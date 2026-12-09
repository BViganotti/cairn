#!/usr/bin/env bash
# Reproducible benchmark wrapper. Results are written only from measured values.
set -euo pipefail
cd "$(dirname "$0")/.."

ROWS=${ROWS:-1000000}
DIR=${DIR:-${TMPDIR:-/tmp}/cairn-bench}
OUT=${OUT:-bench/RESULTS.md}

cargo build --release -q
rm -rf "$DIR"
target/release/cairn bench --rows "$ROWS" --dir "$DIR" --out "$OUT"
