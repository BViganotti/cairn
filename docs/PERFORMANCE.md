# Performance notes

Cairn favors auditable algorithms over peak throughput. The hot paths still avoid
the obvious quadratics:

- page checksums use a runtime-built CRC32C table, not a bit-at-a-time loop;
- checksums are computed when a page is serialized, not on every in-memory edit;
- the free-space map is a per-table ordered set with O(log n) best-fit lookup;
- indexed row fetches use a row-id map instead of scanning the heap;
- WAL appends are buffered by the OS and fsynced once per commit;
- bulk inserts in the benchmark use 500-row transactions, not one fsync per row.

The engine is single-writer: every statement holds one engine mutex. That is a
deliberate scope choice for a local workbench. Queries are not parallelized, and
joins/sorts/aggregations materialize bounded inputs.

## Measured benchmark

See `bench/RESULTS.md` for the exact machine/run. The harness is reproducible:

```sh
target/release/cairn bench --rows 1000000 --dir /tmp/cairn-bench
```

It measures bulk insert, point lookups by primary key, indexed range counts, and
a full aggregate. Timings include SQL parsing and planning. No numbers in the
report are hard-coded into the engine.

## Known quadratic paths

These are documented rather than hidden:

- `UPDATE`/`DELETE` first materialize their target rows, then update each row;
  each `UPDATE` creates a new version and maintains indexes. There is no
  in-place update path.
- Recovery of updates/deletes uses logical `mark` records and searches for the
  version; recovery of a very large update transaction is slower than replaying
  inserts.
- Dropped pages are not reused, so a long create/drop cycle grows the file.

The golden and bench suites are the reference for changes; run both before
claiming an improvement.
