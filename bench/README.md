# Benchmarks

The benchmark harness is built into the binary:

```sh
cargo build --release
target/release/cairn bench --rows 1000000 --dir /tmp/cairn-bench --out bench/RESULTS.md
```

It drops/recreates `bench_events (id INT PRIMARY KEY, bucket INT, payload TEXT)`
with a secondary index on `bucket`, inserts in 500-row transactions, then runs:

- 200 point lookups by primary key;
- 100 range counts over `bucket` windows of 10;
- one full `count/min/max` aggregate.

Every timing includes SQL parsing and plan construction. The report is written
only from measured values; there are no hard-coded numbers.

`RESULTS.md` is the output from this machine. Re-run on yours; results vary with
CPU, disk fsync latency, and filesystem. The engine is single-writer and each
500-row batch performs one WAL fsync, so bulk insert throughput is dominated by
fsync latency.
