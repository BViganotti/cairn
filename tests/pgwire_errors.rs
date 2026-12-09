//! pgwire rejects extended protocol with a clean ErrorResponse and ReadyForQuery.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_server::ServerConfig;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn read_msg(stream: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut k = [0u8; 1];
    stream.read_exact(&mut k).unwrap();
    let mut l = [0u8; 4];
    stream.read_exact(&mut l).unwrap();
    let len = i32::from_be_bytes(l) as usize;
    let mut body = vec![0u8; len - 4];
    stream.read_exact(&mut body).unwrap();
    (k[0], body)
}

#[test]
fn extended_protocol_returns_error_not_a_panic() {
    let dir = std::env::temp_dir().join(format!(
        "cairn-pg-errors-{}-{}",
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
    config.pg_port = Some(0);
    config.token = Some("pg-errors".into());
    let mut server = cairn_server::start(config).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", server.pg_port.unwrap())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut startup = 196_608i32.to_be_bytes().to_vec();
    startup.push(0);
    stream
        .write_all(&((startup.len() + 4) as i32).to_be_bytes())
        .unwrap();
    stream.write_all(&startup).unwrap();
    loop {
        let (kind, _) = read_msg(&mut stream);
        if kind == b'Z' {
            break;
        }
    }
    // Parse message: statement name "s", query "SELECT 1", parameter count 0.
    let mut body = b"s\0SELECT 1\0".to_vec();
    body.extend_from_slice(&0i16.to_be_bytes());
    stream.write_all(b"P").unwrap();
    stream
        .write_all(&((body.len() + 4) as i32).to_be_bytes())
        .unwrap();
    stream.write_all(&body).unwrap();
    let mut saw_error = false;
    loop {
        let (kind, body) = read_msg(&mut stream);
        if kind == b'E' {
            saw_error = true;
            assert!(String::from_utf8_lossy(&body).contains("extended query"));
        }
        if kind == b'Z' {
            break;
        }
    }
    assert!(saw_error);
    stream.write_all(b"X").unwrap();
    stream.write_all(&4i32.to_be_bytes()).unwrap();
    drop(stream);
    server.stop();
    std::fs::remove_dir_all(dir).ok();
}
