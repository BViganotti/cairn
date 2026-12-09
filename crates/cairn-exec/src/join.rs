//! Hash and nested-loop joins. Left joins pad the right side with NULLs.

use crate::expr::eval;
use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;
use cairn_sql::ast::BinaryOp;
use cairn_sql::optimizer::split_conjuncts;
use cairn_sql::plan::{BExpr, JoinAlgo, PlanJoinKind};
use std::collections::HashMap;

pub const MAX_JOIN_OUTPUT: usize = 5_000_000;

pub fn equi_keys(on: &BExpr, left_len: usize) -> Vec<(usize, usize)> {
    let mut keys = Vec::new();
    for c in split_conjuncts(on) {
        if let BExpr::Binary {
            op: BinaryOp::Eq,
            left,
            right,
        } = c
        {
            match (left.as_ref(), right.as_ref()) {
                (BExpr::Column(a), BExpr::Column(b)) => {
                    if *a < left_len && *b >= left_len {
                        keys.push((*a, *b - left_len));
                    } else if *b < left_len && *a >= left_len {
                        keys.push((*b, *a - left_len));
                    }
                }
                _ => {}
            }
        }
    }
    keys
}

pub fn execute_join(
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
    on: Option<&BExpr>,
    kind: PlanJoinKind,
    algo: JoinAlgo,
    left_len: usize,
    right_len: usize,
) -> Result<Vec<Vec<Value>>> {
    let pairs = left.len().saturating_mul(right.len());
    if pairs > MAX_JOIN_OUTPUT.saturating_mul(4) {
        return Err(Error::limit(format!(
            "join would examine {pairs} row pairs; limit is {}",
            MAX_JOIN_OUTPUT * 4
        )));
    }
    let keys = on.map(|e| equi_keys(e, left_len)).unwrap_or_default();
    if algo == JoinAlgo::Hash && !keys.is_empty() && kind != PlanJoinKind::Cross {
        return hash_join(left, right, on, kind, &keys, left_len, right_len);
    }
    nested_loop(left, right, on, kind, left_len, right_len)
}

fn combine(left: &[Value], right: &[Value]) -> Vec<Value> {
    let mut row = Vec::with_capacity(left.len() + right.len());
    row.extend_from_slice(left);
    row.extend_from_slice(right);
    row
}

fn null_pad(left: &[Value], right_len: usize) -> Vec<Value> {
    let mut row = Vec::with_capacity(left.len() + right_len);
    row.extend_from_slice(left);
    row.extend(std::iter::repeat(Value::Null).take(right_len));
    row
}

fn nested_loop(
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
    on: Option<&BExpr>,
    kind: PlanJoinKind,
    left_len: usize,
    right_len: usize,
) -> Result<Vec<Vec<Value>>> {
    let mut out = Vec::new();
    for l in &left {
        let mut matched = false;
        for r in &right {
            let row = combine(l, r);
            let ok = match on {
                Some(e) => eval(e, &row)?.is_true(),
                None => true,
            };
            if ok {
                matched = true;
                out.push(row);
                if out.len() > MAX_JOIN_OUTPUT {
                    return Err(Error::limit("join output exceeds limit"));
                }
            }
        }
        if kind == PlanJoinKind::Left && !matched {
            out.push(null_pad(l, right_len));
            if out.len() > MAX_JOIN_OUTPUT {
                return Err(Error::limit("join output exceeds limit"));
            }
        }
    }
    let _ = left_len;
    Ok(out)
}

fn hash_join(
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
    on: Option<&BExpr>,
    kind: PlanJoinKind,
    keys: &[(usize, usize)],
    left_len: usize,
    right_len: usize,
) -> Result<Vec<Vec<Value>>> {
    let mut table: HashMap<Vec<Value>, Vec<usize>> = HashMap::new();
    for (i, r) in right.iter().enumerate() {
        let mut key = Vec::with_capacity(keys.len());
        let mut has_null = false;
        for (_, ri) in keys {
            let v = r.get(*ri).cloned().unwrap_or(Value::Null);
            if v.is_null() {
                has_null = true;
                break;
            }
            key.push(v);
        }
        if !has_null {
            table.entry(key).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    for l in &left {
        let mut key = Vec::with_capacity(keys.len());
        let mut has_null = false;
        for (li, _) in keys {
            let v = l.get(*li).cloned().unwrap_or(Value::Null);
            if v.is_null() {
                has_null = true;
                break;
            }
            key.push(v);
        }
        let mut matched = false;
        if !has_null {
            if let Some(candidates) = table.get(&key) {
                for idx in candidates {
                    let row = combine(l, &right[*idx]);
                    let ok = match on {
                        Some(e) => eval(e, &row)?.is_true(),
                        None => true,
                    };
                    if ok {
                        matched = true;
                        out.push(row);
                        if out.len() > MAX_JOIN_OUTPUT {
                            return Err(Error::limit("join output exceeds limit"));
                        }
                    }
                }
            }
        }
        if kind == PlanJoinKind::Left && !matched {
            out.push(null_pad(l, right_len));
        }
    }
    let _ = left_len;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(v: i64) -> Vec<Value> {
        vec![Value::Int(v)]
    }

    #[test]
    fn hash_join_and_left_padding() {
        let left = vec![
            vec![Value::Int(1), Value::Text("a".into())],
            vec![Value::Int(2), Value::Text("b".into())],
        ];
        let right = vec![
            vec![Value::Int(1), Value::Int(10)],
            vec![Value::Int(3), Value::Int(30)],
        ];
        let on = BExpr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(BExpr::Column(0)),
            right: Box::new(BExpr::Column(2)),
        };
        let out = execute_join(
            left.clone(),
            right.clone(),
            Some(&on),
            PlanJoinKind::Inner,
            JoinAlgo::Hash,
            2,
            2,
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][3], Value::Int(10));
        let out = execute_join(
            left,
            right,
            Some(&on),
            PlanJoinKind::Left,
            JoinAlgo::NestedLoop,
            2,
            2,
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1][3], Value::Null);
        let _ = row(1);
    }

    #[test]
    fn cross_join_size_guard() {
        let left = vec![vec![Value::Int(1)]; 100];
        let right = vec![vec![Value::Int(1)]; 100];
        let out = execute_join(
            left,
            right,
            None,
            PlanJoinKind::Cross,
            JoinAlgo::NestedLoop,
            1,
            1,
        )
        .unwrap();
        assert_eq!(out.len(), 10000);
    }
}
