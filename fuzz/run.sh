#!/usr/bin/env bash
# Deterministic malformed-input checks. No external crates or tools required.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo run --release -q -- fuzz
cargo test --release --test corruption -q
