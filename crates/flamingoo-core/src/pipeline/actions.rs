//! GitHub Actions-style `uses:` module parser, built-in shims, and composite `action.yml` loader.
//!
//! Security: dynamic `with:` values are always passed through environment variables
//! (`INPUT_*` / `FLAMINGOO_ACTION_*`), never interpolated directly into shell scripts.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Parsed target of a `uses:` reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionRef {
    /// Local workspace path starting with `./`.
    Local(String),
    /// Remote repository reference (`owner/repo[/subpath]@ref`).
    Remote {
        owner: String,
        repo: String,
        subpath: Option<String>,
        git_ref: String,
    },
}

impl ActionRef {
    /// Canonical `owner/repo` key for built-in shim lookup.
    pub fn repo_key(&self) -> Option<String> {
        match self {
            Self::Remote { owner, repo, .. } => {
                Some(format!("{}/{}", owner.to_lowercase(), repo.to_lowercase()))
            }
            Self::Local(_) => None,
        }
    }
}

/// Parses `owner/repo@ref`, `owner/repo/subpath@ref`, or `./local/action`.
pub fn parse_action_ref(uses: &str) -> Result<ActionRef, CoreError> {
    let trimmed = uses.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation("step 'uses' cannot be empty"));
    }
    if trimmed.starts_with("./") {
        if trimmed.split('/').any(|s| s == "..") {
            return Err(CoreError::validation(format!(
                "local action path '{trimmed}' cannot contain '..'"
            )));
        }
        return Ok(ActionRef::Local(trimmed.to_string()));
    }

    let Some((repo_part, git_ref)) = trimmed.split_once('@') else {
        return Err(CoreError::validation(format!(
            "action '{trimmed}' must include '@<ref>' (e.g., actions/checkout@v4)"
        )));
    };
    if git_ref.trim().is_empty() || git_ref.contains(char::is_whitespace) {
        return Err(CoreError::validation(format!(
            "invalid ref '{git_ref}' in action '{trimmed}'"
        )));
    }
    let segs: Vec<&str> = repo_part.split('/').collect();
    if segs.len() < 2 || segs[0].is_empty() || segs[1].is_empty() {
        return Err(CoreError::validation(format!(
            "invalid action reference '{trimmed}' (expected owner/repo@ref)"
        )));
    }
    let subpath = if segs.len() > 2 {
        let sub = segs[2..].join("/");
        if sub.split('/').any(|s| s == "..") {
            return Err(CoreError::validation(format!(
                "action subpath '{sub}' cannot contain '..'"
            )));
        }
        Some(sub)
    } else {
        None
    };

    Ok(ActionRef::Remote {
        owner: segs[0].to_string(),
        repo: segs[1].to_string(),
        subpath,
        git_ref: git_ref.trim().to_string(),
    })
}

/// Subset of GitHub Actions `action.yml` / `action.yaml` supporting composite actions.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActionManifest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, ActionInputDef>,
    pub runs: ActionRuns,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ActionInputDef {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActionRuns {
    pub using: String,
    #[serde(default)]
    pub steps: Vec<CompositeStep>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompositeStep {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Loads `action.yml` or `action.yaml` from a local action directory.
pub fn load_action_manifest(action_dir: &Path) -> Result<ActionManifest, CoreError> {
    let candidates = [
        action_dir.join("action.yml"),
        action_dir.join("action.yaml"),
    ];
    let Some(path) = candidates.into_iter().find(|p| p.exists()) else {
        return Err(CoreError::NotFound(format!(
            "no action.yml or action.yaml found in '{}'",
            action_dir.display()
        )));
    };
    let raw = std::fs::read_to_string(&path)?;
    let manifest: ActionManifest = serde_yaml_ng::from_str(&raw).map_err(|err| {
        CoreError::validation(format!(
            "invalid action manifest '{}': {err}",
            path.display()
        ))
    })?;
    if manifest.runs.using != "composite" {
        return Err(CoreError::Executor(format!(
            "action '{}' uses unsupported runtime '{}'; only 'composite' actions and built-in shims are supported in v1",
            manifest.name, manifest.runs.using
        )));
    }
    Ok(manifest)
}

/// Resolved built-in shim command + environment variables passed safely outside the script string.
#[derive(Debug, Clone)]
pub struct ResolvedAction {
    pub script: String,
    pub env: BTreeMap<String, String>,
}

/// Maps `with:` input entries to GitHub Actions standard `INPUT_<UPPER_NAME>` environment variables.
pub fn build_action_input_env(with: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (k, v) in with {
        let key = format!("INPUT_{}", k.trim().to_ascii_uppercase().replace(' ', "_"));
        env.insert(key, v.clone());
    }
    env
}

/// Attempts to resolve a built-in native shim for popular GitHub Actions modules.
pub fn resolve_builtin_shim(
    action_ref: &ActionRef,
    with: &BTreeMap<String, String>,
) -> Option<ResolvedAction> {
    let repo_key = action_ref.repo_key()?;
    let mut env = build_action_input_env(with);

    match repo_key.as_str() {
        "actions/checkout" => {
            if let Some(repo) = with.get("repository") {
                env.insert("FLAMINGOO_ACTION_REPO".to_string(), repo.clone());
            }
            if let Some(git_ref) = with.get("ref") {
                env.insert("FLAMINGOO_ACTION_REF".to_string(), git_ref.clone());
            }
            env.insert(
                "FLAMINGOO_ACTION_DEPTH".to_string(),
                with.get("fetch-depth")
                    .cloned()
                    .unwrap_or_else(|| "1".to_string()),
            );
            env.insert(
                "FLAMINGOO_ACTION_PATH".to_string(),
                with.get("path").cloned().unwrap_or_else(|| ".".to_string()),
            );
            if let Some(tok) = with.get("token") {
                env.insert("FLAMINGOO_ACTION_TOKEN".to_string(), tok.clone());
            }

            let script = r#"
TARGET="${FLAMINGOO_ACTION_PATH:-.}"
DEPTH="${FLAMINGOO_ACTION_DEPTH:-1}"
REF="${FLAMINGOO_ACTION_REF:-${FLAMINGOO_REF_NAME:-}}"
REPO="${FLAMINGOO_ACTION_REPO:-}"

if [ -z "$REPO" ]; then
  echo "[actions/checkout] missing 'with.repository' (skipping remote clone)"
  exit 0
fi

case "$REPO" in
  https://*|http://*|ssh://*|git@*) URL="$REPO" ;;
  *) URL="https://github.com/${REPO}.git" ;;
esac

mkdir -p "$TARGET"
CLONE_ARGS=""
if [ "$DEPTH" != "0" ]; then
  CLONE_ARGS="--depth $DEPTH"
fi
if [ -n "$REF" ]; then
  CLONE_ARGS="$CLONE_ARGS --branch $REF"
fi

if [ -n "${FLAMINGOO_ACTION_TOKEN:-}" ]; then
  AUTH_HEADER="AUTHORIZATION: basic $(printf 'x-access-token:%s' "$FLAMINGOO_ACTION_TOKEN" | base64 | tr -d '\n')"
  # shellcheck disable=SC2086
  git -c "http.extraheader=$AUTH_HEADER" clone $CLONE_ARGS "$URL" "$TARGET"
else
  # shellcheck disable=SC2086
  git clone $CLONE_ARGS "$URL" "$TARGET"
fi
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        "actions/upload-artifact" => {
            env.insert(
                "FLAMINGOO_ARTIFACT_NAME".to_string(),
                with.get("name")
                    .cloned()
                    .unwrap_or_else(|| "artifact".to_string()),
            );
            env.insert(
                "FLAMINGOO_ARTIFACT_PATH".to_string(),
                with.get("path").cloned().unwrap_or_else(|| ".".to_string()),
            );
            let script = r#"
DEST="${FLAMINGOO_WORKSPACE}/.flamingoo-artifacts/${FLAMINGOO_ARTIFACT_NAME}"
mkdir -p "$DEST"
cp -R ${FLAMINGOO_ARTIFACT_PATH} "$DEST/"
echo "[actions/upload-artifact] staged '${FLAMINGOO_ARTIFACT_NAME}' from '${FLAMINGOO_ARTIFACT_PATH}'"
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        "actions/download-artifact" => {
            env.insert(
                "FLAMINGOO_ARTIFACT_NAME".to_string(),
                with.get("name")
                    .cloned()
                    .unwrap_or_else(|| "artifact".to_string()),
            );
            env.insert(
                "FLAMINGOO_ARTIFACT_PATH".to_string(),
                with.get("path").cloned().unwrap_or_else(|| ".".to_string()),
            );
            let script = r#"
SRC="${FLAMINGOO_WORKSPACE}/.flamingoo-artifacts/${FLAMINGOO_ARTIFACT_NAME}"
mkdir -p "${FLAMINGOO_ARTIFACT_PATH}"
if [ -d "$SRC" ]; then
  cp -R "$SRC"/. "${FLAMINGOO_ARTIFACT_PATH}/"
  echo "[actions/download-artifact] restored '${FLAMINGOO_ARTIFACT_NAME}' to '${FLAMINGOO_ARTIFACT_PATH}'"
else
  echo "[actions/download-artifact] no staged artifact named '${FLAMINGOO_ARTIFACT_NAME}'" >&2
  exit 1
fi
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        "actions/cache" => {
            env.insert(
                "FLAMINGOO_CACHE_KEY".to_string(),
                with.get("key")
                    .cloned()
                    .unwrap_or_else(|| "default".to_string()),
            );
            env.insert(
                "FLAMINGOO_CACHE_PATH".to_string(),
                with.get("path").cloned().unwrap_or_default(),
            );
            let script = r#"
CACHE_DIR="${HOME}/.flamingoo-cache/${FLAMINGOO_CACHE_KEY}"
if [ -n "${FLAMINGOO_CACHE_PATH}" ] && [ -d "$CACHE_DIR" ]; then
  mkdir -p "${FLAMINGOO_CACHE_PATH}"
  cp -R "$CACHE_DIR"/. "${FLAMINGOO_CACHE_PATH}/"
  echo "[actions/cache] restored cache key '${FLAMINGOO_CACHE_KEY}'"
else
  echo "[actions/cache] cache miss for key '${FLAMINGOO_CACHE_KEY}'"
fi
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        "actions/setup-node" => {
            let script = r#"
echo "[actions/setup-node] requested version: ${INPUT_NODE_VERSION:-system}"
node --version
npm --version
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        "dtolnay/rust-toolchain" => {
            let script = r#"
echo "[dtolnay/rust-toolchain] requested toolchain: ${INPUT_TOOLCHAIN:-stable}"
rustc --version
cargo --version
"#
            .trim()
            .to_string();
            Some(ResolvedAction { script, env })
        }
        _ => None,
    }
}

/// Returns the built-in action catalog for UI quick-insert suggestions.
pub fn builtin_action_catalog() -> Vec<(&'static str, &'static str)> {
    vec![
        ("actions/checkout@v4", "Clone repository into workspace"),
        ("actions/cache@v4", "Restore cached paths by key"),
        ("actions/upload-artifact@v4", "Stage build artifacts"),
        ("actions/download-artifact@v4", "Restore staged artifacts"),
        ("actions/setup-node@v4", "Verify Node.js / npm runtime"),
        ("dtolnay/rust-toolchain@stable", "Verify Rust toolchain"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_remote_subpath_and_local_action_refs() {
        assert_eq!(
            parse_action_ref("actions/checkout@v4").unwrap(),
            ActionRef::Remote {
                owner: "actions".to_string(),
                repo: "checkout".to_string(),
                subpath: None,
                git_ref: "v4".to_string(),
            }
        );
        assert_eq!(
            parse_action_ref("org/repo/actions/lint@main").unwrap(),
            ActionRef::Remote {
                owner: "org".to_string(),
                repo: "repo".to_string(),
                subpath: Some("actions/lint".to_string()),
                git_ref: "main".to_string(),
            }
        );
        assert_eq!(
            parse_action_ref("./.flamingoo/actions/custom").unwrap(),
            ActionRef::Local("./.flamingoo/actions/custom".to_string())
        );
        assert!(parse_action_ref("../escape").is_err());
        assert!(parse_action_ref("actions/checkout").is_err());
    }

    #[test]
    fn resolves_builtin_shims_and_maps_inputs_to_env() {
        let mut with = BTreeMap::new();
        with.insert("repository".to_string(), "octocat/hello-world".to_string());
        with.insert("ref".to_string(), "main".to_string());
        let parsed = parse_action_ref("actions/checkout@v4").unwrap();
        let resolved = resolve_builtin_shim(&parsed, &with).unwrap();
        assert_eq!(
            resolved
                .env
                .get("FLAMINGOO_ACTION_REPO")
                .map(String::as_str),
            Some("octocat/hello-world")
        );
        assert_eq!(
            resolved.env.get("INPUT_REPOSITORY").map(String::as_str),
            Some("octocat/hello-world")
        );
        assert!(!resolved.script.contains("octocat/hello-world"));
    }

    #[test]
    fn loads_composite_manifest_and_rejects_node_runtime() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("action.yml"),
            "name: My Action\nruns:\n  using: composite\n  steps:\n    - name: Run\n      run: echo ok\n      shell: bash\n",
        )
        .unwrap();
        let m = load_action_manifest(dir.path()).unwrap();
        assert_eq!(m.runs.steps.len(), 1);

        let dir2 = tempfile::tempdir().unwrap();
        std::fs::write(
            dir2.path().join("action.yml"),
            "name: Js Action\nruns:\n  using: node20\n",
        )
        .unwrap();
        assert!(load_action_manifest(dir2.path()).is_err());
    }
}
