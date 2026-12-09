//! Statistics collection for the optimizer. Memory is bounded: at most
//! `MAX_DISTINCT` distinct values and `SAMPLE` values per column are retained.

use cairn_pager::error::Result;
use cairn_pager::types::Value;
use cairn_sql::plan::{StatsMap, TableStats};
use cairn_txn::Database;
use std::collections::HashSet;

pub const MAX_DISTINCT: usize = 4096;
pub const SAMPLE: usize = 4096;
pub const HIST_BUCKETS: usize = 32;

pub fn build_stats(db: &mut Database) -> Result<StatsMap> {
    let snap = db.read_snapshot();
    let mut out = StatsMap::new();
    let tables: Vec<(u64, usize)> = db
        .catalog()
        .tables
        .iter()
        .map(|t| (t.id, t.schema.columns.len()))
        .collect();
    for (table_id, ncols) in tables {
        let rows = db.scan_with_snapshot(&snap, table_id)?;
        let mut stats = TableStats {
            rows: rows.len() as u64,
            ..Default::default()
        };
        let mut distinct: Vec<HashSet<Value>> = (0..ncols).map(|_| HashSet::new()).collect();
        let mut samples: Vec<Vec<Value>> = vec![Vec::new(); ncols];
        let mut lcg = 0x9e37_79b9_7f4a_7c15u64 ^ table_id;
        for (ri, row) in rows.iter().enumerate() {
            for (ci, v) in row.row.values.iter().enumerate() {
                if ci >= ncols {
                    break;
                }
                if v.is_null() {
                    *stats.nulls.entry(ci).or_insert(0) += 1;
                    continue;
                }
                if distinct[ci].len() < MAX_DISTINCT {
                    distinct[ci].insert(v.clone());
                }
                let replace = if samples[ci].len() < SAMPLE {
                    true
                } else {
                    lcg = lcg
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (lcg % (ri as u64 + 1)) < SAMPLE as u64
                };
                if replace {
                    if samples[ci].len() < SAMPLE {
                        samples[ci].push(v.clone());
                    } else {
                        lcg = lcg
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        let slot = (lcg as usize) % SAMPLE;
                        samples[ci][slot] = v.clone();
                    }
                }
                match stats.min.get(&ci) {
                    Some(m) if v >= m => {}
                    _ => {
                        stats.min.insert(ci, v.clone());
                    }
                }
                match stats.max.get(&ci) {
                    Some(m) if v <= m => {}
                    _ => {
                        stats.max.insert(ci, v.clone());
                    }
                }
            }
        }
        for ci in 0..ncols {
            stats.distinct.insert(ci, distinct[ci].len() as u64);
            let mut sample = samples[ci].clone();
            if sample.is_empty() {
                continue;
            }
            sample.sort();
            let mut hist = Vec::new();
            let step = (sample.len() / HIST_BUCKETS).max(1);
            let mut i = step - 1;
            while i < sample.len() {
                let frac = (i + 1) as f64 / sample.len() as f64;
                let cumulative = (frac * stats.rows as f64).round() as u64;
                hist.push((sample[i].clone(), cumulative));
                i += step;
            }
            if hist.is_empty() {
                hist.push((sample[sample.len() - 1].clone(), stats.rows));
            } else if hist.last().map(|(_, c)| *c < stats.rows).unwrap_or(true) {
                hist.push((sample[sample.len() - 1].clone(), stats.rows));
            }
            stats.histogram.insert(ci, hist);
        }
        out.insert(table_id, stats);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::types::{Column, DataType, Row, Schema};
    use cairn_txn::{DbConfig, Isolation};

    #[test]
    fn stats_are_bounded_and_real() {
        let dir = std::env::temp_dir().join(format!(
            "cairn-stats-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Database::open(DbConfig {
            dir: dir.clone(),
            buffer_pages: 32,
            wal_sync: false,
        })
        .unwrap();
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("name", DataType::Text, true),
        ])
        .unwrap();
        let t = db.create_table("t", schema).unwrap();
        let tx = db.begin(Isolation::Snapshot);
        for i in 0..200 {
            let row = Row::new(vec![
                Value::Int(i),
                if i % 2 == 0 {
                    Value::Text("even".into())
                } else {
                    Value::Null
                },
            ]);
            db.insert_row(tx, t.id, &row).unwrap();
        }
        db.commit(tx).unwrap();
        let stats = build_stats(&mut db).unwrap();
        let s = stats.get(&t.id).unwrap();
        assert_eq!(s.rows, 200);
        assert_eq!(s.distinct.get(&0), Some(&200));
        assert_eq!(s.nulls.get(&1), Some(&100));
        assert!(s.histogram.contains_key(&0));
        std::fs::remove_dir_all(dir).ok();
    }
}
