#!/usr/bin/env bash
set -euo pipefail
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_root/rust"
cargo build --release -p agent-host
echo "Rust agent runtime built: $project_root/rust/target/release/agent-host"
