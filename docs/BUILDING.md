# Building

## Requirements

- Rust stable (developed with 1.100.x).
- Cargo.
- No system libraries beyond the Rust standard library.
- No Node/npm for building or running the product. Playwright is optional and
  only used for the Studio end-to-end test.

There are no build scripts, no procedural macros, no vendored crates, and no
runtime package downloads.

## Commands

```sh
cargo build --release
cargo test --workspace
cargo test --workspace --release
cargo run --release                         # Studio launcher
cargo run --release -- --db ./data --no-open
cargo run --release -- serve --db ./data --port 7000 --no-open
cargo run --release -- recover --db ./data
cargo run --release -- bench --rows 100000 --dir ./bench-data
cargo run --release -- fuzz
```

`cargo fmt --all -- --check` and `RUSTFLAGS="-D warnings" cargo build --release`
are part of `scripts/run_tests.sh`.

## Data directory

The default is `./cairn-data`. It contains:

- `cairn.db` — checksummed 4 KiB pages;
- `cairn.wal` — write-ahead log;
- `cairn.log` — supervisor/engine log when started by the launcher.

Delete the directory to start over. It is ignored by git and contains no
pre-seeded data.

## Platform notes

- Browser opening uses `open` on macOS, `xdg-open` on Linux, and
  `cmd /C start` on Windows.
- The supervisor restarts on a nonzero/signal exit. The crash endpoint uses
  `std::process::abort`, which is supported on all tier-1 platforms, but signal
  reporting differs; direct `cairn serve` can still be recovered with
  `cairn recover`.
- The HTTP server is single-request-per-connection and loopback-only; a proxy is
  neither needed nor supported.
