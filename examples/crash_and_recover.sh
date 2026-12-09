#!/usr/bin/env bash
# Kill the engine mid-write, then reopen the database and show WAL recovery.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=${CAIRN_BIN:-target/release/cairn}
DIR=$(mktemp -d "${TMPDIR:-/tmp}/cairn-crash-demo.XXXXXX")
trap 'rm -rf "$DIR"' EXIT

if [[ ! -x "$BIN" ]]; then
  echo "building $BIN" >&2
  cargo build --release -q
fi

echo "data directory: $DIR"
"$BIN" worker --db "$DIR" --count 100000 >"$DIR/worker.out" 2>"$DIR/worker.err" &
PID=$!

# Wait until the worker has durably committed at least a few rows.
for _ in $(seq 1 100); do
  if [[ -s "$DIR/worker.out" ]]; then break; fi
  sleep 0.05
done
sleep 0.25
kill -9 "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true

echo "last durable commit printed by the worker:"
tail -n 3 "$DIR/worker.out"
echo
echo "recovery report:"
"$BIN" recover --db "$DIR"
