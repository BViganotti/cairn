#!/usr/bin/env bash
# Full local verification. No CI, no network, no external crates.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== format check =="
cargo fmt --all -- --check

echo "== debug tests =="
cargo test --workspace

echo "== debug build =="
cargo build

echo "== release build (warnings are failures) =="
RUSTFLAGS="-D warnings" cargo build --release

echo "== release tests =="
cargo test --workspace --release

echo "== malformed input loops =="
cargo run --release -q -- fuzz

echo "== examples =="
cargo build --release --examples -q

if [[ -n "${NODE_PATH:-}" && -d "$NODE_PATH/playwright" ]]; then
  echo "== Studio Playwright =="
  CAIRN_BIN=target/release/cairn node tests/studio_playwright.cjs
else
  echo "== Studio Playwright: skipped (set NODE_PATH to a Playwright install) =="
fi

echo "all checks passed"
