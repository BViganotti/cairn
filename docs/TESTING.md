# Testing

Cairn has no external test oracle and no external crates. Tests use invariants,
golden fixtures, randomized properties, an independent reference evaluator, and
crash matrices.

## Unit tests (in each crate)

- **pager**: CRC32C vectors; slotted page insert/get/delete/compact; free-space
  failures; corrupted and truncated pages; buffer eviction and writeback; catalog
  round-trip and size limits; free-space map rebuild; heap chains, marks, removes,
  metadata refresh.
- **btree**: node format and child routing; insert/search/reopen; splits; delete
  and merge; root collapse; duplicate replacement; range bounds; text keys; deep
  trees; corruption detection; randomized insert/delete/search compared with
  `BTreeMap`.
- **wal**: record round-trip and limits; append/sync/reopen; LSN monotonicity; torn
  tail repair; middle corruption; checkpoint compaction; checkpoint with active
  transactions rejected; redo/undo; catalog restoration.
- **txn**: visibility matrix; dirty/repeatable reads; snapshot isolation; recovered
  transaction floor; shared/exclusive locks; deadlock detection; vacuum and page
  unlinking; commit/rollback durability; write-write conflicts; DDL durability.
- **sql**: lexer strings/comments/limits; parser statement coverage and precedence;
  malformed inputs; depth and list limits; binding errors; aggregate planning;
  index selection; join reordering; explain text.
- **exec**: arithmetic/NULL logic; LIKE; scalar functions; join padding and hash
  keys; sort order; aggregation and DISTINCT; bounded statistics; engine CRUD,
  joins, aggregates, indexes, transactions, EXPLAIN.
- **server**: JSON parser/serializer and depth limits; percent decoding; token
  comparison; session registry; pgwire framing and command tags.

## Integration tests

- `tests/golden.rs`: 500 queries generated from parameterized templates, compared
  against an independent evaluator over plain Rust structs.
- `tests/isolation.rs`: 100 concurrent clients doing read-modify-write with no lost
  updates; dirty read and non-repeatable read checks; write-write conflict rollback;
  100 concurrent aggregate readers.
- `tests/recovery.rs`: 1,000 randomized in-process crash points (commit, rollback,
  crash with/without dirty-page flush) and three real `SIGKILL` rounds against the
  `cairn worker` child process, verifying every printed commit survives.
- `tests/corruption.rs`: 400 malformed pages, 300 damaged WAL files, 300 malformed
  SQL inputs, and 1,000 random JSON inputs; all must fail cleanly.
- `tests/http_api.rs`: HTTP auth, sessions, demo data, query, schema, status,
  pages, page bytes, WAL, checkpoint, vacuum, crash-disabled behavior, and a
  pgwire startup/simple-query round trip.
- `tests/studio_playwright.cjs`: real Chromium flow: open Studio, load demo, inspect
  WAL/pages, click Crash, wait for supervisor restart, assert committed rows
  survived and the recovery panel reports replayed WAL.

## Commands

```sh
cargo test --workspace
cargo test --workspace --release
cargo run -- fuzz
bash scripts/run_tests.sh
NODE_PATH=... node tests/studio_playwright.cjs
```

The Playwright file is optional at build time (no Node dependency is vendored).
`scripts/run_tests.sh` runs it when Playwright can be found.
