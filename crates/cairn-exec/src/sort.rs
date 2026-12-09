//! ORDER BY implementation. Sort keys are evaluated once per row before a
//! stable comparison sort.

use crate::expr::{eval, sort_cmp};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;
use cairn_sql::plan::SortKey;
use std::cmp::Ordering;

pub fn sort_rows(rows: Vec<Vec<Value>>, keys: &[SortKey]) -> Result<Vec<Vec<Value>>> {
    if keys.is_empty() {
        return Ok(rows);
    }
    let mut decorated: Vec<(Vec<Value>, Vec<Value>)> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut k = Vec::with_capacity(keys.len());
        for key in keys {
            k.push(eval(&key.expr, &row)?);
        }
        decorated.push((k, row));
        if decorated.len() > 10_000_000 {
            return Err(Error::limit("sort input exceeds limit"));
        }
    }
    let keys_meta: Vec<(bool, bool)> = keys.iter().map(|k| (k.asc, k.nulls_first)).collect();
    decorated.sort_by(|a, b| {
        for (i, (asc, nulls_first)) in keys_meta.iter().enumerate() {
            let o = sort_cmp(&a.0[i], &b.0[i], *asc, *nulls_first);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
    Ok(decorated.into_iter().map(|(_, r)| r).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_sql::plan::BExpr;

    #[test]
    fn sorts_desc_with_nulls_last() {
        let rows = vec![
            vec![Value::Int(1)],
            vec![Value::Null],
            vec![Value::Int(3)],
            vec![Value::Int(2)],
        ];
        let out = sort_rows(
            rows,
            &[SortKey {
                expr: BExpr::Column(0),
                asc: false,
                nulls_first: false,
            }],
        )
        .unwrap();
        assert_eq!(out[0][0], Value::Int(3));
        assert_eq!(out[3][0], Value::Null);
    }
}
