# Cairn benchmark

Environment: macos / aarch64 / Rust rustc 1.100.1 (20ddd0171 2026-11-25)

Dataset: 1000000 rows, 500-row insert transactions, 4 KB pages, 1024-frame buffer pool.

| Metric | Value |
|---|---:|
| Bulk insert wall time | 99.68 s |
| Insert throughput | 10032 rows/s |
| Point lookup p50 | 0.13 ms |
| Point lookup p95 | 0.21 ms |
| Point lookup p99 | 0.26 ms |
| Range count p50 | 1242.02 ms |
| Range count p99 | 2008.55 ms |
| Full aggregate | 676.68 ms |

Notes: point lookups use the primary-key B+tree; range counts use the bucket index;
timings include SQL parsing and plan construction. Run `cairn bench --rows N` to reproduce.
