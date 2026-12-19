#!/usr/bin/env bash
set -euo pipefail

# CyberStrikeAI Rust upgrade entry point.
#
# Git work trees fast-forward to their update source, rebuild the Rust release
# binary, and preserve the previous binary for rollback. Release tarball installs
# download and synchronize a tagged source tree while preserving user data.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

BINARY_NAME="cyberstrike-ai"
RUST_BINARY="$ROOT_DIR/rust/target/release/csai-server"
CONFIG_FILE="$ROOT_DIR/config.yaml"
DATA_DIR="$ROOT_DIR/data"
VENV_DIR="$ROOT_DIR/venv"
KNOWLEDGE_BASE_DIR="$ROOT_DIR/knowledge_base"
BACKUP_DIR="$ROOT_DIR/.upgrade-backup"
PREVIOUS_BINARY="$BACKUP_DIR/cyberstrike-ai.previous"
PREVIOUS_COMMIT_FILE="$BACKUP_DIR/previous-commit"

DEFAULT_GITHUB_REPO="Sycun/CyberStrikeAI"
GITHUB_REPO="${GITHUB_REPO:-}"
REPO_ARG=""
TAG=""
PRESERVE_VENV=1
STOP_SERVICE=1
FORCE_STOP=0
YES=0
CHECK_ONLY=0
ROLLBACK_ONLY=0
INSTALL_KIND=""
UPGRADE_TMP_DIR=""

usage() {
  cat <<'EOF'
Usage:
  ./upgrade.sh [--check] [--yes] [--no-venv] [--no-stop] [--force-stop]
               [--tag vX.Y.Z] [--repo <url-or-owner/name>] [--rollback]

Git work tree:
  Fast-forwards the current branch from origin (or --repo), builds the Rust
  release binary with Cargo, installs cyberstrike-ai, and keeps the previous
  binary and commit for rollback.

Plain directory (Release tarball install):
  Downloads a GitHub Release source archive and synchronizes it while preserving
  config.yaml, data/, venv/, tools/, roles/, skills/, and agents/.

Options:
  --check             Report the update source and newest available revision.
  --repo <value>      Git remote URL or GitHub owner/name for this run.
  --tag <tag>         Release tag for tarball installs.
  --rollback          Restore the last Rust binary and source commit.
  --no-venv           Do not preserve venv/ during a tarball upgrade.
  --no-stop           Do not stop or start the service.
  --force-stop        Stop matching CyberStrikeAI processes outside this checkout.
  --yes               Do not ask for confirmation.
EOF
}

log() { printf "%s\n" "$*"; }
info() { log "[INFO]  $*"; }
warn() { log "[WARN]  $*"; }
err() { log "[ERROR] $*"; }
have_cmd() { command -v "$1" >/dev/null 2>&1; }

http_get() {
  if have_cmd curl; then
    if [[ -n "${GITHUB_TOKEN:-}" && "$1" == https://api.github.com/* ]]; then
      curl -sSL -H "Authorization: Bearer ${GITHUB_TOKEN}" "$1"
    else
      curl -sSL "$1"
    fi
  elif have_cmd wget; then
    wget -qO- "$1"
  else
    err "curl or wget is required to download GitHub releases."
    exit 1
  fi
}

physical_path() {
  (cd "$1" 2>/dev/null && pwd -P) || true
}

is_git_work_tree() {
  have_cmd git && git -C "$1" rev-parse --is-inside-work-tree >/dev/null 2>&1
}

resolve_install_kind() {
  if ! is_git_work_tree "$ROOT_DIR"; then
    INSTALL_KIND="tarball"
    return 0
  fi
  local raw_top top_phys root_phys
  raw_top="$(git -C "$ROOT_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
  top_phys="$(physical_path "$raw_top")"
  root_phys="$(physical_path "$ROOT_DIR")"
  if [[ -n "$top_phys" && "$top_phys" != "$root_phys" ]]; then
    err "This script must run from the repository root: ${raw_top}"
    exit 1
  fi
  INSTALL_KIND="git"
}

confirm_or_exit() {
  if [[ "$YES" -eq 1 ]]; then
    return 0
  fi
  if [[ ! -t 0 ]]; then
    err "Non-interactive terminal detected. Add --yes to continue."
    exit 1
  fi
  echo ""
  read -r -p "Continue? (y/N) " answer
  if [[ "${answer:-N}" != "y" && "${answer:-N}" != "Y" ]]; then
    err "Cancelled."
    exit 1
  fi
}

stop_service() {
  if [[ "$STOP_SERVICE" -ne 1 ]]; then
    return 0
  fi
  local pids=""
  if have_cmd pgrep; then
    pids="$(pgrep -f "${ROOT_DIR}.*(csai-server|${BINARY_NAME})" || true)"
    if [[ -z "$pids" && "$FORCE_STOP" -eq 1 ]]; then
      pids="$(pgrep -f "(csai-server|${BINARY_NAME})" || true)"
    fi
  fi
  if [[ -z "$pids" ]]; then
    info "No running CyberStrikeAI service detected."
    return 0
  fi
  warn "Stopping service PID(s): ${pids}"
  for pid in $pids; do
    kill -TERM "$pid" 2>/dev/null || true
  done
  local deadline=$((SECONDS + 20))
  while [[ $SECONDS -lt $deadline ]]; do
    local alive=0
    for pid in $pids; do
      if kill -0 "$pid" 2>/dev/null; then
        alive=1
        break
      fi
    done
    if [[ "$alive" -eq 0 ]]; then
      info "Service stopped."
      return 0
    fi
    sleep 1
  done
  warn "Timed out waiting for process exit: ${pids}"
}

start_service() {
  if [[ "$STOP_SERVICE" -ne 1 ]]; then
    info "--no-stop: restart the service with your supervisor."
    return 0
  fi
  if [[ ! -f "$ROOT_DIR/run.sh" ]]; then
    warn "run.sh not found; start the Rust server manually."
    return 0
  fi
  info "Starting service..."
  chmod +x "$ROOT_DIR/run.sh"
  "$ROOT_DIR/run.sh"
}

install_built_binary() {
  if [[ ! -f "$RUST_BINARY" ]]; then
    err "Cargo completed without producing ${RUST_BINARY}."
    exit 1
  fi
  mkdir -p "$BACKUP_DIR"
  if [[ -f "$ROOT_DIR/$BINARY_NAME" ]]; then
    cp -p "$ROOT_DIR/$BINARY_NAME" "$PREVIOUS_BINARY"
  fi
  local staged="$ROOT_DIR/.${BINARY_NAME}.upgrade.$$"
  cp "$RUST_BINARY" "$staged"
  chmod 755 "$staged"
  mv -f "$staged" "$ROOT_DIR/$BINARY_NAME"
}

build_rust() {
  if ! have_cmd cargo; then
    err "cargo is required to build the Rust release binary."
    exit 1
  fi
  info "Building Rust release binary..."
  cargo build --release --locked --manifest-path "$ROOT_DIR/rust/Cargo.toml" -p csai-server
}

git_branch() {
  git -C "$ROOT_DIR" rev-parse --abbrev-ref HEAD
}

resolve_git_remote() {
  if [[ -n "$REPO_ARG" ]]; then
    printf "%s" "$REPO_ARG"
  elif [[ -n "$GITHUB_REPO" ]]; then
    printf "%s" "$GITHUB_REPO"
  else
    git -C "$ROOT_DIR" remote get-url origin
  fi
}

check_git_update() {
  local branch repo current remote
  branch="$(git_branch)"
  if [[ "$branch" == "HEAD" ]]; then
    err "Detached HEAD is not supported; check out a branch first."
    exit 1
  fi
  repo="$(resolve_git_remote)"
  current="$(git -C "$ROOT_DIR" rev-parse HEAD)"
  remote="$(git ls-remote "$repo" "refs/heads/$branch" | awk 'NR == 1 { print $1 }')"
  if [[ -z "$remote" ]]; then
    err "Could not resolve branch ${branch} from ${repo}."
    exit 1
  fi
  info "Install directory: ${ROOT_DIR}"
  info "Branch: ${branch}"
  info "Update source: ${repo}"
  info "Local commit:  ${current}"
  info "Remote commit: ${remote}"
  if [[ "$current" == "$remote" ]]; then
    info "Status: up to date."
  else
    info "Status: remote revision differs; run ./upgrade.sh to fast-forward."
  fi
}

rollback_git_update() {
  if [[ ! -f "$PREVIOUS_BINARY" || ! -f "$PREVIOUS_COMMIT_FILE" ]]; then
    err "No rollback point found under ${BACKUP_DIR}."
    exit 1
  fi
  local previous_commit
  previous_commit="$(cat "$PREVIOUS_COMMIT_FILE")"
  confirm_or_exit
  stop_service
  local staged="$ROOT_DIR/.${BINARY_NAME}.rollback.$$"
  cp "$PREVIOUS_BINARY" "$staged"
  chmod 755 "$staged"
  mv -f "$staged" "$ROOT_DIR/$BINARY_NAME"
  git -C "$ROOT_DIR" reset --hard "$previous_commit"
  rm -f "$PREVIOUS_BINARY" "$PREVIOUS_COMMIT_FILE"
  info "Restored source commit ${previous_commit} and previous Rust binary."
  start_service
}

update_git_install() {
  local branch repo previous_commit
  branch="$(git_branch)"
  if [[ "$branch" == "HEAD" ]]; then
    err "Detached HEAD is not supported; check out a branch first."
    exit 1
  fi
  repo="$(resolve_git_remote)"
  if [[ -n "$(git -C "$ROOT_DIR" status --porcelain)" ]]; then
    err "Cannot update with uncommitted changes. Commit or stash them first."
    exit 1
  fi
  confirm_or_exit
  stop_service

  previous_commit="$(git -C "$ROOT_DIR" rev-parse HEAD)"
  mkdir -p "$BACKUP_DIR"
  printf "%s\n" "$previous_commit" >"$PREVIOUS_COMMIT_FILE"
  info "Fetching ${branch} from ${repo}..."
  git -C "$ROOT_DIR" fetch "$repo" "$branch"
  if ! git -C "$ROOT_DIR" merge --ff-only FETCH_HEAD; then
    err "Fast-forward failed; resolve the divergence manually."
    exit 1
  fi
  if ! build_rust; then
    err "Rust build failed; restoring source commit ${previous_commit}."
    git -C "$ROOT_DIR" reset --hard "$previous_commit"
    exit 1
  fi
  install_built_binary
  info "Rust source and binary are updated."
  start_service
}

resolve_tag() {
  if [[ -n "$TAG" ]]; then
    info "Using specified Release tag: $TAG"
    return 0
  fi
  local api_url="https://api.github.com/repos/${GITHUB_REPO}/releases/latest"
  info "Fetching latest Release..."
  local json
  json="$(http_get "$api_url")"
  TAG="$(printf '%s' "$json" | python3 -c "import json,sys; print(json.load(sys.stdin).get('tag_name',''))")"
  if [[ -z "$TAG" ]]; then
    err "Failed to discover the latest Release tag. Use --tag or set GITHUB_TOKEN."
    exit 1
  fi
  info "Latest Release tag: $TAG"
}

update_config_version() {
  local new_tag="$1"
  python3 - "$CONFIG_FILE" "$new_tag" <<'PY'
import os
import re
import stat
import sys
import tempfile

path, tag = sys.argv[1], sys.argv[2]
if not re.match(r"^[A-Za-z0-9][A-Za-z0-9._+-]*$", tag):
    sys.stderr.write("Invalid version tag; config.yaml was not changed\n")
    sys.exit(0)
with open(path, "r", encoding="utf-8") as handle:
    lines = handle.readlines()
key = re.compile(r"^(['\"]?version['\"]?)\s*:(.*)$")
out = []
replaced = False
for line in lines:
    if not replaced:
        match = key.match(line)
        if match:
            out.append(f'version: "{tag}"\n')
            replaced = True
            continue
    out.append(line)
if not replaced:
    out.insert(0, f'version: "{tag}"\n')
mode = stat.S_IMODE(os.stat(path).st_mode)
fd, temporary = tempfile.mkstemp(prefix="config.yaml.", dir=os.path.dirname(os.path.abspath(path)))
try:
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.writelines(out)
        handle.flush()
        os.fchmod(handle.fileno(), mode)
    os.replace(temporary, path)
except BaseException:
    try:
        os.unlink(temporary)
    except FileNotFoundError:
        pass
    raise
PY
}

backup_path() {
  local path="$1"
  if [[ -e "$path" ]]; then
    tar -czf "$BACKUP_DIR/$(basename "$path").tgz" -C "$ROOT_DIR" "$(basename "$path")"
  fi
}

sync_code() {
  local source="$1"
  if ! have_cmd rsync; then
    err "rsync is required for the tarball upgrade path."
    exit 1
  fi
  local excludes=(
    "--exclude=.git/"
    "--exclude=.upgrade-backup/"
    "--exclude=config.yaml"
    "--exclude=config.yml"
    "--exclude=config.local.yaml"
    "--exclude=.env"
    "--exclude=data/"
    "--exclude=tmp/"
    "--exclude=chat_uploads/"
    "--exclude=log/"
    "--exclude=logs/"
    "--exclude=tools/"
    "--exclude=roles/"
    "--exclude=skills/"
    "--exclude=agents/"
    "--exclude=upgrade.sh"
  )
  if [[ "$PRESERVE_VENV" -eq 1 ]]; then
    excludes+=("--exclude=venv/")
  elif [[ -d "$VENV_DIR" ]]; then
    rm -rf "$VENV_DIR"
  fi
  if [[ -d "$KNOWLEDGE_BASE_DIR" ]]; then
    excludes+=("--exclude=knowledge_base/")
  fi
  rsync -a --delete "${excludes[@]}" "${source}/" "${ROOT_DIR}/"
}

update_tarball_install() {
  if [[ ! -f "$CONFIG_FILE" ]]; then
    err "Could not find ${CONFIG_FILE}."
    exit 1
  fi
  confirm_or_exit
  stop_service
  resolve_tag
  mkdir -p "$BACKUP_DIR"
  backup_path "$CONFIG_FILE"
  backup_path "$DATA_DIR"
  backup_path "$VENV_DIR"
  backup_path "$KNOWLEDGE_BASE_DIR"
  backup_path "$ROOT_DIR/tools"
  backup_path "$ROOT_DIR/roles"
  backup_path "$ROOT_DIR/skills"
  backup_path "$ROOT_DIR/agents"

  UPGRADE_TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "${UPGRADE_TMP_DIR:-}" >/dev/null 2>&1 || true' EXIT
  local archive="${UPGRADE_TMP_DIR}/source.tar.gz"
  local url="https://github.com/${GITHUB_REPO}/archive/refs/tags/${TAG}.tar.gz"
  info "Downloading ${url}"
  http_get "$url" >"$archive"
  tar -xzf "$archive" -C "$UPGRADE_TMP_DIR"
  local source
  source="$(find "$UPGRADE_TMP_DIR" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
  if [[ -z "$source" || ! -f "$source/run.sh" ]]; then
    err "Downloaded archive does not contain run.sh."
    exit 1
  fi
  sync_code "$source"
  update_config_version "$TAG"
  info "Source upgrade complete; run.sh will build the Rust release binary."
  start_service
}

main() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --check) CHECK_ONLY=1; shift ;;
      --repo) REPO_ARG="${2:-}"; shift 2 ;;
      --tag) TAG="${2:-}"; shift 2 ;;
      --no-venv) PRESERVE_VENV=0; shift ;;
      --no-stop) STOP_SERVICE=0; shift ;;
      --force-stop) FORCE_STOP=1; shift ;;
      --yes) YES=1; shift ;;
      --rollback) ROLLBACK_ONLY=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) err "Unknown parameter: $1"; usage; exit 1 ;;
    esac
  done

  resolve_install_kind
  if [[ "$ROLLBACK_ONLY" -eq 1 ]]; then
    if [[ "$INSTALL_KIND" != "git" ]]; then
      err "--rollback requires a Git work tree."
      exit 1
    fi
    rollback_git_update
    return 0
  fi

  if [[ "$INSTALL_KIND" == "git" ]]; then
    if [[ "$CHECK_ONLY" -eq 1 ]]; then
      check_git_update
    else
      update_git_install
    fi
    return 0
  fi

  if [[ -n "$REPO_ARG" ]]; then
    GITHUB_REPO="$REPO_ARG"
  fi
  if [[ -z "$GITHUB_REPO" ]]; then
    GITHUB_REPO="$DEFAULT_GITHUB_REPO"
    warn "Using default repository ${GITHUB_REPO}."
  fi
  if [[ ! "$GITHUB_REPO" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
    err "Invalid repository: ${GITHUB_REPO} (expected owner/name)."
    exit 1
  fi
  if [[ "$CHECK_ONLY" -eq 1 ]]; then
    resolve_tag
    info "Newest Release tag: ${TAG}"
    info "Report only; no files were changed."
  else
    update_tarball_install
  fi
}

main "$@"
