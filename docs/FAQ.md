# FAQ

**Is this SQLite/Postgres?**
No. The page format, buffer pool, B+tree, WAL, MVCC layer, SQL parser, planner,
executor, HTTP server, and Studio are original code in this repository. There is
no external database engine or SQL library.

**Why one process and one writer?**
It is a local workbench. Statement-level serialization makes reasoning and crash
testing tractable. Explicit transactions still interleave between statements, and
MVCC snapshots are real. See `LIMITATIONS.md`.

**Does the crash button fake recovery?**
No. It calls `std::process::abort` after the HTTP response. A supervisor starts a
new process, which reopens the files and replays the WAL. The recovery panel reads
that new process's report.

**Why does DDL auto-commit?**
Catalog changes are a full-page image. Keeping them outside user MVCC transactions
avoids mixing two commit mechanisms. DDL is rejected while an explicit transaction
is open.

**Why rebuild indexes at open?**
Index changes are derived and not WAL-logged. Rebuilding from the heap is simple
and always sound. The cost is startup time proportional to table size.

**Does `VACUUM` shrink the file?**
No. It removes dead versions, compacts pages, and unlinks empty heap pages. The
file does not shrink and dropped pages are not reused yet.

**Can I connect with `psql`?**
For simple queries, yes, over the pgwire subset. Extended protocol, prepared
statements, SSL, and password auth are not implemented.

**Where is the demo data from?**
Generated handles and `example.com` addresses only. No real personal, health, or
financial data is included.

**How do I reproduce the benchmark?**
`target/release/cairn bench --rows 1000000 --dir /tmp/cairn-bench`. The measured
output is committed in `bench/RESULTS.md`.
