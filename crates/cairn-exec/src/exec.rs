//! Plan execution for SELECT plans. DML and DDL are executed by the engine,
//! which also owns index maintenance.

use crate::agg::aggregate;
use crate::expr::eval;
use crate::join::execute_join;
use crate::sort::sort_rows;
use cairn_btree::{BTree, Key};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;
use cairn_sql::plan::{BExpr, ColumnInfo, IndexPlan, Plan, PlanNode};
use cairn_txn::{Database, Snapshot};
use std::collections::{HashMap, HashSet};
use std::ops::Bound;

pub type IndexMap = HashMap<(u64, String), BTree>;

#[derive(Debug, Clone)]
pub struct SelectOutput {
    pub columns: Vec<ColumnInfo>,
    pub rows: Vec<Vec<Value>>,
}

pub fn execute_select(
    plan: &Plan,
    db: &mut Database,
    indexes: &IndexMap,
    snap: &Snapshot,
    max_rows: usize,
) -> Result<SelectOutput> {
    let columns = plan.columns();
    let rows = exec(plan, db, indexes, snap, max_rows)?;
    if rows.len() > max_rows {
        return Err(Error::limit(format!(
            "result set has {} rows; limit is {max_rows}",
            rows.len()
        )));
    }
    Ok(SelectOutput { columns, rows })
}

fn exec(
    plan: &Plan,
    db: &mut Database,
    indexes: &IndexMap,
    snap: &Snapshot,
    max_rows: usize,
) -> Result<Vec<Vec<Value>>> {
    match &plan.node {
        PlanNode::Values { rows, .. } => Ok(rows.clone()),
        PlanNode::Scan {
            table_id,
            columns,
            filter,
            index,
            table,
            ..
        } => {
            let mut rows: Vec<Vec<Value>> = if let Some(ix) = index {
                match indexes.get(&(*table_id, ix.index_name.clone())) {
                    Some(tree) => scan_index(db, tree, ix, *table_id, snap)?,
                    None => db
                        .scan_with_snapshot(snap, *table_id)?
                        .into_iter()
                        .map(|r| r.row.values)
                        .collect(),
                }
            } else {
                db.scan_with_snapshot(snap, *table_id)?
                    .into_iter()
                    .map(|r| r.row.values)
                    .collect()
            };
            if let Some(f) = filter {
                let mut kept = Vec::with_capacity(rows.len());
                for r in rows {
                    if eval(f, &r)?.is_true() {
                        kept.push(r);
                    }
                    if kept.len() > max_rows {
                        return Err(Error::limit("scan buffer exceeds row limit"));
                    }
                }
                rows = kept;
            }
            if rows.len() > max_rows {
                return Err(Error::limit("scan exceeds row limit"));
            }
            let _ = (columns, table);
            Ok(rows)
        }
        PlanNode::Filter { input, predicate } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            let mut kept = Vec::with_capacity(rows.len());
            for r in rows {
                if eval(predicate, &r)?.is_true() {
                    kept.push(r);
                }
            }
            Ok(kept)
        }
        PlanNode::Project { input, items } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let mut projected = Vec::with_capacity(items.len());
                for item in items {
                    projected.push(eval(&item.expr, &r)?);
                }
                out.push(projected);
            }
            Ok(out)
        }
        PlanNode::Join {
            left,
            right,
            kind,
            on,
            algo,
        } => {
            let left_rows = exec(left, db, indexes, snap, max_rows)?;
            let right_rows = exec(right, db, indexes, snap, max_rows)?;
            let left_len = left.columns().len();
            let right_len = right.columns().len();
            let out = execute_join(
                left_rows,
                right_rows,
                on.as_ref(),
                *kind,
                *algo,
                left_len,
                right_len,
            )?;
            if out.len() > max_rows {
                return Err(Error::limit("join result exceeds row limit"));
            }
            Ok(out)
        }
        PlanNode::Aggregate {
            input,
            group_by,
            aggs,
            ..
        } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            let out = aggregate(rows, group_by, aggs)?;
            if out.len() > max_rows {
                return Err(Error::limit("aggregate result exceeds row limit"));
            }
            Ok(out)
        }
        PlanNode::Sort { input, keys } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            sort_rows(rows, keys)
        }
        PlanNode::Distinct { input } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            let mut seen: HashSet<Vec<Value>> = HashSet::new();
            let mut out = Vec::new();
            for r in rows {
                if seen.insert(r.clone()) {
                    out.push(r);
                }
            }
            Ok(out)
        }
        PlanNode::Limit {
            input,
            limit,
            offset,
        } => {
            let rows = exec(input, db, indexes, snap, max_rows)?;
            let out: Vec<Vec<Value>> = rows
                .into_iter()
                .skip(*offset)
                .take(limit.unwrap_or(usize::MAX))
                .collect();
            Ok(out)
        }
        PlanNode::Insert { .. } | PlanNode::Update { .. } | PlanNode::Delete { .. } => {
            Err(Error::invalid("write plan passed to the read executor"))
        }
    }
}

fn scan_index(
    db: &mut Database,
    tree: &BTree,
    ix: &IndexPlan,
    table_id: u64,
    snap: &Snapshot,
) -> Result<Vec<Vec<Value>>> {
    let lower = key_bound(&ix.lower, false, ix.unique)?;
    let upper = key_bound(&ix.upper, true, ix.unique)?;
    let entries = tree.range(db.buffer_mut(), lower, upper)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, row_id) in entries {
        if !seen.insert(row_id) {
            continue;
        }
        if let Some(row) = db.get_row_with_snapshot(snap, table_id, row_id)? {
            out.push(row.row.values);
        }
    }
    Ok(out)
}

fn key_bound(b: &Bound<Value>, upper: bool, unique: bool) -> Result<Bound<Key>> {
    let key = |v: &Value| -> Result<Key> {
        let base = Key::from_value(v)?;
        Ok(if unique {
            base
        } else if upper {
            base.prefix_high()
        } else {
            base.prefix_low()
        })
    };
    match b {
        Bound::Unbounded => Ok(Bound::Unbounded),
        Bound::Included(v) => {
            if unique {
                Ok(Bound::Included(key(v)?))
            } else if upper {
                Ok(Bound::Included(key(v)?))
            } else {
                Ok(Bound::Included(key(v)?))
            }
        }
        Bound::Excluded(v) => {
            if unique {
                Ok(Bound::Excluded(key(v)?))
            } else if upper {
                Ok(Bound::Excluded(Key::from_value(v)?.prefix_low()))
            } else {
                Ok(Bound::Excluded(Key::from_value(v)?.prefix_high()))
            }
        }
    }
}

/// Evaluate a filter row-by-row without collecting (used by DML target scans).
pub fn filter_true(expr: &BExpr, row: &[Value]) -> Result<bool> {
    Ok(eval(expr, row)?.is_true())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_sql::parser::parse_sql;
    use cairn_sql::plan::*;
    use cairn_sql::Statement;

    #[test]
    fn executes_values_project_filter() {
        let stmt = parse_sql("SELECT a + 1 FROM (SELECT 1) x").ok();
        assert!(stmt.is_none());
        let values = Plan::new(
            PlanNode::Values {
                rows: vec![
                    vec![Value::Int(1)],
                    vec![Value::Int(2)],
                    vec![Value::Int(3)],
                ],
                columns: vec![ColumnInfo::new(
                    None,
                    "x",
                    cairn_pager::types::DataType::Int,
                )],
            },
            3,
        );
        let filter = Plan::new(
            PlanNode::Filter {
                input: Box::new(values),
                predicate: BExpr::Binary {
                    op: cairn_sql::ast::BinaryOp::Gt,
                    left: Box::new(BExpr::Column(0)),
                    right: Box::new(BExpr::Literal(Value::Int(1))),
                },
            },
            2,
        );
        let project = Plan::new(
            PlanNode::Project {
                input: Box::new(filter),
                items: vec![ProjectItem {
                    name: "y".into(),
                    expr: BExpr::Binary {
                        op: cairn_sql::ast::BinaryOp::Add,
                        left: Box::new(BExpr::Column(0)),
                        right: Box::new(BExpr::Literal(Value::Int(10))),
                    },
                    ty: cairn_pager::types::DataType::Int,
                }],
            },
            2,
        );
        let st = match parse_sql("SELECT 1").unwrap() {
            Statement::Select(s) => s,
            _ => unreachable!(),
        };
        let _ = st;
        let dbdir = std::env::temp_dir().join(format!("cairn-exec-{}", std::process::id()));
        std::fs::create_dir_all(&dbdir).unwrap();
        let mut db = Database::open(cairn_txn::DbConfig {
            dir: dbdir.clone(),
            buffer_pages: 16,
            wal_sync: false,
        })
        .unwrap();
        let snap = db.read_snapshot();
        let out = execute_select(&project, &mut db, &IndexMap::new(), &snap, 100).unwrap();
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.rows[0][0], Value::Int(12));
        std::fs::remove_dir_all(dbdir).ok();
    }
}
