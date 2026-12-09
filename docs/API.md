# HTTP/JSON API

The server binds only to `127.0.0.1`. Every `/api/*` request requires the random
access token, supplied as:

- `X-Cairn-Token: <token>`, or
- `?token=<token>`, or
- `Authorization: Bearer <token>`.

The launcher opens `http://127.0.0.1:<port>/?token=<token>`; the Studio stores the
token in `sessionStorage` and removes it from the address bar.

Limits: request line 8 KiB, headers 32 KiB, body 4 MiB, JSON depth 64, one
request per connection, 64 concurrent connections, 15 second read/write timeout.

## Sessions and transactions

`POST /api/session` returns `{ "session": "sess-..." }`. Send it as `X-Session` on
later requests, or include `"session"` in a query body. Each session can hold one
explicit transaction. Sessions are capped at 512.

## Routes

| Method | Path | Body | Result |
|---|---|---|---|
| GET | `/` | — | embedded Studio HTML |
| GET | `/app.css`, `/app.js` | — | embedded assets |
| GET | `/api/health` | — | service/version |
| POST | `/api/session` | `{}` | new session id |
| GET | `/api/status` | — | boot id, uptime, WAL, buffer, recovery, tables, indexes |
| GET | `/api/schema` | — | tables, columns, indexes |
| POST | `/api/query` | `{ "sql": "..." }` | columns, rows, plan, affected, elapsed |
| GET | `/api/pages` | — | page summaries |
| GET | `/api/page/:id?bytes=N` | — | hex preview plus summary |
| GET | `/api/wal` | — | last 5000 WAL frames with type/txn/detail |
| POST | `/api/checkpoint` | `{}` | checkpoint message |
| POST | `/api/vacuum` | `{}` | vacuum statistics |
| POST | `/api/demo` | `{}` | create example schema and fictional rows |
| POST | `/api/crash` | `{}` | kill the engine (only when `--allow-crash`) |
| POST | `/api/shutdown` | `{}` | checkpoint best-effort and exit |

Query response shape:

```json
{
  "ok": true,
  "session": "sess-...",
  "columns": [{"name": "id", "type": "INT"}],
  "rows": [[1], [2]],
  "affected": 0,
  "message": "SELECT",
  "plan": "Project ...\n  Scan ...",
  "elapsed_ms": 1,
  "txn_open": false,
  "boot_id": "18ee..."
}
```

Errors return HTTP 400 (or 401/413 for auth/size) with
`{"ok":false,"error":"..."}`. The server never returns a partial JSON document:
encoding happens before headers are written.

## Security posture

This is a local workbench, not a network service. There is no TLS, no
multi-user authentication, no CORS, and no remote bind option. Unknown API routes
return 404; static paths are fixed, so there is no filesystem traversal surface.
`Content-Security-Policy` restricts scripts to same-origin and disallows frames.
