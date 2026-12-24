#!/usr/bin/env bash
set -euo pipefail

APP_ROOT="${CYBERSTRIKE_ROOT:-/app}"
SEED_ROOT="/opt/cyberstrike/seed"

# Allow arbitrary utility commands such as: docker compose run --rm cyberstrike-ai bash
if [ "$#" -gt 0 ]; then
    case "$1" in
        -*|cyberstrike-ai|./cyberstrike-ai|/usr/local/bin/cyberstrike-ai)
            ;;
        *)
            exec "$@"
            ;;
    esac
fi

# Strip optional leading binary name so flags can be normalized consistently
if [ "$#" -gt 0 ]; then
    case "$1" in
        cyberstrike-ai|./cyberstrike-ai|/usr/local/bin/cyberstrike-ai)
            shift
            ;;
    esac
fi

cd "$APP_ROOT"

# Ensure persistent runtime directories exist
mkdir -p \
    "$APP_ROOT/config" \
    "$APP_ROOT/data" \
    "$APP_ROOT/chat_uploads" \
    "$APP_ROOT/log" \
    "$APP_ROOT/tmp"

# Populate operator-extensible directories if mounted empty, without overwriting user edits
for dir in roles skills tools agents knowledge_base; do
    mkdir -p "$APP_ROOT/$dir"
    if [ -d "$SEED_ROOT/$dir" ]; then
        cp -rn "$SEED_ROOT/$dir/." "$APP_ROOT/$dir/" 2>/dev/null || true
    fi
done

# Detect whether caller explicitly passed -config / --config
HAS_CONFIG_FLAG=0
for arg in "$@"; do
    case "$arg" in
        -config|--config|-config=*|--config=*)
            HAS_CONFIG_FLAG=1
            break
            ;;
    esac
done

if [ "$HAS_CONFIG_FLAG" -eq 0 ]; then
    # Keep config.yaml inside the mounted /app/config directory via symlink so atomic
    # os.Rename saves work cleanly without single-file bind-mount EBUSY errors, while
    # configDir-relative paths (roles, skills, tools, agents, data/tls) stay under /app.
    if [ -f "$APP_ROOT/config.yaml" ] && [ ! -L "$APP_ROOT/config.yaml" ]; then
        CONFIG_TARGET="$APP_ROOT/config.yaml"
    else
        PERSISTED_CONFIG="$APP_ROOT/config/config.yaml"
        if [ ! -f "$PERSISTED_CONFIG" ]; then
            cp "$APP_ROOT/config.example.yaml" "$PERSISTED_CONFIG"
            chmod 600 "$PERSISTED_CONFIG" 2>/dev/null || true
            echo "[docker-entrypoint] Initialized $PERSISTED_CONFIG from config.example.yaml"
        fi
        ln -sfn "$PERSISTED_CONFIG" "$APP_ROOT/config.yaml"
        CONFIG_TARGET="$APP_ROOT/config.yaml"
    fi
    # csai-server only accepts the long form: --config (single-dash is rejected
    # as an unknown argument and the container exits immediately).
    set -- --config "$CONFIG_TARGET" "$@"
fi

exec /usr/local/bin/cyberstrike-ai "$@"
