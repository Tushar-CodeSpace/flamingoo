//! Streaming `tar.gz` artifact archiving, validation (on upload & extract), and extraction.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use globset::{Glob, GlobSetBuilder};
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType};
use walkdir::WalkDir;

use crate::error::CoreError;

pub const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 250 * 1024 * 1024;
pub const DEFAULT_MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ArchiveMeta {
    pub sha256: String,
    pub size_bytes: u64,
    pub file_count: u64,
}

/// Archives glob-matched workspace files into a gzipped tar file while enforcing containment.
pub async fn archive_workspace_paths(
    workspace_root: PathBuf,
    globs: Vec<String>,
    dest_path: PathBuf,
    max_archive_bytes: u64,
) -> Result<ArchiveMeta, CoreError> {
    tokio::task::spawn_blocking(move || {
        archive_sync(&workspace_root, &globs, &dest_path, max_archive_bytes)
    })
    .await
    .map_err(|err| CoreError::Io(io::Error::other(err)))?
}

fn archive_sync(
    workspace_root: &Path,
    globs: &[String],
    dest_path: &Path,
    max_archive_bytes: u64,
) -> Result<ArchiveMeta, CoreError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in globs {
        let glob = Glob::new(pattern).map_err(|err| {
            CoreError::validation(format!("invalid artifact glob '{pattern}': {err}"))
        })?;
        builder.add(glob);
    }
    let globset = builder
        .build()
        .map_err(|err| CoreError::validation(format!("failed to compile artifact globs: {err}")))?;

    let canon_root = std::fs::canonicalize(workspace_root)?;
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let out_file = File::create(dest_path)?;
    let encoder = GzEncoder::new(out_file, Compression::fast());
    let mut tar_builder = Builder::new(encoder);
    let mut file_count = 0u64;

    for entry in WalkDir::new(&canon_root).follow_links(false) {
        let entry = entry.map_err(|err| CoreError::Io(io::Error::other(err)))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&canon_root)
            .map_err(|_| CoreError::validation("artifact path escaped workspace root"))?;
        if !globset.is_match(rel) {
            continue;
        }
        let canon_file = std::fs::canonicalize(entry.path())?;
        if !canon_file.starts_with(&canon_root) {
            return Err(CoreError::validation(
                "artifact file symlink resolves outside workspace root",
            ));
        }
        tar_builder.append_path_with_name(&canon_file, rel)?;
        file_count += 1;
    }

    let encoder = tar_builder.into_inner()?;
    encoder.finish()?;

    let (sha256, size_bytes) = sha256_file(dest_path)?;
    if size_bytes > max_archive_bytes {
        let _ = std::fs::remove_file(dest_path);
        return Err(CoreError::validation(format!(
            "artifact size {size_bytes} exceeds limit {max_archive_bytes}"
        )));
    }

    Ok(ArchiveMeta {
        sha256,
        size_bytes,
        file_count,
    })
}

/// Validates every tar entry header and total uncompressed size **before** accepting an upload.
pub async fn validate_artifact_tar(
    archive_path: PathBuf,
    max_extracted_bytes: u64,
) -> Result<u64, CoreError> {
    tokio::task::spawn_blocking(move || validate_tar_sync(&archive_path, max_extracted_bytes))
        .await
        .map_err(|err| CoreError::Io(io::Error::other(err)))?
}

fn validate_tar_sync(archive_path: &Path, max_extracted_bytes: u64) -> Result<u64, CoreError> {
    let file = File::open(archive_path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut total_uncompressed = 0u64;
    let mut file_count = 0u64;

    for entry in archive.entries()? {
        let entry = entry?;
        let entry_type = entry.header().entry_type();
        let entry_path = entry.path()?;
        validate_tar_path(&entry_path)?;
        match entry_type {
            EntryType::Regular | EntryType::Directory => {}
            other => {
                return Err(CoreError::validation(format!(
                    "disallowed tar entry type {other:?} in artifact archive"
                )));
            }
        }
        let size = entry.header().size()?;
        total_uncompressed = total_uncompressed
            .checked_add(size)
            .ok_or_else(|| CoreError::validation("artifact uncompressed size overflow"))?;
        if total_uncompressed > max_extracted_bytes {
            return Err(CoreError::validation(format!(
                "artifact exceeds max uncompressed size {max_extracted_bytes}"
            )));
        }
        if entry_type == EntryType::Regular {
            file_count += 1;
        }
    }
    Ok(file_count)
}

/// Safely extracts a validated `.tar.gz` into `target_dir` with decompression limit enforcement.
pub async fn extract_artifact_tar(
    archive_path: PathBuf,
    target_dir: PathBuf,
    max_extracted_bytes: u64,
) -> Result<u64, CoreError> {
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&target_dir)?;
        let canon_target = std::fs::canonicalize(&target_dir)?;
        let file = File::open(&archive_path)?;
        let decoder = GzDecoder::new(file);
        let mut archive = Archive::new(decoder);
        let mut total_written = 0u64;
        let mut file_count = 0u64;

        for entry in archive.entries()? {
            let mut entry = entry?;
            let entry_type = entry.header().entry_type();
            let rel = entry.path()?.into_owned();
            validate_tar_path(&rel)?;
            let dest = canon_target.join(&rel);
            match entry_type {
                EntryType::Directory => {
                    std::fs::create_dir_all(&dest)?;
                }
                EntryType::Regular => {
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out = File::create(&dest)?;
                    let mut buf = [0u8; 8192];
                    loop {
                        let n = entry.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        total_written = total_written
                            .checked_add(n as u64)
                            .ok_or_else(|| CoreError::validation("artifact size overflow"))?;
                        if total_written > max_extracted_bytes {
                            return Err(CoreError::validation(
                                "artifact exceeds max extracted byte limit",
                            ));
                        }
                        io::Write::write_all(&mut out, &buf[..n])?;
                    }
                    file_count += 1;
                }
                other => {
                    return Err(CoreError::validation(format!(
                        "disallowed tar entry type {other:?} during extraction"
                    )));
                }
            }
        }
        Ok(file_count)
    })
    .await
    .map_err(|err| CoreError::Io(io::Error::other(err)))?
}

fn validate_tar_path(path: &Path) -> Result<(), CoreError> {
    if path.is_absolute() {
        return Err(CoreError::validation("tar entry contains absolute path"));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::validation(
                    "tar entry contains disallowed traversal component",
                ));
            }
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<(String, u64), CoreError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn archives_validates_and_extracts_safely() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join("dist")).unwrap();
        std::fs::write(ws.join("dist/app"), b"hello-binary").unwrap();
        let tar_path = dir.path().join("artifact.tar.gz");

        let meta = archive_workspace_paths(
            ws,
            vec!["dist/*".to_string()],
            tar_path.clone(),
            DEFAULT_MAX_ARTIFACT_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(meta.file_count, 1);
        assert_eq!(meta.sha256.len(), 64);

        assert_eq!(
            validate_artifact_tar(tar_path.clone(), DEFAULT_MAX_EXTRACTED_BYTES)
                .await
                .unwrap(),
            1
        );

        let out_dir = dir.path().join("out");
        extract_artifact_tar(tar_path, out_dir.clone(), DEFAULT_MAX_EXTRACTED_BYTES)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(out_dir.join("dist/app")).unwrap(),
            b"hello-binary"
        );
    }

    #[tokio::test]
    async fn rejects_tar_slip_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let bad_tar = dir.path().join("bad.tar.gz");
        {
            let file = File::create(&bad_tar).unwrap();
            let enc = GzEncoder::new(file, Compression::fast());
            let mut builder = Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            let data = b"escape";
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "../escape.txt", &data[..])
                .unwrap_err();
        }
        // Validate path guard directly as well (tar::Builder rejects `..` by default).
        assert!(validate_tar_path(Path::new("../escape.txt")).is_err());
        assert!(validate_tar_path(Path::new("/etc/passwd")).is_err());
    }
}
