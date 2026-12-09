# Page format

Every page is exactly 4096 bytes, little-endian, and sealed with CRC32C over the
whole page with the checksum field zeroed. Page type codes:

| Code | Type |
|---:|---|
| 1 | meta |
| 2 | catalog |
| 3 | heap |
| 4 | B+tree |
| 5 | reserved free list |

## Header (40 bytes)

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | page id |
| 8 | 8 | LSN of the last WAL record that touched the page |
| 16 | 4 | CRC32C |
| 20 | 1 | page type |
| 21 | 1 | flags |
| 22 | 2 | slot count |
| 24 | 2 | `free_start` (end of slot array) |
| 26 | 2 | `free_end` (start of tuple area) |
| 28 | 4 | table tag |
| 32 | 8 | next page in a chain |

Slot arrays grow up from byte 40; records grow down from byte 4096. A slot is
four bytes: `offset u16`, `length u16`. Length zero marks a deleted slot.

Invariants checked on read:

- `free_start == 40 + slot_count * 4`
- `40 <= free_start <= free_end <= 4096`
- every live slot points at `[free_end, 4096)`
- checksum matches
- page type is known

A violation is a `Corrupt` error. The storage layer never repairs a page on its
own and never indexes a corrupted page.

## Heap tuples

Tuple bytes begin with a 25-byte MVCC header:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | logical row id |
| 8 | 8 | `xmin` inserting transaction |
| 16 | 8 | `xmax` deleting transaction (0 if live) |
| 24 | 1 | flags |
| 25 | … | encoded row payload |

The row payload starts with a `u16` column count and a NULL bitmap, followed by
fixed-width integers/floats/booleans and length-prefixed UTF-8 text. Rows that do
not fit on one page are rejected (limit 3550 bytes including the header).

## B+tree pages

Each node is one record on a B+tree page:

```
type u8 | count u16 | next_leaf u64 | leftmost u64 | entries...
leaf entry:     key_len u16 | key bytes | row_id u64
internal entry: key_len u16 | key bytes | right_child u64
```

Internal nodes are `leftmost, (separator, right_child)...`; the separator is the
first key of the right subtree. Leaves form a singly linked list. The B+tree meta
page stores the root page id in its `next_page` field.

Keys are order-preserving byte strings produced by `Value::encode_key`: a type
tag followed by sign-flipped big-endian integers or raw UTF-8 text. Non-unique
secondary indexes append a big-endian row id so duplicate values remain distinct
entries.

## Catalog page

Page 1 holds a single record: magic `CAT1`, next table id, then each table's id,
heap root, last page, next row id, name, encoded schema, and index list. The
image must fit in 4000 bytes; DDL that would exceed the bound fails cleanly. This
deliberate limit keeps catalog updates atomic at page granularity.

## Meta page

Page 0 stores magic `CAIRN01`, format version 1, and the page size after the page
header. Open validates both the meta and catalog pages before returning.
