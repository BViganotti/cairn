# Contributing

Cairn is a std-only Rust workspace. Keep it that way.

## Ground rules

- No external crates, vendored code, build scripts, or runtime downloads.
- No CI configuration in this repository.
- Every parser gets hard limits on size, nesting, recursion, and list length.
- Malformed input returns an error; never panic or silently repair.
- Never fake recovery, isolation, or benchmark results. If a feature cannot be
  made sound, reduce it and document the reduction in `LIMITATIONS.md`.
- Use generated data and `example.com` addresses only.

## Before sending a change

```sh
cargo fmt --all -- --check
cargo test --workspace
RUSTFLAGS="-D warnings" cargo build --release
cargo run --release -- fuzz
```

For storage or recovery changes, run `tests/recovery.rs` and the B+tree property
tests. For SQL changes, run the 500-query golden suite. For Studio changes, run
`scripts/studio_e2e.sh` when Playwright is available.

## Commit slices

A commit should be one coherent vertical slice with tests. Useful slice examples:
page format, buffer eviction, B+tree merge, WAL torn tail, snapshot visibility,
one planner rule, one HTTP route, one Studio panel. Keep the build green at every
commit.

## Documentation

Update the relevant file in `docs/` and `CHANGELOG.md` when behavior or scope
changes. `LIMITATIONS.md` is part of the interface: if something is not
implemented, say so there.
