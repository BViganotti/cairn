# Security and safety posture

Cairn is a local desktop workbench. It is not a network database and does not
pretend to be one.

## Network

- The HTTP server binds only to `127.0.0.1`.
- Every `/api/*` request requires a random 192-bit token generated per launch.
- The token is accepted as a header, query parameter, or bearer token. The Studio
  removes it from the address bar and keeps it in `sessionStorage`.
- Static HTML/CSS/JS is embedded; there is no CDN, remote font, remote image, or
  runtime download.
- `Content-Security-Policy` restricts scripts to `'self'`, disallows framing, and
  sets `X-Content-Type-Options: nosniff`.
- pgwire is loopback-only, trust-auth, and disabled unless a port is configured.
- There is no TLS, no remote-bind flag, and no user account system. Do not expose
  the ports.

## Input handling

- SQL input: 256 KiB and 200,000 tokens; expression depth 96; list sizes and
  VALUES rows bounded.
- HTTP: 8 KiB request line, 32 KiB headers, 4 MiB body; one request per
  connection; 64 concurrent connections.
- JSON: 4 MiB, depth 64, 1,000,000 values, 1 MiB strings.
- WAL records: 1 MiB max body; tuple/catalog sizes checked separately.
- Pages: exactly 4096 bytes with structural invariants checked on read.
- Fuzz loops and tests assert that malformed inputs return errors and never panic.

## Data safety

- No real personal, health, financial, or production data is included.
- Demo rows use fictional handles and `example.com` addresses.
- No secrets, credentials, `.env` files, or private code are present.
- The data directory contains plain files; there is no encryption at rest.
- Committed transactions are fsynced before success is reported (default
  configuration). Rollback flushes undo pages before making the abort record
  durable.

## Non-goals

No offensive tooling, no sandbox escape, no authentication hardening, and no
multi-tenant isolation. Treat the data directory and the loopback ports as
belonging to the local user.
