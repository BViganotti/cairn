//! Crash recovery matrix: randomized crash points in-process plus real
//! process-kill rounds against the `cairn worker` helper.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::{Column, DataType, Row, Schema, Value};
use cairn_txn::{Database, DbConfig, Isolation};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cairn-recovery-test-{name}-{}-{}",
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
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn schema() -> Schema {
    Schema::new(vec![
        Column::new("id", DataType::Int, false),
        Column::new("payload", DataType::Text, true),
    ])
    .unwrap()
}

#[test]
fn one_thousand_randomized_crash_points() {
    let root = temp("matrix");
    let mut rng = Rng(0xdead_beef_1234_5678);
    for case in 0..1000usize {
        let dir = root.join(format!("case-{case}"));
        std::fs::create_dir_all(&dir).unwrap();
        let config = DbConfig {
            dir: dir.clone(),
            buffer_pages: 16,
            wal_sync: true,
        };
        let mut db = Database::open(config.clone()).unwrap();
        let table = db.create_table("t", schema()).unwrap();
        let txn = db.begin(Isolation::Snapshot);
        let n = 1 + (rng.next() % 4) as i64;
        for i in 0..n {
            let row = Row::new(vec![Value::Int(i), Value::Text(format!("case-{case}-{i}"))]);
            db.insert_row(txn, table.id, &row).unwrap();
        }
        let mut committed = false;
        if rng.chance(60) {
            db.commit(txn).unwrap();
            committed = true;
        } else if rng.chance(50) {
            db.rollback(txn).unwrap();
        } else {
            // Simulated crash: dirty pages may reach disk, no clean close.
            if rng.chance(50) {
                db.flush_pages_for_test().unwrap();
            }
        }
        drop(db);
        let mut reopened = Database::open(config).unwrap();
        let snap = reopened.read_snapshot();
        let rows = reopened.scan_with_snapshot(&snap, table.id).unwrap();
        if committed {
            assert_eq!(rows.len(), n as usize, "committed rows lost in case {case}");
            for (i, r) in rows.iter().enumerate() {
                assert_eq!(r.row.values[0], Value::Int(i as i64));
            }
        } else {
            assert_eq!(rows.len(), 0, "uncommitted rows survived in case {case}");
        }
        drop(reopened);
        std::fs::remove_dir_all(&dir).ok();
    }
    std::fs::remove_dir_all(root).ok();
}

fn read_committed_lines(dir: &std::path::Path, minimum: usize) -> (Vec<u64>, std::process::Child) {
    let bin = env!("CARGO_BIN_EXE_cairn");
    let mut child = Command::new(bin)
        .arg("worker")
        .arg("--db")
        .arg(dir)
        .arg("--count")
        .arg("100000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn worker");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(n) = line.strip_prefix("committed ") {
                let _ = tx.send(n.parse::<u64>().unwrap_or(0));
            }
        }
    });
    let mut committed = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while committed.len() < minimum && std::time::Instant::now() < deadline {
        if let Ok(n) = rx.recv_timeout(Duration::from_millis(500)) {
            committed.push(n);
        }
    }
    (committed, child)
}

#[test]
fn real_process_kills_preserve_every_printed_commit() {
    for round in 0..3u64 {
        let dir = temp(&format!("kill-{round}"));
        let (committed, mut child) = read_committed_lines(&dir, 4);
        assert!(!committed.is_empty(), "worker produced no commits");
        child.kill().expect("SIGKILL worker");
        let _ = child.wait();
        let last = *committed.iter().max().unwrap();
        let mut engine = Engine::open(EngineConfig {
            db: DbConfig {
                dir: dir.clone(),
                buffer_pages: 64,
                wal_sync: true,
            },
            max_rows: 100_000,
        })
        .unwrap();
        let mut session = Session::new(1);
        let result = engine
            .execute("SELECT id FROM crash_test ORDER BY id", &mut session)
            .expect("read recovered rows");
        let ids: HashSet<i64> = result
            .rows
            .iter()
            .filter_map(|r| r.first().and_then(|v| v.as_i64()))
            .collect();
        for n in &committed {
            assert!(
                ids.contains(&(*n as i64)),
                "printed commit {n} missing after kill in round {round}"
            );
        }
        assert!(
            ids.len() as u64 >= last,
            "recovered row count {} is less than last printed commit {}",
            ids.len(),
            last
        );
        let report = engine.recovery_report().clone();
        assert!(
            report.recovered,
            "real kill round {round} should replay WAL"
        );
        let _ = engine.db_mut().close();
        drop(engine);
        std::fs::remove_dir_all(dir).ok();
    }
}
