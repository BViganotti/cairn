//! Concurrency and isolation anomaly suite with 100 clients.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;
use std::sync::{Arc, Mutex};
use std::thread;

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-isolation-{name}-{}-{}",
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

fn int_of(v: &Value) -> i64 {
    v.as_i64()
        .unwrap_or_else(|| panic!("expected integer, got {v:?}"))
}

#[test]
fn one_hundred_clients_no_lost_updates() {
    let dir = temp("lost-update");
    let engine = Arc::new(Mutex::new(
        Engine::open(EngineConfig {
            db: DbConfig {
                dir: dir.clone(),
                buffer_pages: 256,
                wal_sync: false,
            },
            max_rows: 100_000,
        })
        .unwrap(),
    ));
    {
        let mut e = engine.lock().unwrap();
        let mut s = Session::new(0);
        e.execute(
            "CREATE TABLE counter (id INT PRIMARY KEY, value INT NOT NULL)",
            &mut s,
        )
        .unwrap();
        e.execute("INSERT INTO counter VALUES (1, 0)", &mut s)
            .unwrap();
    }

    let clients = 100usize;
    let mut handles = Vec::new();
    for i in 0..clients {
        let engine = engine.clone();
        handles.push(thread::spawn(move || -> bool {
            let mut session = Session::new(i as u64 + 1);
            let mut e = engine.lock().unwrap();
            if e.execute("BEGIN", &mut session).is_err() {
                return false;
            }
            let read = e.execute("SELECT value FROM counter WHERE id = 1", &mut session);
            let value = match read {
                Ok(r) => r
                    .rows
                    .first()
                    .and_then(|row| row.first())
                    .map(int_of)
                    .unwrap_or(0),
                Err(_) => {
                    let _ = e.execute("ROLLBACK", &mut session);
                    return false;
                }
            };
            let updated = e.execute(
                &format!("UPDATE counter SET value = {} WHERE id = 1", value + 1),
                &mut session,
            );
            match updated {
                Ok(r) if r.affected == 1 => match e.execute("COMMIT", &mut session) {
                    Ok(_) => true,
                    Err(_) => false,
                },
                _ => {
                    let _ = e.execute("ROLLBACK", &mut session);
                    false
                }
            }
        }));
    }
    let successes = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|b| *b)
        .count() as i64;
    assert!(successes > 0, "at least one writer should succeed");
    assert!(successes <= clients as i64);

    let mut e = engine.lock().unwrap();
    let mut s = Session::new(9999);
    let final_value = e
        .execute("SELECT value FROM counter WHERE id = 1", &mut s)
        .unwrap()
        .rows[0][0]
        .as_i64()
        .unwrap();
    assert_eq!(
        final_value, successes,
        "no lost updates: final value must equal successful increments"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn dirty_reads_and_non_repeatable_reads_are_impossible() {
    let dir = temp("repeatable");
    let mut engine = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 64,
            wal_sync: false,
        },
        max_rows: 1000,
    })
    .unwrap();
    let mut setup = Session::new(1);
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut setup)
        .unwrap();
    engine
        .execute("INSERT INTO t VALUES (1, 10)", &mut setup)
        .unwrap();

    let mut reader = Session::new(2);
    engine.execute("BEGIN", &mut reader).unwrap();
    let first = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut reader)
        .unwrap();
    assert_eq!(first.rows[0][0], Value::Int(10));

    // A different session writes and commits while the reader is open.
    let mut writer = Session::new(3);
    engine.execute("BEGIN", &mut writer).unwrap();
    engine
        .execute("UPDATE t SET v = 20 WHERE id = 1", &mut writer)
        .unwrap();
    let dirty = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut reader)
        .unwrap();
    assert_eq!(dirty.rows[0][0], Value::Int(10), "no dirty read");
    engine.execute("COMMIT", &mut writer).unwrap();

    let again = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut reader)
        .unwrap();
    assert_eq!(again.rows[0][0], Value::Int(10), "no non-repeatable read");
    engine.execute("COMMIT", &mut reader).unwrap();

    let mut fresh = Session::new(4);
    let after = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut fresh)
        .unwrap();
    assert_eq!(after.rows[0][0], Value::Int(20));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn write_write_conflict_rolls_back_the_loser() {
    let dir = temp("write-write");
    let mut engine = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 64,
            wal_sync: false,
        },
        max_rows: 1000,
    })
    .unwrap();
    let mut s = Session::new(1);
    engine
        .execute("CREATE TABLE t (id INT PRIMARY KEY, v INT)", &mut s)
        .unwrap();
    engine
        .execute("INSERT INTO t VALUES (1, 10)", &mut s)
        .unwrap();

    let mut a = Session::new(2);
    let mut b = Session::new(3);
    engine.execute("BEGIN", &mut a).unwrap();
    engine.execute("BEGIN", &mut b).unwrap();
    engine
        .execute("UPDATE t SET v = 11 WHERE id = 1", &mut a)
        .unwrap();
    let err = engine.execute("UPDATE t SET v = 12 WHERE id = 1", &mut b);
    assert!(
        err.is_err(),
        "second writer must observe a serialization conflict"
    );
    // The failed transaction was rolled back and its session cleared.
    assert!(b.txn.is_none());
    let check = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut a)
        .unwrap();
    assert_eq!(check.rows[0][0], Value::Int(11));
    engine.execute("COMMIT", &mut a).unwrap();
    let mut c = Session::new(4);
    let final_row = engine
        .execute("SELECT v FROM t WHERE id = 1", &mut c)
        .unwrap();
    assert_eq!(final_row.rows[0][0], Value::Int(11));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn one_hundred_parallel_aggregate_readers_are_stable() {
    let dir = temp("readers");
    let engine = Arc::new(Mutex::new(
        Engine::open(EngineConfig {
            db: DbConfig {
                dir: dir.clone(),
                buffer_pages: 128,
                wal_sync: false,
            },
            max_rows: 100_000,
        })
        .unwrap(),
    ));
    {
        let mut e = engine.lock().unwrap();
        let mut s = Session::new(0);
        e.execute(
            "CREATE TABLE t (id INT PRIMARY KEY, v INT NOT NULL)",
            &mut s,
        )
        .unwrap();
        for batch in 0..2 {
            let mut sql = String::from("INSERT INTO t (id, v) VALUES ");
            for i in 0..100 {
                if i > 0 {
                    sql.push(',');
                }
                let id = batch * 100 + i;
                sql.push_str(&format!("({id}, {})", id % 10));
            }
            e.execute(&sql, &mut s).unwrap();
        }
    }
    let mut handles = Vec::new();
    for i in 0..100 {
        let engine = engine.clone();
        handles.push(thread::spawn(move || {
            let mut s = Session::new(i + 1);
            let mut e = engine.lock().unwrap();
            let r = e
                .execute("SELECT count(*), sum(v) FROM t", &mut s)
                .expect("aggregate read");
            assert_eq!(r.rows[0][0], Value::Int(200));
            assert_eq!(r.rows[0][1], Value::Int(900));
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    std::fs::remove_dir_all(dir).ok();
}
