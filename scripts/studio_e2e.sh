#!/usr/bin/env bash
# Run the Studio crash/recovery end-to-end test. Playwright is intentionally not
# a repository dependency; point NODE_PATH at an existing installation.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ -z "${NODE_PATH:-}" ]]; then
  for candidate in "$HOME"/.npm/_npx/*/node_modules; do
    if [[ -d "$candidate/playwright" ]]; then
      export NODE_PATH="$candidate"
      break
    fi
  done
fi
if [[ -z "${NODE_PATH:-}" || ! -d "$NODE_PATH/playwright" ]]; then
  echo "Playwright not found. Install it locally or set NODE_PATH to its node_modules." >&2
  exit 77
fi

cargo build -q
CAIRN_BIN=target/debug/cairn node tests/studio_playwright.cjs
