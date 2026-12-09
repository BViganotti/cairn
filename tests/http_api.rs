//! Embedded HTTP API and PostgreSQL wire-protocol integration tests.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_server::json::{self, Json};
use cairn_server::ServerConfig;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-http-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn request(
    port: u16,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, Json) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let body = body.unwrap_or("");
    let auth = token
        .map(|t| format!("X-Cairn-Token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .expect("response must have headers");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap();
    let value = json::parse(body).unwrap_or(Json::Null);
    (status, value)
}

#[test]
fn http_api_round_trip_and_auth() {
    let dir = temp("api");
    let mut config = ServerConfig::new(dir.clone());
    config.port = 0;
    config.pg_port = Some(0);
    config.token = Some("test-token-123".into());
    config.allow_crash = false;
    let mut server = cairn_server::start(config).unwrap();
    let port = server.port;
    assert!(server.pg_port.is_some());

    let (status, _) = request(port, None, "GET", "/api/health", None);
    assert_eq!(status, 401);
    let (status, health) = request(port, Some("test-token-123"), "GET", "/api/health", None);
    assert_eq!(status, 200);
    assert_eq!(health.get("ok").and_then(|v| v.as_bool()), Some(true));

    let (status, session) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/session",
        Some("{}"),
    );
    assert_eq!(status, 200);
    let session_id = session
        .get("session")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();

    let (status, demo) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/demo",
        Some("{}"),
    );
    assert_eq!(status, 200);
    assert!(demo.get("ok").and_then(|v| v.as_bool()).unwrap());

    let (status, q) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/query",
        Some(r#"{"sql":"SELECT count(*) AS n FROM users"}"#),
    );
    assert_eq!(status, 200);
    assert_eq!(
        q.get("rows").unwrap().as_array().unwrap()[0]
            .as_array()
            .unwrap()[0]
            .as_i64(),
        Some(5)
    );

    // Transactions through the HTTP session.
    let (_, begin) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/query",
        Some(&format!(r#"{{"sql":"BEGIN","session":"{session_id}"}}"#)),
    );
    assert_eq!(begin.get("txn_open").and_then(|v| v.as_bool()), Some(true));
    let (_, _) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/query",
        Some(&format!(
            r#"{{"sql":"INSERT INTO users (id, name, email, age) VALUES (99, 'temp', 'temp@example.com', 1)","session":"{session_id}"}}"#
        )),
    );
    let (_, rollback) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/query",
        Some(&format!(r#"{{"sql":"ROLLBACK","session":"{session_id}"}}"#)),
    );
    assert_eq!(
        rollback.get("txn_open").and_then(|v| v.as_bool()),
        Some(false)
    );
    let (_, q) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/query",
        Some(r#"{"sql":"SELECT count(*) AS n FROM users"}"#),
    );
    assert_eq!(
        q.get("rows").unwrap().as_array().unwrap()[0]
            .as_array()
            .unwrap()[0]
            .as_i64(),
        Some(5)
    );

    let (status, schema) = request(port, Some("test-token-123"), "GET", "/api/schema", None);
    assert_eq!(status, 200);
    assert_eq!(schema.get("tables").unwrap().as_array().unwrap().len(), 2);

    let (status, status_json) = request(port, Some("test-token-123"), "GET", "/api/status", None);
    assert_eq!(status, 200);
    assert_eq!(status_json.get("tables").and_then(|v| v.as_i64()), Some(2));
    assert!(status_json.get("recovery").is_some());

    let (status, pages) = request(port, Some("test-token-123"), "GET", "/api/pages", None);
    assert_eq!(status, 200);
    assert!(!pages.get("pages").unwrap().as_array().unwrap().is_empty());
    let first_id = pages.get("pages").unwrap().as_array().unwrap()[0]
        .get("id")
        .unwrap()
        .as_i64()
        .unwrap();
    let (status, page) = request(
        port,
        Some("test-token-123"),
        "GET",
        &format!("/api/page/{first_id}?bytes=64"),
        None,
    );
    assert_eq!(status, 200);
    assert!(page
        .get("hex")
        .and_then(|v| v.as_str())
        .unwrap()
        .contains("0000"));

    let (status, wal) = request(port, Some("test-token-123"), "GET", "/api/wal", None);
    assert_eq!(status, 200);
    assert!(!wal.get("entries").unwrap().as_array().unwrap().is_empty());

    let (status, cp) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/checkpoint",
        Some("{}"),
    );
    assert_eq!(status, 200);
    assert!(cp.get("message").is_some());
    let (status, _) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/vacuum",
        Some("{}"),
    );
    assert_eq!(status, 200);

    // Crash endpoint is disabled in this test server.
    let (status, _) = request(
        port,
        Some("test-token-123"),
        "POST",
        "/api/crash",
        Some("{}"),
    );
    assert_eq!(status, 400);

    // Static assets are embedded and served without a token.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("200 OK"));
    assert!(text.contains("Cairn"));

    server.stop();
    std::fs::remove_dir_all(dir).ok();
}

fn read_exact_vec(stream: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    stream.read_exact(&mut v).unwrap();
    v
}

fn pg_message(stream: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut kind = [0u8; 1];
    stream.read_exact(&mut kind).unwrap();
    let mut lenb = [0u8; 4];
    stream.read_exact(&mut lenb).unwrap();
    let len = i32::from_be_bytes(lenb) as usize;
    assert!((4..=16 * 1024 * 1024).contains(&len));
    let body = read_exact_vec(stream, len - 4);
    (kind[0], body)
}

#[test]
fn pgwire_simple_query() {
    let dir = temp("pg");
    let mut config = ServerConfig::new(dir.clone());
    config.port = 0;
    config.pg_port = Some(0);
    config.token = Some("pg-token".into());
    config.allow_crash = false;
    let mut server = cairn_server::start(config).unwrap();
    let pg = server.pg_port.unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", pg)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    // Minimal startup: protocol 3.0 plus a parameter terminator.
    let mut startup = Vec::new();
    startup.extend_from_slice(&196_608i32.to_be_bytes());
    startup.push(0);
    let len = (startup.len() + 4) as i32;
    stream.write_all(&len.to_be_bytes()).unwrap();
    stream.write_all(&startup).unwrap();
    loop {
        let (kind, _) = pg_message(&mut stream);
        if kind == b'Z' {
            break;
        }
        assert!(
            kind == b'R' || kind == b'S' || kind == b'K',
            "unexpected startup message {kind}"
        );
    }
    let mut q = Vec::new();
    q.extend_from_slice(b"SELECT 1 AS n\0");
    let len = (q.len() + 4) as i32;
    stream.write_all(b"Q").unwrap();
    stream.write_all(&len.to_be_bytes()).unwrap();
    stream.write_all(&q).unwrap();
    let mut saw_row = false;
    loop {
        let (kind, body) = pg_message(&mut stream);
        if kind == b'D' {
            saw_row = true;
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains('1'), "data row should contain 1");
        }
        if kind == b'Z' {
            break;
        }
    }
    assert!(saw_row, "expected a DataRow message");

    let mut q = Vec::new();
    q.extend_from_slice(b"CREATE TABLE pg_test (id INT PRIMARY KEY, name TEXT)\0");
    let len = (q.len() + 4) as i32;
    stream.write_all(b"Q").unwrap();
    stream.write_all(&len.to_be_bytes()).unwrap();
    stream.write_all(&q).unwrap();
    loop {
        let (kind, _) = pg_message(&mut stream);
        if kind == b'Z' {
            break;
        }
    }
    stream.write_all(b"X").unwrap();
    let mut len = Vec::new();
    len.extend_from_slice(&4i32.to_be_bytes());
    stream.write_all(&len).unwrap();
    drop(stream);
    server.stop();
    std::fs::remove_dir_all(dir).ok();
}
