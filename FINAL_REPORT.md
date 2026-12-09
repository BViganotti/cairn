# Cairn — final report

Date: 2026-12-09. Status: v1 complete against the Definition of Done, with the
gaps listed below stated plainly.

## What was built

A full local relational database workbench in a std-only Rust workspace:

- 4 KiB slotted pages, CRC32C, bounded buffer pool, heap chains, free-space map,
  row-id position index, atomic catalog page.
- Disk B+tree with splits, borrow/merge deletion, root collapse, linked leaves,
  range cursors, text/composite keys, structural validation.
- WAL with LSN frames, explicit fsync, torn-tail repair, checkpoints, atomic
  compaction, redo/undo recovery.
- MVCC snapshots, row write locks, first-updater-wins conflicts, rollback undo,
  vacuum, and page unlinking.
- Hand-written SQL lexer/parser/AST/binder, logical plans, histogram statistics,
  predicate pushdown, index selection, cost-based inner-join ordering, hash and
  nested-loop joins, sort/aggregate/distinct/limit execution.
- Embedded HTTP/JSON server with sessions and a random token.
- Original embedded Studio: editor, results, plans, page inspector, WAL timeline,
  recovery visualizer, crash/restart demo, checkpoint, vacuum, demo data.
- PostgreSQL wire subset for startup and simple queries.
- Launcher/supervisor, recovery CLI, benchmark harness, crash worker, fuzz loops.
- Unit, golden, isolation, crash, corruption, HTTP, pgwire, and Playwright tests.
- README, MIT license, CHANGELOG, docs, examples, fuzz corpus, benchmark output,
  LIMITATIONS, CONTRIBUTING, and this report.

No external crates, build scripts, vendored code, CDNs, remote fonts, external
database engine, or CI configuration are present. The only non-Rust source is the
original HTML/CSS/JS embedded in the binary.

## LOC

| Area | Lines |
|---|---:|
| Rust engine crates + binary (`crates/`, `src/`) | 17,050 |
| Integration tests (`tests/*.rs`) | 3,727 |
| Embedded Studio assets (`assets/`) | 915 |
| Examples (`examples/*.rs`) | included in Rust total |
| **Rust total including integration tests** | **20,825** |

The engine/CLI source is inside the 17–18k target range. Unit tests live next to
their modules and are included in the crate line count; integration tests and UI
assets are reported separately. Generated data, benchmark data, and docs are not
included.

## Commits and repository

- 104 commits on `main` including this report, each a coherent slice.
- Public repository: https://github.com/BViganotti/cairn
- Working tree clean; build artifacts and local planning files are ignored.
- History was filtered once to remove accidentally committed `target/` objects;
  the commit slices and messages were preserved.

## Verification

Commands run on the final tree:

```sh
cargo fmt --all -- --check
RUSTFLAGS="-D warnings" cargo build --release
cargo test --workspace
cargo test --workspace --release
target/release/cairn fuzz
cargo build --release --examples
NODE_PATH=... node tests/studio_playwright.cjs
```

Results:

- Release build: success, zero warnings under `-D warnings`.
- Debug and release test suites: pass.
- 204 test functions across 8 crate unit suites and 44 integration test files.
- 500-query golden suite vs the independent reference evaluator: pass.
- 1,000 randomized in-process crash/reopen points: pass.
- 3 real `SIGKILL` rounds against `cairn worker`: every printed durable commit
  survived; recovery reports were real replays.
- 100-client lost-update test: final value equals successful increments; no lost
  updates, dirty reads, or non-repeatable reads.
- Corruption suite: 400 malformed pages, 300 damaged WAL files, 300 malformed SQL
  inputs, 1,000 random JSON inputs — no panics.
- Fuzz command: 4,000 malformed inputs handled without panics.
- HTTP API/pgwire integration: auth, sessions, transactions, schema/status/pages/
  WAL, checkpoint, vacuum, and simple-query round trips pass.
- Playwright: Chromium opened the Studio, loaded demo data, inspected WAL and
  pages, clicked Crash, waited for supervisor restart, and verified committed rows
  survived with a replayed-WAL recovery report.

### Coverage

Coverage is not instrumented with an external tool because the project forbids
external crates. Coverage is reported as exercised modules and test counts: every
crate has unit tests; pager, B+tree, WAL, MVCC, SQL, planner, executor, server,
and Studio all have dedicated suites. The honest limitation is that line/branch
coverage percentages are not measured.

## Benchmark

Measured 1,000,000-row run on macOS/aarch64, Rust 1.100.1; full output in
`bench/RESULTS.md`.

| Metric | Value |
|---|---:|
| Bulk insert wall time | 99.68 s |
| Insert throughput | 10,032 rows/s |
| Point lookup p50 / p95 / p99 | 0.13 / 0.21 / 0.26 ms |
| Range count p50 / p99 | 1242 / 2009 ms |
| Full aggregate | 677 ms |

The insert rate is dominated by one WAL fsync per 500-row transaction. Range
counts over 10,000-row windows fetch visible heap rows; an index-only scan is not
implemented. These are measured values, not targets.

## Definition of Done

| Item | Status |
|---|---|
| `cargo build --release` zero warnings | yes (`-D warnings`) |
| `cargo test`, `cargo test --release` | yes |
| Project acceptance tests | golden, isolation, crash, corruption, HTTP, pgwire, Studio pass |
| 1,000 malformed inputs fail cleanly | yes (plus 4,000 fuzz inputs) |
| Browser Studio crash/recovery via Playwright | yes |
| README, docs, CHANGELOG, LICENSE, LIMITATIONS, FINAL_REPORT | yes |
| Final report lists LOC, commits, tests, coverage, benchmarks, gaps | yes |
| Repo committed and pushed | yes |
| No external crates/DB/CI/CLI-only product | yes |

## Gaps and honest reductions

- The 1,000 crash iterations are in-process reopen simulations; real process kills
  are 3 rounds. 1,000 real kills were judged outside a practical test budget. This
  is stated in `LIMITATIONS.md`, not presented as 1,000 process kills.
- No line/branch coverage percentages (external instrumentation unavailable under
  the std-only rule).
- Single engine mutex; statements do not run in parallel. Snapshot isolation only.
- Checkpoints require quiescent transactions; no fuzzy checkpoints.
- Indexes are rebuilt at open and after rollback; index changes are not WAL-logged.
- No index-only scans; UPDATE/DELETE target scans use the heap.
- Catalog is one 4000-byte page; large schemas fail cleanly.
- No page reuse: dropped tables/indexes leak pages and the file does not shrink.
- SQL subset lacks subqueries, CTEs, window functions, foreign keys, composite
  keys/indexes, ALTER, exact decimals, and date/time types.
- DDL auto-commits and is rejected inside explicit transactions.
- Materialized joins/sorts/aggregates with a 1M-row default result bound.
- pgwire is simple-query only; no extended protocol, SSL, or password auth.
- Studio accessibility has not been audited with a screen reader.
- Playwright is not vendored; the end-to-end script requires an existing install.
