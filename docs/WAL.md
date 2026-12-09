# Write-ahead log

Cairn uses a single logical WAL file, `cairn.wal`.

## File layout

```
header 32 bytes
frame: body_len u32 | body_crc32c u32 | body
...
```

Header: magic `CAIRNW01`, version 1, page size, creation time. A record's LSN is
the byte offset of its frame. Body length is capped at 1 MiB and tuple/catalog
payload sizes are checked independently.

## Record types

| Type | Payload | Purpose |
|---|---|---|
| `begin` | txn id | transaction starts |
| `commit` | txn id | durability point after fsync |
| `abort` | txn id | written only after undo pages are flushed |
| `catalog` | txn id, full image | DDL commit |
| `insert` | txn id, table id, tuple bytes | new version |
| `mark` | txn id, table, row id, xmin, xmax | delete/update of a version |
| `checkpoint` | catalog image, active list | recovery start point |

`insert` is idempotent: recovery checks for `(table, row_id, xmin)` before
replaying. `mark` is idempotent too; replaying an already-applied mark is a no-op.

## Ordering rules

- A page is never written to the data file before the WAL record describing the
  change has been appended.
- `commit` is appended and `fsync`ed before the engine reports success.
- Checkpoints flush all dirty data pages, `fsync` the data file, append a
  checkpoint record, and `sync` the WAL. They are refused while any transaction
  is active, because compaction would discard the active transactions' undo
  records.
- After a checkpoint larger than the compaction threshold, the WAL is atomically
  rewritten as header + checkpoint frame through a temporary file, `fsync`,
  rename, and directory `fsync`.

## Torn tails and corruption

On open, the WAL is scanned frame by frame:

- fewer than 8 bytes remaining, or a frame that runs past EOF: truncate to the
  last complete frame;
- a frame with an invalid length or checksum at the very tail: truncate;
- a checksum or structure failure before the tail: return `Corrupt` and refuse
  to open.

A zero-filled tail (for example from preallocation) is treated as a torn tail and
removed. Middle corruption is never skipped silently: doing so could lose
committed transactions without the user asking.

## Recovery

1. Read and validate every frame.
2. Find the last checkpoint; its catalog image is the base catalog.
3. Classify transactions: committed, aborted, and losers (no commit/abort).
4. Redo committed inserts/marks/catalog images in LSN order.
5. Undo loser operations in reverse LSN order.
6. Recompute heap metadata, rebuild the catalog page, rebuild indexes (engine
   layer), flush the buffer pool, and `fsync`.
7. Publish a recovery report with record counts, redone/undone operations,
   start/checkpoint LSNs, and elapsed milliseconds.

The Studio shows this report after a crash, and `cairn recover --db DIR` prints
it headlessly.

## Deliberate reductions

- Index modifications are not WAL-logged. Indexes are derived and rebuilt from
  the heap after recovery.
- Checkpoints with active transactions are rejected instead of implementing
  fuzzy-checkpoint undo tables.
- The WAL is a single file; there are no segments or archival.
