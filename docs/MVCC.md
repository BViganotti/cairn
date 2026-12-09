# Transactions and MVCC

Cairn uses monotonic transaction ids and tuple version headers, not in-place row
updates.

## Snapshot

A snapshot records:

- `xmax`: the next transaction id at snapshot time;
- `active`: transaction ids in progress at snapshot time;
- `own`: the snapshot's transaction, if any.

A tuple has `xmin` (inserter) and `xmax` (deleter, zero when live).

A version is visible when:

1. `xmin` is the current transaction, or `xmin` is committed and
   `xmin < xmax && xmin not in active`.
2. `xmax` is zero, or `xmax` is aborted, or `xmax` is not visible to the snapshot
   (own delete, active at snapshot, or `xmax >= xmax`).

This gives snapshot isolation for reads:

- no dirty reads: an active writer's versions are invisible;
- repeatable reads: the active set and `xmax` never change;
- no phantom visibility from transactions that commit after the snapshot.

## Writes

Writers lock each logical row for the life of the transaction. A second writer
touching the same row receives a serialization error immediately (no blocking, no
deadlock in the engine). Before creating a new version, the engine also refuses to
overwrite a version whose `xmax` was produced by another transaction, even if that
transaction is invisible to the snapshot. This prevents two updates from
overwriting each other's delete marker.

On commit, first-updater-wins conflict detection examines every row in the write
set. If a version by another committed transaction is not visible to the
transaction's snapshot, commit fails and the transaction is rolled back. A failed
commit also rebuilds indexes from the heap.

`UPDATE` and `DELETE` mark the old version with `xmax` and insert a new version for
updates. `INSERT` appends a new version. Uncommitted versions are never visible to
other snapshots.

## Rollback

Rollback applies undo in reverse order:

- remove versions inserted by the transaction;
- reset delete markers the transaction placed.

The engine then flushes those pages and only afterwards appends and syncs
`ABORT`. If a crash happens before the abort record is durable, recovery sees a
loser and applies the same undo again. If the abort record is durable, the pages
it describes are already durable, so recovery does not need to touch them.

## Vacuum

`VACUUM` is allowed only when no transaction is active. It removes:

- versions whose deleting transaction is committed and older than the next
  transaction id;
- versions whose inserting transaction aborted.

Pages that become empty (other than a table's root) are unlinked from the heap
chain. Surviving pages are compacted, and the row-id index and free-space map are
rebuilt.

## Isolation caveats

The engine serializes statements through one mutex. Explicit transactions can
interleave only between statements. This is a valid local workbench design, but it
is not a multi-writer engine: throughput is bounded by one statement at a time.
There is no serializable isolation level, no predicate locking, and writes that
conflict at row level abort rather than wait. See `LIMITATIONS.md`.
