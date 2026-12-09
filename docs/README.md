# Documentation index

Start with the architecture, then follow the component you are changing.

| Document | What it covers |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | crate graph, storage layout, write/query paths, concurrency |
| [PAGE_FORMAT.md](PAGE_FORMAT.md) | page header, slots, tuples, B+tree nodes, catalog page |
| [CATALOG.md](CATALOG.md) | catalog encoding, DDL transactions, index metadata, row ids |
| [WAL.md](WAL.md) | frames, LSNs, record types, fsync rules, compaction |
| [RECOVERY.md](RECOVERY.md) | guarantees, failure matrix, redo/undo procedure |
| [MVCC.md](MVCC.md) | snapshots, visibility, write conflicts, rollback, vacuum |
| [SQL.md](SQL.md) | supported grammar, expressions, semantics, omissions |
| [OPTIMIZER.md](OPTIMIZER.md) | statistics, pushdown, index selection, join order |
| [API.md](API.md) | HTTP routes, auth, sessions, limits, response shapes |
| [PGWIRE.md](PGWIRE.md) | PostgreSQL wire subset and unsupported messages |
| [STUDIO.md](STUDIO.md) | UI panels, supervisor, crash demo |
| [SECURITY.md](SECURITY.md) | loopback-only posture, token, input limits, data safety |
| [PERFORMANCE.md](PERFORMANCE.md) | hot-path choices, benchmark scope, known quadratic paths |
| [BUILDING.md](BUILDING.md) | toolchain, commands, data directory, platform notes |
| [TESTING.md](TESTING.md) | unit/integration/golden/crash/Studio test inventory |
| [ROADMAP.md](ROADMAP.md) | honest future work, not claims about v1 |
| [FAQ.md](FAQ.md) | common questions about scope and behavior |

Product-level files: [README](../README.md), [LIMITATIONS](../LIMITATIONS.md),
[CHANGELOG](../CHANGELOG.md), [FINAL_REPORT](../FINAL_REPORT.md).
