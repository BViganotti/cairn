//! Embedded HTTP/JSON server for the Studio and headless clients.

use crate::http::{read_request, write_response, HttpError, Request};
use crate::json::{parse_bytes, Json};
use crate::session::{random_token, token_eq, SessionStore};
use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::{DataType, Value};
use cairn_txn::DbConfig;
use cairn_wal::Record;
use std::net::{TcpListener, TcpStream};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_CONNECTIONS: usize = 64;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub db: DbConfig,
    pub max_rows: usize,
    pub port: u16,
    pub pg_port: Option<u16>,
    pub token: Option<String>,
    pub allow_crash: bool,
}

impl ServerConfig {
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        ServerConfig {
            db: DbConfig {
                dir: dir.into(),
                buffer_pages: 1024,
                wal_sync: true,
            },
            max_rows: 1_000_000,
            port: 0,
            pg_port: None,
            token: None,
            allow_crash: false,
        }
    }
}

pub struct RunningServer {
    pub port: u16,
    pub pg_port: Option<u16>,
    pub token: String,
    shutdown: Arc<AtomicBool>,
    http_thread: Option<JoinHandle<()>>,
    pg_thread: Option<JoinHandle<()>>,
    started: Instant,
}

impl RunningServer {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port, self.token)
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(t) = self.http_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.pg_thread.take() {
            let _ = t.join();
        }
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

struct Shared {
    engine: Arc<Mutex<Engine>>,
    sessions: Arc<Mutex<SessionStore>>,
    token: String,
    started: Instant,
    allow_crash: bool,
}

struct HttpReply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    crash_after: bool,
    shutdown_after: bool,
}

impl HttpReply {
    fn json(status: u16, value: Json) -> Self {
        HttpReply {
            status,
            content_type: "application/json; charset=utf-8",
            body: value.encode().into_bytes(),
            crash_after: false,
            shutdown_after: false,
        }
    }
    fn text(status: u16, body: impl Into<String>) -> Self {
        HttpReply {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.into().into_bytes(),
            crash_after: false,
            shutdown_after: false,
        }
    }
    fn static_file(content_type: &'static str, body: &'static str) -> Self {
        HttpReply {
            status: 200,
            content_type,
            body: body.as_bytes().to_vec(),
            crash_after: false,
            shutdown_after: false,
        }
    }
}

pub fn start(config: ServerConfig) -> Result<RunningServer> {
    let engine = Engine::open(EngineConfig {
        db: config.db,
        max_rows: config.max_rows,
    })?;
    let started = Instant::now();
    let token = config.token.unwrap_or_else(random_token);
    let http_listener = TcpListener::bind(("127.0.0.1", config.port))
        .map_err(|e| Error::invalid(format!("cannot bind HTTP port: {e}")))?;
    let port = http_listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(config.port);
    http_listener.set_nonblocking(true)?;

    let (pg_listener, pg_port) = if let Some(p) = config.pg_port {
        let l = TcpListener::bind(("127.0.0.1", p))
            .map_err(|e| Error::invalid(format!("cannot bind pgwire port: {e}")))?;
        let actual = l.local_addr().map(|a| a.port()).unwrap_or(p);
        l.set_nonblocking(true)?;
        (Some(l), Some(actual))
    } else {
        (None, None)
    };

    let shared = Arc::new(Shared {
        engine: Arc::new(Mutex::new(engine)),
        sessions: Arc::new(Mutex::new(SessionStore::new())),
        token,
        started,
        allow_crash: config.allow_crash,
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));

    let http_shared = shared.clone();
    let http_shutdown = shutdown.clone();
    let http_active = active.clone();
    let http_thread = thread::Builder::new()
        .name("cairn-http".into())
        .spawn(move || {
            serve_http(http_listener, http_shared, http_shutdown, http_active);
        })
        .map_err(|e| Error::Io(e.to_string()))?;

    let pg_thread = if let Some(listener) = pg_listener {
        let pg_shared = shared.clone();
        let pg_shutdown = shutdown.clone();
        Some(
            thread::Builder::new()
                .name("cairn-pgwire".into())
                .spawn(move || {
                    crate::pgwire::serve(listener, pg_shared.engine.clone(), pg_shutdown);
                })
                .map_err(|e| Error::Io(e.to_string()))?,
        )
    } else {
        None
    };

    Ok(RunningServer {
        port,
        pg_port,
        token: shared.token.clone(),
        shutdown,
        http_thread: Some(http_thread),
        pg_thread,
        started,
    })
}

fn serve_http(
    listener: TcpListener,
    shared: Arc<Shared>,
    shutdown: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    let mut s = stream;
                    let body = b"busy";
                    write_response(&mut s, 503, "text/plain", body, &[]);
                    continue;
                }
                active.fetch_add(1, Ordering::SeqCst);
                let shared = shared.clone();
                let active = active.clone();
                thread::spawn(move || {
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        handle_connection(stream, shared);
                    }));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(8));
            }
            Err(_) => break,
        }
    }
}

fn handle_connection(mut stream: TcpStream, shared: Arc<Shared>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    let req = match read_request(&stream) {
        Ok(r) => r,
        Err(e) => {
            write_response(
                &mut stream,
                e.status,
                "text/plain; charset=utf-8",
                e.message.as_bytes(),
                &[],
            );
            return;
        }
    };
    let reply = match std::panic::catch_unwind(AssertUnwindSafe(|| route(&req, &shared))) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => HttpReply::json(
            e.status,
            Json::object(vec![
                ("ok", Json::Bool(false)),
                ("error", Json::str(e.message)),
            ]),
        ),
        Err(_) => HttpReply::json(
            500,
            Json::object(vec![
                ("ok", Json::Bool(false)),
                ("error", Json::str("internal server error")),
            ]),
        ),
    };
    write_response(
        &mut stream,
        reply.status,
        reply.content_type,
        &reply.body,
        if reply.status == 401 {
            &[("WWW-Authenticate", "Bearer")]
        } else {
            &[]
        },
    );
    let _ = stream.flush();
    if reply.crash_after {
        thread::sleep(Duration::from_millis(30));
        std::process::abort();
    }
    if reply.shutdown_after {
        thread::sleep(Duration::from_millis(30));
        std::process::exit(0);
    }
}

use std::io::Write;

fn route(req: &Request, shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    if req.path == "/" || req.path == "/index.html" {
        return Ok(HttpReply::static_file(
            "text/html; charset=utf-8",
            cairn_studio::index_html(),
        ));
    }
    if req.path == "/app.css" {
        return Ok(HttpReply::static_file(
            "text/css; charset=utf-8",
            cairn_studio::app_css(),
        ));
    }
    if req.path == "/app.js" {
        return Ok(HttpReply::static_file(
            "application/javascript; charset=utf-8",
            cairn_studio::app_js(),
        ));
    }
    if !req.path.starts_with("/api/") {
        return Ok(HttpReply::text(404, "not found"));
    }
    let supplied = req
        .header("x-cairn-token")
        .map(|s| s.to_string())
        .or_else(|| req.query_param("token").map(|s| s.to_string()))
        .or_else(|| {
            req.header("authorization")
                .and_then(|a| a.strip_prefix("Bearer "))
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    if !token_eq(&supplied, &shared.token) {
        return Ok(HttpReply::json(
            401,
            Json::object(vec![
                ("ok", Json::Bool(false)),
                ("error", Json::str("invalid or missing access token")),
            ]),
        ));
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/health") => Ok(HttpReply::json(
            200,
            Json::object(vec![
                ("ok", Json::Bool(true)),
                ("service", Json::str("cairn")),
                ("version", Json::str(cairn_studio::VERSION)),
            ]),
        )),
        ("GET", "/api/status") => status_reply(shared),
        ("GET", "/api/schema") => schema_reply(shared),
        ("GET", "/api/pages") => pages_reply(shared),
        ("GET", "/api/wal") => wal_reply(shared),
        ("POST", "/api/session") => {
            let (id, _) = lock(&shared.sessions).create();
            Ok(HttpReply::json(
                200,
                Json::object(vec![("ok", Json::Bool(true)), ("session", Json::str(id))]),
            ))
        }
        ("POST", "/api/query") => query_reply(req, shared),
        ("POST", "/api/checkpoint") => {
            let mut engine = lock(&shared.engine);
            match engine.db_mut().checkpoint() {
                Ok(info) => Ok(HttpReply::json(
                    200,
                    Json::object(vec![
                        ("ok", Json::Bool(true)),
                        (
                            "message",
                            Json::str(format!(
                                "checkpoint lsn={} tables={} wal={} bytes",
                                info.lsn, info.tables, info.wal_bytes
                            )),
                        ),
                    ]),
                )),
                Err(e) => Ok(error_reply(e)),
            }
        }
        ("POST", "/api/vacuum") => {
            let mut engine = lock(&shared.engine);
            match engine.db_mut().vacuum(None) {
                Ok(stats) => Ok(HttpReply::json(
                    200,
                    Json::object(vec![
                        ("ok", Json::Bool(true)),
                        (
                            "message",
                            Json::str(format!(
                                "vacuum removed {} versions, compacted {} pages, reclaimed {} bytes",
                                stats.removed, stats.pages_compacted, stats.bytes_reclaimed
                            )),
                        ),
                    ]),
                )),
                Err(e) => Ok(error_reply(e)),
            }
        }
        ("POST", "/api/demo") => demo_reply(shared),
        ("POST", "/api/crash") => {
            if !shared.allow_crash {
                return Ok(HttpReply::json(
                    400,
                    Json::object(vec![
                        ("ok", Json::Bool(false)),
                        (
                            "error",
                            Json::str("crash endpoint disabled (start with --allow-crash)"),
                        ),
                    ]),
                ));
            }
            let mut reply = HttpReply::json(
                200,
                Json::object(vec![
                    ("ok", Json::Bool(true)),
                    (
                        "message",
                        Json::str("engine is being killed; supervisor will restart it"),
                    ),
                ]),
            );
            reply.crash_after = true;
            Ok(reply)
        }
        ("POST", "/api/shutdown") => {
            let _ = lock(&shared.engine).db_mut().close();
            let mut reply = HttpReply::json(
                200,
                Json::object(vec![
                    ("ok", Json::Bool(true)),
                    ("message", Json::str("shutting down")),
                ]),
            );
            reply.shutdown_after = true;
            Ok(reply)
        }
        ("GET", path) if path.starts_with("/api/page/") => page_reply(req, shared),
        _ => Ok(HttpReply::text(404, "not found")),
    }
}

fn lock<T>(m: &Arc<Mutex<T>>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn error_reply(e: Error) -> HttpReply {
    HttpReply::json(
        400,
        Json::object(vec![
            ("ok", Json::Bool(false)),
            ("error", Json::str(e.to_string())),
        ]),
    )
}

fn value_json(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Int(n) => Json::Int(*n),
        Value::Float(f) => Json::Float(*f),
        Value::Bool(b) => Json::Bool(*b),
        Value::Text(s) => Json::Str(s.clone()),
    }
}

fn type_name(t: DataType) -> &'static str {
    t.name()
}

fn query_reply(req: &Request, shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let body = parse_bytes(&req.body).map_err(|e| HttpError::new(400, e.to_string()))?;
    let sql = body
        .get("sql")
        .and_then(|v| v.as_str())
        .ok_or_else(|| HttpError::new(400, "missing sql"))?;
    if sql.len() > 256 * 1024 {
        return Err(HttpError::new(413, "SQL statement too large"));
    }
    let trimmed = sql.trim_start().to_ascii_uppercase();
    let schema_changed = trimmed.starts_with("CREATE")
        || trimmed.starts_with("DROP")
        || trimmed.starts_with("ALTER");
    let session_id = req.header("x-session").map(|s| s.to_string()).or_else(|| {
        body.get("session")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    });
    let (id, mut session) = lock(&shared.sessions).take(session_id.as_deref());
    let result = {
        let mut engine = lock(&shared.engine);
        engine.execute(sql, &mut session)
    };
    let txn_open = session.txn.is_some();
    let boot_id = lock(&shared.engine).boot_id();
    lock(&shared.sessions).put(id.clone(), session);
    match result {
        Ok(r) => {
            let columns: Vec<Json> = r
                .columns
                .iter()
                .map(|c| {
                    Json::object(vec![
                        ("name", Json::str(c.name.clone())),
                        ("type", Json::str(type_name(c.ty))),
                    ])
                })
                .collect();
            let rows: Vec<Json> = r
                .rows
                .iter()
                .map(|row| Json::Array(row.iter().map(value_json).collect()))
                .collect();
            Ok(HttpReply::json(
                200,
                Json::object(vec![
                    ("ok", Json::Bool(true)),
                    ("session", Json::str(id)),
                    ("columns", Json::Array(columns)),
                    ("rows", Json::Array(rows)),
                    ("affected", Json::Int(r.affected as i64)),
                    ("message", Json::str(r.message.clone())),
                    ("plan", r.plan.clone().map(Json::Str).unwrap_or(Json::Null)),
                    ("elapsed_ms", Json::Int(r.elapsed_ms as i64)),
                    ("txn_open", Json::Bool(txn_open)),
                    ("schema_changed", Json::Bool(schema_changed)),
                    ("boot_id", Json::str(format!("{boot_id:016x}"))),
                ]),
            ))
        }
        Err(e) => Ok(HttpReply::json(
            400,
            Json::object(vec![
                ("ok", Json::Bool(false)),
                ("error", Json::str(e.to_string())),
                ("session", Json::str(id)),
                ("txn_open", Json::Bool(txn_open)),
                ("boot_id", Json::str(format!("{boot_id:016x}"))),
            ]),
        )),
    }
}

fn status_reply(shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let mut engine = lock(&shared.engine);
    let db_stats = engine.db_stats();
    let recovery = engine.recovery_report().clone();
    let uptime = shared.started.elapsed().as_millis() as i64;
    let index_stats = engine.index_stats();
    let catalog = engine.catalog();
    let stats_map = engine.stats_map().clone();
    let tables: Vec<Json> = catalog
        .tables
        .iter()
        .map(|t| {
            let rows = stats_map.get(&t.id).map(|s| s.rows as i64).unwrap_or(0);
            let columns: Vec<Json> = t
                .schema
                .columns
                .iter()
                .map(|c| {
                    Json::object(vec![
                        ("name", Json::str(c.name.clone())),
                        ("type", Json::str(type_name(c.ty))),
                        ("nullable", Json::Bool(c.nullable)),
                        ("primary_key", Json::Bool(c.primary_key)),
                    ])
                })
                .collect();
            let indexes: Vec<Json> = t
                .indexes
                .iter()
                .map(|i| {
                    Json::object(vec![
                        ("name", Json::str(i.name.clone())),
                        ("column", Json::Int(i.column as i64)),
                        ("unique", Json::Bool(i.unique)),
                    ])
                })
                .collect();
            Json::object(vec![
                ("name", Json::str(t.name.clone())),
                ("rows", Json::Int(rows)),
                ("columns", Json::Array(columns)),
                ("indexes", Json::Array(indexes)),
            ])
        })
        .collect();
    let indexes: Vec<Json> = index_stats
        .iter()
        .map(|i| {
            Json::object(vec![
                ("table", Json::str(i.table.clone())),
                ("name", Json::str(i.index.clone())),
                ("entries", Json::Int(i.entries as i64)),
                ("height", Json::Int(i.height as i64)),
                ("pages", Json::Int(i.pages as i64)),
            ])
        })
        .collect();
    let recovery_json = Json::object(vec![
        ("recovered", Json::Bool(recovery.recovered)),
        ("records", Json::Int(recovery.records as i64)),
        ("redone_inserts", Json::Int(recovery.redone_inserts as i64)),
        ("redone_marks", Json::Int(recovery.redone_marks as i64)),
        ("undone_inserts", Json::Int(recovery.undone_inserts as i64)),
        ("undone_marks", Json::Int(recovery.undone_marks as i64)),
        ("committed_txns", Json::Int(recovery.committed_txns as i64)),
        ("losers", Json::Int(recovery.losers as i64)),
        ("start_lsn", Json::Int(recovery.start_lsn as i64)),
        (
            "checkpoint_lsn",
            recovery
                .checkpoint_lsn
                .map(|v| Json::Int(v as i64))
                .unwrap_or(Json::Null),
        ),
        ("duration_ms", Json::Int(recovery.duration_ms as i64)),
        ("summary", Json::str(recovery.summary())),
        ("max_txn", Json::Int(recovery.max_txn as i64)),
    ]);
    let body = Json::object(vec![
        ("ok", Json::Bool(true)),
        ("service", Json::str("cairn")),
        ("version", Json::str(cairn_studio::VERSION)),
        ("boot_id", Json::str(format!("{:016x}", db_stats.boot_id))),
        ("uptime_ms", Json::Int(uptime)),
        (
            "path",
            Json::str(db_stats.path.to_string_lossy().to_string()),
        ),
        ("page_count", Json::Int(db_stats.page_count as i64)),
        ("active_txns", Json::Int(db_stats.active_txns as i64)),
        ("tables", Json::Int(db_stats.tables as i64)),
        ("indexes", Json::Int(db_stats.indexes as i64)),
        ("tables_detail", Json::Array(tables)),
        ("index_stats", Json::Array(indexes)),
        ("recovery", recovery_json),
        (
            "buffer",
            Json::object(vec![
                ("hits", Json::Int(db_stats.buffer.hits as i64)),
                ("misses", Json::Int(db_stats.buffer.misses as i64)),
                ("evictions", Json::Int(db_stats.buffer.evictions as i64)),
                ("writes", Json::Int(db_stats.buffer.writes as i64)),
                ("cached", Json::Int(db_stats.buffer.cached as i64)),
                ("capacity", Json::Int(db_stats.buffer.capacity as i64)),
            ]),
        ),
        (
            "wal",
            Json::object(vec![
                ("size", Json::Int(db_stats.wal.size as i64)),
                ("records", Json::Int(db_stats.wal.records as i64)),
                ("synced_lsn", Json::Int(db_stats.wal.synced_lsn as i64)),
                ("last_lsn", Json::Int(db_stats.wal.last_lsn as i64)),
                ("compactions", Json::Int(db_stats.wal.compactions as i64)),
            ]),
        ),
        (
            "counters",
            Json::object(vec![
                ("commits", Json::Int(db_stats.counters.commits as i64)),
                ("aborts", Json::Int(db_stats.counters.aborts as i64)),
                ("conflicts", Json::Int(db_stats.counters.conflicts as i64)),
                ("inserts", Json::Int(db_stats.counters.inserts as i64)),
                ("updates", Json::Int(db_stats.counters.updates as i64)),
                ("deletes", Json::Int(db_stats.counters.deletes as i64)),
                ("scans", Json::Int(db_stats.counters.scans as i64)),
            ]),
        ),
    ]);
    Ok(HttpReply::json(200, body))
}

fn schema_reply(shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let engine = lock(&shared.engine);
    let mut tables = Vec::new();
    for t in &engine.catalog().tables {
        let columns: Vec<Json> = t
            .schema
            .columns
            .iter()
            .map(|c| {
                Json::object(vec![
                    ("name", Json::str(c.name.clone())),
                    ("type", Json::str(type_name(c.ty))),
                    ("nullable", Json::Bool(c.nullable)),
                    ("primary_key", Json::Bool(c.primary_key)),
                ])
            })
            .collect();
        let indexes: Vec<Json> = t
            .indexes
            .iter()
            .map(|i| {
                Json::object(vec![
                    ("name", Json::str(i.name.clone())),
                    ("column", Json::Int(i.column as i64)),
                    ("unique", Json::Bool(i.unique)),
                ])
            })
            .collect();
        tables.push(Json::object(vec![
            ("name", Json::str(t.name.clone())),
            ("columns", Json::Array(columns)),
            ("indexes", Json::Array(indexes)),
        ]));
    }
    Ok(HttpReply::json(
        200,
        Json::object(vec![
            ("ok", Json::Bool(true)),
            ("tables", Json::Array(tables)),
        ]),
    ))
}

fn pages_reply(shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let mut engine = lock(&shared.engine);
    let summaries = engine
        .page_summaries()
        .map_err(|e| HttpError::new(500, e.to_string()))?;
    let pages: Vec<Json> = summaries
        .iter()
        .map(|p| {
            Json::object(vec![
                ("id", Json::Int(p.id as i64)),
                ("type", Json::str(p.type_name())),
                ("lsn", Json::Int(p.lsn as i64)),
                ("slots", Json::Int(p.slot_count as i64)),
                ("live", Json::Int(p.live_records as i64)),
                ("free", Json::Int(p.free_space as i64)),
                ("used", Json::Int(p.used_bytes as i64)),
                ("next_page", Json::Int(p.next_page as i64)),
            ])
        })
        .collect();
    Ok(HttpReply::json(
        200,
        Json::object(vec![
            ("ok", Json::Bool(true)),
            ("pages", Json::Array(pages)),
        ]),
    ))
}

fn page_reply(req: &Request, shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let id_text = req.path.trim_start_matches("/api/page/").to_string();
    let id: u64 = id_text
        .parse()
        .map_err(|_| HttpError::new(400, "invalid page id"))?;
    let bytes = req
        .query_param("bytes")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(256)
        .clamp(1, 4096);
    let mut engine = lock(&shared.engine);
    let summaries = engine
        .page_summaries()
        .map_err(|e| HttpError::new(500, e.to_string()))?;
    let summary = summaries
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| HttpError::new(404, "page not found"))?;
    let hex = engine
        .page_hex(id, bytes)
        .map_err(|e| HttpError::new(500, e.to_string()))?;
    Ok(HttpReply::json(
        200,
        Json::object(vec![
            ("ok", Json::Bool(true)),
            ("hex", Json::str(hex)),
            (
                "summary",
                Json::object(vec![
                    ("id", Json::Int(summary.id as i64)),
                    ("type", Json::str(summary.type_name())),
                    ("lsn", Json::Int(summary.lsn as i64)),
                    ("slots", Json::Int(summary.slot_count as i64)),
                    ("live", Json::Int(summary.live_records as i64)),
                    ("free", Json::Int(summary.free_space as i64)),
                    ("used", Json::Int(summary.used_bytes as i64)),
                    ("next_page", Json::Int(summary.next_page as i64)),
                ]),
            ),
        ]),
    ))
}

fn wal_reply(shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let engine = lock(&shared.engine);
    let entries = engine
        .wal_entries()
        .map_err(|e| HttpError::new(500, e.to_string()))?;
    let total = entries.len();
    let start = total.saturating_sub(5000);
    let mut out = Vec::new();
    for e in &entries[start..] {
        let (txn, detail) = match &e.record {
            Record::Begin { txn } => (Some(*txn), "transaction begin".to_string()),
            Record::Commit { txn } => (Some(*txn), "transaction commit (fsynced)".to_string()),
            Record::Abort { txn } => (Some(*txn), "transaction abort".to_string()),
            Record::Catalog { txn, image } => {
                (Some(*txn), format!("catalog image {} bytes", image.len()))
            }
            Record::Insert { txn, table, tuple } => (
                Some(*txn),
                format!("table {table} tuple {} bytes", tuple.len()),
            ),
            Record::Mark {
                txn,
                table,
                row_id,
                xmin,
                xmax,
            } => (
                Some(*txn),
                format!("table {table} row {row_id} xmin {xmin} xmax {xmax}"),
            ),
            Record::Checkpoint { catalog, active } => (
                None,
                format!(
                    "checkpoint catalog={} bytes active={}",
                    catalog.len(),
                    active.len()
                ),
            ),
        };
        out.push(Json::object(vec![
            ("lsn", Json::Int(e.lsn as i64)),
            ("type", Json::str(e.record.type_name())),
            ("frame_len", Json::Int(e.frame_len as i64)),
            (
                "txn",
                txn.map(|t| Json::Int(t as i64)).unwrap_or(Json::Null),
            ),
            ("detail", Json::str(detail)),
        ]));
    }
    Ok(HttpReply::json(
        200,
        Json::object(vec![
            ("ok", Json::Bool(true)),
            ("total", Json::Int(total as i64)),
            ("truncated", Json::Bool(total > out.len())),
            ("entries", Json::Array(out)),
        ]),
    ))
}

fn demo_reply(shared: &Shared) -> std::result::Result<HttpReply, HttpError> {
    let mut engine = lock(&shared.engine);
    if engine.catalog().table_by_name("users").is_some() {
        return Ok(HttpReply::json(
            200,
            Json::object(vec![
                ("ok", Json::Bool(true)),
                ("message", Json::str("demo data already present")),
            ]),
        ));
    }
    let mut session = Session::new(0);
    let statements = [
        "CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, email TEXT, age INT)",
        "CREATE UNIQUE INDEX users_email ON users (email)",
        "CREATE INDEX users_age ON users (age)",
        "CREATE TABLE orders (id INT PRIMARY KEY, user_id INT NOT NULL, total FLOAT, status TEXT)",
        "CREATE INDEX orders_user ON orders (user_id)",
        "INSERT INTO users (id, name, email, age) VALUES \
            (1, 'user-one', 'user.one@example.com', 34), \
            (2, 'user-two', 'user.two@example.com', 41), \
            (3, 'user-three', 'user.three@example.com', 27), \
            (4, 'user-four', 'user.four@example.com', 52), \
            (5, 'user-five', 'user.five@example.com', 19)",
        "INSERT INTO orders (id, user_id, total, status) VALUES \
            (1, 1, 42.50, 'paid'), (2, 1, 12.00, 'pending'), \
            (3, 2, 99.99, 'paid'), (4, 3, 7.25, 'refunded'), \
            (5, 4, 310.00, 'paid'), (6, 5, 18.75, 'pending')",
    ];
    for sql in statements {
        if let Err(e) = engine.execute(sql, &mut session) {
            return Ok(error_reply(e));
        }
    }
    let _ = engine.refresh_stats();
    Ok(HttpReply::json(
        200,
        Json::object(vec![
            ("ok", Json::Bool(true)),
            ("message", Json::str("demo schema and rows created")),
        ]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_defaults() {
        let c = ServerConfig::new("./x");
        assert_eq!(c.port, 0);
        assert!(c.token.is_none());
    }
}
