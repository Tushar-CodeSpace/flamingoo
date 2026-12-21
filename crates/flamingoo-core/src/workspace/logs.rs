//! Append-only NDJSON build log writer with 16-byte `(seq, byte_offset)` sidecar index,
//! per-line (`64 KiB`) and per-job (`50 MB`) caps, idempotent ingestion watermark,
//! and crash-tolerant reader.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const MAX_LOG_LINE_BYTES: usize = 64 * 1024;
pub const MAX_JOB_LOG_BYTES: u64 = 50 * 1024 * 1024;
pub const IDX_INTERVAL_LINES: u64 = 100;
const IDX_RECORD_BYTES: u64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub stream: LogStream,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub text: String,
}

/// Returns the `.idx` sidecar path for a `.log.ndjson` file.
pub fn idx_path_for(log_path: &Path) -> PathBuf {
    let mut s = log_path.as_os_str().to_os_string();
    s.push(".idx");
    PathBuf::from(s)
}

pub struct LogWriter {
    log_path: PathBuf,
    idx_path: PathBuf,
    log_file: File,
    idx_file: File,
    last_accepted_seq: u64,
    bytes_written: u64,
    lines_since_idx: u64,
    capped: bool,
    max_line_bytes: usize,
    max_job_bytes: u64,
}

impl LogWriter {
    pub fn open(
        log_path: PathBuf,
        max_line_bytes: usize,
        max_job_bytes: u64,
    ) -> Result<Self, CoreError> {
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let idx_path = idx_path_for(&log_path);
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&log_path)?;
        let bytes_written = log_file.metadata()?.len();

        let idx_file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&idx_path)?;

        // Truncate any incomplete trailing < 16-byte index record from a prior crash.
        let idx_len = idx_file.metadata()?.len();
        let aligned = idx_len - (idx_len % IDX_RECORD_BYTES);
        if aligned != idx_len {
            idx_file.set_len(aligned)?;
        }

        let last_accepted_seq = detect_last_seq(&log_path)?;

        Ok(Self {
            log_path,
            idx_path,
            log_file,
            idx_file,
            last_accepted_seq,
            bytes_written,
            lines_since_idx: 0,
            capped: bytes_written >= max_job_bytes,
            max_line_bytes,
            max_job_bytes,
        })
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn idx_path(&self) -> &Path {
        &self.idx_path
    }

    pub fn last_accepted_seq(&self) -> u64 {
        self.last_accepted_seq
    }

    pub fn is_capped(&self) -> bool {
        self.capped
    }

    /// Appends a single log entry idempotently (ignores `seq <= last_accepted_seq`).
    /// Returns `Ok(true)` if written, `Ok(false)` if deduplicated or dropped after cap.
    pub fn append(&mut self, mut entry: LogEntry) -> Result<bool, CoreError> {
        if entry.seq <= self.last_accepted_seq {
            return Ok(false);
        }
        if self.capped {
            self.last_accepted_seq = entry.seq;
            return Ok(false);
        }

        if entry.text.len() > self.max_line_bytes {
            let mut cut = self.max_line_bytes;
            while !entry.text.is_char_boundary(cut) {
                cut -= 1;
            }
            entry.text.truncate(cut);
            entry.text.push_str("...[line truncated]");
        }

        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');

        let next_total = self.bytes_written.saturating_add(line.len() as u64);
        if next_total > self.max_job_bytes {
            self.capped = true;
            let notice = LogEntry {
                seq: entry.seq,
                timestamp_ms: entry.timestamp_ms,
                stream: LogStream::System,
                step_id: entry.step_id,
                text: format!(
                    "[flamingoo] per-job log cap ({} bytes) reached; further output is drained and discarded",
                    self.max_job_bytes
                ),
            };
            let mut notice_line = serde_json::to_vec(&notice)?;
            notice_line.push(b'\n');
            self.log_file.write_all(&notice_line)?;
            self.log_file.flush()?;
            self.bytes_written = self.bytes_written.saturating_add(notice_line.len() as u64);
            self.last_accepted_seq = entry.seq;
            return Ok(true);
        }

        let offset_before = self.bytes_written;
        self.log_file.write_all(&line)?;
        self.bytes_written = next_total;
        self.last_accepted_seq = entry.seq;
        self.lines_since_idx += 1;

        // Write `.idx` strictly after flushing `.log.ndjson` so offsets always point to valid data.
        if self.lines_since_idx >= IDX_INTERVAL_LINES || entry.seq == 1 {
            self.log_file.flush()?;
            let mut rec = [0u8; 16];
            rec[..8].copy_from_slice(&entry.seq.to_le_bytes());
            rec[8..].copy_from_slice(&offset_before.to_le_bytes());
            self.idx_file.write_all(&rec)?;
            self.idx_file.flush()?;
            self.lines_since_idx = 0;
        }

        Ok(true)
    }

    pub fn flush(&mut self) -> Result<(), CoreError> {
        self.log_file.flush()?;
        Ok(())
    }
}

fn detect_last_seq(log_path: &Path) -> Result<u64, CoreError> {
    if !log_path.exists() {
        return Ok(0);
    }
    let file = File::open(log_path)?;
    let reader = BufReader::new(file);
    let mut last_seq = 0u64;
    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        if let Ok(entry) = serde_json::from_str::<LogEntry>(&line) {
            if entry.seq > last_seq {
                last_seq = entry.seq;
            }
        }
    }
    Ok(last_seq)
}

pub struct LogReader;

impl LogReader {
    /// Reads up to `limit` entries starting at `from_seq`, using `.idx` for fast seek
    /// and ignoring any unterminated trailing line left by a crash.
    pub fn read_from(
        log_path: &Path,
        from_seq: u64,
        limit: usize,
    ) -> Result<Vec<LogEntry>, CoreError> {
        if !log_path.exists() {
            return Ok(Vec::new());
        }
        let start_offset = find_nearest_offset(&idx_path_for(log_path), from_seq).unwrap_or(0);
        let mut file = File::open(log_path)?;
        file.seek(SeekFrom::Start(start_offset))?;
        let mut reader = BufReader::new(file);
        let mut out = Vec::new();
        let mut buf = Vec::new();

        while out.len() < limit {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            // Ignore unterminated trailing line from a crashed write.
            if !buf.ends_with(b"\n") {
                break;
            }
            if let Ok(entry) = serde_json::from_slice::<LogEntry>(&buf) {
                if entry.seq >= from_seq {
                    out.push(entry);
                }
            }
        }
        Ok(out)
    }
}

fn find_nearest_offset(idx_path: &Path, target_seq: u64) -> Option<u64> {
    let mut file = File::open(idx_path).ok()?;
    let len = file.metadata().ok()?.len();
    let records = len / IDX_RECORD_BYTES;
    if records == 0 {
        return None;
    }

    let mut best_offset = 0u64;
    let mut lo = 0u64;
    let mut hi = records;
    let mut rec = [0u8; 16];

    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if file.seek(SeekFrom::Start(mid * IDX_RECORD_BYTES)).is_err() {
            break;
        }
        if file.read_exact(&mut rec).is_err() {
            break;
        }
        let seq = u64::from_le_bytes(rec[..8].try_into().ok()?);
        let offset = u64::from_le_bytes(rec[8..].try_into().ok()?);
        if seq <= target_seq {
            best_offset = offset;
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(best_offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_deduplicates_indexes_and_handles_crash_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.log.ndjson");
        let mut writer =
            LogWriter::open(path.clone(), MAX_LOG_LINE_BYTES, MAX_JOB_LOG_BYTES).unwrap();

        for seq in 1..=250 {
            let ok = writer
                .append(LogEntry {
                    seq,
                    timestamp_ms: seq as i64,
                    stream: LogStream::Stdout,
                    step_id: Some("build".to_string()),
                    text: format!("line {seq}"),
                })
                .unwrap();
            assert!(ok);
        }
        // Retry duplicate batch must be ignored idempotently.
        assert!(!writer
            .append(LogEntry {
                seq: 200,
                timestamp_ms: 200,
                stream: LogStream::Stdout,
                step_id: None,
                text: "dup".to_string(),
            })
            .unwrap());
        writer.flush().unwrap();

        // Append corrupted unterminated trailing line and partial index bytes.
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(br#"{"seq":251,"trunc"#)
            .unwrap();
        OpenOptions::new()
            .append(true)
            .open(idx_path_for(&path))
            .unwrap()
            .write_all(b"partial")
            .unwrap();

        let entries = LogReader::read_from(&path, 200, 100).unwrap();
        assert_eq!(entries.len(), 51);
        assert_eq!(entries.first().unwrap().seq, 200);
        assert_eq!(entries.last().unwrap().seq, 250);
    }

    #[test]
    fn enforces_per_job_log_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cap.log.ndjson");
        let mut writer = LogWriter::open(path.clone(), 128, 300).unwrap();
        for seq in 1..=20 {
            writer
                .append(LogEntry {
                    seq,
                    timestamp_ms: seq as i64,
                    stream: LogStream::Stdout,
                    step_id: None,
                    text: "x".repeat(80),
                })
                .unwrap();
        }
        assert!(writer.is_capped());
        writer.flush().unwrap();
        let entries = LogReader::read_from(&path, 1, 100).unwrap();
        assert!(entries.iter().any(|e| e.stream == LogStream::System));
    }
}
