# Limitations

Cairn is a local relational workbench, not a production database server. The
following reductions are deliberate and documented rather than hidden.

## Concurrency and durability

- The engine serializes every SQL statement behind one mutex. Explicit
  transactions can interleave between statements, but queries do not execute in
  parallel. Throughput is bounded by one statement at a time.
- Row writers do not wait. A conflicting writer receives a serialization error and
  its transaction is rolled back. There is no lock queue, no deadlock victim
  selection inside the engine, and no predicate locking.
- Isolation is snapshot isolation. There is no serializable level.
- Checkpoints require zero active transactions. Fuzzy checkpoints and their undo
  tables are not implemented.
- The WAL is a single file. There are no segments, archival, replication, or
  point-in-time recovery.
- Index changes are not WAL-logged. Indexes are derived and rebuilt from the heap
  at open and after rollback, which costs startup time proportional to table size.

## SQL

- No subqueries, CTEs, window functions, foreign keys, CHECK constraints,
  triggers, views, stored procedures, `ALTER TABLE`, `MERGE`, `UPSERT`, or
  multi-statement transactions for DDL.
- DDL auto-commits and is rejected while an explicit transaction is open.
- Only single-column primary keys and single-column indexes. No composite keys.
- No `DECIMAL`/`NUMERIC` exact arithmetic. `FLOAT` is IEEE-754 double.
- No `CASE`, `CAST`, `EXTRACT`, date/time types, arrays, JSON, or collations.
- `LIKE` has no `ESCAPE` clause.
- `DISTINCT` aggregates are supported for `sum/avg/min/max/count(expr)`; `count(*)`
  cannot be combined with `DISTINCT`.
- Index-only scans are not implemented. The B+tree stores keys and row ids, and
  visibility requires tuple headers, so index plans still fetch heap rows.
- UPDATE/DELETE target scans use the heap scan even when a predicate could use an
  index. SELECT plans do use index scans.

## Storage and memory

- The catalog is a single 4000-byte page record. Very large schemas fail cleanly;
  the catalog cannot span pages.
- Dropped tables and indexes leave their pages unreferenced. There is no page
  reuse or free-list reclamation yet; the file grows monotonically.
- Vacuum unlinks empty heap pages but does not return space to the filesystem.
- Query execution materializes result sets, join build/probe inputs, sort inputs,
  and aggregate inputs. The default result limit is 1,000,000 rows; the engine
  returns a clear error above it. There is no streaming join or external sort.
- Statistics retain at most 4096 distinct values and 4096 samples per column.
  Distinct estimates saturate, so equality estimates can be pessimistic on very
  high-cardinality columns.
- B+tree keys are capped at 512 bytes. Longer text cannot be indexed.

## Server and UI

- HTTP is intentionally minimal: one request per connection, no keep-alive, no
  chunked bodies, no compression, no CORS, no TLS, and no remote bind.
- The access token is a local capability. There is no user account system.
- pgwire supports only the simple query protocol. Extended protocol, prepared
  statements, binary formats, COPY, SSL, and password auth are absent.
- The supervisor relies on process exit signals. On platforms where `kill` or
  process signal reporting differs, the Studio crash button may terminate without
  automatic restart; headless recovery still works.
- The Studio has no accessibility audit beyond native controls and contrast
  choices; it has not been tested with screen readers.
- Playwright is not a Rust dependency and is not vendored. The end-to-end script
  requires an existing Playwright installation; the Rust HTTP tests cover the
  same API flow when Playwright is unavailable.

## Testing gaps

- The 1,000 randomized crash points are in-process reopen simulations plus three
  real `SIGKILL` rounds, not 1,000 real process kills. Real process kills are the
  stronger test; 1,000 of them exceed a practical test budget and the report
  states the actual number.
- The golden suite contains 500 generated queries, not every SQL combination.
- Property tests cover randomized B+tree operations and crash matrices, but there
  is no formal proof or model checker.
- Coverage is reported by test counts and module exercise, not by an external
  instrumentation tool (no external crates are allowed). `FINAL_REPORT.md` lists
  the measured numbers.

## Security and data

- No real personal, financial, or health data is included. Demo rows use fictional
  handles and `example.com` addresses.
- There is no encryption at rest. The data directory is plain files.
- This is not a hardened network service; bind and token behavior are loopback
  only by design.
