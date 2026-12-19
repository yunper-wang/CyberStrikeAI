#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

echo "[1/6] Rust workspace tests"
(
  cd "$ROOT/rust"
  cargo test --workspace --locked
)

echo "[2/6] Rust clippy"
(
  cd "$ROOT/rust"
  cargo clippy --workspace --all-targets --locked -- -D warnings
)

echo "[3/6] Native C2 beacon compile test"
(
  cd "$ROOT/rust"
  cargo test -p csai-server --lib \
    c2::tests::native_beacon_template_compiles_for_the_host \
    --locked -- --ignored --nocapture
)

echo "[4/6] Native C2 beacon encrypted HTTP integration"
(
  cd "$ROOT/rust"
  cargo test -p csai-server --test server_api \
    native_rust_beacon_runs_real_encrypted_http_task \
    --locked -- --ignored --nocapture
)

echo "[5/6] Frontend build and locale audit"
(
  cd "$ROOT/web/frontend"
  npm run build
  npm run audit:i18n -- --strict
)

echo "[6/6] Production acceptance"
if [[ "${1:-}" == "--live" ]]; then
  shift
  python3 "$ROOT/scripts/production_acceptance.py" "$@"
else
  echo "Local quality gates passed. Re-run with: $0 --live --base-url <url> --username <user> --password <password>"
fi
