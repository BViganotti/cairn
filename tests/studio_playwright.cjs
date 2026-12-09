#!/usr/bin/env node
/*
 * Studio end-to-end test: query, demo data, kill the engine, wait for the
 * supervisor to restart it, and verify that WAL replay preserved committed rows.
 *
 * Requires Playwright. The repository intentionally has no Node dependencies;
 * run with a locally installed Playwright, for example:
 *
 *   NODE_PATH="$HOME/.npm/_npx/<hash>/node_modules" node tests/studio_playwright.cjs
 *
 * If Playwright is not available the script exits 77 (skipped) and the Rust
 * HTTP tests still cover the same API flow headlessly.
 */
"use strict";

const assert = require("assert");
const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

function loadPlaywright() {
  try {
    return require("playwright");
  } catch (e) {
    console.error("SKIP: playwright module not found; set NODE_PATH to a Playwright install.");
    process.exit(77);
  }
}

const { chromium } = loadPlaywright();
const bin = process.env.CAIRN_BIN || path.resolve(__dirname, "..", "target", "debug", "cairn");
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "cairn-studio-e2e-"));

function startServer() {
  return new Promise((resolve, reject) => {
    const child = spawn(bin, ["--db", tmp, "--no-open"], { stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    const timer = setTimeout(() => reject(new Error(`server did not start:\n${out}`)), 30000);
    const onData = (buf) => {
      out += buf.toString();
      const m = out.match(/http:\/\/127\.0\.0\.1:(\d+)\/\?token=([0-9a-f]+)/);
      if (m) {
        clearTimeout(timer);
        resolve({ child, port: Number(m[1]), token: m[2] });
      }
    };
    child.stdout.on("data", onData);
    child.stderr.on("data", onData);
    child.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`server exited early (${code}):\n${out}`));
    });
  });
}

async function api(port, token, pathname, body) {
  const res = await fetch(`http://127.0.0.1:${port}${pathname}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { "X-Cairn-Token": token, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return res.json();
}

(async () => {
  let child;
  let browser;
  let port = null;
  let token = null;
  try {
    const server = await startServer();
    child = server.child;
    port = server.port;
    token = server.token;

    browser = await chromium.launch({ headless: true });
    const page = await browser.newPage({ viewport: { width: 1440, height: 950 } });
    page.on("console", (msg) => {
      if (msg.type() === "error") console.error("PAGE ERROR:", msg.text());
    });

    await page.goto(`http://127.0.0.1:${port}/?token=${token}`);
    await page.waitForSelector("#app:not(.hidden)", { timeout: 15000 });
    await page.waitForFunction(() => document.querySelector("#status-pill").textContent === "live");

    // Demo schema and rows.
    await page.click("#btn-demo");
    await page.waitForFunction(
      () => document.querySelectorAll("#result-table tbody tr").length >= 5,
      { timeout: 20000 }
    );
    const firstCells = await page.$$eval("#result-table tbody tr td", (tds) =>
      tds.slice(0, 20).map((td) => td.textContent)
    );
    assert(firstCells.some((t) => t === "user-one"), "demo rows should be visible");

    const before = await api(port, token, "/api/status");
    assert.strictEqual(before.tables, 2);
    const bootBefore = before.boot_id;
    const usersBefore = before.tables_detail.find((t) => t.name === "users").rows;
    assert.strictEqual(usersBefore, 5);

    // Open the WAL and page inspectors.
    await page.click('.tab[data-tab="wal"]');
    await page.waitForFunction(() => document.querySelectorAll(".wal-row").length > 4, { timeout: 10000 });
    await page.click('.tab[data-tab="pages"]');
    await page.waitForFunction(() => document.querySelectorAll("#page-table tbody tr").length > 3, { timeout: 10000 });
    await page.click("#page-table tbody tr");
    await page.waitForFunction(() => document.querySelector("#page-hex").textContent.includes("page "), { timeout: 10000 });

    // Crash the engine and wait for the supervisor to replay the WAL.
    page.on("response", async (res) => {
      if (res.url().includes("/api/crash")) {
        console.log("crash response", res.status());
      }
    });
    await page.click("#btn-crash");
    await page.waitForSelector("#modal:not(.hidden)");
    await page.click("#modal-ok");
    let after = null;
    const deadline = Date.now() + 30000;
    while (Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 400));
      try {
        const s = await api(port, token, "/api/status");
        if (s.boot_id !== bootBefore) { after = s; break; }
      } catch (e) { /* engine down */ }
    }
    assert(after, "engine did not restart after crash");
    await page.waitForFunction(() => {
      const pill = document.querySelector("#status-pill");
      return pill && pill.textContent === "live";
    }, { timeout: 30000 });
    await page.waitForFunction(
      () => document.querySelector("#recovery-body").textContent.includes("replayed"),
      { timeout: 30000 }
    );
    assert.notStrictEqual(after.boot_id, bootBefore, "boot id must change after crash");
    assert.strictEqual(after.recovery.recovered, true, "recovery report must be marked recovered");
    assert(after.recovery.records > 0, "WAL records should be replayed");
    assert.strictEqual(
      after.tables_detail.find((t) => t.name === "users").rows,
      usersBefore,
      "committed rows must survive the crash"
    );

    const count = await api(port, token, "/api/query", { sql: "SELECT count(*) AS n FROM users" });
    assert.strictEqual(count.rows[0][0], 5, "query after recovery must return committed rows");
    await page.screenshot({ path: path.join(tmp, "studio.png"), fullPage: true });

    console.log(
      `studio: PASS boot ${bootBefore.slice(0, 8)} -> ${after.boot_id.slice(0, 8)}, ` +
        `replayed ${after.recovery.records} records, users=${count.rows[0][0]}`
    );
  } finally {
    if (browser) await browser.close().catch(() => {});
    // Ask the engine to exit cleanly so the supervisor also exits.
    if (port && token) {
      try {
        await fetch(`http://127.0.0.1:${port}/api/shutdown`, {
          method: "POST",
          headers: { "X-Cairn-Token": token, "Content-Type": "application/json" },
          body: "{}",
        });
      } catch { /* already down */ }
      await new Promise((r) => setTimeout(r, 600));
    }
    if (child) {
      child.kill("SIGKILL");
      await new Promise((r) => setTimeout(r, 200));
    }
    fs.rmSync(tmp, { recursive: true, force: true });
  }
})().catch((e) => {
  console.error("studio: FAIL", e);
  process.exit(1);
});
