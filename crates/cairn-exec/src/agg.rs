//! Sort-based aggregation: GROUP BY keys are ordered deterministically, then
//! each group is folded. Handles COUNT/SUM/AVG/MIN/MAX and DISTINCT.

use crate::expr::{compare, eval};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;
use cairn_sql::plan::{AggFunc, AggSpec, BExpr};
use std::cmp::Ordering;
use std::collections::HashSet;

fn cmp_key(a: &[Value], b: &[Value]) -> Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = x.total_cmp(y);
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

pub fn aggregate(
    rows: Vec<Vec<Value>>,
    group_by: &[BExpr],
    aggs: &[AggSpec],
) -> Result<Vec<Vec<Value>>> {
    if group_by.is_empty() {
        let out = compute_group(&rows, aggs)?;
        return Ok(vec![out]);
    }
    let mut decorated: Vec<(Vec<Value>, Vec<Value>)> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut key = Vec::with_capacity(group_by.len());
        for g in group_by {
            key.push(eval(g, &row)?);
        }
        decorated.push((key, row));
    }
    decorated.sort_by(|a, b| cmp_key(&a.0, &b.0));
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < decorated.len() {
        let mut end = start + 1;
        while end < decorated.len()
            && cmp_key(&decorated[start].0, &decorated[end].0) == Ordering::Equal
        {
            end += 1;
        }
        let group_rows: Vec<Vec<Value>> = decorated[start..end]
            .iter()
            .map(|(_, r)| r.clone())
            .collect();
        let mut row = decorated[start].0.clone();
        row.extend(compute_group(&group_rows, aggs)?);
        out.push(row);
        start = end;
        if out.len() > 10_000_000 {
            return Err(Error::limit("aggregate produced too many groups"));
        }
    }
    Ok(out)
}

fn compute_group(rows: &[Vec<Value>], aggs: &[AggSpec]) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(aggs.len());
    for spec in aggs {
        out.push(compute_agg(rows, spec)?);
    }
    Ok(out)
}

fn compute_agg(rows: &[Vec<Value>], spec: &AggSpec) -> Result<Value> {
    if spec.func == AggFunc::Count && spec.arg.is_none() {
        return Ok(Value::Int(rows.len() as i64));
    }
    let arg = spec
        .arg
        .as_ref()
        .ok_or_else(|| Error::invalid("aggregate is missing an argument"))?;
    let mut seen: HashSet<Vec<Value>> = HashSet::new();
    let mut count: u64 = 0;
    let mut sum_i: i64 = 0;
    let mut sum_f: f64 = 0.0;
    let mut use_float = false;
    let mut min: Option<Value> = None;
    let mut max: Option<Value> = None;
    for row in rows {
        let v = eval(arg, row)?;
        if v.is_null() {
            continue;
        }
        if spec.distinct {
            let key = vec![v.clone()];
            if !seen.insert(key) {
                continue;
            }
        }
        count += 1;
        match spec.func {
            AggFunc::Count => {}
            AggFunc::Sum | AggFunc::Avg => match &v {
                Value::Int(i) => {
                    sum_i = sum_i
                        .checked_add(*i)
                        .ok_or_else(|| Error::invalid("integer overflow in SUM"))?;
                    sum_f += *i as f64;
                }
                Value::Float(f) => {
                    use_float = true;
                    sum_f += f;
                }
                other => {
                    return Err(Error::invalid(format!(
                        "{} expects numeric values, found {}",
                        spec.func.name(),
                        other.sql_literal()
                    )))
                }
            },
            AggFunc::Min => {
                if min
                    .as_ref()
                    .map(|m| compare(&v, m).map(|o| o == Ordering::Less).unwrap_or(false))
                    .unwrap_or(true)
                {
                    min = Some(v);
                }
            }
            AggFunc::Max => {
                if max
                    .as_ref()
                    .map(|m| {
                        compare(&v, m)
                            .map(|o| o == Ordering::Greater)
                            .unwrap_or(false)
                    })
                    .unwrap_or(true)
                {
                    max = Some(v);
                }
            }
        }
    }
    Ok(match spec.func {
        AggFunc::Count => Value::Int(count as i64),
        AggFunc::Sum => {
            if count == 0 {
                Value::Null
            } else if use_float {
                Value::Float(sum_f)
            } else {
                Value::Int(sum_i)
            }
        }
        AggFunc::Avg => {
            if count == 0 {
                Value::Null
            } else {
                Value::Float(sum_f / count as f64)
            }
        }
        AggFunc::Min => min.unwrap_or(Value::Null),
        AggFunc::Max => max.unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::types::DataType;

    fn agg(func: AggFunc, arg: Option<BExpr>, distinct: bool) -> AggSpec {
        AggSpec {
            func,
            arg,
            distinct,
            name: func.name().to_string(),
            ty: DataType::Int,
        }
    }

    #[test]
    fn groups_and_aggregates() {
        let rows = vec![
            vec![Value::Int(1), Value::Int(10)],
            vec![Value::Int(1), Value::Int(20)],
            vec![Value::Int(2), Value::Int(5)],
            vec![Value::Int(2), Value::Null],
        ];
        let aggs = vec![
            agg(AggFunc::Count, None, false),
            agg(AggFunc::Sum, Some(BExpr::Column(1)), false),
            agg(AggFunc::Avg, Some(BExpr::Column(1)), false),
            agg(AggFunc::Min, Some(BExpr::Column(1)), false),
            agg(AggFunc::Max, Some(BExpr::Column(1)), false),
        ];
        let out = aggregate(rows, &[BExpr::Column(0)], &aggs).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0][0], Value::Int(1));
        assert_eq!(out[0][1], Value::Int(2));
        assert_eq!(out[0][2], Value::Int(30));
        assert_eq!(out[0][3], Value::Float(15.0));
        assert_eq!(out[0][4], Value::Int(10));
        assert_eq!(out[0][5], Value::Int(20));
        assert_eq!(out[1][2], Value::Int(5));
    }

    #[test]
    fn distinct_count() {
        let rows = vec![
            vec![Value::Int(1)],
            vec![Value::Int(1)],
            vec![Value::Int(2)],
            vec![Value::Null],
        ];
        let out = aggregate(
            rows,
            &[],
            &[agg(AggFunc::Count, Some(BExpr::Column(0)), true)],
        )
        .unwrap();
        assert_eq!(out, vec![vec![Value::Int(2)]]);
    }

    #[test]
    fn empty_input_without_group_yields_one_row() {
        let out = aggregate(vec![], &[], &[agg(AggFunc::Count, None, false)]).unwrap();
        assert_eq!(out, vec![vec![Value::Int(0)]]);
        let out = aggregate(
            vec![],
            &[BExpr::Column(0)],
            &[agg(AggFunc::Count, None, false)],
        )
        .unwrap();
        assert!(out.is_empty());
    }
}
