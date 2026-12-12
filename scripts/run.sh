#!/usr/bin/env bash
# Run the editor on a project.
#   scripts/run.sh [root] [file]
# Defaults to the bundled Go sample.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

ROOT="${1:-examples/sample-go}"
FILE="${2:-}"

echo "==> root: $ROOT"
if [[ -n "$FILE" ]]; then
  echo "==> file: $FILE"
  cargo run -p corvus-ide -- "$ROOT" "$FILE"
else
  cargo run -p corvus-ide -- "$ROOT"
fi
