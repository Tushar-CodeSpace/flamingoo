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
        "ansible/ssh-exec" => Some(build_ssh_exec_action(env)),
        "ansible/ssh-copy" => Some(build_ssh_copy_action(env)),
        "ansible/module" => Some(build_ansible_module_action(env, None, None)),
        "ansible/ping" => Some(build_ansible_module_action(
            env,
            Some("ansible.builtin.ping"),
            None,
        )),
        "ansible/apt" => Some(build_ansible_apt_action(env)),
        "ansible/systemd" => Some(build_ansible_systemd_action(env)),
        "ansible/playbook" => Some(build_ansible_playbook_action(env)),
        _ => None,
    }
}

/// Shared shell helper for SSH authentication using secret env var references.
/// Never passes passwords via CLI flags and always cleans up temporary key/inventory files.
const SSH_AUTH_PREAMBLE: &str = r#"
flm_work_tmp="$(mktemp -d "${TMPDIR:-/tmp}/flamingoo-ssh.XXXXXX")"
chmod 0700 "$flm_work_tmp"
flm_key_file=""
flm_inv_file=""
flm_vars_file=""
flm_pb_file=""
flm_cleanup() {
  rm -rf "$flm_work_tmp"
}
trap flm_cleanup EXIT

flm_read_secret_var() {
  local var_name="$1"
  if ! printf '%s' "$var_name" | grep -Eq '^[A-Za-z_][A-Za-z0-9_]*$'; then
    echo "[ansible] invalid secret variable name '${var_name}'" >&2
    exit 1
  fi
  local val
  if ! val="$(printenv "$var_name")"; then
    echo "[ansible] secret '${var_name}' is not available in job env (add it to jobs.<id>.secrets)" >&2
    exit 1
  fi
  printf '%s' "$val"
}

FLM_HOST="${INPUT_HOST:-}"
FLM_USER="${INPUT_USER:-}"
FLM_PORT="${INPUT_PORT:-22}"
FLM_CONNECT_TIMEOUT="${INPUT_CONNECT_TIMEOUT:-15}"
FLM_STRICT_HK="${INPUT_STRICT_HOST_KEY_CHECKING:-accept-new}"
FLM_KEY_SECRET="${INPUT_KEY_SECRET:-}"
FLM_PASS_SECRET="${INPUT_PASSWORD_SECRET:-}"
FLM_BECOME="${INPUT_BECOME:-false}"
FLM_BECOME_PASS_SECRET="${INPUT_BECOME_PASSWORD_SECRET:-}"

if [ -z "$FLM_HOST" ]; then
  echo "[ansible] missing required 'with.host'" >&2
  exit 1
fi
if [ -z "$FLM_USER" ]; then
  echo "[ansible] missing required 'with.user'" >&2
  exit 1
fi
if ! printf '%s' "$FLM_PORT" | grep -Eq '^[0-9]+$'; then
  echo "[ansible] invalid 'with.port' value '${FLM_PORT}'" >&2
  exit 1
fi
if ! printf '%s' "$FLM_CONNECT_TIMEOUT" | grep -Eq '^[0-9]+$'; then
  echo "[ansible] invalid 'with.connect_timeout' value '${FLM_CONNECT_TIMEOUT}'" >&2
  exit 1
fi
case "$FLM_STRICT_HK" in
  accept-new|yes|no) ;;
  *)
    echo "[ansible] invalid 'with.strict_host_key_checking' (expected accept-new, yes, or no)" >&2
    exit 1
    ;;
esac

FLM_USE_SSHPASS=0
if [ -n "$FLM_KEY_SECRET" ]; then
  flm_key_content="$(flm_read_secret_var "$FLM_KEY_SECRET")"
  flm_key_file="${flm_work_tmp}/id_key"
  umask 077
  printf '%s\n' "$flm_key_content" > "$flm_key_file"
  chmod 0600 "$flm_key_file"
  unset flm_key_content
elif [ -n "$FLM_PASS_SECRET" ]; then
  if ! command -v sshpass >/dev/null 2>&1; then
    echo "[ansible] 'sshpass' is required for password authentication; install sshpass on the worker or use key_secret" >&2
    exit 1
  fi
  SSHPASS="$(flm_read_secret_var "$FLM_PASS_SECRET")"
  export SSHPASS
  FLM_USE_SSHPASS=1
fi
"#;

const ANSIBLE_INVENTORY_PREAMBLE: &str = r#"
flm_require_cmd() {
  local bin="$1"
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "[ansible] '${bin}' not found on worker; install ansible-core (e.g. sudo apt install ansible)" >&2
    exit 1
  fi
}

flm_inv_file="${flm_work_tmp}/inventory.ini"
umask 077
{
  printf '[targets]\n'
  OLD_IFS="$IFS"
  IFS=','
  for raw_host in $FLM_HOST; do
    h="$(printf '%s' "$raw_host" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    if [ -n "$h" ]; then
      printf '%s ansible_host=%s ansible_port=%s ansible_user=%s\n' "$h" "$h" "$FLM_PORT" "$FLM_USER"
    fi
  done
  IFS="$OLD_IFS"
  printf '\n[targets:vars]\n'
  printf 'ansible_ssh_common_args=-o StrictHostKeyChecking=%s -o ConnectTimeout=%s -o UserKnownHostsFile=%s/known_hosts\n' "$FLM_STRICT_HK" "$FLM_CONNECT_TIMEOUT" "$flm_work_tmp"
  if [ -n "$flm_key_file" ]; then
    printf 'ansible_ssh_private_key_file=%s\n' "$flm_key_file"
  fi
} > "$flm_inv_file"
chmod 0600 "$flm_inv_file"

flm_vars_file="${flm_work_tmp}/extra-secrets.json"
python3 - "$flm_vars_file" "$FLM_USE_SSHPASS" "$FLM_BECOME_PASS_SECRET" <<'PY'
import json, os, re, sys
out_path, use_sshpass, become_var = sys.argv[1], sys.argv[2], sys.argv[3]
data = {}
if use_sshpass == "1":
    data["ansible_ssh_pass"] = os.environ.get("SSHPASS", "")
if become_var:
    if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", become_var):
        sys.stderr.write(f"[ansible] invalid become_password_secret '{become_var}'\n")
        sys.exit(1)
    if become_var not in os.environ:
        sys.stderr.write(f"[ansible] secret '{become_var}' is not available in job env\n")
        sys.exit(1)
    data["ansible_become_pass"] = os.environ[become_var]
fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as fh:
    json.dump(data, fh)
PY
chmod 0600 "$flm_vars_file"

export ANSIBLE_NOCOLOR=1
export ANSIBLE_FORCE_COLOR=0
export ANSIBLE_HOST_KEY_CHECKING=False
if [ "$FLM_STRICT_HK" = "yes" ]; then
  export ANSIBLE_HOST_KEY_CHECKING=True
fi
"#;

fn build_ssh_exec_action(env: BTreeMap<String, String>) -> ResolvedAction {
    let script = format!(
        r#"{SSH_AUTH_PREAMBLE}
if ! command -v ssh >/dev/null 2>&1; then
  echo "[ansible/ssh-exec] 'ssh' client not found on worker; install openssh-client" >&2
  exit 1
fi
FLM_CMD="${{INPUT_COMMAND:-}}"
if [ -z "$FLM_CMD" ]; then
  echo "[ansible/ssh-exec] missing required 'with.command'" >&2
  exit 1
fi

SSH_OPTS=(-p "$FLM_PORT" -o "StrictHostKeyChecking=$FLM_STRICT_HK" -o "ConnectTimeout=$FLM_CONNECT_TIMEOUT" -o "UserKnownHostsFile=${{flm_work_tmp}}/known_hosts" -o "BatchMode=yes")
if [ "$FLM_USE_SSHPASS" -eq 1 ]; then
  SSH_OPTS=(-p "$FLM_PORT" -o "StrictHostKeyChecking=$FLM_STRICT_HK" -o "ConnectTimeout=$FLM_CONNECT_TIMEOUT" -o "UserKnownHostsFile=${{flm_work_tmp}}/known_hosts")
fi
if [ -n "$flm_key_file" ]; then
  SSH_OPTS+=(-i "$flm_key_file")
fi

REMOTE_RUNNER="bash -euo pipefail -s"
if [ "$FLM_BECOME" = "true" ]; then
  REMOTE_RUNNER="sudo -n bash -euo pipefail -s"
fi

OLD_IFS="$IFS"
IFS=','
for raw_host in $FLM_HOST; do
  h="$(printf '%s' "$raw_host" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
  [ -z "$h" ] && continue
  echo "[ansible/ssh-exec] connecting to ${{FLM_USER}}@${{h}}:${{FLM_PORT}}"
  if [ "$FLM_USE_SSHPASS" -eq 1 ]; then
    printf '%s\n' "$FLM_CMD" | sshpass -e ssh "${{SSH_OPTS[@]}}" "${{FLM_USER}}@${{h}}" "$REMOTE_RUNNER"
  else
    printf '%s\n' "$FLM_CMD" | ssh "${{SSH_OPTS[@]}}" "${{FLM_USER}}@${{h}}" "$REMOTE_RUNNER"
  fi
done
IFS="$OLD_IFS"
"#
    );
    ResolvedAction {
        script: script.trim().to_string(),
        env,
    }
}

fn build_ssh_copy_action(env: BTreeMap<String, String>) -> ResolvedAction {
    let script = format!(
        r#"{SSH_AUTH_PREAMBLE}
if ! command -v scp >/dev/null 2>&1; then
  echo "[ansible/ssh-copy] 'scp' not found on worker; install openssh-client" >&2
  exit 1
fi
FLM_SRC="${{INPUT_SRC:-}}"
FLM_DEST="${{INPUT_DEST:-}}"
FLM_RECURSIVE="${{INPUT_RECURSIVE:-false}}"
if [ -z "$FLM_SRC" ] || [ -z "$FLM_DEST" ]; then
  echo "[ansible/ssh-copy] 'with.src' and 'with.dest' are required" >&2
  exit 1
fi

SCP_OPTS=(-P "$FLM_PORT" -o "StrictHostKeyChecking=$FLM_STRICT_HK" -o "ConnectTimeout=$FLM_CONNECT_TIMEOUT" -o "UserKnownHostsFile=${{flm_work_tmp}}/known_hosts" -o "BatchMode=yes")
if [ "$FLM_USE_SSHPASS" -eq 1 ]; then
  SCP_OPTS=(-P "$FLM_PORT" -o "StrictHostKeyChecking=$FLM_STRICT_HK" -o "ConnectTimeout=$FLM_CONNECT_TIMEOUT" -o "UserKnownHostsFile=${{flm_work_tmp}}/known_hosts")
fi
if [ -n "$flm_key_file" ]; then
  SCP_OPTS+=(-i "$flm_key_file")
fi
if [ "$FLM_RECURSIVE" = "true" ]; then
  SCP_OPTS+=(-r)
fi

OLD_IFS="$IFS"
IFS=','
for raw_host in $FLM_HOST; do
  h="$(printf '%s' "$raw_host" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
  [ -z "$h" ] && continue
  echo "[ansible/ssh-copy] copying '${{FLM_SRC}}' to ${{FLM_USER}}@${{h}}:${{FLM_DEST}}"
  if [ "$FLM_USE_SSHPASS" -eq 1 ]; then
    sshpass -e scp "${{SCP_OPTS[@]}}" "$FLM_SRC" "${{FLM_USER}}@${{h}}:${{FLM_DEST}}"
  else
    scp "${{SCP_OPTS[@]}}" "$FLM_SRC" "${{FLM_USER}}@${{h}}:${{FLM_DEST}}"
  fi
done
IFS="$OLD_IFS"
"#
    );
    ResolvedAction {
        script: script.trim().to_string(),
        env,
    }
}

fn build_ansible_module_action(
    mut env: BTreeMap<String, String>,
    fixed_module: Option<&str>,
    default_args: Option<&str>,
) -> ResolvedAction {
    if let Some(m) = fixed_module {
        env.insert("FLAMINGOO_ANSIBLE_MODULE".to_string(), m.to_string());
    }
    if let Some(a) = default_args {
        env.entry("FLAMINGOO_ANSIBLE_ARGS".to_string())
            .or_insert_with(|| a.to_string());
    }

    let script = format!(
        r#"{SSH_AUTH_PREAMBLE}
{ANSIBLE_INVENTORY_PREAMBLE}
flm_require_cmd ansible

FLM_MODULE="${{FLAMINGOO_ANSIBLE_MODULE:-${{INPUT_MODULE:-}}}}"
FLM_ARGS="${{FLAMINGOO_ANSIBLE_ARGS:-${{INPUT_ARGS:-}}}}"
if [ -z "$FLM_MODULE" ]; then
  echo "[ansible/module] missing required 'with.module' (e.g. ansible.builtin.apt)" >&2
  exit 1
fi

ANSIBLE_CMD=(ansible targets -i "$flm_inv_file" -m "$FLM_MODULE" -e "@${{flm_vars_file}}")
if [ -n "$FLM_ARGS" ]; then
  ANSIBLE_CMD+=(-a "$FLM_ARGS")
fi
if [ "$FLM_BECOME" = "true" ]; then
  ANSIBLE_CMD+=(--become)
fi
if [ "${{INPUT_CHECK:-false}}" = "true" ]; then
  ANSIBLE_CMD+=(--check)
fi
if [ "${{INPUT_DIFF:-false}}" = "true" ]; then
  ANSIBLE_CMD+=(--diff)
fi
if [ -n "${{INPUT_EXTRA_VARS:-}}" ]; then
  ANSIBLE_CMD+=(-e "$INPUT_EXTRA_VARS")
fi

echo "[ansible/module] running module '${{FLM_MODULE}}' on '${{FLM_HOST}}'"
"${{ANSIBLE_CMD[@]}}"
"#
    );
    ResolvedAction {
        script: script.trim().to_string(),
        env,
    }
}

fn build_ansible_apt_action(mut env: BTreeMap<String, String>) -> ResolvedAction {
    let name = env.get("INPUT_NAME").cloned().unwrap_or_default();
    let state = env
        .get("INPUT_STATE")
        .cloned()
        .unwrap_or_else(|| "present".to_string());
    let update_cache = env
        .get("INPUT_UPDATE_CACHE")
        .cloned()
        .unwrap_or_else(|| "false".to_string());
    let args = format!("name={name} state={state} update_cache={update_cache}");
    env.insert("FLAMINGOO_ANSIBLE_ARGS".to_string(), args);
    build_ansible_module_action(env, Some("ansible.builtin.apt"), None)
}

fn build_ansible_systemd_action(mut env: BTreeMap<String, String>) -> ResolvedAction {
    let mut parts = Vec::new();
    if let Some(name) = env.get("INPUT_NAME").filter(|s| !s.is_empty()) {
        parts.push(format!("name={name}"));
    }
    if let Some(state) = env.get("INPUT_STATE").filter(|s| !s.is_empty()) {
        parts.push(format!("state={state}"));
    }
    if let Some(enabled) = env.get("INPUT_ENABLED").filter(|s| !s.is_empty()) {
        parts.push(format!("enabled={enabled}"));
    }
    if let Some(reload) = env.get("INPUT_DAEMON_RELOAD").filter(|s| !s.is_empty()) {
        parts.push(format!("daemon_reload={reload}"));
    }
    env.insert("FLAMINGOO_ANSIBLE_ARGS".to_string(), parts.join(" "));
    build_ansible_module_action(env, Some("ansible.builtin.systemd"), None)
}

fn build_ansible_playbook_action(env: BTreeMap<String, String>) -> ResolvedAction {
    let script = format!(
        r#"{SSH_AUTH_PREAMBLE}
{ANSIBLE_INVENTORY_PREAMBLE}
flm_require_cmd ansible-playbook

if [ -n "${{INPUT_PLAYBOOK_FILE:-}}" ]; then
  flm_pb_file="$INPUT_PLAYBOOK_FILE"
  if [ ! -f "$flm_pb_file" ]; then
    echo "[ansible/playbook] playbook file not found: '${{flm_pb_file}}'" >&2
    exit 1
  fi
elif [ -n "${{INPUT_PLAYBOOK:-}}" ]; then
  flm_pb_file="${{flm_work_tmp}}/playbook.yml"
  printf '%s\n' "$INPUT_PLAYBOOK" > "$flm_pb_file"
  chmod 0600 "$flm_pb_file"
else
  echo "[ansible/playbook] provide either 'with.playbook' or 'with.playbook_file'" >&2
  exit 1
fi

PB_CMD=(ansible-playbook -i "$flm_inv_file" -e "@${{flm_vars_file}}" "$flm_pb_file")
if [ "$FLM_BECOME" = "true" ]; then
  PB_CMD+=(--become)
fi
if [ "${{INPUT_CHECK:-false}}" = "true" ]; then
  PB_CMD+=(--check)
fi
if [ "${{INPUT_DIFF:-false}}" = "true" ]; then
  PB_CMD+=(--diff)
fi
if [ -n "${{INPUT_TAGS:-}}" ]; then
  PB_CMD+=(--tags "$INPUT_TAGS")
fi
if [ -n "${{INPUT_EXTRA_VARS:-}}" ]; then
  PB_CMD+=(-e "$INPUT_EXTRA_VARS")
fi

echo "[ansible/playbook] executing playbook on '${{FLM_HOST}}'"
"${{PB_CMD[@]}}"
"#
    );
    ResolvedAction {
        script: script.trim().to_string(),
        env,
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
        (
            "ansible/ssh-exec@v1",
            "Run commands on remote hosts via SSH (key or password secret)",
        ),
        (
            "ansible/ssh-copy@v1",
            "Copy files to remote hosts via SCP (key or password secret)",
        ),
        (
            "ansible/ping@v1",
            "Verify SSH connectivity and Python via ansible.builtin.ping",
        ),
        (
            "ansible/apt@v1",
            "Manage Debian/Ubuntu packages via ansible.builtin.apt",
        ),
        (
            "ansible/systemd@v1",
            "Manage systemd services via ansible.builtin.systemd",
        ),
        (
            "ansible/module@v1",
            "Run any pre-loaded Ansible module (apt, copy, file, service, shell, ...)",
        ),
        (
            "ansible/playbook@v1",
            "Run an inline or file-based Ansible playbook over SSH",
        ),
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

    #[test]
    fn resolves_ansible_ssh_and_builtin_module_shims_safely() {
        let cases = [
            "ansible/ssh-exec@v1",
            "ansible/ssh-copy@v1",
            "ansible/ping@v1",
            "ansible/apt@v1",
            "ansible/systemd@v1",
            "ansible/module@v1",
            "ansible/playbook@v1",
        ];

        for uses in cases {
            let mut with = BTreeMap::new();
            with.insert("host".to_string(), "10.0.0.15,10.0.0.16".to_string());
            with.insert("user".to_string(), "deploy".to_string());
            with.insert("key_secret".to_string(), "SSH_PRIVATE_KEY".to_string());
            with.insert("command".to_string(), "uptime".to_string());
            with.insert("module".to_string(), "ansible.builtin.file".to_string());
            with.insert("name".to_string(), "nginx".to_string());
            with.insert("src".to_string(), "dist/app".to_string());
            with.insert("dest".to_string(), "/opt/app".to_string());
            with.insert(
                "playbook".to_string(),
                "- hosts: targets\n  tasks:\n    - ping: {}\n".to_string(),
            );

            let parsed = parse_action_ref(uses).unwrap();
            let resolved = resolve_builtin_shim(&parsed, &with).unwrap();

            // Dynamic inputs must flow through env vars, never raw script interpolation.
            assert!(!resolved.script.contains("10.0.0.15"), "{uses}");
            assert!(!resolved.script.contains("SSH_PRIVATE_KEY"), "{uses}");
            assert_eq!(
                resolved.env.get("INPUT_HOST").map(String::as_str),
                Some("10.0.0.15,10.0.0.16")
            );
            assert_eq!(
                resolved.env.get("INPUT_USER").map(String::as_str),
                Some("deploy")
            );

            // Validate generated script syntax with bash -n.
            let output = std::process::Command::new("bash")
                .arg("-n")
                .arg("-c")
                .arg(&resolved.script)
                .output()
                .expect("bash must be available on Linux test host");
            assert!(
                output.status.success(),
                "bash -n failed for {uses}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn ansible_apt_and_systemd_populate_module_env() {
        let mut apt_with = BTreeMap::new();
        apt_with.insert("host".to_string(), "srv1".to_string());
        apt_with.insert("user".to_string(), "ubuntu".to_string());
        apt_with.insert("name".to_string(), "nginx".to_string());
        apt_with.insert("state".to_string(), "latest".to_string());
        apt_with.insert("update_cache".to_string(), "true".to_string());
        let apt =
            resolve_builtin_shim(&parse_action_ref("ansible/apt@v1").unwrap(), &apt_with).unwrap();
        assert_eq!(
            apt.env.get("FLAMINGOO_ANSIBLE_MODULE").map(String::as_str),
            Some("ansible.builtin.apt")
        );
        assert_eq!(
            apt.env.get("FLAMINGOO_ANSIBLE_ARGS").map(String::as_str),
            Some("name=nginx state=latest update_cache=true")
        );

        let mut svc_with = BTreeMap::new();
        svc_with.insert("host".to_string(), "srv1".to_string());
        svc_with.insert("user".to_string(), "ubuntu".to_string());
        svc_with.insert("name".to_string(), "nginx".to_string());
        svc_with.insert("state".to_string(), "restarted".to_string());
        svc_with.insert("enabled".to_string(), "true".to_string());
        let svc = resolve_builtin_shim(&parse_action_ref("ansible/systemd@v1").unwrap(), &svc_with)
            .unwrap();
        assert_eq!(
            svc.env.get("FLAMINGOO_ANSIBLE_MODULE").map(String::as_str),
            Some("ansible.builtin.systemd")
        );
        assert_eq!(
            svc.env.get("FLAMINGOO_ANSIBLE_ARGS").map(String::as_str),
            Some("name=nginx state=restarted enabled=true")
        );
    }
}
