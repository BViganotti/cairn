//! HTTP boundary behavior: methods, sizes, malformed JSON, and static assets.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_server::ServerConfig;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn raw(port: u16, request: &[u8]) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(request).unwrap();
    let mut bytes = Vec::new();
    s.read_to_end(&mut bytes).unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

#[test]
fn rejects_bad_methods_sizes_and_payloads() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-http-limits-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = ServerConfig::new(dir.clone());
    config.port = 0;
    config.pg_port = None;
    config.token = Some("limits-token".into());
    let mut server = cairn_server::start(config).unwrap();
    let port = server.port;

    let (status, _) = raw(
        port,
        b"PUT /api/query HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 405);

    let (status, _) = raw(
        port,
        b"GET /api/nope HTTP/1.1\r\nHost: x\r\nX-Cairn-Token: limits-token\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 404);

    let (status, _) = raw(
        port,
        b"POST /api/query HTTP/1.1\r\nHost: x\r\nX-Cairn-Token: limits-token\r\nContent-Length: 5000000\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 413);

    let (status, _) = raw(
        port,
        b"POST /api/query HTTP/1.1\r\nHost: x\r\nX-Cairn-Token: limits-token\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 411);

    let body = b"{";
    let req = format!(
        "POST /api/query HTTP/1.1\r\nHost: x\r\nX-Cairn-Token: limits-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    let (status, _) = raw(port, &bytes);
    assert_eq!(status, 400);

    let (status, css) = raw(
        port,
        b"GET /app.css HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 200);
    assert!(css.contains("text/css"));
    let (status, js) = raw(
        port,
        b"GET /app.js HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 200);
    assert!(js.contains("application/javascript"));

    server.stop();
    std::fs::remove_dir_all(dir).ok();
}
