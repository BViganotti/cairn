# Architecture

Cairn is a set of small crates with a strict dependency direction. Storage knows
nothing about SQL; SQL knows nothing about sockets; the server knows nothing
about page formats beyond the inspector JSON.

```
cairn-pager   pages, checksums, buffer pool, heap files, catalog, free-space map
   ├── cairn-btree   disk B+tree over pager pages
   ├── cairn-wal     WAL frames, checkpoints, redo/undo recovery
   └── cairn-txn     MVCC, transactions, locks, vacuum, Database coordinator
          ├── cairn-sql    lexer, parser, AST, binder, plans, optimizer
          └── cairn-exec   expressions, scans, joins, aggregation, engine
                 └── cairn-server   HTTP/JSON, sessions, pgwire
                        └── cairn-studio   embedded HTML/CSS/JS
                               └── cairn (binary) launcher, supervisor, CLI
```

No crate uses an external dependency. There is no build script, procedural
macro, generated code, or runtime asset download.

## Storage layout

`cairn.db` is a sequence of 4096-byte pages.

| Page | Purpose |
|---:|---|
| 0 | meta: magic, format version, page size |
| 1 | catalog: one checksummed record containing tables, schemas, indexes |
| 2+ | heap pages, B+tree nodes, B+tree meta pages |

A table's heap is a linked chain (`next_page` in the page header). A B+tree has
a stable meta page whose `next_page` field points at the current root, so catalog
entries never go stale across splits and root collapses.

The **free-space map** is an acceleration structure rebuilt from page headers at
open. It keeps a per-table ordered set of `(free_bytes, page_id)` and chooses a
best-fit page in O(log n). Page headers remain the source of truth.

The **row-id index** in `Database` maps `(table_id, row_id)` to every physical
heap position holding a version of that row. It is rebuilt from the heap at open
and after vacuum or rollback, and updated on insert/update. It turns indexed
point/range lookups into O(1) position lookups instead of table scans.

## Write path

1. Parse and bind the statement into a logical plan.
2. Execute under an MVCC snapshot. Row writers take a write lock on
   `(table, row_id)` for the life of the transaction.
3. Append logical WAL records (`INSERT`, `MARK`) before touching buffer pages.
4. Mutate checksummed pages in the buffer pool. Dirty pages may be written at
   any time (steal), so the WAL must contain undo information.
5. On commit, append `COMMIT` and `fsync` the WAL. That is the durability point.
6. On rollback, apply in-memory undo, flush those pages, then append `ABORT` and
   sync. Recovery can undo a loser idempotently if the crash happens earlier.

DDL is a separate auto-committing operation: it allocates roots, flushes any new
structural pages, appends a full catalog image, commits, then writes page 1.
Indexes are derived structures and are rebuilt from the heap after recovery,
rollback, and at every open.

## Query path

`cairn-sql` resolves names against the catalog and produces a positional
`Plan`. `cairn-exec` evaluates it:

- full scans stream from the heap into a bounded result vector;
- index scans fetch row ids from a B+tree and resolve visible rows by row id;
- joins use hash join for equality predicates and nested loops otherwise;
- aggregation is sort-based and deterministic;
- sort, distinct, limit, and projection are explicit plan nodes.

The optimizer uses real row counts, bounded distinct counts, min/max, and
equi-depth histograms. It pushes single-table predicates into scans, selects a
B+tree range when a filter matches an indexed column, and greedily orders inner
joins by estimated intermediate cardinality.

## Concurrency model

The public `Engine` is protected by one mutex. Each SQL statement is atomic with
respect to other statements, while explicit transactions can interleave between
statements. MVCC snapshots plus first-updater-wins row locks provide snapshot
isolation. The lock manager crate is also available for explicit shared/exclusive
resource locks and has wait-for cycle detection, but the engine does not block:
conflicting writers receive a serialization error and the transaction is rolled
back. See `docs/MVCC.md`.

## Failure model

Malformed input must produce `Result::Err`, never a panic. Every parser has a
hard input size, token count, nesting depth, list size, and recursion limit.
Page and WAL checksums are verified on read. A torn WAL tail is truncated to the
last complete frame; a checksum mismatch in the middle is reported and the
database refuses to open rather than silently discarding committed data.
