# Cairn

Cairn is a small relational database engine and a local browser workbench,
written from scratch in Rust with only the standard library. It is not a
wrapper around SQLite or PostgreSQL. The pager, buffer pool, B+tree indexes,
write-ahead log, MVCC transaction layer, SQL parser, cost-based optimizer,
executor, HTTP server, and Studio all live in this repository.

```
cargo run --release
```

This starts the engine on `127.0.0.1`, generates a random access token, and
opens the Studio in your browser. The data directory defaults to
`./cairn-data`; pass `--db <dir>` to choose another one. No network access is
required or performed.

## Why it exists

Most small apps hide a database behind a library. Cairn exposes the machinery:
you can inspect pages, follow WAL frames, read a query plan, kill the process, and
watch recovery put the committed rows back. The engine is the product, not a thin
CRUD layer.

## What is inside

| Component | Responsibility |
|---|---|
| `cairn-pager` | 4 KB slotted pages, CRC32C checksums, buffer pool, heap files, catalog |
| `cairn-btree` | Disk-backed B+tree with splits, merges, range scans |
| `cairn-wal` | Checksummed WAL records, LSNs, checkpoints, redo/undo recovery |
| `cairn-txn` | MVCC snapshots, commit/rollback, write conflicts, vacuum |
| `cairn-sql` | Lexer, recursive-descent parser, AST, binder, planner, optimizer |
| `cairn-exec` | Expression evaluation, scans, joins, aggregates, sort, DML |
| `cairn-server` | Embedded HTTP/JSON API, sessions, PostgreSQL wire subset |
| `cairn-studio` | Original HTML/CSS/JS Studio compiled into the binary |

Design notes:

- [Architecture](docs/ARCHITECTURE.md)
- [Page format](docs/PAGE_FORMAT.md)
- [WAL and recovery](docs/WAL.md) · [Recovery guarantees](docs/RECOVERY.md)
- [MVCC and transactions](docs/MVCC.md)
- [SQL surface](docs/SQL.md)
- [Optimizer](docs/OPTIMIZER.md)
- [HTTP API](docs/API.md) · [pgwire](docs/PGWIRE.md)
- [Studio](docs/STUDIO.md)
- [Building](docs/BUILDING.md) · [Testing](docs/TESTING.md)
- [Security posture](docs/SECURITY.md) · [Performance notes](docs/PERFORMANCE.md)


## Studio

The Studio contains a SQL editor, result grid, query plan viewer, page
inspector, WAL timeline, and a crash/recovery simulator. Crash recovery is
real: the engine process is killed without a clean shutdown, the supervisor
restarts it, and the new process replays the WAL before accepting queries.

## SQL subset

```sql
CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, age INT);
CREATE INDEX users_age ON users (age);
INSERT INTO users (id, name, age) VALUES (1, 'ada', 36), (2, 'grace', 45);
SELECT name, age FROM users WHERE age > 40 ORDER BY age DESC LIMIT 10;
SELECT count(*), avg(age) FROM users;
SELECT u.name, o.total FROM users u JOIN orders o ON o.user_id = u.id;
UPDATE users SET age = age + 1 WHERE id = 1;
DELETE FROM users WHERE id = 2;
BEGIN; ... COMMIT; -- or ROLLBACK
EXPLAIN ANALYZE SELECT * FROM users WHERE id = 1;
```

Aggregates, hash and nested-loop joins, index scans, DISTINCT, GROUP BY,
HAVING, LIMIT/OFFSET, and three-valued NULL logic are supported. Constraints
are limited to `NOT NULL` and single-column primary keys.

## Headless use

The engine has a library API in `cairn-exec::Engine`. A small CLI exists for
tests, benchmarks, recovery tooling, and batch scripts:

```
cairn serve --db ./data --port 7000 --no-open
cairn bench --rows 100000 --dir ./bench-data
cairn recover --db ./crashed-data
cairn worker --db ./data --count 100     # crash-test helper
```

## Building and testing

```
cargo build --release
cargo test
cargo test --release
bash scripts/run_tests.sh
```

There are no external crates, no build scripts, and no CI configuration.
See `docs/` for design notes, `LIMITATIONS.md` for the honest scope, and
`FINAL_REPORT.md` for the measured status.

## Quality

- 500 golden queries compared against an independent in-repo reference evaluator.
- 1,000 randomized in-process crash/reopen points plus real `SIGKILL` rounds that
  verify every printed commit.
- 100 concurrent clients, snapshot isolation, lost-update, dirty-read, and
  non-repeatable-read checks.
- 1,000+ malformed page/WAL/SQL/JSON inputs fail cleanly and never panic.
- B+tree randomized property tests against `BTreeMap`, including splits, merges,
  range scans, and reopen.
- Page/WAL checksums, torn-tail repair, and mid-file corruption are explicit tests.

The measured 1M-row run is in [bench/RESULTS.md](bench/RESULTS.md): bulk insert,
point lookups, indexed range counts, and a full aggregate, all with SQL parsing and
planning included. Re-run it with `cairn bench --rows 1000000`.

## Known limits

The local workbench is single-writer at the statement level, uses snapshot
isolation rather than serializable isolation, supports a focused SQL subset, and
rejects checkpoints while transactions are active. See [LIMITATIONS.md](LIMITATIONS.md)
for the complete, honest list.

## License

MIT. See `LICENSE`.
