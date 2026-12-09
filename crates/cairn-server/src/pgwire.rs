//! PostgreSQL wire-protocol subset: startup, cleartext trust auth on loopback,
//! simple Query, RowDescription, DataRow, CommandComplete, and errors.

use cairn_exec::{Engine, Session};
use cairn_pager::types::{DataType, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

const PROTOCOL_V3: i32 = 196_608;
const SSL_REQUEST: i32 = 80_877_103;

pub fn serve(listener: TcpListener, engine: Arc<Mutex<Engine>>, shutdown: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    let mut conn_id = 0u64;
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if active.load(Ordering::SeqCst) >= 32 {
                    drop(stream);
                    continue;
                }
                conn_id += 1;
                active.fetch_add(1, Ordering::SeqCst);
                let engine = engine.clone();
                let active = active.clone();
                thread::spawn(move || {
                    let _ = handle(stream, engine, conn_id);
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
}

fn lock<T>(m: &Arc<Mutex<T>>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn handle(mut stream: TcpStream, engine: Arc<Mutex<Engine>>, conn_id: u64) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    if !startup(&mut stream)? {
        return Ok(());
    }
    let mut session = Session::new(conn_id);
    loop {
        let mut kind = [0u8; 1];
        match stream.read_exact(&mut kind) {
            Ok(()) => {}
            Err(_) => return Ok(()),
        }
        let len = read_i32(&mut stream)?;
        if !(4..=16 * 1024 * 1024).contains(&len) {
            return Ok(());
        }
        let mut body = vec![0u8; (len - 4) as usize];
        stream.read_exact(&mut body)?;
        match kind[0] {
            b'Q' => {
                let sql = cstr(&body);
                if sql.trim().is_empty() {
                    stream.write_all(&msg(b'I', &[]))?;
                    continue;
                }
                let result = {
                    let mut e = lock(&engine);
                    e.execute(&sql, &mut session)
                };
                match result {
                    Ok(r) => {
                        if !r.columns.is_empty() {
                            stream.write_all(&row_description(&r.columns))?;
                            for row in &r.rows {
                                stream.write_all(&data_row(row))?;
                            }
                            stream.write_all(&command_complete(&format!(
                                "SELECT {}",
                                r.rows.len()
                            )))?;
                        } else if r.affected > 0 {
                            let tag = match sql.trim_start().to_ascii_uppercase() {
                                s if s.starts_with("INSERT") => format!("INSERT 0 {}", r.affected),
                                s if s.starts_with("UPDATE") => format!("UPDATE {}", r.affected),
                                s if s.starts_with("DELETE") => format!("DELETE {}", r.affected),
                                _ => format!("OK {}", r.affected),
                            };
                            stream.write_all(&command_complete(&tag))?;
                        } else {
                            let tag = command_tag(&r.message, &sql);
                            stream.write_all(&command_complete(&tag))?;
                        }
                    }
                    Err(e) => {
                        stream.write_all(&error_response(&e.to_string()))?;
                    }
                }
                let status = if session.txn.is_some() { b'T' } else { b'I' };
                stream.write_all(&msg(b'Z', &[status]))?;
            }
            b'X' => return Ok(()),
            b'P' | b'B' | b'D' | b'E' | b'S' => {
                stream.write_all(&error_response(
                    "extended query protocol is not supported; use simple Query",
                ))?;
                stream.write_all(&msg(b'Z', &[b'I']))?;
            }
            _ => {
                stream.write_all(&error_response("unsupported protocol message"))?;
                stream.write_all(&msg(b'Z', &[b'I']))?;
            }
        }
    }
}

fn startup(stream: &mut TcpStream) -> std::io::Result<bool> {
    loop {
        let len = read_i32(stream)?;
        if !(8..=1024 * 1024).contains(&len) {
            return Ok(false);
        }
        let mut body = vec![0u8; (len - 4) as usize];
        stream.read_exact(&mut body)?;
        let code = i32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        if code == SSL_REQUEST {
            stream.write_all(b"N")?;
            continue;
        }
        if code != PROTOCOL_V3 {
            let err = error_response("unsupported protocol version");
            stream.write_all(&err)?;
            return Ok(false);
        }
        break;
    }
    // AuthenticationOk
    stream.write_all(&msg(b'R', &0i32.to_be_bytes()))?;
    for (k, v) in [
        ("server_version", "15.0-cairn"),
        ("server_encoding", "UTF8"),
        ("client_encoding", "UTF8"),
        ("DateStyle", "ISO, MDY"),
        ("integer_datetimes", "on"),
        ("is_superuser", "off"),
        ("session_authorization", "cairn"),
    ] {
        let mut body = Vec::new();
        body.extend_from_slice(k.as_bytes());
        body.push(0);
        body.extend_from_slice(v.as_bytes());
        body.push(0);
        stream.write_all(&msg(b'S', &body))?;
    }
    let mut key = Vec::new();
    key.extend_from_slice(&std::process::id().to_be_bytes());
    key.extend_from_slice(&conn_key().to_be_bytes());
    stream.write_all(&msg(b'K', &key))?;
    stream.write_all(&msg(b'Z', &[b'I']))?;
    Ok(true)
}

fn conn_key() -> u32 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(1);
    t ^ (std::process::id() << 8)
}

fn read_i32(stream: &mut TcpStream) -> std::io::Result<i32> {
    let mut b = [0u8; 4];
    stream.read_exact(&mut b)?;
    Ok(i32::from_be_bytes(b))
}

fn cstr(body: &[u8]) -> String {
    let end = body.iter().position(|b| *b == 0).unwrap_or(body.len());
    String::from_utf8_lossy(&body[..end]).to_string()
}

fn msg(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(kind);
    out.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn row_description(columns: &[cairn_exec::ResultColumn]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(columns.len() as i16).to_be_bytes());
    for c in columns {
        body.extend_from_slice(c.name.as_bytes());
        body.push(0);
        body.extend_from_slice(&0i32.to_be_bytes()); // table oid
        body.extend_from_slice(&0i16.to_be_bytes()); // column number
        let (oid, size) = match c.ty {
            DataType::Int => (23i32, 4i16),
            DataType::Text => (25i32, -1i16),
            DataType::Bool => (16i32, 1i16),
            DataType::Float => (701i32, 8i16),
        };
        body.extend_from_slice(&oid.to_be_bytes());
        body.extend_from_slice(&size.to_be_bytes());
        body.extend_from_slice(&(-1i32).to_be_bytes()); // type modifier
        body.extend_from_slice(&0i16.to_be_bytes()); // text format
    }
    msg(b'T', &body)
}

fn data_row(row: &[Value]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&(row.len() as i16).to_be_bytes());
    for v in row {
        match v {
            Value::Null => body.extend_from_slice(&(-1i32).to_be_bytes()),
            _ => {
                let text = match v {
                    Value::Int(n) => n.to_string(),
                    Value::Float(f) => f.to_string(),
                    Value::Bool(b) => (if *b { "t" } else { "f" }).to_string(),
                    Value::Text(s) => s.clone(),
                    Value::Null => unreachable!(),
                };
                body.extend_from_slice(&(text.len() as i32).to_be_bytes());
                body.extend_from_slice(text.as_bytes());
            }
        }
    }
    msg(b'D', &body)
}

fn command_complete(tag: &str) -> Vec<u8> {
    let mut body = tag.as_bytes().to_vec();
    body.push(0);
    msg(b'C', &body)
}

fn error_response(message: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(b'S');
    body.extend_from_slice(b"ERROR\0");
    body.push(b'C');
    body.extend_from_slice(b"42601\0");
    body.push(b'M');
    body.extend_from_slice(message.as_bytes());
    body.push(0);
    body.push(0);
    msg(b'E', &body)
}

fn command_tag(message: &str, sql: &str) -> String {
    let upper = sql.trim_start().to_ascii_uppercase();
    if upper.starts_with("BEGIN") {
        "BEGIN".into()
    } else if upper.starts_with("COMMIT") {
        "COMMIT".into()
    } else if upper.starts_with("ROLLBACK") {
        "ROLLBACK".into()
    } else if upper.starts_with("CREATE") {
        "CREATE".into()
    } else if upper.starts_with("DROP") {
        "DROP".into()
    } else if upper.starts_with("INSERT") {
        "INSERT 0 0".into()
    } else if upper.starts_with("UPDATE") {
        "UPDATE 0".into()
    } else if upper.starts_with("DELETE") {
        "DELETE 0".into()
    } else if upper.starts_with("EXPLAIN") {
        "EXPLAIN".into()
    } else {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            "OK".into()
        } else {
            trimmed
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_framing() {
        let m = msg(b'Z', &[b'I']);
        assert_eq!(m[0], b'Z');
        assert_eq!(i32::from_be_bytes([m[1], m[2], m[3], m[4]]), 5);
        assert_eq!(m[5], b'I');
    }

    #[test]
    fn command_tags() {
        assert_eq!(command_tag("SELECT", "SELECT 1"), "SELECT");
        assert_eq!(command_tag("", "BEGIN"), "BEGIN");
        assert_eq!(command_tag("", "CREATE TABLE t"), "CREATE");
    }
}
