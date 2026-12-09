//! 500-query golden suite. Expected rows are produced by an independent
//! reference evaluator over plain Rust structs; the engine never feeds the
//! reference results.

use std::sync::atomic::{AtomicU64, Ordering};

static CAIRN_TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

use cairn_exec::{Engine, EngineConfig, Session};
use cairn_pager::types::Value;
use cairn_txn::DbConfig;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone)]
struct User {
    id: i64,
    name: String,
    email: Option<String>,
    age: i64,
}

#[derive(Clone)]
struct Order {
    id: i64,
    user_id: i64,
    total: f64,
    status: &'static str,
}

fn users() -> Vec<User> {
    (0..50)
        .map(|id| User {
            id,
            name: format!("user-{id:02}"),
            email: if id % 7 == 0 {
                None
            } else {
                Some(format!("user{id}@example.com"))
            },
            age: 18 + (id * 7) % 50,
        })
        .collect()
}

fn orders() -> Vec<Order> {
    (0..120)
        .map(|id| Order {
            id,
            user_id: (id * 13) % 50,
            total: ((id * 37) % 1000 + 10) as f64,
            status: ["paid", "pending", "refunded"][id as usize % 3],
        })
        .collect()
}

fn iv(n: i64) -> Value {
    Value::Int(n)
}
fn tv(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}
fn fv(n: f64) -> Value {
    Value::Float(n)
}

fn user_row(u: &User) -> Vec<Value> {
    vec![
        iv(u.id),
        tv(u.name.clone()),
        u.email.clone().map(Value::Text).unwrap_or(Value::Null),
        iv(u.age),
    ]
}

fn setup() -> (Engine, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cairn-golden-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            ^ (CAIRN_TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed) as u128)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut engine = Engine::open(EngineConfig {
        db: DbConfig {
            dir: dir.clone(),
            buffer_pages: 256,
            wal_sync: false,
        },
        max_rows: 100_000,
    })
    .unwrap();
    let mut session = Session::new(1);
    for sql in [
        "CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, email TEXT, age INT NOT NULL)",
        "CREATE TABLE orders (id INT PRIMARY KEY, user_id INT NOT NULL, total FLOAT, status TEXT)",
        "CREATE INDEX orders_user ON orders (user_id)",
    ] {
        engine.execute(sql, &mut session).unwrap();
    }
    let mut user_sql = String::from("INSERT INTO users (id, name, email, age) VALUES ");
    for (i, u) in users().iter().enumerate() {
        if i > 0 {
            user_sql.push(',');
        }
        let email = u
            .email
            .as_ref()
            .map(|e| format!("'{e}'"))
            .unwrap_or_else(|| "NULL".into());
        user_sql.push_str(&format!("({}, '{}', {}, {})", u.id, u.name, email, u.age));
    }
    engine.execute(&user_sql, &mut session).unwrap();
    let mut order_sql = String::from("INSERT INTO orders (id, user_id, total, status) VALUES ");
    for (i, o) in orders().iter().enumerate() {
        if i > 0 {
            order_sql.push(',');
        }
        order_sql.push_str(&format!(
            "({}, {}, {}, '{}')",
            o.id, o.user_id, o.total, o.status
        ));
    }
    engine.execute(&order_sql, &mut session).unwrap();
    (engine, dir)
}

fn case(i: usize) -> (String, Vec<Vec<Value>>) {
    let p = i / 10;
    let us = users();
    let os = orders();
    match i % 10 {
        0 => {
            let k = (p * 3 % 50) as i64;
            let sql = format!("SELECT id, name, age FROM users WHERE id = {k} ORDER BY id");
            let rows = us
                .iter()
                .filter(|u| u.id == k)
                .map(|u| vec![iv(u.id), tv(u.name.clone()), iv(u.age)])
                .collect();
            (sql, rows)
        }
        1 => {
            let a = (p * 7 % 50) as i64;
            let b = a + 10;
            let sql =
                format!("SELECT id, name FROM users WHERE id >= {a} AND id < {b} ORDER BY id");
            let rows = us
                .iter()
                .filter(|u| u.id >= a && u.id < b)
                .map(|u| vec![iv(u.id), tv(u.name.clone())])
                .collect();
            (sql, rows)
        }
        2 => {
            let lo = 20 + (p % 30) as i64;
            let hi = lo + 15;
            let sql = format!(
                "SELECT id, age FROM users WHERE age >= {lo} AND age <= {hi} ORDER BY age, id"
            );
            let mut rows: Vec<(i64, i64)> = us
                .iter()
                .filter(|u| u.age >= lo && u.age <= hi)
                .map(|u| (u.age, u.id))
                .collect();
            rows.sort();
            let rows = rows
                .into_iter()
                .map(|(age, id)| vec![iv(id), iv(age)])
                .collect();
            (sql, rows)
        }
        3 => {
            let d = p % 5;
            let sql = format!("SELECT id, name FROM users WHERE name LIKE 'user-{d}%' ORDER BY id");
            let prefix = format!("user-{d}");
            let rows = us
                .iter()
                .filter(|u| u.name.starts_with(&prefix))
                .map(|u| vec![iv(u.id), tv(u.name.clone())])
                .collect();
            (sql, rows)
        }
        4 => {
            let off = p % 20;
            let sql =
                format!("SELECT id, age FROM users ORDER BY age DESC, id ASC LIMIT 7 OFFSET {off}");
            let mut r = us.clone();
            r.sort_by(|a, b| b.age.cmp(&a.age).then(a.id.cmp(&b.id)));
            let rows = r
                .into_iter()
                .skip(off)
                .take(7)
                .map(|u| vec![iv(u.id), iv(u.age)])
                .collect();
            (sql, rows)
        }
        5 if p % 2 == 0 => {
            let sql = "SELECT id, age + 1, age * 2, age / 10 FROM users WHERE id < 25 ORDER BY id";
            let rows = us
                .iter()
                .filter(|u| u.id < 25)
                .map(|u| vec![iv(u.id), iv(u.age + 1), iv(u.age * 2), iv(u.age / 10)])
                .collect();
            (sql.to_string(), rows)
        }
        5 => {
            let lo = 18 + (p % 35) as i64;
            let sql =
                format!("SELECT DISTINCT age FROM users WHERE age >= {lo} ORDER BY age LIMIT 12");
            let mut ages: Vec<i64> = us.iter().filter(|u| u.age >= lo).map(|u| u.age).collect();
            ages.sort();
            ages.dedup();
            let rows = ages.into_iter().take(12).map(iv).map(|v| vec![v]).collect();
            (sql, rows)
        }
        6 => {
            let k = p as i64;
            let sql = format!(
                "SELECT count(*), sum(age), avg(age), min(age), max(age) FROM users WHERE id >= {k}"
            );
            let sel: Vec<&User> = us.iter().filter(|u| u.id >= k).collect();
            let count = sel.len() as i64;
            let sum: i64 = sel.iter().map(|u| u.age).sum();
            let avg = if count == 0 {
                Value::Null
            } else {
                fv(sum as f64 / count as f64)
            };
            let min = sel
                .iter()
                .map(|u| u.age)
                .min()
                .map(iv)
                .unwrap_or(Value::Null);
            let max = sel
                .iter()
                .map(|u| u.age)
                .max()
                .map(iv)
                .unwrap_or(Value::Null);
            (sql, vec![vec![iv(count), iv(sum), avg, min, max]])
        }
        7 => {
            let r = (p % 3) as i64;
            let sql = format!(
                "SELECT age / 10 AS decade, count(*), sum(age) FROM users WHERE id % 3 = {r} GROUP BY age / 10 ORDER BY decade"
            );
            let mut groups: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
            for u in us.iter().filter(|u| u.id % 3 == r) {
                let g = groups.entry(u.age / 10).or_insert((0, 0));
                g.0 += 1;
                g.1 += u.age;
            }
            let rows = groups
                .into_iter()
                .map(|(d, (c, s))| vec![iv(d), iv(c), iv(s)])
                .collect();
            (sql, rows)
        }
        8 => {
            let a = 18 + (p % 35) as i64;
            let sql = format!(
                "SELECT u.id, u.name, o.id, o.total FROM users u JOIN orders o ON o.user_id = u.id WHERE u.age >= {a} ORDER BY o.id LIMIT 20"
            );
            let mut rows: Vec<(i64, String, i64, f64)> = Vec::new();
            for o in &os {
                if let Some(u) = us.iter().find(|u| u.id == o.user_id) {
                    if u.age >= a {
                        rows.push((u.id, u.name.clone(), o.id, o.total));
                    }
                }
            }
            rows.sort_by_key(|r| r.2);
            let rows = rows
                .into_iter()
                .take(20)
                .map(|(uid, name, oid, total)| vec![iv(uid), tv(name), iv(oid), fv(total)])
                .collect();
            (sql, rows)
        }
        _ => {
            let sql = "SELECT u.id, count(*), sum(o.total), avg(o.total) FROM users u JOIN orders o ON o.user_id = u.id GROUP BY u.id HAVING count(*) >= 2 ORDER BY u.id".to_string();
            let mut groups: BTreeMap<i64, (i64, f64)> = BTreeMap::new();
            for o in &os {
                let g = groups.entry(o.user_id).or_insert((0, 0.0));
                g.0 += 1;
                g.1 += o.total;
            }
            let rows = groups
                .into_iter()
                .filter(|(_, (c, _))| *c >= 2)
                .map(|(uid, (c, sum))| vec![iv(uid), iv(c), fv(sum), fv(sum / c as f64)])
                .collect();
            (sql, rows)
        }
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => (x - y).abs() < 1e-9,
        _ => a == b,
    }
}

fn same_rows(a: &[Vec<Value>], b: &[Vec<Value>]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(ra, rb)| ra.len() == rb.len() && ra.iter().zip(rb).all(|(x, y)| same(x, y)))
}

#[test]
fn golden_five_hundred_queries_match_reference() {
    let (mut engine, dir) = setup();
    let mut session = Session::new(1);
    for i in 0..500 {
        let (sql, expected) = case(i);
        let result = engine
            .execute(&sql, &mut session)
            .unwrap_or_else(|e| panic!("query {i} failed: {sql}\n{e}"));
        if !same_rows(&result.rows, &expected) {
            panic!(
                "query {i} mismatch\nSQL: {sql}\nexpected: {:?}\nactual: {:?}",
                expected, result.rows
            );
        }
        assert_eq!(
            result.columns.len(),
            expected.first().map(|r| r.len()).unwrap_or(0)
        );
    }
    let _ = engine.db_mut().close();
    std::fs::remove_dir_all(dir).ok();
    let _ = user_row(&users()[0]);
}
