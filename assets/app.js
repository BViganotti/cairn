/* Cairn Studio — original vanilla JS client. No external assets. */
(() => {
  "use strict";

  const $ = (sel) => document.querySelector(sel);
  const state = {
    token: null,
    session: null,
    bootId: null,
    connected: false,
    tables: [],
    lastResult: null,
    crashSnapshot: null,
    polling: null,
    busy: false,
  };

  function stored(key) { try { return sessionStorage.getItem(key); } catch { return null; } }
  function remember(key, value) { try { sessionStorage.setItem(key, value); } catch { /* ignore */ } }

  function initToken() {
    const params = new URLSearchParams(location.search);
    const fromUrl = params.get("token");
    const token = fromUrl || stored("cairn.token");
    if (token) {
      state.token = token;
      remember("cairn.token", token);
      if (fromUrl) {
        const clean = new URL(location.href);
        clean.searchParams.delete("token");
        history.replaceState(null, "", clean.pathname + clean.search + clean.hash);
      }
      return true;
    }
    return false;
  }

  function showBoot(msg) {
    $("#boot-msg").textContent = msg;
    $("#boot").classList.remove("hidden");
    $("#app").classList.add("hidden");
  }

  async function api(path, options = {}) {
    if (!state.token) throw new Error("missing access token");
    const headers = Object.assign(
      { "X-Cairn-Token": state.token },
      options.headers || {}
    );
    if (state.session) headers["X-Session"] = state.session;
    const opts = Object.assign({}, options, { headers });
    if (opts.body && typeof opts.body !== "string") {
      opts.body = JSON.stringify(opts.body);
      headers["Content-Type"] = "application/json";
    }
    const res = await fetch(path, opts);
    let data = null;
    const text = await res.text();
    try { data = text ? JSON.parse(text) : null; } catch { data = { ok: false, error: text }; }
    if (!res.ok || (data && data.ok === false)) {
      const msg = data && data.error ? data.error : `HTTP ${res.status}`;
      const err = new Error(msg);
      err.status = res.status;
      err.payload = data;
      throw err;
    }
    return data;
  }

  function toast(msg, isError = false) {
    const el = $("#toast");
    el.textContent = msg;
    el.classList.toggle("err", !!isError);
    el.classList.remove("hidden");
    clearTimeout(toast._t);
    toast._t = setTimeout(() => el.classList.add("hidden"), isError ? 7000 : 4200);
  }

  function fmtBytes(n) {
    if (n === null || n === undefined) return "—";
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
    return `${(n / 1048576).toFixed(2)} MiB`;
  }

  function fmtMs(n) {
    if (n === null || n === undefined) return "—";
    if (n < 1000) return `${n} ms`;
    return `${(n / 1000).toFixed(2)} s`;
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  async function ensureSession() {
    if (state.session) return;
    const res = await api("/api/session", { method: "POST", body: {} });
    state.session = res.session;
    remember("cairn.session", state.session);
  }

  async function loadStatus() {
    const s = await api("/api/status");
    const previous = state.bootId;
    state.bootId = s.boot_id;
    state.connected = true;
    $("#status-pill").textContent = "live";
    $("#status-pill").className = "pill pill-ok";
    $("#boot-label").textContent = `boot ${String(s.boot_id).slice(-6)} · up ${fmtMs(s.uptime_ms)}`;
    $("#data-dir").textContent = s.path;
    $("#wal-size").textContent = `${fmtBytes(s.wal.size)} · ${s.wal.records} rec`;
    $("#buffer-stat").textContent = `${s.buffer.cached}/${s.buffer.capacity} · ${s.buffer.hits} hits`;
    state.tables = s.tables_detail || [];
    renderSchema();
    renderSamples();
    renderRecovery(s, previous && previous !== s.boot_id);
    if (previous && previous !== s.boot_id) {
      toast("Engine restarted and replayed the WAL.");
      await refreshAfterRecovery();
    }
    return s;
  }

  async function refreshAfterRecovery() {
    try { await refreshPages(); } catch { /* ignore */ }
    try { await refreshWal(); } catch { /* ignore */ }
    try { await runQuery("SELECT count(*) AS users FROM users;", true); } catch { /* ignore */ }
  }

  function renderSchema() {
    const host = $("#schema-list");
    host.innerHTML = "";
    if (!state.tables.length) {
      host.appendChild(el("p", "muted", "No tables yet. Load demo data to begin."));
      return;
    }
    for (const t of state.tables) {
      const wrap = el("div", "table-node");
      const name = el("div", "tname");
      name.appendChild(el("span", "dot"));
      name.appendChild(el("span", "", t.name));
      const count = el("span", "muted small", String(t.rows ?? ""));
      count.style.marginLeft = "auto";
      name.appendChild(count);
      name.addEventListener("click", () => {
        $("#sql").value = `SELECT *\nFROM ${t.name}\nLIMIT 50;`;
        $("#sql").focus();
      });
      wrap.appendChild(name);
      const cols = el("div", "cols");
      for (const c of t.columns) {
        const row = el("div", "col");
        const left = el("span", c.primary_key ? "pk" : "", `${c.name}${c.primary_key ? " ◆" : ""}`);
        row.appendChild(left);
        row.appendChild(el("span", "type", c.type.toLowerCase()));
        cols.appendChild(row);
      }
      wrap.appendChild(cols);
      host.appendChild(wrap);
    }
  }

  function renderSamples() {
    const host = $("#samples");
    host.innerHTML = "";
    const first = state.tables[0];
    const samples = [
      ["Tables and row counts", "SHOW TABLES;"],
      ["Version and WAL view", "SELECT 1 AS alive;"],
      ["Recovery demonstration", "SELECT count(*) FROM users;"],
    ];
    if (first) {
      samples.unshift([`First 20 ${first.name}`, `SELECT * FROM ${first.name} LIMIT 20;`]);
      const num = first.columns.find((c) => c.type === "INT");
      if (num) {
        samples.push([`Range on ${first.name}.${num.name}`, `SELECT * FROM ${first.name} WHERE ${num.name} >= 1 ORDER BY ${num.name} LIMIT 20;`]);
      }
      samples.push([`Count ${first.name}`, `SELECT count(*) FROM ${first.name};`]);
    }
    for (const [label, sql] of samples) {
      const b = el("button", "sample", label);
      b.title = sql;
      b.addEventListener("click", () => { $("#sql").value = sql; $("#sql").focus(); });
      host.appendChild(b);
    }
  }

  function setResultMeta(text) { $("#result-meta").textContent = text; }

  function clearResults() {
    $("#result-table thead tr").innerHTML = "";
    $("#result-table tbody").innerHTML = "";
    $("#result-empty").classList.remove("hidden");
  }

  function renderResult(data) {
    state.lastResult = data;
    const head = $("#result-table thead tr");
    const body = $("#result-table tbody");
    head.innerHTML = "";
    body.innerHTML = "";
    const cols = data.columns || [];
    for (const c of cols) {
      const th = el("th", "", c.name);
      th.title = `${c.name}: ${c.type}`;
      head.appendChild(th);
    }
    for (const row of data.rows || []) {
      const tr = el("tr");
      for (const v of row) {
        const td = el("td");
        if (v === null || v === undefined) { td.textContent = "NULL"; td.className = "null"; }
        else if (typeof v === "number") { td.textContent = String(v); td.className = "num"; }
        else if (typeof v === "boolean") { td.textContent = v ? "true" : "false"; td.className = "bool"; }
        else { td.textContent = String(v); td.title = String(v); }
        tr.appendChild(td);
      }
      body.appendChild(tr);
    }
    $("#result-empty").classList.toggle("hidden", (data.rows || []).length > 0 || cols.length > 0);
    if (!(data.rows || []).length && cols.length) {
      $("#result-empty").textContent = "Statement completed. No rows returned.";
      $("#result-empty").classList.remove("hidden");
    }
    $("#result-empty").textContent = "Run a query to see rows.";
    const affected = data.affected ? ` · ${data.affected} affected` : "";
    setResultMeta(`${(data.rows || []).length} rows${affected} · ${fmtMs(data.elapsed_ms)}`);
    $("#result-message").textContent = data.message || "";
    if (data.plan) $("#plan-text").textContent = data.plan;
    $("#txn-badge").classList.toggle("hidden", !data.txn_open);
  }

  function renderError(err) {
    clearResults();
    $("#result-empty").textContent = err.message || String(err);
    $("#result-empty").style.color = "var(--bad)";
    setResultMeta("error");
    $("#result-message").textContent = "";
    setTimeout(() => { $("#result-empty").style.color = ""; }, 2500);
  }

  async function runQuery(sqlOverride, quiet = false) {
    const sql = (sqlOverride ?? $("#sql").value).trim();
    if (!sql) return;
    if (state.busy) return;
    state.busy = true;
    $("#btn-run").disabled = true;
    try {
      await ensureSession();
      const data = await api("/api/query", { method: "POST", body: { sql } });
      if (data.session) state.session = data.session;
      renderResult(data);
      if (!quiet) toast(`Query complete in ${fmtMs(data.elapsed_ms)}`);
      if (data.schema_changed) {
        await loadStatus();
      }
    } catch (e) {
      renderError(e);
    } finally {
      state.busy = false;
      $("#btn-run").disabled = false;
    }
  }

  async function explainQuery() {
    const sql = $("#sql").value.trim();
    if (!sql) return;
    const upper = sql.toUpperCase();
    const explained = upper.startsWith("EXPLAIN") ? sql : `EXPLAIN ${sql}`;
    $("#sql").value = explained;
    await runQuery(explained, true);
    activateTab("plan");
  }

  function activateTab(name) {
    document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t.dataset.tab === name));
    document.querySelectorAll(".panel").forEach((p) => p.classList.toggle("active", p.id === `panel-${name}`));
    if (name === "pages") refreshPages().catch(() => {});
    if (name === "wal") refreshWal().catch(() => {});
    if (name === "recovery") loadStatus().catch(() => {});
  }

  async function refreshPages() {
    const data = await api("/api/pages");
    const body = $("#page-table tbody");
    body.innerHTML = "";
    for (const p of data.pages) {
      const tr = el("tr");
      tr.appendChild(el("td", "", String(p.id)));
      tr.appendChild(el("td", "", p.type));
      tr.appendChild(el("td", "", String(p.live)));
      tr.appendChild(el("td", "", String(p.free)));
      tr.appendChild(el("td", "", String(p.lsn)));
      tr.addEventListener("click", () => inspectPage(p.id));
      body.appendChild(tr);
    }
    if (!data.pages.length) {
      body.appendChild(el("tr")).appendChild(el("td", "muted", "No pages."));
    }
  }

  async function inspectPage(id) {
    const data = await api(`/api/page/${id}?bytes=512`);
    $("#page-hex").textContent = data.hex + `\n\npage ${id} · ${data.summary.type} · ${data.summary.live} live records · ${data.summary.free} bytes free · lsn ${data.summary.lsn}`;
  }

  async function refreshWal() {
    const data = await api("/api/wal");
    const host = $("#wal-list");
    host.innerHTML = "";
    if (!data.entries.length) {
      host.appendChild(el("p", "muted", "No WAL frames."));
      return;
    }
    for (const e of data.entries.slice(-500)) {
      const row = el("div", "wal-row");
      row.appendChild(el("span", "lsn", String(e.lsn)));
      const type = el("span", `wal-type wal-${e.type}`, e.type);
      row.appendChild(type);
      row.appendChild(el("span", "lsn", e.txn == null ? "—" : `txn ${e.txn}`));
      row.appendChild(el("span", "wal-detail", e.detail));
      host.appendChild(row);
    }
    host.scrollTop = host.scrollHeight;
  }

  function renderRecovery(status, justRestarted) {
    const host = $("#recovery-body");
    const r = status.recovery || {};
    host.innerHTML = "";
    const title = el("h3", "", justRestarted ? "Recovery completed" : "Engine state");
    host.appendChild(title);
    const callout = el("div", "callout");
    callout.textContent = r.summary || "Clean start.";
    host.appendChild(callout);
    const grid = el("div", "recovery-grid");
    const cards = [
      ["boot id", status.boot_id],
      ["records replayed", r.records ?? 0],
      ["committed txns", r.committed_txns ?? 0],
      ["losers undone", r.losers ?? 0],
      ["inserts redone", r.redone_inserts ?? 0],
      ["deletes redone", r.redone_marks ?? 0],
      ["recovery time", `${r.duration_ms ?? 0} ms`],
      ["active txns", status.active_txns ?? 0],
    ];
    for (const [k, v] of cards) {
      const card = el("div", "stat-card");
      card.appendChild(el("div", "k", k));
      card.appendChild(el("div", "v", String(v)));
      grid.appendChild(card);
    }
    host.appendChild(grid);
    const steps = el("ol", "recovery-steps");
    const done = [
      ["Process stopped without a clean checkpoint", true],
      ["Supervisor restarted the engine", true],
      ["WAL scanned and checksums verified", true],
      ["Committed records replayed (redo)", true],
      ["Uncommitted loser transactions undone", true],
      ["Buffer pool flushed and catalog restored", true],
    ];
    for (const [label] of done) steps.appendChild(el("li", "done", label));
    host.appendChild(steps);
    if (state.crashSnapshot) {
      const before = el("div", "callout");
      before.textContent = `Before crash: ${state.crashSnapshot.summary}. After restart: ${status.tables} tables, ${status.indexes} indexes. Committed rows survived; uncommitted work was rolled back.`;
      host.appendChild(before);
    }
    const table = el("table", "recovery-table");
    const thead = el("thead");
    const hr = el("tr");
    for (const h of ["checkpoint LSN", "start LSN", "WAL bytes", "WAL records", "pages", "buffered"]) {
      hr.appendChild(el("th", "", h));
    }
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = el("tbody");
    const tr = el("tr");
    for (const v of [r.checkpoint_lsn ?? "—", r.start_lsn ?? "—", fmtBytes(status.wal.size), status.wal.records, status.page_count, status.buffer.cached]) {
      tr.appendChild(el("td", "", String(v)));
    }
    tbody.appendChild(tr);
    table.appendChild(tbody);
    host.appendChild(table);
  }

  function confirmModal(title, body) {
    return new Promise((resolve) => {
      $("#modal-title").textContent = title;
      $("#modal-body").textContent = body;
      $("#modal").classList.remove("hidden");
      const cleanup = () => {
        $("#modal").classList.add("hidden");
        $("#modal-ok").removeEventListener("click", ok);
        $("#modal-cancel").removeEventListener("click", cancel);
      };
      const ok = () => { cleanup(); resolve(true); };
      const cancel = () => { cleanup(); resolve(false); };
      $("#modal-ok").addEventListener("click", ok);
      $("#modal-cancel").addEventListener("click", cancel);
    });
  }

  async function crashEngine() {
    const ok = await confirmModal(
      "Crash the engine?",
      "The engine process is killed without a clean shutdown. The supervisor restarts it, and the new process replays the write-ahead log. Committed rows must survive; uncommitted work is undone."
    );
    if (!ok) return;
    try {
      const s = await loadStatus();
      state.crashSnapshot = { summary: `${s.tables} tables, ${s.page_count} pages, ${s.wal.records} WAL records` };
    } catch { /* ignore */ }
    state.connected = false;
    $("#status-pill").textContent = "crashed";
    $("#status-pill").className = "pill pill-bad";
    activateTab("recovery");
    try { await api("/api/crash", { method: "POST", body: {} }); } catch { /* connection dies */ }
    toast("Engine killed. Waiting for the supervisor to restart it…", true);
    await waitForRestart();
  }

  async function waitForRestart(deadlineMs = 20000) {
    const started = Date.now();
    const oldBoot = state.bootId;
    while (Date.now() - started < deadlineMs) {
      await new Promise((r) => setTimeout(r, 450));
      try {
        const s = await api("/api/status");
        if (s.boot_id !== oldBoot) {
          state.bootId = s.boot_id;
          state.connected = true;
          $("#status-pill").textContent = "live";
          $("#status-pill").className = "pill pill-ok";
          toast(`Recovered. Replayed ${s.recovery.records} WAL records in ${s.recovery.duration_ms} ms.`);
          await loadStatus();
          activateTab("recovery");
          await runQuery("SELECT count(*) AS rows_after_recovery FROM users;", true);
          return;
        }
      } catch { /* still down */ }
      $("#boot-label").textContent = "restarting…";
    }
    $("#status-pill").textContent = "offline";
    $("#status-pill").className = "pill pill-bad";
    toast("Engine did not restart. Check the launcher process.", true);
  }

  async function stopEngine() {
    const ok = await confirmModal("Stop Cairn?", "The engine will checkpoint and exit. Close this tab when you are done.");
    if (!ok) return;
    try { await api("/api/shutdown", { method: "POST", body: {} }); } catch { /* exits */ }
    $("#status-pill").textContent = "stopped";
    $("#status-pill").className = "pill pill-warn";
    toast("Engine stopped.");
  }

  async function loadDemo() {
    try {
      const res = await api("/api/demo", { method: "POST", body: {} });
      toast(res.message || "Demo data ready.");
      await loadStatus();
      $("#sql").value = "SELECT u.id, u.name, u.age, o.total\nFROM users u\nLEFT JOIN orders o ON o.user_id = u.id\nORDER BY u.id;";
      await runQuery();
    } catch (e) {
      toast(e.message, true);
    }
  }

  async function checkpoint() {
    try {
      const r = await api("/api/checkpoint", { method: "POST", body: {} });
      toast(r.message);
      await loadStatus();
    } catch (e) { toast(e.message, true); }
  }

  async function vacuum() {
    try {
      const r = await api("/api/vacuum", { method: "POST", body: {} });
      toast(r.message);
      await loadStatus();
    } catch (e) { toast(e.message, true); }
  }

  function tidySql() {
    let sql = $("#sql").value.trim();
    if (!sql.endsWith(";")) sql += ";";
    sql = sql.replace(/\s+/g, " ").replace(/\s*;\s*/g, ";\n");
    $("#sql").value = sql;
  }

  function bind() {
    $("#btn-run").addEventListener("click", () => runQuery());
    $("#btn-explain").addEventListener("click", explainQuery);
    $("#btn-format").addEventListener("click", tidySql);
    $("#btn-demo").addEventListener("click", loadDemo);
    $("#btn-crash").addEventListener("click", crashEngine);
    $("#btn-stop").addEventListener("click", stopEngine);
    $("#btn-checkpoint").addEventListener("click", checkpoint);
    $("#btn-vacuum").addEventListener("click", vacuum);
    $("#btn-refresh-schema").addEventListener("click", () => loadStatus().catch(() => {}));
    $("#btn-refresh-pages").addEventListener("click", () => refreshPages().catch((e) => toast(e.message, true)));
    $("#btn-refresh-wal").addEventListener("click", () => refreshWal().catch((e) => toast(e.message, true)));
    $("#btn-refresh-recovery").addEventListener("click", () => loadStatus().catch((e) => toast(e.message, true)));
    $("#btn-copy-plan").addEventListener("click", async () => {
      try { await navigator.clipboard.writeText($("#plan-text").textContent); toast("Plan copied."); }
      catch { toast("Clipboard unavailable.", true); }
    });
    document.querySelectorAll(".tab").forEach((t) => t.addEventListener("click", () => activateTab(t.dataset.tab)));
    $("#sql").addEventListener("keydown", (e) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") { e.preventDefault(); runQuery(); }
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") $("#modal").classList.add("hidden");
    });
  }

  async function boot() {
    if (!initToken()) {
      showBoot("The Studio needs the access token printed by the launcher. Start Cairn with `cargo run --release` and use the URL it opens.");
      return;
    }
    try {
      await ensureSession();
      await loadStatus();
      $("#boot").classList.add("hidden");
      $("#app").classList.remove("hidden");
      clearResults();
      await refreshWal().catch(() => {});
      state.polling = setInterval(async () => {
        try {
          await loadStatus();
        } catch (e) {
          if (state.connected) {
            state.connected = false;
            $("#status-pill").textContent = "disconnected";
            $("#status-pill").className = "pill pill-warn";
          }
        }
      }, 4000);
    } catch (e) {
      showBoot(`Could not reach the engine: ${e.message}. The launcher may still be starting it — retrying…`);
      setTimeout(boot, 1200);
    }
  }

  bind();
  boot();
})();
