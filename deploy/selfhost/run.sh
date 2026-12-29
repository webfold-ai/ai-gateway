#!/usr/bin/env bash
set -euo pipefail
[[ $# == 1 && -f "$1" ]] || { echo "usage: bash deploy/selfhost/run.sh config.yaml" >&2; exit 2; }
: "${API_KEY_SERVER_SECRET:?set operator secret}"
[[ -z "${AI_GATEWAY_PLATFORM_TOKEN:-}" ]] || { echo "standalone mode does not accept platform bearer" >&2; exit 2; }
export HUB_MODE=yaml HUB_BIND_HOST=127.0.0.1 CONFIG_FILE_PATH="$1"
exec "${HUB_BINARY:-./target/release/hub}"
