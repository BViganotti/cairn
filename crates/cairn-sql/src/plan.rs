//! Bound logical plans and the expressions evaluated by the executor.

use crate::ast::{BinaryOp, UnaryOp};
use cairn_pager::types::{DataType, Value};
use std::collections::HashMap;
use std::ops::Bound;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInfo {
    pub table: Option<String>,
    pub name: String,
    pub ty: DataType,
}

impl ColumnInfo {
    pub fn new(table: Option<&str>, name: &str, ty: DataType) -> Self {
        ColumnInfo {
            table: table.map(|s| s.to_string()),
            name: name.to_string(),
            ty,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BExpr {
    Column(usize),
    Literal(Value),
    Unary {
        op: UnaryOp,
        expr: Box<BExpr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<BExpr>,
        right: Box<BExpr>,
    },
    Function {
        name: String,
        args: Vec<BExpr>,
        distinct: bool,
    },
    IsNull {
        expr: Box<BExpr>,
        negated: bool,
    },
    InList {
        expr: Box<BExpr>,
        list: Vec<BExpr>,
        negated: bool,
    },
    Between {
        expr: Box<BExpr>,
        low: Box<BExpr>,
        high: Box<BExpr>,
        negated: bool,
    },
    Like {
        expr: Box<BExpr>,
        pattern: Box<BExpr>,
        negated: bool,
    },
}

impl BExpr {
    pub fn col(i: usize) -> BExpr {
        BExpr::Column(i)
    }

    pub fn lit(v: Value) -> BExpr {
        BExpr::Literal(v)
    }

    pub fn infer_type(&self, columns: &[ColumnInfo]) -> Option<DataType> {
        match self {
            BExpr::Column(i) => columns.get(*i).map(|c| c.ty),
            BExpr::Literal(Value::Null) => None,
            BExpr::Literal(v) => v.data_type(),
            BExpr::Unary { op, expr } => match op {
                UnaryOp::Not => Some(DataType::Bool),
                _ => expr.infer_type(columns),
            },
            BExpr::Binary { op, left, right } => match op {
                BinaryOp::And | BinaryOp::Or => Some(DataType::Bool),
                BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq => Some(DataType::Bool),
                BinaryOp::Concat => Some(DataType::Text),
                BinaryOp::Div => Some(DataType::Float),
                _ => {
                    let l = left.infer_type(columns)?;
                    let r = right.infer_type(columns)?;
                    if l == DataType::Float || r == DataType::Float {
                        Some(DataType::Float)
                    } else {
                        Some(DataType::Int)
                    }
                }
            },
            BExpr::Function { name, args, .. } => match name.as_str() {
                "count" | "length" => Some(DataType::Int),
                "avg" | "round" => Some(DataType::Float),
                "lower" | "upper" => Some(DataType::Text),
                "abs" => args.first().and_then(|a| a.infer_type(columns)),
                "coalesce" => args.iter().find_map(|a| a.infer_type(columns)),
                _ => None,
            },
            BExpr::IsNull { .. } | BExpr::InList { .. } | BExpr::Between { .. } => {
                Some(DataType::Bool)
            }
            BExpr::Like { .. } => Some(DataType::Bool),
        }
    }

    pub fn contains_column(&self) -> bool {
        match self {
            BExpr::Column(_) => true,
            BExpr::Literal(_) => false,
            BExpr::Unary { expr, .. } | BExpr::IsNull { expr, .. } => expr.contains_column(),
            BExpr::Binary { left, right, .. } => left.contains_column() || right.contains_column(),
            BExpr::Function { args, .. } => args.iter().any(|a| a.contains_column()),
            BExpr::InList { expr, list, .. } => {
                expr.contains_column() || list.iter().any(|a| a.contains_column())
            }
            BExpr::Between {
                expr, low, high, ..
            } => expr.contains_column() || low.contains_column() || high.contains_column(),
            BExpr::Like { expr, pattern, .. } => {
                expr.contains_column() || pattern.contains_column()
            }
        }
    }

    pub fn rewrite_columns(&self, map: &[usize]) -> BExpr {
        match self {
            BExpr::Column(i) => BExpr::Column(map.get(*i).copied().unwrap_or(usize::MAX)),
            BExpr::Literal(v) => BExpr::Literal(v.clone()),
            BExpr::Unary { op, expr } => BExpr::Unary {
                op: *op,
                expr: Box::new(expr.rewrite_columns(map)),
            },
            BExpr::Binary { op, left, right } => BExpr::Binary {
                op: *op,
                left: Box::new(left.rewrite_columns(map)),
                right: Box::new(right.rewrite_columns(map)),
            },
            BExpr::Function {
                name,
                args,
                distinct,
            } => BExpr::Function {
                name: name.clone(),
                args: args.iter().map(|a| a.rewrite_columns(map)).collect(),
                distinct: *distinct,
            },
            BExpr::IsNull { expr, negated } => BExpr::IsNull {
                expr: Box::new(expr.rewrite_columns(map)),
                negated: *negated,
            },
            BExpr::InList {
                expr,
                list,
                negated,
            } => BExpr::InList {
                expr: Box::new(expr.rewrite_columns(map)),
                list: list.iter().map(|a| a.rewrite_columns(map)).collect(),
                negated: *negated,
            },
            BExpr::Between {
                expr,
                low,
                high,
                negated,
            } => BExpr::Between {
                expr: Box::new(expr.rewrite_columns(map)),
                low: Box::new(low.rewrite_columns(map)),
                high: Box::new(high.rewrite_columns(map)),
                negated: *negated,
            },
            BExpr::Like {
                expr,
                pattern,
                negated,
            } => BExpr::Like {
                expr: Box::new(expr.rewrite_columns(map)),
                pattern: Box::new(pattern.rewrite_columns(map)),
                negated: *negated,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

impl AggFunc {
    pub fn parse(name: &str) -> Option<AggFunc> {
        match name {
            "count" => Some(AggFunc::Count),
            "sum" => Some(AggFunc::Sum),
            "avg" => Some(AggFunc::Avg),
            "min" => Some(AggFunc::Min),
            "max" => Some(AggFunc::Max),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            AggFunc::Count => "count",
            AggFunc::Sum => "sum",
            AggFunc::Avg => "avg",
            AggFunc::Min => "min",
            AggFunc::Max => "max",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AggSpec {
    pub func: AggFunc,
    pub arg: Option<BExpr>,
    pub distinct: bool,
    pub name: String,
    pub ty: DataType,
}

#[derive(Debug, Clone)]
pub struct ProjectItem {
    pub name: String,
    pub expr: BExpr,
    pub ty: DataType,
}

#[derive(Debug, Clone)]
pub struct SortKey {
    pub expr: BExpr,
    pub asc: bool,
    pub nulls_first: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinAlgo {
    NestedLoop,
    Hash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanJoinKind {
    Inner,
    Left,
    Cross,
}

#[derive(Debug, Clone)]
pub struct IndexPlan {
    pub index_name: String,
    pub root: u64,
    pub unique: bool,
    pub lower: Bound<Value>,
    pub upper: Bound<Value>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub node: PlanNode,
    pub est_rows: u64,
}

#[derive(Debug, Clone)]
pub enum PlanNode {
    Values {
        rows: Vec<Vec<Value>>,
        columns: Vec<ColumnInfo>,
    },
    Scan {
        table_id: u64,
        table: String,
        alias: String,
        columns: Vec<ColumnInfo>,
        filter: Option<BExpr>,
        index: Option<IndexPlan>,
    },
    Filter {
        input: Box<Plan>,
        predicate: BExpr,
    },
    Project {
        input: Box<Plan>,
        items: Vec<ProjectItem>,
    },
    Join {
        left: Box<Plan>,
        right: Box<Plan>,
        kind: PlanJoinKind,
        on: Option<BExpr>,
        algo: JoinAlgo,
    },
    Aggregate {
        input: Box<Plan>,
        group_by: Vec<BExpr>,
        aggs: Vec<AggSpec>,
        columns: Vec<ColumnInfo>,
    },
    Sort {
        input: Box<Plan>,
        keys: Vec<SortKey>,
    },
    Distinct {
        input: Box<Plan>,
    },
    Limit {
        input: Box<Plan>,
        limit: Option<usize>,
        offset: usize,
    },
    Insert {
        table_id: u64,
        table: String,
        columns: Vec<usize>,
        rows: Vec<Vec<BExpr>>,
        table_columns: Vec<ColumnInfo>,
    },
    Update {
        table_id: u64,
        table: String,
        assignments: Vec<(usize, BExpr)>,
        filter: Option<BExpr>,
        scan: Box<Plan>,
    },
    Delete {
        table_id: u64,
        table: String,
        filter: Option<BExpr>,
        scan: Box<Plan>,
    },
}

impl Plan {
    pub fn new(node: PlanNode, est_rows: u64) -> Self {
        Plan {
            node,
            est_rows: est_rows.max(0),
        }
    }

    pub fn columns(&self) -> Vec<ColumnInfo> {
        match &self.node {
            PlanNode::Values { columns, .. } => columns.clone(),
            PlanNode::Scan { columns, .. } => columns.clone(),
            PlanNode::Filter { input, .. } => input.columns(),
            PlanNode::Project { items, .. } => items
                .iter()
                .map(|i| ColumnInfo {
                    table: None,
                    name: i.name.clone(),
                    ty: i.ty,
                })
                .collect(),
            PlanNode::Join { left, right, .. } => {
                let mut cols = left.columns();
                cols.extend(right.columns());
                cols
            }
            PlanNode::Aggregate { columns, .. } => columns.clone(),
            PlanNode::Sort { input, .. } => input.columns(),
            PlanNode::Distinct { input } => input.columns(),
            PlanNode::Limit { input, .. } => input.columns(),
            PlanNode::Insert { table_columns, .. } => table_columns.clone(),
            PlanNode::Update { scan, .. } => scan.columns(),
            PlanNode::Delete { scan, .. } => scan.columns(),
        }
    }

    pub fn explain(&self) -> String {
        let mut out = String::new();
        self.explain_at(0, &mut out);
        out
    }

    fn explain_at(&self, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        out.push_str(&format!("{pad}"));
        match &self.node {
            PlanNode::Values { rows, .. } => {
                out.push_str(&format!(
                    "Values rows={} est={}\n",
                    rows.len(),
                    self.est_rows
                ));
            }
            PlanNode::Scan {
                table,
                alias,
                columns,
                filter,
                index,
                ..
            } => {
                out.push_str(&format!(
                    "Scan table={} alias={} columns={} est={}",
                    table,
                    alias,
                    columns.len(),
                    self.est_rows
                ));
                if let Some(ix) = index {
                    out.push_str(&format!(
                        " index={} range=[{},{}]",
                        ix.index_name,
                        bound_text(&ix.lower),
                        bound_text(&ix.upper)
                    ));
                }
                out.push('\n');
                if let Some(f) = filter {
                    out.push_str(&format!("{pad}  Filter {}\n", expr_text(f, Some(&columns))));
                }
            }
            PlanNode::Filter { input, predicate } => {
                out.push_str(&format!(
                    "Filter {} est={}\n",
                    expr_text(predicate, Some(&input.columns())),
                    self.est_rows
                ));
                input.explain_at(depth + 1, out);
            }
            PlanNode::Project { input, items } => {
                let cols = input.columns();
                out.push_str(&format!(
                    "Project exprs={} est={}\n",
                    items.len(),
                    self.est_rows
                ));
                for it in items {
                    out.push_str(&format!(
                        "{pad}  {} = {}\n",
                        it.name,
                        expr_text(&it.expr, Some(&cols))
                    ));
                }
                input.explain_at(depth + 1, out);
            }
            PlanNode::Join {
                left,
                right,
                kind,
                on,
                algo,
            } => {
                let mut cols = left.columns();
                cols.extend(right.columns());
                out.push_str(&format!(
                    "Join {:?} {:?} on={} est={}\n",
                    kind,
                    algo,
                    on.as_ref()
                        .map(|e| expr_text(e, Some(&cols)))
                        .unwrap_or_else(|| "-".into()),
                    self.est_rows
                ));
                left.explain_at(depth + 1, out);
                right.explain_at(depth + 1, out);
            }
            PlanNode::Aggregate {
                input,
                group_by,
                aggs,
                ..
            } => {
                let cols = input.columns();
                let groups: Vec<String> =
                    group_by.iter().map(|e| expr_text(e, Some(&cols))).collect();
                let names: Vec<String> = aggs.iter().map(|a| a.name.clone()).collect();
                out.push_str(&format!(
                    "Aggregate group_by=[{}] aggs=[{}] est={}\n",
                    groups.join(", "),
                    names.join(", "),
                    self.est_rows
                ));
                input.explain_at(depth + 1, out);
            }
            PlanNode::Sort { input, keys } => {
                let cols = input.columns();
                let ks: Vec<String> = keys
                    .iter()
                    .map(|k| {
                        format!(
                            "{}{}",
                            expr_text(&k.expr, Some(&cols)),
                            if k.asc { " ASC" } else { " DESC" }
                        )
                    })
                    .collect();
                out.push_str(&format!(
                    "Sort keys=[{}] est={}\n",
                    ks.join(", "),
                    self.est_rows
                ));
                input.explain_at(depth + 1, out);
            }
            PlanNode::Distinct { input } => {
                out.push_str(&format!("Distinct est={}\n", self.est_rows));
                input.explain_at(depth + 1, out);
            }
            PlanNode::Limit {
                input,
                limit,
                offset,
            } => {
                out.push_str(&format!(
                    "Limit limit={:?} offset={} est={}\n",
                    limit, offset, self.est_rows
                ));
                input.explain_at(depth + 1, out);
            }
            PlanNode::Insert {
                table,
                columns,
                rows,
                ..
            } => {
                out.push_str(&format!(
                    "Insert table={} columns={} rows={} est={}\n",
                    table,
                    columns.len(),
                    rows.len(),
                    self.est_rows
                ));
            }
            PlanNode::Update {
                table,
                assignments,
                filter,
                scan,
                ..
            } => {
                let cols = scan.columns();
                out.push_str(&format!(
                    "Update table={} assignments={} filter={} est={}\n",
                    table,
                    assignments.len(),
                    filter
                        .as_ref()
                        .map(|e| expr_text(e, Some(&cols)))
                        .unwrap_or_else(|| "-".into()),
                    self.est_rows
                ));
                scan.explain_at(depth + 1, out);
            }
            PlanNode::Delete {
                table,
                filter,
                scan,
                ..
            } => {
                let cols = scan.columns();
                out.push_str(&format!(
                    "Delete table={} filter={} est={}\n",
                    table,
                    filter
                        .as_ref()
                        .map(|e| expr_text(e, Some(&cols)))
                        .unwrap_or_else(|| "-".into()),
                    self.est_rows
                ));
                scan.explain_at(depth + 1, out);
            }
        }
    }
}

pub fn bound_text(b: &Bound<Value>) -> String {
    match b {
        Bound::Unbounded => "-inf".to_string(),
        Bound::Included(v) => format!(">={}", v.sql_literal()),
        Bound::Excluded(v) => format!(">{}", v.sql_literal()),
    }
}

pub fn expr_text(expr: &BExpr, columns: Option<&[ColumnInfo]>) -> String {
    match expr {
        BExpr::Column(i) => columns
            .and_then(|c| c.get(*i))
            .map(|c| match &c.table {
                Some(t) => format!("{t}.{}", c.name),
                None => c.name.clone(),
            })
            .unwrap_or_else(|| format!("#{i}")),
        BExpr::Literal(v) => v.sql_literal(),
        BExpr::Unary { op, expr } => match op {
            UnaryOp::Not => format!("NOT {}", expr_text(expr, columns)),
            UnaryOp::Negate => format!("-{}", expr_text(expr, columns)),
            UnaryOp::Plus => format!("+{}", expr_text(expr, columns)),
        },
        BExpr::Binary { op, left, right } => {
            let sym = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Mod => "%",
                BinaryOp::Concat => "||",
                BinaryOp::Eq => "=",
                BinaryOp::NotEq => "<>",
                BinaryOp::Lt => "<",
                BinaryOp::LtEq => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::GtEq => ">=",
                BinaryOp::And => "AND",
                BinaryOp::Or => "OR",
            };
            format!(
                "({} {} {})",
                expr_text(left, columns),
                sym,
                expr_text(right, columns)
            )
        }
        BExpr::Function {
            name,
            args,
            distinct,
        } => format!(
            "{}({}{})",
            name,
            if *distinct { "DISTINCT " } else { "" },
            args.iter()
                .map(|a| expr_text(a, columns))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        BExpr::IsNull { expr, negated } => format!(
            "{} IS {}NULL",
            expr_text(expr, columns),
            if *negated { "NOT " } else { "" }
        ),
        BExpr::InList {
            expr,
            list,
            negated,
        } => format!(
            "{} {}IN ({})",
            expr_text(expr, columns),
            if *negated { "NOT " } else { "" },
            list.iter()
                .map(|e| expr_text(e, columns))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        BExpr::Between {
            expr,
            low,
            high,
            negated,
        } => format!(
            "{} {}BETWEEN {} AND {}",
            expr_text(expr, columns),
            if *negated { "NOT " } else { "" },
            expr_text(low, columns),
            expr_text(high, columns)
        ),
        BExpr::Like {
            expr,
            pattern,
            negated,
        } => format!(
            "{} {}LIKE {}",
            expr_text(expr, columns),
            if *negated { "NOT " } else { "" },
            expr_text(pattern, columns)
        ),
    }
}

#[derive(Debug, Clone, Default)]
pub struct TableStats {
    pub rows: u64,
    pub distinct: HashMap<usize, u64>,
    pub nulls: HashMap<usize, u64>,
    pub min: HashMap<usize, Value>,
    pub max: HashMap<usize, Value>,
    /// Equi-depth-ish histogram: (upper bound, cumulative row count).
    pub histogram: HashMap<usize, Vec<(Value, u64)>>,
}

pub type StatsMap = HashMap<u64, TableStats>;
