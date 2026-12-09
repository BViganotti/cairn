//! Expression evaluation with SQL three-valued logic. Every operation is
//! checked; arithmetic overflow and division by zero are errors, never panics.

use cairn_pager::error::{Error, Result};
use cairn_pager::types::Value;
use cairn_sql::ast::{BinaryOp, UnaryOp};
use cairn_sql::plan::BExpr;
use std::cmp::Ordering;

pub fn eval(expr: &BExpr, row: &[Value]) -> Result<Value> {
    match expr {
        BExpr::Column(i) => row
            .get(*i)
            .cloned()
            .ok_or_else(|| Error::invalid(format!("column index {i} out of range"))),
        BExpr::Literal(v) => Ok(v.clone()),
        BExpr::Unary { op, expr } => {
            let v = eval(expr, row)?;
            match op {
                UnaryOp::Not => match v {
                    Value::Null => Ok(Value::Null),
                    Value::Bool(b) => Ok(Value::Bool(!b)),
                    other => Err(Error::invalid(format!(
                        "NOT expects BOOL, found {}",
                        other.sql_literal()
                    ))),
                },
                UnaryOp::Negate => match v {
                    Value::Null => Ok(Value::Null),
                    Value::Int(i) => i
                        .checked_neg()
                        .map(Value::Int)
                        .ok_or_else(|| Error::invalid("integer overflow in negation")),
                    Value::Float(f) => Ok(Value::Float(-f)),
                    other => Err(Error::invalid(format!(
                        "unary minus expects a number, found {}",
                        other.sql_literal()
                    ))),
                },
                UnaryOp::Plus => match v {
                    Value::Null | Value::Int(_) | Value::Float(_) => Ok(v),
                    other => Err(Error::invalid(format!(
                        "unary plus expects a number, found {}",
                        other.sql_literal()
                    ))),
                },
            }
        }
        BExpr::Binary { op, left, right } => {
            if matches!(op, BinaryOp::And | BinaryOp::Or) {
                return logical(*op, eval(left, row)?, eval(right, row)?);
            }
            let l = eval(left, row)?;
            let r = eval(right, row)?;
            binary(*op, l, r)
        }
        BExpr::Function {
            name,
            args,
            distinct,
        } => {
            if *distinct {
                return Err(Error::invalid(format!(
                    "DISTINCT is only valid inside aggregate {name}"
                )));
            }
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, row)?);
            }
            scalar(name, &vals)
        }
        BExpr::IsNull { expr, negated } => {
            let v = eval(expr, row)?;
            let is_null = v.is_null();
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        BExpr::InList {
            expr,
            list,
            negated,
        } => {
            let v = eval(expr, row)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            let mut saw_null = false;
            for item in list {
                let x = eval(item, row)?;
                if x.is_null() {
                    saw_null = true;
                    continue;
                }
                if compare(&v, &x)? == Ordering::Equal {
                    return Ok(Value::Bool(!*negated));
                }
            }
            if saw_null {
                Ok(Value::Null)
            } else {
                Ok(Value::Bool(*negated))
            }
        }
        BExpr::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let v = eval(expr, row)?;
            let lo = eval(low, row)?;
            let hi = eval(high, row)?;
            if v.is_null() || lo.is_null() || hi.is_null() {
                return Ok(Value::Null);
            }
            let inside =
                compare(&v, &lo)? != Ordering::Less && compare(&v, &hi)? != Ordering::Greater;
            Ok(Value::Bool(if *negated { !inside } else { inside }))
        }
        BExpr::Like {
            expr,
            pattern,
            negated,
        } => {
            let v = eval(expr, row)?;
            let p = eval(pattern, row)?;
            match (v, p) {
                (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
                (Value::Text(s), Value::Text(p)) => {
                    let m = like_match(&s, &p);
                    Ok(Value::Bool(if *negated { !m } else { m }))
                }
                (v, _) => Err(Error::invalid(format!(
                    "LIKE expects TEXT, found {}",
                    v.sql_literal()
                ))),
            }
        }
    }
}

pub fn eval_bool(expr: &BExpr, row: &[Value]) -> Result<bool> {
    Ok(eval(expr, row)?.is_true())
}

fn logical(op: BinaryOp, l: Value, r: Value) -> Result<Value> {
    let truth = |v: &Value| -> Result<Option<bool>> {
        match v {
            Value::Null => Ok(None),
            Value::Bool(b) => Ok(Some(*b)),
            other => Err(Error::invalid(format!(
                "logical operator expects BOOL, found {}",
                other.sql_literal()
            ))),
        }
    };
    let a = truth(&l)?;
    let b = truth(&r)?;
    let out = match op {
        BinaryOp::And => match (a, b) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        BinaryOp::Or => match (a, b) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        _ => unreachable!("logical called with non-logical op"),
    };
    Ok(match out {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    })
}

fn numeric(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn binary(op: BinaryOp, l: Value, r: Value) -> Result<Value> {
    use BinaryOp::*;
    if matches!(op, Eq | NotEq | Lt | LtEq | Gt | GtEq) {
        if l.is_null() || r.is_null() {
            return Ok(Value::Null);
        }
        let ord = compare(&l, &r)?;
        let b = match op {
            Eq => ord == Ordering::Equal,
            NotEq => ord != Ordering::Equal,
            Lt => ord == Ordering::Less,
            LtEq => ord != Ordering::Greater,
            Gt => ord == Ordering::Greater,
            GtEq => ord != Ordering::Less,
            _ => unreachable!(),
        };
        return Ok(Value::Bool(b));
    }
    if op == Concat {
        if l.is_null() || r.is_null() {
            return Ok(Value::Null);
        }
        return Ok(Value::Text(format!("{}{}", text_of(&l), text_of(&r))));
    }
    if l.is_null() || r.is_null() {
        return Ok(Value::Null);
    }
    match (&l, &r) {
        (Value::Int(a), Value::Int(b)) => {
            let out = match op {
                Add => a.checked_add(*b),
                Sub => a.checked_sub(*b),
                Mul => a.checked_mul(*b),
                Div => {
                    if *b == 0 {
                        return Err(Error::invalid("division by zero"));
                    }
                    a.checked_div(*b)
                }
                Mod => {
                    if *b == 0 {
                        return Err(Error::invalid("division by zero"));
                    }
                    a.checked_rem(*b)
                }
                _ => None,
            };
            out.map(Value::Int)
                .ok_or_else(|| Error::invalid("integer overflow"))
        }
        _ => {
            let a = numeric(&l).ok_or_else(|| {
                Error::invalid(format!(
                    "arithmetic expects numbers, found {}",
                    l.sql_literal()
                ))
            })?;
            let b = numeric(&r).ok_or_else(|| {
                Error::invalid(format!(
                    "arithmetic expects numbers, found {}",
                    r.sql_literal()
                ))
            })?;
            let out = match op {
                Add => a + b,
                Sub => a - b,
                Mul => a * b,
                Div => {
                    if b == 0.0 {
                        return Err(Error::invalid("division by zero"));
                    }
                    a / b
                }
                Mod => {
                    if b == 0.0 {
                        return Err(Error::invalid("division by zero"));
                    }
                    a % b
                }
                _ => return Err(Error::invalid("unsupported float operator")),
            };
            if !out.is_finite() {
                return Err(Error::invalid("floating point overflow"));
            }
            Ok(Value::Float(out))
        }
    }
}

pub fn compare(a: &Value, b: &Value) -> Result<Ordering> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Ok(Ordering::Equal),
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Int(_), Value::Float(_))
        | (Value::Float(_), Value::Int(_))
        | (Value::Float(_), Value::Float(_)) => {
            let x = a.as_f64().unwrap();
            let y = b.as_f64().unwrap();
            Ok(x.partial_cmp(&y).unwrap_or(Ordering::Equal))
        }
        (Value::Text(x), Value::Text(y)) => Ok(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Ok(x.cmp(y)),
        _ => Err(Error::invalid(format!(
            "cannot compare {} with {}",
            a.sql_literal(),
            b.sql_literal()
        ))),
    }
}

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Text(s) => s.clone(),
        other => other.sql_literal().trim_matches('\'').to_string(),
    }
}

fn scalar(name: &str, args: &[Value]) -> Result<Value> {
    match name {
        "lower" => match &args[0] {
            Value::Null => Ok(Value::Null),
            Value::Text(s) => Ok(Value::Text(s.to_lowercase())),
            v => Err(Error::invalid(format!(
                "lower expects TEXT, found {}",
                v.sql_literal()
            ))),
        },
        "upper" => match &args[0] {
            Value::Null => Ok(Value::Null),
            Value::Text(s) => Ok(Value::Text(s.to_uppercase())),
            v => Err(Error::invalid(format!(
                "upper expects TEXT, found {}",
                v.sql_literal()
            ))),
        },
        "trim" => match &args[0] {
            Value::Null => Ok(Value::Null),
            Value::Text(s) => Ok(Value::Text(s.trim().to_string())),
            v => Err(Error::invalid(format!(
                "trim expects TEXT, found {}",
                v.sql_literal()
            ))),
        },
        "length" => match &args[0] {
            Value::Null => Ok(Value::Null),
            Value::Text(s) => Ok(Value::Int(s.chars().count() as i64)),
            v => Err(Error::invalid(format!(
                "length expects TEXT, found {}",
                v.sql_literal()
            ))),
        },
        "abs" => match &args[0] {
            Value::Null => Ok(Value::Null),
            Value::Int(i) => i
                .checked_abs()
                .map(Value::Int)
                .ok_or_else(|| Error::invalid("integer overflow in abs")),
            Value::Float(f) => Ok(Value::Float(f.abs())),
            v => Err(Error::invalid(format!(
                "abs expects a number, found {}",
                v.sql_literal()
            ))),
        },
        "round" => {
            if args[0].is_null() {
                return Ok(Value::Null);
            }
            let v = args[0]
                .as_f64()
                .ok_or_else(|| Error::invalid("round expects a number"))?;
            let digits = if args.len() > 1 {
                match &args[1] {
                    Value::Int(i) => *i,
                    Value::Null => return Ok(Value::Null),
                    _ => return Err(Error::invalid("round digits must be an integer")),
                }
            } else {
                0
            };
            if !(-30..=30).contains(&digits) {
                return Err(Error::invalid("round digits out of range"));
            }
            let scale = 10f64.powi(digits as i32);
            Ok(Value::Float((v * scale).round() / scale))
        }
        "coalesce" | "ifnull" => {
            for a in args {
                if !a.is_null() {
                    return Ok(a.clone());
                }
            }
            Ok(Value::Null)
        }
        "nullif" => {
            if args[0].is_null() {
                return Ok(Value::Null);
            }
            if args[1].is_null() {
                return Ok(args[0].clone());
            }
            if compare(&args[0], &args[1])? == Ordering::Equal {
                Ok(Value::Null)
            } else {
                Ok(args[0].clone())
            }
        }
        "substr" | "substring" => {
            if args[0].is_null() || args[1].is_null() {
                return Ok(Value::Null);
            }
            let Value::Text(s) = &args[0] else {
                return Err(Error::invalid("substr expects TEXT"));
            };
            let start = match &args[1] {
                Value::Int(i) => *i,
                _ => return Err(Error::invalid("substr start must be an integer")),
            };
            let chars: Vec<char> = s.chars().collect();
            let start0 = if start > 0 {
                (start - 1) as usize
            } else if start < 0 {
                chars.len().saturating_sub((-start) as usize)
            } else {
                0
            };
            let len = if args.len() > 2 {
                match &args[2] {
                    Value::Int(i) if *i >= 0 => *i as usize,
                    Value::Null => return Ok(Value::Null),
                    _ => return Err(Error::invalid("substr length must be non-negative")),
                }
            } else {
                chars.len().saturating_sub(start0)
            };
            let end = start0.saturating_add(len).min(chars.len());
            if start0 >= chars.len() {
                return Ok(Value::Text(String::new()));
            }
            Ok(Value::Text(chars[start0..end].iter().collect()))
        }
        other => Err(Error::invalid(format!("unknown function '{other}'"))),
    }
}

/// SQL LIKE with `%` and `_`. Linear backtracking, no recursion.
pub fn like_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star, mut match_at) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '_' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '%' {
            star = Some(pi);
            match_at = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_at += 1;
            ti = match_at;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '%' {
        pi += 1;
    }
    pi == p.len()
}

pub fn sort_cmp(a: &Value, b: &Value, asc: bool, nulls_first: bool) -> Ordering {
    if a.is_null() && b.is_null() {
        return Ordering::Equal;
    }
    if a.is_null() {
        return if nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if b.is_null() {
        return if nulls_first {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    let ord = a.total_cmp(b);
    if asc {
        ord
    } else {
        ord.reverse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_sql::ast::BinaryOp;

    fn bin(op: BinaryOp, a: Value, b: Value) -> Value {
        eval(
            &BExpr::Binary {
                op,
                left: Box::new(BExpr::Literal(a)),
                right: Box::new(BExpr::Literal(b)),
            },
            &[],
        )
        .unwrap()
    }

    #[test]
    fn arithmetic_and_nulls() {
        assert_eq!(
            bin(BinaryOp::Add, Value::Int(2), Value::Int(3)),
            Value::Int(5)
        );
        assert_eq!(
            bin(BinaryOp::Mul, Value::Int(2), Value::Float(1.5)),
            Value::Float(3.0)
        );
        assert_eq!(bin(BinaryOp::Add, Value::Null, Value::Int(3)), Value::Null);
        assert!(eval(
            &BExpr::Binary {
                op: BinaryOp::Div,
                left: Box::new(BExpr::Literal(Value::Int(1))),
                right: Box::new(BExpr::Literal(Value::Int(0))),
            },
            &[]
        )
        .is_err());
    }

    #[test]
    fn three_valued_logic() {
        let and = BExpr::Binary {
            op: BinaryOp::And,
            left: Box::new(BExpr::Literal(Value::Null)),
            right: Box::new(BExpr::Literal(Value::Bool(false))),
        };
        assert_eq!(eval(&and, &[]).unwrap(), Value::Bool(false));
        let or = BExpr::Binary {
            op: BinaryOp::Or,
            left: Box::new(BExpr::Literal(Value::Null)),
            right: Box::new(BExpr::Literal(Value::Bool(false))),
        };
        assert_eq!(eval(&or, &[]).unwrap(), Value::Null);
    }

    #[test]
    fn like_patterns() {
        assert!(like_match("hello", "h%"));
        assert!(like_match("hello", "_ello"));
        assert!(like_match("hello", "%ll%"));
        assert!(!like_match("hello", "h_o"));
        assert!(like_match("", "%"));
        assert!(like_match("abc", "a%c%"));
        assert!(!like_match("ab", "a%c%"));
        assert!(like_match("a%c", "a\\%c") == false);
    }

    #[test]
    fn scalar_functions() {
        assert_eq!(
            eval(
                &BExpr::Function {
                    name: "upper".into(),
                    args: vec![BExpr::Literal(Value::Text("ab".into()))],
                    distinct: false
                },
                &[]
            )
            .unwrap(),
            Value::Text("AB".into())
        );
        assert_eq!(
            eval(
                &BExpr::Function {
                    name: "length".into(),
                    args: vec![BExpr::Literal(Value::Text("hé".into()))],
                    distinct: false
                },
                &[]
            )
            .unwrap(),
            Value::Int(2)
        );
    }

    #[test]
    fn comparison_type_errors() {
        assert!(eval(
            &BExpr::Binary {
                op: BinaryOp::Lt,
                left: Box::new(BExpr::Literal(Value::Text("a".into()))),
                right: Box::new(BExpr::Literal(Value::Int(1)))
            },
            &[]
        )
        .is_err());
    }
}
