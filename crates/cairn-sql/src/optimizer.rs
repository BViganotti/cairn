//! Cost and selectivity estimation, predicate utilities, and index selection.
//! Estimates are derived from real row counts and per-column histograms built
//! by the executor; no fixed fake plans are used.

use crate::ast::BinaryOp;
use crate::plan::{BExpr, IndexPlan, StatsMap, TableStats};
use cairn_pager::catalog::TableMeta;
use cairn_pager::types::Value;
use std::ops::Bound;

/// Maps plan columns back to catalog tables and local column indexes.
#[derive(Debug, Clone, Default)]
pub struct ColumnStatsMap {
    pub table_of: Vec<u64>,
    pub local: Vec<usize>,
}

impl ColumnStatsMap {
    pub fn for_table(table: u64, n: usize) -> Self {
        ColumnStatsMap {
            table_of: vec![table; n],
            local: (0..n).collect(),
        }
    }
}

pub fn split_conjuncts(expr: &BExpr) -> Vec<BExpr> {
    match expr {
        BExpr::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => {
            let mut out = split_conjuncts(left);
            out.extend(split_conjuncts(right));
            out
        }
        other => vec![other.clone()],
    }
}

pub fn combine_and(exprs: &[BExpr]) -> Option<BExpr> {
    let mut it = exprs.iter().cloned();
    let mut acc = it.next()?;
    for e in it {
        acc = BExpr::Binary {
            op: BinaryOp::And,
            left: Box::new(acc),
            right: Box::new(e),
        };
    }
    Some(acc)
}

pub fn expr_columns(expr: &BExpr, out: &mut Vec<usize>) {
    match expr {
        BExpr::Column(i) => {
            if !out.contains(i) {
                out.push(*i);
            }
        }
        BExpr::Literal(_) => {}
        BExpr::Unary { expr, .. } | BExpr::IsNull { expr, .. } => expr_columns(expr, out),
        BExpr::Binary { left, right, .. } => {
            expr_columns(left, out);
            expr_columns(right, out);
        }
        BExpr::Function { args, .. } => {
            for a in args {
                expr_columns(a, out);
            }
        }
        BExpr::InList { expr, list, .. } => {
            expr_columns(expr, out);
            for a in list {
                expr_columns(a, out);
            }
        }
        BExpr::Between {
            expr, low, high, ..
        } => {
            expr_columns(expr, out);
            expr_columns(low, out);
            expr_columns(high, out);
        }
        BExpr::Like { expr, pattern, .. } => {
            expr_columns(expr, out);
            expr_columns(pattern, out);
        }
    }
}

fn literal(expr: &BExpr) -> Option<&Value> {
    match expr {
        BExpr::Literal(v) => Some(v),
        _ => None,
    }
}

fn distinct_count(ctx: &ColumnStatsMap, stats: &StatsMap, col: usize) -> Option<u64> {
    let table = *ctx.table_of.get(col)?;
    let local = *ctx.local.get(col)?;
    stats
        .get(&table)
        .and_then(|s| s.distinct.get(&local).copied())
}

fn null_count(ctx: &ColumnStatsMap, stats: &StatsMap, col: usize) -> Option<u64> {
    let table = *ctx.table_of.get(col)?;
    let local = *ctx.local.get(col)?;
    stats.get(&table).and_then(|s| s.nulls.get(&local).copied())
}

fn row_count(ctx: &ColumnStatsMap, stats: &StatsMap, col: usize) -> u64 {
    ctx.table_of
        .get(col)
        .and_then(|t| stats.get(t))
        .map(|s| s.rows)
        .unwrap_or(0)
        .max(1)
}

fn histogram_fraction(hist: &[(Value, u64)], v: &Value) -> Option<f64> {
    if hist.is_empty() {
        return None;
    }
    let total = hist.last()?.1.max(1) as f64;
    let mut prev = 0u64;
    for (bound, cumulative) in hist {
        if v <= bound {
            let within = cumulative.saturating_sub(prev);
            let span = (within as f64).max(1.0);
            return Some(((prev as f64 + span * 0.5) / total).clamp(0.0, 1.0));
        }
        prev = *cumulative;
    }
    Some(1.0)
}

fn range_selectivity(
    ctx: &ColumnStatsMap,
    stats: &StatsMap,
    col: usize,
    op: BinaryOp,
    v: &Value,
) -> f64 {
    let table = ctx.table_of.get(col).copied().unwrap_or(0);
    let local = ctx.local.get(col).copied().unwrap_or(0);
    if let Some(s) = stats.get(&table) {
        if let Some(hist) = s.histogram.get(&local) {
            if let Some(frac) = histogram_fraction(hist, v) {
                return match op {
                    BinaryOp::Lt | BinaryOp::LtEq => frac.max(0.001),
                    BinaryOp::Gt | BinaryOp::GtEq => (1.0 - frac).max(0.001),
                    _ => 0.33,
                };
            }
        }
    }
    0.33
}

pub fn selectivity(expr: &BExpr, ctx: &ColumnStatsMap, stats: &StatsMap) -> f64 {
    let s = match expr {
        BExpr::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => selectivity(left, ctx, stats) * selectivity(right, ctx, stats),
        BExpr::Binary {
            op: BinaryOp::Or,
            left,
            right,
        } => {
            let l = selectivity(left, ctx, stats);
            let r = selectivity(right, ctx, stats);
            (l + r - l * r).clamp(0.000001, 1.0)
        }
        BExpr::Unary {
            op: crate::ast::UnaryOp::Not,
            expr,
        } => 1.0 - selectivity(expr, ctx, stats),
        BExpr::Binary { op, left, right } => match (left.as_ref(), right.as_ref()) {
            (BExpr::Column(c), other) if literal(other).is_some() => match op {
                BinaryOp::Eq => 1.0 / distinct_count(ctx, stats, *c).unwrap_or(10).max(1) as f64,
                BinaryOp::NotEq => {
                    1.0 - 1.0 / distinct_count(ctx, stats, *c).unwrap_or(10).max(1) as f64
                }
                BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                    range_selectivity(ctx, stats, *c, *op, literal(other).unwrap())
                }
                _ => 0.5,
            },
            (other, BExpr::Column(c)) if literal(other).is_some() => {
                let rev = match op {
                    BinaryOp::Lt => BinaryOp::Gt,
                    BinaryOp::LtEq => BinaryOp::GtEq,
                    BinaryOp::Gt => BinaryOp::Lt,
                    BinaryOp::GtEq => BinaryOp::LtEq,
                    x => *x,
                };
                selectivity(
                    &BExpr::Binary {
                        op: rev,
                        left: Box::new(BExpr::Column(*c)),
                        right: Box::new(other.clone()),
                    },
                    ctx,
                    stats,
                )
            }
            (BExpr::Column(a), BExpr::Column(b)) if op == &BinaryOp::Eq => {
                let da = distinct_count(ctx, stats, *a).unwrap_or(10).max(1);
                let db = distinct_count(ctx, stats, *b).unwrap_or(10).max(1);
                1.0 / da.max(db) as f64
            }
            _ => 0.1,
        },
        BExpr::IsNull {
            expr: inner,
            negated,
        } => {
            if let BExpr::Column(c) = inner.as_ref() {
                let rows = row_count(ctx, stats, *c) as f64;
                let nulls = null_count(ctx, stats, *c).unwrap_or(0) as f64;
                let frac = (nulls / rows).clamp(0.0, 1.0);
                if *negated {
                    1.0 - frac
                } else {
                    frac.max(0.001)
                }
            } else {
                0.1
            }
        }
        BExpr::InList {
            expr,
            list,
            negated,
        } => {
            let base = if let BExpr::Column(c) = expr.as_ref() {
                let d = distinct_count(ctx, stats, *c).unwrap_or(10).max(1) as f64;
                (list.len() as f64 / d).clamp(0.0, 1.0)
            } else {
                0.1
            };
            if *negated {
                (1.0 - base).max(0.001)
            } else {
                base.max(0.001)
            }
        }
        BExpr::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let base = if let (BExpr::Column(c), BExpr::Literal(lo), BExpr::Literal(hi)) =
                (expr.as_ref(), low.as_ref(), high.as_ref())
            {
                let a = range_selectivity(ctx, stats, *c, BinaryOp::Lt, lo);
                let b = range_selectivity(ctx, stats, *c, BinaryOp::LtEq, hi);
                (b - a).abs().max(0.001)
            } else {
                prev_eq_width(low, high)
            };
            if *negated {
                (1.0 - base).max(0.001)
            } else {
                base
            }
        }
        BExpr::Like { .. } => 0.1,
        BExpr::Literal(Value::Bool(true)) => 1.0,
        BExpr::Literal(Value::Bool(false)) => 0.0,
        _ => 0.5,
    };
    s.clamp(0.000001, 1.0)
}

fn prev_eq_width(_low: &BExpr, _high: &BExpr) -> f64 {
    0.1
}

/// Determine if a predicate is an equality join between the two sides.
pub fn is_equi_join(expr: &BExpr, left_len: usize) -> bool {
    split_conjuncts(expr).iter().any(|c| {
        if let BExpr::Binary {
            op: BinaryOp::Eq,
            left,
            right,
        } = c
        {
            match (left.as_ref(), right.as_ref()) {
                (BExpr::Column(a), BExpr::Column(b)) => (*a < left_len) != (*b < left_len),
                _ => false,
            }
        } else {
            false
        }
    })
}

pub fn join_selectivity(expr: &BExpr, ctx: &ColumnStatsMap, stats: &StatsMap) -> f64 {
    selectivity(expr, ctx, stats)
}

/// Pick a usable B+tree index for a scan filter. The residual filter remains in
/// the plan, so an index lookup can never change results.
pub fn find_index(table: &TableMeta, filter: &BExpr, _stats: &TableStats) -> Option<IndexPlan> {
    for conjunct in split_conjuncts(filter) {
        for ix in &table.indexes {
            let col = ix.column;
            let (lower, upper) = match &conjunct {
                BExpr::Binary { op, left, right } => match (left.as_ref(), right.as_ref()) {
                    (BExpr::Column(c), BExpr::Literal(v)) if *c == col => match op {
                        BinaryOp::Eq => (Bound::Included(v.clone()), Bound::Included(v.clone())),
                        BinaryOp::Lt => (Bound::Unbounded, Bound::Excluded(v.clone())),
                        BinaryOp::LtEq => (Bound::Unbounded, Bound::Included(v.clone())),
                        BinaryOp::Gt => (Bound::Excluded(v.clone()), Bound::Unbounded),
                        BinaryOp::GtEq => (Bound::Included(v.clone()), Bound::Unbounded),
                        _ => continue,
                    },
                    (BExpr::Literal(v), BExpr::Column(c)) if *c == col => match op {
                        BinaryOp::Eq => (Bound::Included(v.clone()), Bound::Included(v.clone())),
                        BinaryOp::Lt => (Bound::Excluded(v.clone()), Bound::Unbounded),
                        BinaryOp::LtEq => (Bound::Included(v.clone()), Bound::Unbounded),
                        BinaryOp::Gt => (Bound::Unbounded, Bound::Excluded(v.clone())),
                        BinaryOp::GtEq => (Bound::Unbounded, Bound::Included(v.clone())),
                        _ => continue,
                    },
                    _ => continue,
                },
                BExpr::Between {
                    expr,
                    low,
                    high,
                    negated: false,
                } => match (expr.as_ref(), low.as_ref(), high.as_ref()) {
                    (BExpr::Column(c), BExpr::Literal(lo), BExpr::Literal(hi)) if *c == col => {
                        (Bound::Included(lo.clone()), Bound::Included(hi.clone()))
                    }
                    _ => continue,
                },
                _ => continue,
            };
            let empty = match (&lower, &upper) {
                (Bound::Included(a), Bound::Included(b)) if a > b => true,
                _ => false,
            };
            if empty {
                // The predicate is unsatisfiable; a range on the index is still
                // correct, so keep it.
            }
            return Some(IndexPlan {
                index_name: ix.name.clone(),
                root: ix.root,
                unique: ix.unique,
                lower,
                upper,
            });
        }
    }
    None
}

pub fn estimate_index_rows(
    ix: &IndexPlan,
    filter: &BExpr,
    ctx: &ColumnStatsMap,
    stats: &StatsMap,
    scan_rows: u64,
) -> u64 {
    if ix.unique
        && matches!(&ix.lower, Bound::Included(_))
        && matches!(&ix.upper, Bound::Included(_))
    {
        return 1;
    }
    let sel = selectivity(filter, ctx, stats);
    ((scan_rows as f64 * sel).round() as u64).min(scan_rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::catalog::Catalog;
    use cairn_pager::types::{Column, DataType, Schema};

    fn table() -> TableMeta {
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("age", DataType::Int, true),
        ])
        .unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema, 2).unwrap();
        cat.add_index("t", "t_id", 0, 10, true).unwrap();
        cat.tables[0].clone()
    }

    #[test]
    fn splits_and_combines_conjuncts() {
        let e = BExpr::Binary {
            op: BinaryOp::And,
            left: Box::new(BExpr::Literal(Value::Bool(true))),
            right: Box::new(BExpr::Binary {
                op: BinaryOp::And,
                left: Box::new(BExpr::Literal(Value::Bool(true))),
                right: Box::new(BExpr::Literal(Value::Bool(false))),
            }),
        };
        let parts = split_conjuncts(&e);
        assert_eq!(parts.len(), 3);
        assert!(combine_and(&parts).is_some());
    }

    #[test]
    fn index_selection_for_equality_and_range() {
        let t = table();
        let eq = BExpr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(BExpr::Column(0)),
            right: Box::new(BExpr::Literal(Value::Int(5))),
        };
        let ix = find_index(&t, &eq, &TableStats::default()).unwrap();
        assert_eq!(ix.index_name, "t_id");
        assert!(ix.unique);
        let range = BExpr::Binary {
            op: BinaryOp::Gt,
            left: Box::new(BExpr::Column(0)),
            right: Box::new(BExpr::Literal(Value::Int(5))),
        };
        assert!(find_index(&t, &range, &TableStats::default()).is_some());
        let no = BExpr::Binary {
            op: BinaryOp::Gt,
            left: Box::new(BExpr::Column(1)),
            right: Box::new(BExpr::Literal(Value::Int(5))),
        };
        assert!(find_index(&t, &no, &TableStats::default()).is_none());
    }

    #[test]
    fn selectivity_is_bounded() {
        let ctx = ColumnStatsMap::for_table(1, 2);
        let mut stats = StatsMap::new();
        let mut ts = TableStats::default();
        ts.rows = 100;
        ts.distinct.insert(0, 100);
        ts.distinct.insert(1, 10);
        stats.insert(1, ts);
        let eq = BExpr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(BExpr::Column(0)),
            right: Box::new(BExpr::Literal(Value::Int(1))),
        };
        let s = selectivity(&eq, &ctx, &stats);
        assert!((s - 0.01).abs() < 1e-9);
        assert!((0.0..=1.0).contains(&s));
    }
}
