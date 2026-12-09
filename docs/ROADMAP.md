# Roadmap

This is future work, not a claim about the current release. Nothing here is
silently stubbed in the engine.

## Storage

- Page free-list reuse for dropped tables/indexes.
- Persisted free-space map hints (the current map is rebuilt at open).
- WAL segments and background checkpointing with fuzzy-checkpoint undo tables.
- Online index build with a visibility rule for concurrent writes.
- Composite indexes and composite primary keys.
- Index-only scans once visibility can be answered from index entries.

## SQL

- Subqueries, CTEs, and `EXISTS`.
- `CASE`, `CAST`, date/time types, and exact decimal arithmetic.
- `ALTER TABLE`, `UPSERT`, and DDL inside explicit transactions.
- Multi-column statistics and better join selectivity for correlated columns.
- Busy-wait/queue semantics as an alternative to immediate serialization errors.

## Server and Studio

- Streaming result pagination instead of materialized result sets.
- Query cancellation with a per-statement token.
- pgwire extended protocol and prepared statements.
- More Studio inspector views: tuple version chains and index page trees.
- An automated accessibility pass with a screen reader.

## Operations

- `EXPLAIN (FORMAT JSON)` output for tooling.
- A small migration/export format.
- Deterministic backup by checkpoint + file copy, with verification.
