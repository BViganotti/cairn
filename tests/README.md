# Test layout

| Path | Purpose |
|---|---|
| crate `src` modules | unit tests next to the algorithms they exercise |
| `tests/golden.rs` | 500 queries vs independent reference evaluator |
| `tests/isolation.rs` | 100 concurrent clients and isolation anomalies |
| `tests/recovery.rs` | 1,000 in-process crash points + real `SIGKILL` |
| `tests/corruption.rs` | malformed pages, WAL, SQL, JSON |
| `tests/http_api.rs` | HTTP API and pgwire round trips |
| `tests/*_extra.rs` | focused engine, planner, parser, index, DDL, vacuum cases |
| `tests/studio_playwright.cjs` | Chromium Studio crash/recovery flow |
| `fuzz/` | deterministic malformed-input loops and seed corpus |

Run everything with `bash scripts/run_tests.sh`. Playwright is optional and is
not vendored; `scripts/studio_e2e.sh` locates an existing install or exits 77.
