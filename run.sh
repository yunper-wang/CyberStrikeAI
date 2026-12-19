#!/bin/bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT_DIR"

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
NC='\033[0m'

info() { echo -e "${BLUE}ℹ️  $1${NC}"; }
success() { echo -e "${GREEN}✅ $1${NC}"; }
warning() { echo -e "${YELLOW}⚠️  $1${NC}"; }
error() { echo -e "${RED}❌ $1${NC}"; }
note() { echo -e "${CYAN}ℹ️  $1${NC}"; }

PIP_INDEX_URL="${PIP_INDEX_URL:-https://pypi.tuna.tsinghua.edu.cn/simple}"
CONFIG_FILE="$ROOT_DIR/config.yaml"
EXAMPLE_CONFIG_FILE="$ROOT_DIR/config.example.yaml"
VENV_DIR="$ROOT_DIR/venv"
REQUIREMENTS_FILE="$ROOT_DIR/requirements.txt"
RUST_MANIFEST="$ROOT_DIR/rust/Cargo.toml"
RUST_BINARY="$ROOT_DIR/rust/target/release/csai-server"

show_progress() {
    local pid=$1
    local message=$2
    local i=0
    local dots=""

    if ! kill -0 "$pid" 2>/dev/null; then
        return 0
    fi

    while kill -0 "$pid" 2>/dev/null; do
        i=$((i + 1))
        case $((i % 4)) in
            0) dots="." ;;
            1) dots=".." ;;
            2) dots="..." ;;
            3) dots="...." ;;
        esac
        printf "\r${BLUE}⏳ %s%s${NC}" "$message" "$dots"
        sleep 0.5
    done
    printf "\r"
}

print_banner() {
    echo ""
    echo "=========================================="
    echo "  CyberStrikeAI Deploy & Start Script"
    echo "  (Rust server; HTTPS by default, plain HTTP: $0 --http)"
    echo "=========================================="
    echo ""
}

check_python() {
    if ! command -v python3 >/dev/null 2>&1; then
        error "python3 not found"
        info "Install Python 3.10 or later first:"
        echo "  macOS:   brew install python3"
        echo "  Ubuntu:  sudo apt-get install python3 python3-venv"
        exit 1
    fi

    local version major minor
    version="$(python3 --version 2>&1 | awk '{print $2}')"
    major="${version%%.*}"
    minor="${version#*.}"
    minor="${minor%%.*}"
    if [ "$major" -lt 3 ] || { [ "$major" -eq 3 ] && [ "$minor" -lt 10 ]; }; then
        error "Python version too old: $version (requires 3.10+)"
        exit 1
    fi
    success "Python check passed: $version"
}

setup_python_env() {
    if [ ! -d "$VENV_DIR" ]; then
        info "Creating Python virtual environment..."
        python3 -m venv "$VENV_DIR"
        success "Virtual environment created"
    else
        info "Python virtual environment already exists"
    fi

    # shellcheck disable=SC1091
    source "$VENV_DIR/bin/activate"

    if [ ! -f "$REQUIREMENTS_FILE" ]; then
        warning "requirements.txt not found; skipping Python dependency install"
        return 0
    fi

    note "Using temporary pip mirror: ${PIP_INDEX_URL}"
    info "Upgrading pip..."
    pip install --index-url "$PIP_INDEX_URL" --upgrade pip >/dev/null 2>&1 || true

    info "Installing Python dependencies..."
    local log_file
    log_file="$(mktemp)"
    (
        set +e
        pip install --index-url "$PIP_INDEX_URL" -r "$REQUIREMENTS_FILE" >"$log_file" 2>&1
        echo $? >"${log_file}.exit"
    ) &
    local pid=$!
    show_progress "$pid" "Installing dependencies"
    wait "$pid" 2>/dev/null || true

    local exit_code=1
    if [ -f "${log_file}.exit" ]; then
        exit_code="$(cat "${log_file}.exit" 2>/dev/null || echo 1)"
        rm -f "${log_file}.exit"
    elif ! grep -qiE "error|failed|exception" "$log_file" 2>/dev/null; then
        exit_code=0
    fi

    if [ "$exit_code" -eq 0 ]; then
        success "Python dependencies installed"
    elif grep -q "angr" "$log_file" && grep -qE "Rust compiler|can't find Rust" "$log_file"; then
        warning "angr install failed because a Rust compiler is required; other dependencies were installed"
    else
        warning "Some Python dependencies failed to install, but the server will continue"
        tail -n 10 "$log_file" | sed 's/^/  /'
    fi
    rm -f "$log_file"
}

prepare_config() {
    if [ ! -f "$CONFIG_FILE" ] && [ ! -f "$EXAMPLE_CONFIG_FILE" ]; then
        error "config.yaml not found, and config.example.yaml is missing"
        exit 1
    fi
    if [ ! -f "$CONFIG_FILE" ]; then
        info "Creating config.yaml from config.example.yaml..."
        cp "$EXAMPLE_CONFIG_FILE" "$CONFIG_FILE"
        chmod 600 "$CONFIG_FILE" 2>/dev/null || true
    fi
}

check_rust() {
    if ! command -v cargo >/dev/null 2>&1; then
        error "cargo not found"
        info "Install the Rust toolchain first:"
        echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
        echo "  Or visit: https://rustup.rs/"
        exit 1
    fi
    success "Rust check passed: $(cargo --version)"
}

need_rust_rebuild() {
    if [ ! -f "$RUST_BINARY" ]; then
        return 0
    fi
    if [ "$RUST_BINARY" -ot "$RUST_MANIFEST" ] || \
       [ "$RUST_BINARY" -ot "$ROOT_DIR/rust/Cargo.lock" ] || \
       find "$ROOT_DIR/rust/crates" -type f -newer "$RUST_BINARY" 2>/dev/null | grep -q .; then
        return 0
    fi
    return 1
}

build_rust_project() {
    echo ""
    info "Building Rust server (csai-server release)..."
    if ! cargo build --release --locked --manifest-path "$RUST_MANIFEST" -p csai-server; then
        error "Rust build failed"
        exit 1
    fi
    success "Rust build complete: $RUST_BINARY"
    echo ""
}

run_server() {
    prepare_config
    print_banner
    info "Checking Rust runtime environment..."
    check_rust
    if need_rust_rebuild; then
        build_rust_project
    else
        success "Rust binary is up to date; skipping build"
    fi

    if [ "$RESET_ADMIN_PASSWORD" -eq 0 ]; then
        info "Setting up Python tool environment..."
        check_python
        setup_python_env
    fi

    local rust_args=(--config "$CONFIG_FILE")
    if [ "$USE_HTTPS" -eq 1 ]; then
        info "Starting CyberStrikeAI Rust server (HTTPS + HTTP/2)..."
        rust_args+=(--https)
    else
        info "Starting CyberStrikeAI Rust server (HTTP)..."
        rust_args+=(--http)
    fi
    if [ "$RESET_ADMIN_PASSWORD" -eq 1 ]; then
        rust_args+=(--reset-admin-password)
    fi
    if [ "${#FORWARD_ARGS[@]}" -gt 0 ]; then
        rust_args+=("${FORWARD_ARGS[@]}")
    fi

    echo "=========================================="
    echo ""
    exec "$RUST_BINARY" "${rust_args[@]}"
}

main() {
    USE_HTTPS=1
    RESET_ADMIN_PASSWORD=0
    FORWARD_ARGS=()
    local raw_args=("$@")
    local index=0
    local arg=""
    while [ "$index" -lt "${#raw_args[@]}" ]; do
        arg="${raw_args[$index]}"
        case "$arg" in
            --http)
                USE_HTTPS=0
                ;;
            --https)
                USE_HTTPS=1
                ;;
            --reset-admin-password)
                RESET_ADMIN_PASSWORD=1
                ;;
            --engine|--engine=*)
                error "--engine is no longer supported; CyberStrikeAI uses the Rust runtime"
                exit 1
                ;;
            *)
                FORWARD_ARGS+=("$arg")
                ;;
        esac
        index=$((index + 1))
    done

    run_server
}

main "$@"
