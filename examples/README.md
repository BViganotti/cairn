# Examples

- `demo.sql` — schema, fictional rows, joins, aggregation, EXPLAIN ANALYZE.
- `embed.rs` — headless Rust API: create, insert, query, print the plan,
  checkpoint, close.
- `crash_and_recover.sh` — runs the kill-test worker, sends SIGKILL, reopens the
  database with `cairn recover`, and prints the recovery report.

```sh
cargo run --release --example embed
bash examples/crash_and_recover.sh
```

The SQL examples use only generated handles and `example.com` addresses.
