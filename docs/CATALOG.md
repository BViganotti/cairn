# Catalog and DDL

The catalog is a single encoded record on page 1. It is written after every
committed DDL statement and reconstructed by WAL recovery.

## Contents

```
CAT1
next_table_id u64
table_count u16
for each table:
  id u64
  heap_root u64
  last_heap_page u64
  next_row_id u64
  name (u8 length + bytes)
  schema length u16 + encoded schema
  index_count u16
  for each index:
    name
    column u16
    btree meta page u64
    unique u8
```

Encoded schema: column count, then each column's name, type code, and
nullable/primary-key flags. Names are 1–128 bytes and identifiers are restricted
to `[A-Za-z_][A-Za-z0-9_$]*`.

Catalog images are limited to 4000 bytes so they fit in one page record. Exceeding
the limit is a clean DDL error; the transaction is not committed. This caps the
number of tables/indexes rather than allowing the catalog to split.

## DDL transactions

DDL uses an internal transaction id and the WAL records `begin`, `catalog`,
`commit`. New structural pages (heap root, B+tree roots) are flushed before the
catalog commit so the root page ids always exist on disk. After the catalog commit,
page 1 is rewritten and flushed.

DDL statements are rejected inside explicit user transactions. This is simpler
and safer than mixing auto-committed catalog changes with an open MVCC
transaction; it is documented in `LIMITATIONS.md`.

## Index metadata

An index entry stores a stable B+tree meta page. The meta page's `next_page` field
points at the current root, so catalog metadata does not need to be rewritten when
the tree grows or shrinks. At open, the engine recreates every index from the heap
and rewrites the meta roots in one catalog update.

## Row ids

`next_row_id` is stored in the catalog for fast allocation but is recomputed from
the maximum physical row id after recovery. Row ids are never reused, including
after deletes, so stale index entries or row-id references can never point at a
different logical row.
