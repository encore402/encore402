#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

ENV_FILE="$ROOT_DIR/.env"
EXAMPLE_FILE="$ROOT_DIR/.env.example"
KEY_PLACEHOLDER="REPLACE_WITH_64_HEX_CHAR_AES256_KEY"

generate_hex_key() {
    if command -v openssl >/dev/null 2>&1; then
        openssl rand -hex 32
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c 'import secrets; print(secrets.token_hex(32))'
    else
        echo "Error: neither openssl nor python3 is available to generate an AES-256 key." >&2
        exit 1
    fi
}

if [[ ! -f "$ENV_FILE" ]]; then
    if [[ ! -f "$EXAMPLE_FILE" ]]; then
        echo "Error: $EXAMPLE_FILE not found." >&2
        exit 1
    fi

    umask 077
    cp "$EXAMPLE_FILE" "$ENV_FILE"
    GENERATED_KEY="$(generate_hex_key)"

    if [[ "${#GENERATED_KEY}" -ne 64 ]]; then
        echo "Error: failed to generate a 64-hex-char encryption key." >&2
        rm -f "$ENV_FILE"
        exit 1
    fi

    TMP_ENV="$(mktemp "$ROOT_DIR/.env.tmp.XXXXXX")"
    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" == *"$KEY_PLACEHOLDER"* ]]; then
            printf '%s\n' "${line//$KEY_PLACEHOLDER/$GENERATED_KEY}"
        else
            printf '%s\n' "$line"
        fi
    done < "$ENV_FILE" > "$TMP_ENV"
    mv "$TMP_ENV" "$ENV_FILE"
    chmod 600 "$ENV_FILE"
    unset GENERATED_KEY

    echo "[encore402] Created .env with a fresh random AES-256 encryption key."
elif grep -q "$KEY_PLACEHOLDER" "$ENV_FILE"; then
    echo "Error: .env still contains the placeholder encryption key. Delete .env or set a 64-hex-char key." >&2
    exit 1
fi

echo "[encore402] Starting Encore402 stack (postgres, proxy, seller, worker, buyer)..."
echo "[encore402] Demo UI will be live at: http://localhost:4020"

exec docker compose up --build "$@"
