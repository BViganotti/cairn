//! Malformed page, WAL, SQL, and JSON inputs must fail cleanly. No test here
//! asserts a specific error text; the invariant is simply "no panic".

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_pager::page::Page;
use cairn_wal::{Record, Wal};
use std::path::PathBuf;

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-corrupt-{name}-{}-{}",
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

struct Rng(u64);
impl Rng {
    fn byte(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as u8
    }
}

#[test]
fn four_hundred_malformed_pages() {
    let mut rng = Rng(0x1234_abcd_5678_ef01);
    for i in 0..400usize {
        let mut bytes = vec![0u8; 4096];
        for b in bytes.iter_mut() {
            *b = rng.byte();
        }
        let result = std::panic::catch_unwind(|| Page::from_bytes(&bytes));
        assert!(result.is_ok(), "page parser panicked on input {i}");
        if let Ok(page) = result.unwrap() {
            // A few random buffers may accidentally have a valid CRC; verify
            // that operations on them still do not panic.
            let _ = page.live_count();
            let _ = page.free_space();
            let _ = page.hex_preview(64);
        }
        let cut = i % 4096;
        let _ = std::panic::catch_unwind(|| Page::from_bytes(&bytes[..cut]));
    }
}

#[test]
fn three_hundred_damaged_wal_files() {
    let dir = temp("wal");
    let mut rng = Rng(0x0bad_c0de_dead_1010);
    for i in 0..300usize {
        let path = dir.join(format!("wal-{i}"));
        {
            let mut wal = Wal::open(&path).unwrap();
            for t in 0..(i % 5 + 1) {
                let _ = wal.append(&Record::Begin { txn: t as u64 });
            }
            let _ = wal.commit(40);
            // Some files are left unsynced on purpose.
        }
        if let Ok(mut bytes) = std::fs::read(&path) {
            match i % 3 {
                0 => {
                    let at = rng.byte() as usize % bytes.len().max(1);
                    if !bytes.is_empty() {
                        bytes[at] ^= rng.byte() | 1;
                    }
                }
                1 => bytes.truncate(bytes.len() * 2 / 3),
                _ => {
                    for _ in 0..8 {
                        if !bytes.is_empty() {
                            let at = rng.byte() as usize % bytes.len();
                            bytes[at] = rng.byte();
                        }
                    }
                }
            }
            let _ = std::fs::write(&path, &bytes);
        }
        let ok = std::panic::catch_unwind(|| match Wal::open(&path) {
            Ok(wal) => {
                let _ = wal.read_all();
                let _ = wal.stats();
            }
            Err(_) => {}
        });
        assert!(ok.is_ok(), "WAL parser panicked on damaged file {i}");
        let _ = std::fs::remove_file(&path);
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn three_hundred_malformed_sql_inputs() {
    let seeds = [
        "",
        "SELECT",
        "SELECT * FROM",
        "INSERT",
        "CREATE TABLE",
        "SELECT ((((((((((((((1))))))))))))))",
        "SELECT 'unterminated",
        "SELECT * FROM t WHERE x IN (",
        "UPDATE t SET",
        "DELETE FROM",
        "EXPLAIN",
        "SELECT 1e999999999",
        "/*",
        "--",
        "\u{0}\u{1}\u{2}",
        "SELECT \"unterminated",
    ];
    let mut rng = Rng(0xfeed_face_1020_3040);
    let alphabet =
        b"abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ()'\"*,;+-/%<>=_0123456789\n\t";
    for i in 0..300usize {
        let sql = if i < seeds.len() {
            seeds[i].to_string()
        } else {
            let len = (rng.byte() as usize % 200) + 1;
            let mut s = String::new();
            for _ in 0..len {
                s.push(alphabet[rng.byte() as usize % alphabet.len()] as char);
            }
            s
        };
        let result = std::panic::catch_unwind(|| cairn_sql::parse_sql(&sql));
        assert!(result.is_ok(), "SQL parser panicked on input {i}: {sql:?}");
    }
}

#[test]
fn json_and_depth_limits_do_not_panic() {
    let mut rng = Rng(0x1111_2222_3333_4444);
    for i in 0..1000usize {
        let len = (rng.byte() as usize % 120) + 1;
        let alphabet = b"{}[]\":,0123456789truefalsnul\\u \n\t";
        let mut s = String::new();
        for _ in 0..len {
            s.push(alphabet[rng.byte() as usize % alphabet.len()] as char);
        }
        let r = std::panic::catch_unwind(|| cairn_server::json::parse(&s));
        assert!(r.is_ok(), "JSON parser panicked on input {i}");
    }
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    assert!(cairn_server::json::parse(&deep).is_err());
    let sql_deep = format!("SELECT {}1{}", "(".repeat(300), ")".repeat(300));
    assert!(cairn_sql::parse_sql(&sql_deep).is_err());
}
