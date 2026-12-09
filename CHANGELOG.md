# Changelog

All notable changes to Cairn are documented here. The format is intentionally
plain; versions follow semantic versioning.

## 0.1.0 — unreleased

### Storage

- 4 KiB slotted pages with CRC32C checksums, structural invariants, compaction.
- Bounded buffer pool with deterministic LRU eviction and writeback.
- Heap files with a per-table free-space map and O(log n) best-fit allocation.
- Row-id position map for indexed point/range lookups without heap scans.
- Catalog encoded in one atomic page record; row-id high-water marks recomputed
  after recovery.
- Disk B+tree with splits, borrow/merge deletion, root collapse, linked leaves,
  range cursors, text/integer/composite keys, and structural checks.

### Transactions and recovery

- MVCC snapshots with three-valued visibility and own-write visibility.
- Row write locks and first-updater-wins commit conflict detection.
- Checked arithmetic and NULL semantics in expressions.
- WAL frames with LSNs, CRC32C, explicit fsync, torn-tail repair, and atomic
  checkpoint compaction.
- Redo committed operations and undo loser transactions; catalog reconstruction
  from checkpoint or WAL history.
- Vacuum with dead-version removal, page unlinking, and index/row-map rebuild.
- 1,000-point randomized crash matrix plus real process-kill tests.

### SQL and execution

- Hand-written lexer and recursive-descent parser with hard limits.
- CREATE/DROP TABLE, CREATE/DROP INDEX, INSERT, UPDATE, DELETE, SELECT, BEGIN,
  COMMIT, ROLLBACK, EXPLAIN/EXPLAIN ANALYZE, VACUUM, CHECKPOINT, SHOW, DESCRIBE.
- Joins (inner, left, cross), hash/nested-loop selection, aggregates with DISTINCT,
  GROUP BY expressions, HAVING, DISTINCT, ORDER BY with NULL placement, LIMIT/OFFSET.
- Scalar functions and SQL three-valued logic.
- Predicate pushdown, B+tree range selection, histogram-based estimates, and
  greedy cost-based inner-join ordering.

### Server and Studio

- Embedded HTTP/JSON server on loopback with a random access token.
- Sessions with one explicit transaction each.
- Embedded original HTML/CSS/JS Studio: editor, results, plan, page inspector, WAL
  timeline, recovery visualizer, demo data, checkpoint, vacuum, crash, stop.
- Supervisor that restarts the engine after `abort` and reopens the WAL.
- PostgreSQL wire subset for startup and simple queries, including transaction
  status and rollback.

### Tooling and documentation

- `serve`, `recover`, `checkpoint`, `bench`, `worker`, and `fuzz` commands.
- Unit, golden, isolation, crash, corruption, HTTP, pgwire, and Playwright tests.
- Architecture, page, WAL, MVCC, SQL, optimizer, API, pgwire, Studio, recovery,
  security, performance, building, and testing docs.
- Honest limitations, benchmark output, examples, fuzz corpus, and a full local
  verification script.
