//! Cairn launcher, supervisor, headless server, recovery tool, benchmark, and
//! crash-test worker. The default command opens the Studio.

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_server::{random_token, ServerConfig};
use cairn_txn::DbConfig;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Args {
    command: String,
    values: BTreeMap<String, String>,
    flags: BTreeMap<String, bool>,
}

impl Args {
    fn parse() -> Self {
        let mut values = BTreeMap::new();
        let mut flags = BTreeMap::new();
        let mut command = "studio".to_string();
        let mut it = std::env::args().skip(1).peekable();
        let mut saw_command = false;
        while let Some(arg) = it.next() {
            if let Some(rest) = arg.strip_prefix("--") {
                let (key, inline) = match rest.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (rest.to_string(), None),
                };
                match inline {
                    Some(v) => {
                        values.insert(key, v);
                    }
                    None => {
                        let looks_bool = matches!(
                            key.as_str(),
                            "no-open" | "allow-crash" | "help" | "reset" | "quiet"
                        );
                        if looks_bool {
                            flags.insert(key, true);
                        } else if let Some(v) = it.next() {
                            values.insert(key, v);
                        } else {
                            flags.insert(key, true);
                        }
                    }
                }
            } else if !saw_command {
                command = arg;
                saw_command = true;
            }
        }
        Args {
            command,
            values,
            flags,
        }
    }

    fn value(&self, key: &str, default: &str) -> String {
        self.values
            .get(key)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }

    fn flag(&self, key: &str) -> bool {
        self.flags.get(key).copied().unwrap_or(false)
    }

    fn usize_value(&self, key: &str, default: usize) -> usize {
        self.values
            .get(key)
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    }

    fn u16_value(&self, key: &str, default: u16) -> u16 {
        self.values
            .get(key)
            .and_then(|s| s.parse().ok())
            .unwrap_or(default)
    }
}

fn main() {
    let args = Args::parse();
    if args.flag("help") {
        print_help();
        return;
    }
    let code = match args.command.as_str() {
        "studio" | "launch" => launch_studio(&args),
        "serve" => serve(&args),
        "recover" => recover(&args),
        "checkpoint" => checkpoint(&args),
        "bench" | "benchmark" => bench(&args),
        "worker" => worker(&args),
        "fuzz" => fuzz(&args),
        "version" => {
            println!("cairn {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "help" | "--help" => {
            print_help();
            0
        }
        other => {
            eprintln!("unknown command '{other}'. Try `cairn help`.");
            2
        }
    };
    std::process::exit(code);
}

fn print_help() {
    println!(
        "cairn {} — local relational workbench\n\n\
         Usage:\n  cairn [--db DIR] [--port N] [--no-open]     start Studio (default)\n\
         \n  cairn serve --db DIR [--port N] [--pg-port N] [--no-open] [--allow-crash]\n\
         \n  cairn recover --db DIR                     open and replay WAL, then checkpoint\n\
         \n  cairn checkpoint --db DIR                  flush pages and write a checkpoint\n\
         \n  cairn bench --rows N --dir DIR             run the insert/query benchmark\n\
         \n  cairn worker --db DIR --count N            crash-test write worker\n\
         \n  cairn fuzz                                 run malformed-input safety loops\n\
         \n  cairn version | help\n",
        env!("CARGO_PKG_VERSION")
    );
}

fn db_config(dir: &str, sync: bool) -> DbConfig {
    DbConfig {
        dir: PathBuf::from(dir),
        buffer_pages: 1024,
        wal_sync: sync,
    }
}

fn engine_config(dir: &str, sync: bool) -> EngineConfig {
    EngineConfig {
        db: db_config(dir, sync),
        max_rows: 1_000_000,
    }
}

fn launch_studio(args: &Args) -> i32 {
    let dir = args.value("db", "cairn-data");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("cannot create data directory '{dir}': {e}");
        return 1;
    }
    let port = match free_port() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot find a local port: {e}");
            return 1;
        }
    };
    let token = random_token();
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot locate cairn executable: {e}");
            return 1;
        }
    };
    let log_path = PathBuf::from(&dir).join("cairn.log");
    let open_browser = !args.flag("no-open");
    let mut crashes = 0u32;
    loop {
        let log = OpenOptions::new().create(true).append(true).open(&log_path);
        let mut cmd = Command::new(&exe);
        cmd.arg("serve")
            .arg("--db")
            .arg(&dir)
            .arg("--port")
            .arg(port.to_string())
            .arg("--token")
            .arg(&token)
            .arg("--allow-crash")
            .arg("--pg-port")
            .arg("0")
            .arg("--no-open");
        match &log {
            Ok(f) => {
                if let Ok(f2) = f.try_clone() {
                    cmd.stdout(Stdio::from(f2));
                }
                if let Ok(f3) = f.try_clone() {
                    cmd.stderr(Stdio::from(f3));
                }
            }
            Err(_) => {
                cmd.stdout(Stdio::null());
                cmd.stderr(Stdio::null());
            }
        }
        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("cannot start engine: {e}");
                return 1;
            }
        };
        let url = format!("http://127.0.0.1:{port}/?token={token}");
        if !wait_healthy(port, &token, Duration::from_secs(15)) {
            let _ = child.kill();
            let _ = child.wait();
            crashes += 1;
            if crashes >= 3 {
                eprintln!("engine did not become healthy; see {}", log_path.display());
                return 1;
            }
            thread::sleep(Duration::from_millis(400));
            continue;
        }
        println!("Cairn Studio: {url}");
        if open_browser {
            open_url(&url);
        }
        let status = child.wait();
        match status {
            Ok(s) if s.success() => return 0,
            Ok(s) => {
                if started.elapsed() > Duration::from_secs(10) {
                    crashes = 0;
                }
                crashes += 1;
                eprintln!("engine exited ({s}); replaying WAL and restarting…");
            }
            Err(e) => {
                eprintln!("failed to wait for engine: {e}");
                return 1;
            }
        }
        if crashes > 12 {
            eprintln!("engine crashed too many times; giving up");
            return 1;
        }
        thread::sleep(Duration::from_millis(300));
    }
}

fn serve(args: &Args) -> i32 {
    let dir = args.value("db", "cairn-data");
    let port = args.u16_value("port", 0);
    let pg = if args.values.contains_key("pg-port") {
        Some(args.u16_value("pg-port", 0))
    } else {
        None
    };
    let token = args.values.get("token").cloned();
    let mut config = ServerConfig::new(dir);
    config.port = port;
    config.pg_port = pg;
    config.token = token;
    config.allow_crash = args.flag("allow-crash");
    let server = match cairn_server::start(config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cairn server failed to start: {e}");
            return 1;
        }
    };
    println!(
        "Cairn engine listening on http://127.0.0.1:{}/ (token {})",
        server.port, server.token
    );
    if !args.flag("no-open") {
        open_url(&server.url());
    }
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

fn recover(args: &Args) -> i32 {
    let dir = args.value("db", "cairn-data");
    let mut engine = match Engine::open(engine_config(&dir, true)) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("recovery failed: {e}");
            return 1;
        }
    };
    let report = engine.recovery_report().clone();
    println!("{}", report.summary());
    println!(
        "committed_txns={} losers={} max_txn={} catalog_tables={}",
        report.committed_txns, report.losers, report.max_txn, report.catalog_tables
    );
    let tables: Vec<String> = engine
        .catalog()
        .tables
        .iter()
        .map(|t| t.name.clone())
        .collect();
    for name in tables {
        match engine.select_output(&format!("SELECT count(*) FROM {name}")) {
            Ok(out) => {
                let n = out
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                println!("table {name}: {n} rows");
            }
            Err(e) => println!("table {name}: count failed: {e}"),
        }
    }
    match engine.db_mut().checkpoint() {
        Ok(info) => println!("checkpoint written at lsn {}", info.lsn),
        Err(e) => {
            eprintln!("checkpoint failed: {e}");
            return 1;
        }
    }
    if let Err(e) = engine.db_mut().close() {
        eprintln!("close failed: {e}");
        return 1;
    }
    0
}

fn checkpoint(args: &Args) -> i32 {
    let dir = args.value("db", "cairn-data");
    let mut engine = match Engine::open(engine_config(&dir, true)) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("open failed: {e}");
            return 1;
        }
    };
    match engine.db_mut().checkpoint() {
        Ok(info) => {
            println!(
                "checkpoint lsn={} tables={} wal_bytes={}",
                info.lsn, info.tables, info.wal_bytes
            );
            0
        }
        Err(e) => {
            eprintln!("checkpoint failed: {e}");
            1
        }
    }
}

fn worker(args: &Args) -> i32 {
    let dir = args.value("db", "cairn-data");
    let count = args.usize_value("count", 1000);
    let mut engine = match Engine::open(engine_config(&dir, true)) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("worker open failed: {e}");
            return 1;
        }
    };
    let mut session = Session::new(1);
    let prep = ["CREATE TABLE IF NOT EXISTS crash_test (id INT PRIMARY KEY, payload TEXT)"];
    for sql in prep {
        if let Err(e) = engine.execute(sql, &mut session) {
            eprintln!("worker setup failed: {e}");
            return 1;
        }
    }
    let start = engine
        .select_output("SELECT count(*) FROM crash_test")
        .ok()
        .and_then(|o| {
            o.rows
                .first()
                .and_then(|r| r.first())
                .and_then(|v| v.as_i64())
        })
        .unwrap_or(0) as u64;
    let mut i = start + 1;
    loop {
        if count > 0 && (i - start) as usize > count {
            break;
        }
        let sql = format!("BEGIN; INSERT INTO crash_test VALUES ({i}, 'payload-{i}'); COMMIT;");
        // The engine executes one statement at a time.
        let mut ok = true;
        for stmt in sql.split(';').filter(|s| !s.trim().is_empty()) {
            if let Err(e) = engine.execute(stmt, &mut session) {
                eprintln!("worker insert failed at {i}: {e}");
                ok = false;
                break;
            }
        }
        if !ok {
            return 1;
        }
        println!("committed {i}");
        let _ = std::io::stdout().flush();
        i += 1;
    }
    0
}

fn bench(args: &Args) -> i32 {
    let rows = args.usize_value("rows", 100_000);
    let dir = args.value("dir", "bench-data");
    let out = args.values.get("out").cloned();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("cannot create bench dir: {e}");
        return 1;
    }
    let mut engine = match Engine::open(engine_config(&dir, true)) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("bench open failed: {e}");
            return 1;
        }
    };
    let mut session = Session::new(1);
    let setup = [
        "DROP TABLE IF EXISTS bench_events",
        "CREATE TABLE bench_events (id INT PRIMARY KEY, bucket INT NOT NULL, payload TEXT)",
        "CREATE INDEX bench_bucket ON bench_events (bucket)",
    ];
    for sql in setup {
        if let Err(e) = engine.execute(sql, &mut session) {
            eprintln!("bench setup failed: {e}");
            return 1;
        }
    }
    let batch = 500usize;
    let started = Instant::now();
    let mut inserted = 0usize;
    while inserted < rows {
        let n = batch.min(rows - inserted);
        let mut sql = String::from("BEGIN; INSERT INTO bench_events (id, bucket, payload) VALUES ");
        for k in 0..n {
            if k > 0 {
                sql.push(',');
            }
            let id = inserted + k;
            sql.push_str(&format!("({id}, {}, 'payload-{id}-xxxxxxxx')", id % 1000));
        }
        sql.push_str("; COMMIT;");
        let parts: Vec<&str> = sql.split(';').filter(|p| !p.trim().is_empty()).collect();
        for part in parts {
            if let Err(e) = engine.execute(part, &mut session) {
                eprintln!("bench insert failed: {e}");
                return 1;
            }
        }
        inserted += n;
        if inserted % 50_000 == 0 {
            eprintln!("inserted {inserted}/{rows} rows…");
        }
    }
    let insert_elapsed = started.elapsed();
    let ins_per_s = inserted as f64 / insert_elapsed.as_secs_f64().max(0.000_001);
    let _ = engine.refresh_stats();

    let mut rng = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut latencies: Vec<f64> = Vec::new();
    let point_queries = 200usize.min(rows.max(1));
    for _ in 0..point_queries {
        let id = (next() % rows.max(1) as u64) as usize;
        let sql = format!("SELECT payload FROM bench_events WHERE id = {id}");
        let t = Instant::now();
        match engine.execute(&sql, &mut session) {
            Ok(_) => latencies.push(t.elapsed().as_secs_f64() * 1000.0),
            Err(e) => {
                eprintln!("point query failed: {e}");
                return 1;
            }
        }
    }
    let mut range_latencies: Vec<f64> = Vec::new();
    for _ in 0..100 {
        let b = (next() % 990) as usize;
        let sql = format!(
            "SELECT count(*) FROM bench_events WHERE bucket >= {b} AND bucket < {}",
            b + 10
        );
        let t = Instant::now();
        match engine.execute(&sql, &mut session) {
            Ok(_) => range_latencies.push(t.elapsed().as_secs_f64() * 1000.0),
            Err(e) => {
                eprintln!("range query failed: {e}");
                return 1;
            }
        }
    }
    let t = Instant::now();
    let agg = engine.execute(
        "SELECT count(*), min(id), max(id) FROM bench_events",
        &mut session,
    );
    let agg_ms = t.elapsed().as_secs_f64() * 1000.0;
    let agg_ok = agg.is_ok();

    fn pct(v: &mut Vec<f64>, p: f64) -> f64 {
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
        v[idx]
    }
    let point_p50 = pct(&mut latencies, 0.50);
    let point_p95 = pct(&mut latencies, 0.95);
    let point_p99 = pct(&mut latencies, 0.99);
    let range_p50 = pct(&mut range_latencies, 0.50);
    let range_p99 = pct(&mut range_latencies, 0.99);

    let report = format!(
        "# Cairn benchmark\n\n\
         Environment: {} / {} / Rust {}\n\n\
         Dataset: {rows} rows, {batch}-row insert transactions, 4 KB pages, 1024-frame buffer pool.\n\n\
         | Metric | Value |\n|---|---:|\n\
         | Bulk insert wall time | {:.2} s |\n\
         | Insert throughput | {:.0} rows/s |\n\
         | Point lookup p50 | {:.2} ms |\n\
         | Point lookup p95 | {:.2} ms |\n\
         | Point lookup p99 | {:.2} ms |\n\
         | Range count p50 | {:.2} ms |\n\
         | Range count p99 | {:.2} ms |\n\
         | Full aggregate | {:.2} ms |\n\n\
         Notes: point lookups use the primary-key B+tree; range counts use the bucket index;\n\
         timings include SQL parsing and plan construction. Run `cairn bench --rows N` to reproduce.\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        rustc_version_hint(),
        insert_elapsed.as_secs_f64(),
        ins_per_s,
        point_p50,
        point_p95,
        point_p99,
        range_p50,
        range_p99,
        agg_ms
    );
    println!("{report}");
    if let Some(path) = out {
        if let Err(e) = std::fs::write(&path, &report) {
            eprintln!("could not write {path}: {e}");
            return 1;
        }
    }
    if !agg_ok {
        eprintln!("aggregate failed");
        return 1;
    }
    0
}

fn rustc_version_hint() -> String {
    Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "stable".to_string())
}

fn fuzz(_args: &Args) -> i32 {
    let mut failures = 0usize;
    for i in 0..1000usize {
        let ok = std::panic::catch_unwind(|| {
            let mut bytes = vec![0u8; 4096];
            let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ i as u64;
            for b in bytes.iter_mut() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *b = seed as u8;
            }
            let _ = cairn_pager::page::Page::from_bytes(&bytes);
            let _ = cairn_pager::page::Page::from_bytes(&bytes[..(i % 4096)]);
        });
        if ok.is_err() {
            failures += 1;
        }
    }
    let dir = std::env::temp_dir().join(format!("cairn-fuzz-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    for i in 0..1000usize {
        let path = dir.join(format!("wal-{i}"));
        let ok = std::panic::catch_unwind(|| {
            let mut wal = cairn_wal::Wal::open(&path).ok();
            if let Some(w) = wal.as_mut() {
                let _ = w.append(&cairn_wal::Record::Begin { txn: i as u64 });
                let _ = w.commit(i as u64);
            }
            drop(wal);
            if let Ok(mut bytes) = std::fs::read(&path) {
                if !bytes.is_empty() {
                    let at = (i * 31) % bytes.len();
                    bytes[at] ^= 0x5a;
                    let _ = std::fs::write(&path, &bytes);
                }
            }
            let reopened = cairn_wal::Wal::open(&path);
            if let Ok(w) = reopened {
                let _ = w.read_all();
            }
        });
        if ok.is_err() {
            failures += 1;
        }
        let _ = std::fs::remove_file(&path);
    }
    let sql_inputs = [
        "",
        "SELECT",
        "SELECT * FROM",
        "INSERT INTO",
        "CREATE TABLE (",
        "SELECT ((((((((((((1))))))))))))",
        "SELECT 'unterminated",
        "SELECT * FROM t WHERE x IN (",
        "UPDATE t SET",
        "DELETE FROM",
        "EXPLAIN",
        "SELECT * FROM t LIMIT 999999999999999999999",
        "SELECT 1e99999",
        "/* comment",
        "\u{0000}\u{0001}\u{0002}",
    ];
    for i in 0..1000usize {
        let input = if i < sql_inputs.len() {
            sql_inputs[i].to_string()
        } else {
            let mut seed = 0x51ed_2701u64 ^ i as u64;
            let mut s = String::new();
            let alphabet = b"abcdefghijklmnopqrstuvwxyz SELECTFROMWHERE()'\"*,;+-/0123456789";
            for _ in 0..(i % 80 + 1) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let c = alphabet[seed as usize % alphabet.len()];
                s.push(c as char);
            }
            s
        };
        let ok = std::panic::catch_unwind(|| {
            let _ = cairn_sql::parse_sql(&input);
        });
        if ok.is_err() {
            failures += 1;
        }
    }
    for i in 0..1000usize {
        let mut seed = 0xabcd_ef01u64 ^ i as u64;
        let mut s = String::new();
        let alphabet = b"{}[]\":,0123456789truefalsnul\\u";
        for _ in 0..(i % 120 + 1) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let c = alphabet[seed as usize % alphabet.len()];
            s.push(c as char);
        }
        let ok = std::panic::catch_unwind(|| {
            let _ = cairn_server::json::parse(&s);
        });
        if ok.is_err() {
            failures += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    if failures == 0 {
        println!("fuzz: 4000 malformed inputs handled without panics");
        0
    } else {
        eprintln!("fuzz: {failures} panics detected");
        1
    }
}

fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

fn wait_healthy(port: u16, token: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let req = format!(
                "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Cairn-Token: {token}\r\nConnection: close\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_ok() {
                let mut buf = [0u8; 512];
                if let Ok(n) = stream.read(&mut buf) {
                    if n > 0 && String::from_utf8_lossy(&buf[..n]).contains("200 OK") {
                        return true;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(120));
    }
    false
}

fn open_url(url: &str) {
    let status = match std::env::consts::OS {
        "macos" => Command::new("open").arg(url).status(),
        "windows" => Command::new("cmd").args(["/C", "start", "", url]).status(),
        _ => Command::new("xdg-open").arg(url).status(),
    };
    if status.map(|s| !s.success()).unwrap_or(true) {
        println!("Open this URL in your browser: {url}");
    }
}

#[allow(dead_code)]
fn value_as_text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Int(n) => n.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Text(s) => s.clone(),
    }
}
