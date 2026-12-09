# Crash recovery

## What is guaranteed

After a crash, every transaction whose `COMMIT` was acknowledged before the crash
is visible after reopening the database. No torn page is accepted: checksums are
verified on read, and a corrupted page is an error rather than a best-effort
repair. Uncommitted transactions are undone.

The guarantee depends on `wal_sync = true` (the default). Tests that disable fsync
exercise in-memory behavior only and document that durability is not claimed.

## Failure points covered

The crash matrix varies:

- crash before any commit (only loser operations);
- crash with committed rows whose pages never reached disk;
- crash with committed rows whose pages did reach disk;
- crash after flushing loser pages (steal), requiring undo;
- crash after rollback flushed undo pages but before/after the abort record;
- crash after a checkpoint, including a compacted WAL;
- real `SIGKILL` of a child process that prints a line only after a durable commit.

`tests/recovery.rs` runs 1,000 randomized in-process crash points and three real
`SIGKILL` rounds. Each real round verifies that every printed commit is present in
the reopened table and that the recovery report is marked recovered.

The worker and example scripts use the same path:

```sh
cairn worker --db /tmp/demo --count 100000
kill -9 <pid>
cairn recover --db /tmp/demo
```

## Procedure

1. Open the page file and verify meta/catalog pages.
2. Open the WAL, scan frames, verify CRC32C, and truncate a torn tail.
3. Rebuild the base catalog from the last checkpoint (or from empty).
4. Classify transactions as committed, aborted, or losers.
5. Redo committed inserts, marks, and catalog images in order.
6. Undo losers in reverse order.
7. Refresh heap metadata, rebuild indexes, rebuild the row-id index and
   free-space map, write the catalog page, and flush/sync the buffer pool.
8. Expose the recovery report to the Studio, `cairn recover`, and status JSON.

## What is not claimed

- No point-in-time restore, WAL archive, or replication.
- No automatic repair of a middle-of-file checksum failure. The engine refuses to
  open so an operator can preserve the evidence.
- Rebuilding indexes at open is not logged; a crash during index rebuild simply
  causes the rebuild to run again.
- The actual number of real process kills in the test suite is three rounds, not
  one thousand. See `LIMITATIONS.md`.
