# Studio

The Studio is original HTML/CSS/JavaScript compiled into the binary with
`include_str!`. It uses no framework, no web font, no CDN, and no network access
beyond the local API.

## Layout

- **Top bar**: connection status, boot id/uptime, Checkpoint, Vacuum, Demo data,
  Crash, Stop.
- **Schema sidebar**: tables, columns, types, primary-key marks, row counts, and
  generated sample queries.
- **Editor**: one statement at a time, `Cmd/Ctrl+Enter` to run, Explain, Tidy.
- **Tabs**:
  - Results: sticky-header table, typed rendering, NULL styling, affected count,
    timing, message.
  - Plan: logical plan with estimates for the last query.
  - Pages: page id/type/live/free/LSN list and a hex inspector. Select a row to
    fetch up to 4096 bytes.
  - WAL: the last 5000 frames with LSN, type, transaction id, and a safe summary
    (tuple bytes and catalog images are not dumped wholesale).
  - Recovery: boot id, recovery report cards, replay steps, and before/after
    crash context.
- **Crash simulator**: confirms, kills the engine process, polls until the
  supervisor restarts it, then shows the recovery report and re-runs a committed
  row count.
- **Demo data**: creates `users` and `orders` with generated fictional handles and
  `example.com` addresses only.

## Supervisor

`cairn` (the default command) chooses a free loopback port, generates a random
token, starts a child `cairn serve --allow-crash` process, waits for `/api/health`,
opens the browser, and restarts the child if it dies. A clean `Stop` (exit 0)
stops the supervisor. Logs go to `<data-dir>/cairn.log`.

`/api/crash` writes its response, waits briefly, then calls `std::process::abort`.
The supervisor observes the signal and starts a new process on the same port with
the same token. That new process reopens the data files and replays the WAL; its
recovery report is what the Studio displays. No crash result is simulated in the
UI.

## Accessibility and responsiveness

Buttons are native elements, tabs use `role=tab`, the layout collapses to one
column under 900px, and all colors come from a small dark palette with explicit
contrast. `prefers-reduced-motion` is not needed because there are no animations
beyond short transitions.
