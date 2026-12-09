//! Headless engine example. Run with:
//!
//!     cargo run --release --example embed

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_txn::DbConfig;

fn main() {
    let dir = std::env::temp_dir().join(format!("cairn-embed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut engine = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 64,
            wal_sync: true,
        },
        max_rows: 100_000,
    })
    .expect("open engine");
    let mut session = Session::new(1);
    for sql in [
        "CREATE TABLE people (id INT PRIMARY KEY, name TEXT NOT NULL, score INT)",
        "INSERT INTO people VALUES (1, 'one', 10), (2, 'two', 30), (3, 'three', 20)",
    ] {
        engine.execute(sql, &mut session).expect(sql);
    }
    let result = engine
        .execute(
            "SELECT id, upper(name) AS name, score FROM people WHERE score >= 20 ORDER BY score DESC",
            &mut session,
        )
        .expect("query");
    println!("{}", result.message);
    for row in &result.rows {
        println!(
            "{}\t{}\t{}",
            row[0].sql_literal(),
            row[1].sql_literal(),
            row[2].sql_literal()
        );
    }
    if let Some(plan) = &result.plan {
        println!("\nplan:\n{plan}");
    }
    engine.db_mut().checkpoint().expect("checkpoint");
    engine.db_mut().close().expect("close");
    std::fs::remove_dir_all(dir).ok();
}
