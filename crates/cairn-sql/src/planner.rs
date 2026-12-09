//! Binder and logical planner: resolves names, binds expressions to positions,
//! pushes predicates, chooses indexes, plans joins and aggregation, and adds
//! sort/limit/distinct nodes. Estimates come from optimizer.rs.

use crate::ast::*;
use crate::optimizer::{
    combine_and, estimate_index_rows, expr_columns, find_index, is_equi_join, join_selectivity,
    selectivity, split_conjuncts, ColumnStatsMap,
};
use crate::plan::*;
use cairn_pager::catalog::{Catalog, TableMeta};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::DataType;
use std::collections::BTreeSet;

struct Source {
    table: TableMeta,
    alias: String,
    offset: usize,
    columns: Vec<ColumnInfo>,
}

struct Env {
    columns: Vec<ColumnInfo>,
    sources: Vec<Source>,
    stats_ctx: ColumnStatsMap,
}

impl Env {
    fn empty() -> Env {
        Env {
            columns: Vec::new(),
            sources: Vec::new(),
            stats_ctx: ColumnStatsMap::default(),
        }
    }

    fn resolve(&self, table: Option<&str>, name: &str) -> Result<usize> {
        match table {
            Some(q) => {
                let src = self
                    .sources
                    .iter()
                    .find(|s| {
                        s.alias.eq_ignore_ascii_case(q) || s.table.name.eq_ignore_ascii_case(q)
                    })
                    .ok_or_else(|| Error::invalid(format!("unknown table or alias '{q}'")))?;
                let ci = src
                    .table
                    .schema
                    .index_of(name)
                    .ok_or_else(|| Error::invalid(format!("unknown column '{q}.{name}'")))?;
                Ok(src.offset + ci)
            }
            None => {
                let mut found = None;
                for s in &self.sources {
                    if let Some(ci) = s.table.schema.index_of(name) {
                        if found.is_some() {
                            return Err(Error::invalid(format!("ambiguous column '{name}'")));
                        }
                        found = Some(s.offset + ci);
                    }
                }
                found.ok_or_else(|| Error::invalid(format!("unknown column '{name}'")))
            }
        }
    }

    fn source_of_column(&self, col: usize) -> Option<usize> {
        self.sources
            .iter()
            .position(|s| col >= s.offset && col < s.offset + s.columns.len())
    }

    fn local_col(&self, col: usize) -> usize {
        self.sources
            .iter()
            .find(|s| col >= s.offset && col < s.offset + s.columns.len())
            .map(|s| col - s.offset)
            .unwrap_or(col)
    }
}

fn build_env(from: &[FromItem], catalog: &Catalog) -> Result<Env> {
    let mut env = Env::empty();
    let mut seen = BTreeSet::new();
    for item in from {
        let table = catalog
            .table_by_name(&item.table)
            .ok_or_else(|| Error::not_found(format!("table '{}'", item.table)))?
            .clone();
        let alias = item.alias.clone().unwrap_or_else(|| table.name.clone());
        if !seen.insert(alias.to_ascii_lowercase()) {
            return Err(Error::invalid(format!("duplicate table alias '{alias}'")));
        }
        let offset = env.columns.len();
        let mut columns = Vec::with_capacity(table.schema.columns.len());
        for (ci, c) in table.schema.columns.iter().enumerate() {
            columns.push(ColumnInfo::new(Some(&alias), &c.name, c.ty));
            env.stats_ctx.table_of.push(table.id);
            env.stats_ctx.local.push(ci);
        }
        env.columns.extend(columns.iter().cloned());
        env.sources.push(Source {
            table,
            alias,
            offset,
            columns,
        });
    }
    Ok(env)
}

fn bind_expr(expr: &Expr, env: &Env) -> Result<BExpr> {
    match expr {
        Expr::Literal(v) => Ok(BExpr::Literal(v.clone())),
        Expr::Column { table, name } => Ok(BExpr::Column(env.resolve(table.as_deref(), name)?)),
        Expr::Star => Err(Error::invalid(
            "'*' is only valid in SELECT lists and count(*)",
        )),
        Expr::Unary { op, expr } => Ok(BExpr::Unary {
            op: *op,
            expr: Box::new(bind_expr(expr, env)?),
        }),
        Expr::Binary { op, left, right } => {
            let l = bind_expr(left, env)?;
            let r = bind_expr(right, env)?;
            validate_binary(*op, &l, &r, &env.columns)?;
            Ok(BExpr::Binary {
                op: *op,
                left: Box::new(l),
                right: Box::new(r),
            })
        }
        Expr::Function {
            name,
            args,
            distinct,
        } => {
            if is_aggregate(name) {
                return Err(Error::invalid(format!(
                    "aggregate function {name} is not allowed in this expression"
                )));
            }
            validate_scalar(name, args.len())?;
            let mut bound = Vec::with_capacity(args.len());
            for a in args {
                bound.push(bind_expr(a, env)?);
            }
            Ok(BExpr::Function {
                name: name.clone(),
                args: bound,
                distinct: *distinct,
            })
        }
        Expr::IsNull { expr, negated } => Ok(BExpr::IsNull {
            expr: Box::new(bind_expr(expr, env)?),
            negated: *negated,
        }),
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let mut bound = Vec::with_capacity(list.len());
            for e in list {
                bound.push(bind_expr(e, env)?);
            }
            Ok(BExpr::InList {
                expr: Box::new(bind_expr(expr, env)?),
                list: bound,
                negated: *negated,
            })
        }
        Expr::Between {
            expr,
            low,
            high,
            negated,
        } => Ok(BExpr::Between {
            expr: Box::new(bind_expr(expr, env)?),
            low: Box::new(bind_expr(low, env)?),
            high: Box::new(bind_expr(high, env)?),
            negated: *negated,
        }),
        Expr::Like {
            expr,
            pattern,
            negated,
        } => Ok(BExpr::Like {
            expr: Box::new(bind_expr(expr, env)?),
            pattern: Box::new(bind_expr(pattern, env)?),
            negated: *negated,
        }),
    }
}

fn validate_binary(
    op: BinaryOp,
    left: &BExpr,
    right: &BExpr,
    columns: &[ColumnInfo],
) -> Result<()> {
    let lt = left.infer_type(columns);
    let rt = right.infer_type(columns);
    match op {
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
            for t in [lt, rt].into_iter().flatten() {
                if !t.is_numeric() {
                    return Err(Error::invalid(format!(
                        "arithmetic operand must be numeric, found {}",
                        t.name()
                    )));
                }
            }
        }
        BinaryOp::And | BinaryOp::Or => {}
        _ => {}
    }
    Ok(())
}

fn validate_scalar(name: &str, nargs: usize) -> Result<()> {
    let arity = match name {
        "lower" | "upper" | "length" | "abs" | "trim" => (1, 1),
        "round" => (1, 2),
        "coalesce" | "ifnull" => (1, 64),
        "nullif" => (2, 2),
        "substr" | "substring" => (2, 3),
        _ => {
            return Err(Error::invalid(format!("unknown function '{name}'")));
        }
    };
    if nargs < arity.0 || nargs > arity.1 {
        return Err(Error::invalid(format!(
            "function {name} expects {}..{} arguments, got {nargs}",
            arity.0, arity.1
        )));
    }
    Ok(())
}

fn collect_aggs(expr: &Expr, out: &mut Vec<Expr>) -> Result<()> {
    match expr {
        Expr::Function { name, args, .. } if is_aggregate(name) => {
            if args.iter().any(|a| a.contains_aggregate()) {
                return Err(Error::invalid(
                    "nested aggregate functions are not supported",
                ));
            }
            if !out.contains(expr) {
                out.push(expr.clone());
            }
        }
        Expr::Unary { expr, .. } | Expr::IsNull { expr, .. } => collect_aggs(expr, out)?,
        Expr::Binary { left, right, .. } => {
            collect_aggs(left, out)?;
            collect_aggs(right, out)?;
        }
        Expr::Function { args, .. } => {
            for a in args {
                collect_aggs(a, out)?;
            }
        }
        Expr::InList { expr, list, .. } => {
            collect_aggs(expr, out)?;
            for e in list {
                collect_aggs(e, out)?;
            }
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            collect_aggs(expr, out)?;
            collect_aggs(low, out)?;
            collect_aggs(high, out)?;
        }
        Expr::Like { expr, pattern, .. } => {
            collect_aggs(expr, out)?;
            collect_aggs(pattern, out)?;
        }
        _ => {}
    }
    Ok(())
}

fn bind_post_agg(
    expr: &Expr,
    env: &Env,
    group_asts: &[Expr],
    agg_asts: &[Expr],
    agg_types: &[DataType],
    group_count: usize,
    agg_columns: &[ColumnInfo],
) -> Result<BExpr> {
    if let Some(i) = agg_asts.iter().position(|a| a == expr) {
        return Ok(BExpr::Column(group_count + i));
    }
    if let Some(i) = group_asts.iter().position(|g| g == expr) {
        return Ok(BExpr::Column(i));
    }
    match expr {
        Expr::Literal(v) => Ok(BExpr::Literal(v.clone())),
        Expr::Column { table, name } => Err(Error::invalid(format!(
            "column {}{} must appear in GROUP BY or be used in an aggregate",
            table
                .as_deref()
                .map(|t| format!("{t}."))
                .unwrap_or_default(),
            name
        ))),
        Expr::Star => Err(Error::invalid("'*' cannot appear here")),
        Expr::Unary { op, expr } => Ok(BExpr::Unary {
            op: *op,
            expr: Box::new(bind_post_agg(
                expr,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
        }),
        Expr::Binary { op, left, right } => Ok(BExpr::Binary {
            op: *op,
            left: Box::new(bind_post_agg(
                left,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            right: Box::new(bind_post_agg(
                right,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
        }),
        Expr::Function {
            name,
            args,
            distinct,
        } => {
            validate_scalar(name, args.len())?;
            let mut bound = Vec::with_capacity(args.len());
            for a in args {
                bound.push(bind_post_agg(
                    a,
                    env,
                    group_asts,
                    agg_asts,
                    agg_types,
                    group_count,
                    agg_columns,
                )?);
            }
            Ok(BExpr::Function {
                name: name.clone(),
                args: bound,
                distinct: *distinct,
            })
        }
        Expr::IsNull { expr, negated } => Ok(BExpr::IsNull {
            expr: Box::new(bind_post_agg(
                expr,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            negated: *negated,
        }),
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let mut bound = Vec::new();
            for e in list {
                bound.push(bind_post_agg(
                    e,
                    env,
                    group_asts,
                    agg_asts,
                    agg_types,
                    group_count,
                    agg_columns,
                )?);
            }
            Ok(BExpr::InList {
                expr: Box::new(bind_post_agg(
                    expr,
                    env,
                    group_asts,
                    agg_asts,
                    agg_types,
                    group_count,
                    agg_columns,
                )?),
                list: bound,
                negated: *negated,
            })
        }
        Expr::Between {
            expr,
            low,
            high,
            negated,
        } => Ok(BExpr::Between {
            expr: Box::new(bind_post_agg(
                expr,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            low: Box::new(bind_post_agg(
                low,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            high: Box::new(bind_post_agg(
                high,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            negated: *negated,
        }),
        Expr::Like {
            expr,
            pattern,
            negated,
        } => Ok(BExpr::Like {
            expr: Box::new(bind_post_agg(
                expr,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            pattern: Box::new(bind_post_agg(
                pattern,
                env,
                group_asts,
                agg_asts,
                agg_types,
                group_count,
                agg_columns,
            )?),
            negated: *negated,
        }),
    }
}

fn agg_spec(expr: &Expr, env: &Env) -> Result<AggSpec> {
    let Expr::Function {
        name,
        args,
        distinct,
    } = expr
    else {
        return Err(Error::invalid("expected aggregate function"));
    };
    let func = AggFunc::parse(name)
        .ok_or_else(|| Error::invalid(format!("unknown aggregate '{name}'")))?;
    let arg = if matches!(args.as_slice(), [Expr::Star]) {
        if func != AggFunc::Count {
            return Err(Error::invalid("only count(*) accepts '*'"));
        }
        if *distinct {
            return Err(Error::invalid("count(DISTINCT *) is not supported"));
        }
        None
    } else if args.len() == 1 {
        Some(bind_expr(&args[0], env)?)
    } else {
        return Err(Error::invalid(format!(
            "{name} expects exactly one argument"
        )));
    };
    let ty = match func {
        AggFunc::Count => DataType::Int,
        AggFunc::Avg => DataType::Float,
        _ => arg
            .as_ref()
            .and_then(|a| a.infer_type(&env.columns))
            .unwrap_or(DataType::Int),
    };
    let arg_text = arg
        .as_ref()
        .map(|a| expr_text(a, Some(&env.columns)))
        .unwrap_or_else(|| "*".to_string());
    let name = format!(
        "{}({}{})",
        func.name(),
        if *distinct { "DISTINCT " } else { "" },
        arg_text
    );
    Ok(AggSpec {
        func,
        arg,
        distinct: *distinct,
        name,
        ty,
    })
}

fn plan_table_scan(source: &Source, stats: &StatsMap) -> Plan {
    let ts = stats.get(&source.table.id).cloned().unwrap_or_default();
    Plan::new(
        PlanNode::Scan {
            table_id: source.table.id,
            table: source.table.name.clone(),
            alias: source.alias.clone(),
            columns: source.columns.clone(),
            filter: None,
            index: None,
        },
        ts.rows,
    )
}

fn apply_scan_filter(
    source: &Source,
    plan: Plan,
    filters: &[BExpr],
    stats: &StatsMap,
) -> Result<Plan> {
    if filters.is_empty() {
        return Ok(plan);
    }
    let filter = combine_and(filters).expect("nonempty");
    let ts = stats.get(&source.table.id).cloned().unwrap_or_default();
    let ctx = ColumnStatsMap::for_table(source.table.id, source.columns.len());
    let index = find_index(&source.table, &filter, &ts);
    let rows = if let Some(ix) = &index {
        estimate_index_rows(ix, &filter, &ctx, stats, ts.rows)
    } else {
        let sel = selectivity(&filter, &ctx, stats);
        ((ts.rows as f64) * sel).round() as u64
    };
    let node = match plan.node {
        PlanNode::Scan {
            table_id,
            table,
            alias,
            columns,
            ..
        } => PlanNode::Scan {
            table_id,
            table,
            alias,
            columns,
            filter: Some(filter),
            index,
        },
        other => {
            return Ok(Plan::new(
                PlanNode::Filter {
                    input: Box::new(Plan::new(other, plan.est_rows)),
                    predicate: filter,
                },
                rows,
            ))
        }
    };
    Ok(Plan::new(node, rows))
}

pub fn plan_select(sel: &Select, catalog: &Catalog, stats: &StatsMap) -> Result<Plan> {
    let env = build_env(&sel.from, catalog)?;
    let mut scans: Vec<Plan> = env
        .sources
        .iter()
        .map(|s| plan_table_scan(s, stats))
        .collect();

    let where_parts = match &sel.filter {
        Some(e) => split_conjuncts(&bind_expr(e, &env)?),
        None => Vec::new(),
    };
    let mut pushed: Vec<Vec<BExpr>> = vec![Vec::new(); env.sources.len()];
    let mut remaining: Vec<BExpr> = Vec::new();
    for part in where_parts {
        let mut cols = Vec::new();
        expr_columns(&part, &mut cols);
        let mut owner: Option<usize> = None;
        let mut single = true;
        for c in &cols {
            match env.source_of_column(*c) {
                Some(s) => match owner {
                    None => owner = Some(s),
                    Some(o) if o == s => {}
                    _ => {
                        single = false;
                        break;
                    }
                },
                None => {
                    single = false;
                    break;
                }
            }
        }
        if single {
            if let Some(s) = owner {
                let map: Vec<usize> = (0..env.columns.len())
                    .map(|i| {
                        if env.source_of_column(i) == Some(s) {
                            env.local_col(i)
                        } else {
                            usize::MAX
                        }
                    })
                    .collect();
                pushed[s].push(part.rewrite_columns(&map));
            } else {
                remaining.push(part);
            }
        } else {
            remaining.push(part);
        }
    }
    for (i, source) in env.sources.iter().enumerate() {
        let filters = std::mem::take(&mut pushed[i]);
        scans[i] = apply_scan_filter(source, scans[i].clone(), &filters, stats)?;
    }

    let mut on_by_item: Vec<Vec<BExpr>> = vec![Vec::new(); env.sources.len()];
    for i in 1..env.sources.len() {
        if let Some(on) = &sel.from[i].on {
            for p in split_conjuncts(&bind_expr(on, &env)?) {
                let mut cols = Vec::new();
                expr_columns(&p, &mut cols);
                if cols
                    .iter()
                    .any(|c| env.source_of_column(*c).map(|s| s > i).unwrap_or(true))
                {
                    return Err(Error::invalid(
                        "JOIN ON may only reference tables to its left",
                    ));
                }
                on_by_item[i].push(p);
            }
        }
    }

    let condition_sources = |e: &BExpr| -> Vec<usize> {
        let mut cols = Vec::new();
        expr_columns(e, &mut cols);
        let mut srcs: Vec<usize> = cols
            .into_iter()
            .filter_map(|c| env.source_of_column(c))
            .collect();
        srcs.sort_unstable();
        srcs.dedup();
        srcs
    };

    let all_inner = env.sources.len() > 1
        && sel
            .from
            .iter()
            .skip(1)
            .all(|f| matches!(f.join, JoinKind::Inner | JoinKind::Cross));

    let mut plan = if scans.is_empty() {
        Plan::new(
            PlanNode::Values {
                rows: vec![vec![]],
                columns: Vec::new(),
            },
            1,
        )
    } else if env.sources.len() == 1 {
        scans[0].clone()
    } else if all_inner {
        // Cost-based join ordering over inner joins. Start with the smallest
        // scan, then greedily add the table producing the smallest estimated
        // intermediate cardinality. Conditions are applied as soon as all of
        // their tables are present.
        let mut conditions: Vec<BExpr> = Vec::new();
        for parts in &on_by_item[1..] {
            conditions.extend(parts.iter().cloned());
        }
        conditions.extend(remaining.iter().cloned());
        let refs: Vec<Vec<usize>> = conditions.iter().map(condition_sources).collect();
        let n = env.sources.len();
        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut in_order = vec![false; n];
        let first = (0..n).min_by_key(|i| (scans[*i].est_rows, *i)).unwrap_or(0);
        order.push(first);
        in_order[first] = true;
        let mut est = scans[first].est_rows;
        while order.len() < n {
            let mut best: Option<(usize, u64)> = None;
            for c in 0..n {
                if in_order[c] {
                    continue;
                }
                let mut mask = 0usize;
                for s in &order {
                    mask |= 1 << *s;
                }
                mask |= 1 << c;
                let mut sel = 1.0f64;
                for (idx, r) in refs.iter().enumerate() {
                    if r.iter().all(|s| mask & (1 << *s) != 0) && r.iter().any(|s| *s == c) {
                        sel *= join_selectivity(&conditions[idx], &env.stats_ctx, stats);
                    }
                }
                let rows = ((est as f64) * (scans[c].est_rows as f64) * sel).round() as u64;
                if best.map(|(_, b)| rows < b).unwrap_or(true) {
                    best = Some((c, rows));
                }
            }
            let (c, rows) = best.ok_or_else(|| Error::invalid("join ordering failed"))?;
            order.push(c);
            in_order[c] = true;
            est = rows;
        }
        // Remap every original column position into the reordered schema.
        let mut old_to_new = vec![usize::MAX; env.columns.len()];
        let mut new_ctx = ColumnStatsMap::default();
        let mut next = 0usize;
        for s in &order {
            let src = &env.sources[*s];
            for local in 0..src.columns.len() {
                old_to_new[src.offset + local] = next;
                new_ctx.table_of.push(src.table.id);
                new_ctx.local.push(local);
                next += 1;
            }
        }
        let mut used = vec![false; conditions.len()];
        let mut plan = scans[order[0]].clone();
        let mut available = 1usize << order[0];
        // Conditions that are already fully available (single-table ON).
        let mut ready_parts = Vec::new();
        for (idx, r) in refs.iter().enumerate() {
            if !used[idx] && r.iter().all(|s| available & (1 << *s) != 0) {
                used[idx] = true;
                ready_parts.push(conditions[idx].rewrite_columns(&old_to_new));
            }
        }
        if let Some(pred) = combine_and(&ready_parts) {
            let sel = selectivity(&pred, &new_ctx, stats);
            let rows = ((plan.est_rows as f64) * sel).round() as u64;
            plan = Plan::new(
                PlanNode::Filter {
                    input: Box::new(plan),
                    predicate: pred,
                },
                rows,
            );
        }
        for s in order.iter().skip(1) {
            available |= 1 << *s;
            let mut parts = Vec::new();
            for (idx, r) in refs.iter().enumerate() {
                if !used[idx] && r.iter().all(|x| available & (1 << *x) != 0) {
                    used[idx] = true;
                    parts.push(conditions[idx].rewrite_columns(&old_to_new));
                }
            }
            let on = combine_and(&parts);
            let left_len = plan.columns().len();
            let algo = match &on {
                Some(e) if is_equi_join(e, left_len) => JoinAlgo::Hash,
                _ => JoinAlgo::NestedLoop,
            };
            let left_rows = plan.est_rows;
            let right_rows = scans[*s].est_rows;
            let inner = if let Some(e) = &on {
                let sel = join_selectivity(e, &new_ctx, stats);
                ((left_rows as f64) * (right_rows as f64) * sel).round() as u64
            } else {
                left_rows.saturating_mul(right_rows)
            };
            plan = Plan::new(
                PlanNode::Join {
                    left: Box::new(plan),
                    right: Box::new(scans[*s].clone()),
                    kind: PlanJoinKind::Inner,
                    on,
                    algo,
                },
                inner,
            );
        }
        let mut leftover = Vec::new();
        for (idx, cond) in conditions.iter().enumerate() {
            if !used[idx] {
                leftover.push(cond.rewrite_columns(&old_to_new));
            }
        }
        if let Some(cond) = combine_and(&leftover) {
            let sel = selectivity(&cond, &new_ctx, stats);
            let rows = ((plan.est_rows as f64) * sel).round() as u64;
            plan = Plan::new(
                PlanNode::Filter {
                    input: Box::new(plan),
                    predicate: cond,
                },
                rows,
            );
        }
        if order.iter().enumerate().any(|(i, s)| i != *s) {
            // Restore the original column order for the clauses bound above.
            let items: Vec<ProjectItem> = env
                .columns
                .iter()
                .enumerate()
                .map(|(old, c)| ProjectItem {
                    name: c.name.clone(),
                    expr: BExpr::Column(old_to_new[old]),
                    ty: c.ty,
                })
                .collect();
            let est = plan.est_rows;
            plan = Plan::new(
                PlanNode::Project {
                    input: Box::new(plan),
                    items,
                },
                est,
            );
        }
        plan
    } else {
        // Left joins preserve their written order and ON placement.
        let mut plan = scans[0].clone();
        let mut still = remaining.clone();
        for i in 1..env.sources.len() {
            let item = &sel.from[i];
            let kind = match item.join {
                JoinKind::Left => PlanJoinKind::Left,
                JoinKind::Cross => PlanJoinKind::Cross,
                _ => PlanJoinKind::Inner,
            };
            let mut on_parts: Vec<BExpr> = on_by_item[i].clone();
            let mut keep = Vec::new();
            for cond in still.drain(..) {
                let mut cols = Vec::new();
                expr_columns(&cond, &mut cols);
                let ready = cols
                    .iter()
                    .all(|c| env.source_of_column(*c).map(|s| s <= i).unwrap_or(false));
                if ready {
                    on_parts.push(cond);
                } else {
                    keep.push(cond);
                }
            }
            still = keep;
            let on = combine_and(&on_parts);
            let left_len = plan.columns().len();
            let algo = match &on {
                Some(e) if is_equi_join(e, left_len) => JoinAlgo::Hash,
                _ => JoinAlgo::NestedLoop,
            };
            let left_rows = plan.est_rows;
            let right_rows = scans[i].est_rows;
            let inner = if let Some(e) = &on {
                let sel = join_selectivity(e, &env.stats_ctx, stats);
                ((left_rows as f64) * (right_rows as f64) * sel).round() as u64
            } else {
                left_rows.saturating_mul(right_rows)
            };
            let est = match kind {
                PlanJoinKind::Left => inner.max(left_rows),
                _ => inner,
            };
            plan = Plan::new(
                PlanNode::Join {
                    left: Box::new(plan),
                    right: Box::new(scans[i].clone()),
                    kind,
                    on,
                    algo,
                },
                est,
            );
        }
        if let Some(cond) = combine_and(&still) {
            let sel = selectivity(&cond, &env.stats_ctx, stats);
            let rows = ((plan.est_rows as f64) * sel).round() as u64;
            plan = Plan::new(
                PlanNode::Filter {
                    input: Box::new(plan),
                    predicate: cond,
                },
                rows,
            );
        }
        plan
    };

    // Determine aggregate mode.
    let mut agg_asts = Vec::new();
    for item in &sel.items {
        if let SelectItem::Expr { expr, .. } = item {
            collect_aggs(expr, &mut agg_asts)?;
        }
    }
    if let Some(h) = &sel.having {
        collect_aggs(h, &mut agg_asts)?;
    }
    for o in &sel.order_by {
        collect_aggs(&o.expr, &mut agg_asts)?;
    }
    let aggregate_mode = !sel.group_by.is_empty() || !agg_asts.is_empty();
    if sel.having.is_some() && !aggregate_mode {
        return Err(Error::invalid("HAVING requires GROUP BY or an aggregate"));
    }

    let mut group_asts = Vec::new();
    let mut group_exprs = Vec::new();
    for g in &sel.group_by {
        if g.contains_aggregate() {
            return Err(Error::invalid(
                "GROUP BY expressions cannot contain aggregates",
            ));
        }
        group_asts.push(g.clone());
        group_exprs.push(bind_expr(g, &env)?);
    }

    let mut agg_specs = Vec::new();
    let mut agg_types = Vec::new();
    for a in &agg_asts {
        let spec = agg_spec(a, &env)?;
        agg_types.push(spec.ty);
        agg_specs.push(spec);
    }
    let group_count = group_exprs.len();
    let agg_columns: Vec<ColumnInfo> = group_exprs
        .iter()
        .enumerate()
        .map(|(i, e)| ColumnInfo {
            table: None,
            name: expr_name(&group_asts[i]),
            ty: e.infer_type(&env.columns).unwrap_or(DataType::Text),
        })
        .chain(agg_specs.iter().map(|a| ColumnInfo {
            table: None,
            name: a.name.clone(),
            ty: a.ty,
        }))
        .collect();

    // Build output expressions.
    let mut bound_items: Vec<(String, BExpr)> = Vec::new();
    let mut alias_map: Vec<(String, BExpr)> = Vec::new();
    for item in &sel.items {
        match item {
            SelectItem::Wildcard { table } => {
                if aggregate_mode {
                    return Err(Error::invalid(
                        "SELECT * is not valid with GROUP BY/aggregates",
                    ));
                }
                let source_idx = match table {
                    Some(q) => env
                        .sources
                        .iter()
                        .position(|s| {
                            s.alias.eq_ignore_ascii_case(q) || s.table.name.eq_ignore_ascii_case(q)
                        })
                        .ok_or_else(|| Error::invalid(format!("unknown table or alias '{q}'")))?,
                    None => {
                        if env.sources.is_empty() {
                            continue;
                        }
                        usize::MAX
                    }
                };
                for (s, src) in env.sources.iter().enumerate() {
                    if source_idx != usize::MAX && s != source_idx {
                        continue;
                    }
                    for (ci, c) in src.columns.iter().enumerate() {
                        bound_items.push((c.name.clone(), BExpr::Column(src.offset + ci)));
                    }
                }
            }
            SelectItem::Expr { expr, alias } => {
                let bound = if aggregate_mode {
                    bind_post_agg(
                        expr,
                        &env,
                        &group_asts,
                        &agg_asts,
                        &agg_types,
                        group_count,
                        &agg_columns,
                    )?
                } else {
                    if expr.contains_aggregate() {
                        return Err(Error::invalid("internal aggregate planning error"));
                    }
                    bind_expr(expr, &env)?
                };
                let name = alias.clone().unwrap_or_else(|| expr_name(expr));
                if let Some(a) = alias {
                    alias_map.push((a.clone(), bound.clone()));
                }
                bound_items.push((name, bound));
            }
        }
    }
    if bound_items.is_empty() {
        return Err(Error::invalid("SELECT list resolved to no columns"));
    }

    let mut having_bound = None;
    if let Some(h) = &sel.having {
        having_bound = Some(bind_post_agg(
            h,
            &env,
            &group_asts,
            &agg_asts,
            &agg_types,
            group_count,
            &agg_columns,
        )?);
    }

    let mut sort_keys: Vec<SortKey> = Vec::new();
    for o in &sel.order_by {
        let alias_expr = if let Expr::Column { table: None, name } = &o.expr {
            alias_map
                .iter()
                .find(|(a, _)| a.eq_ignore_ascii_case(name))
                .map(|(_, e)| e.clone())
        } else {
            None
        };
        let expr = match alias_expr {
            Some(e) => e,
            None => {
                if aggregate_mode {
                    bind_post_agg(
                        &o.expr,
                        &env,
                        &group_asts,
                        &agg_asts,
                        &agg_types,
                        group_count,
                        &agg_columns,
                    )?
                } else {
                    bind_expr(&o.expr, &env)?
                }
            }
        };
        sort_keys.push(SortKey {
            expr,
            asc: o.asc,
            nulls_first: o.nulls_first,
        });
    }

    let mut input_est = plan.est_rows;
    if aggregate_mode {
        let group_columns: Vec<BExpr> = group_exprs.clone();
        let group_est = if group_columns.is_empty() {
            1
        } else {
            let mut product = 1u64;
            for g in &group_columns {
                let d = match g {
                    BExpr::Column(c) => env
                        .stats_ctx
                        .table_of
                        .get(*c)
                        .and_then(|t| stats.get(t))
                        .and_then(|s| s.distinct.get(&env.stats_ctx.local[*c]).copied())
                        .unwrap_or(4),
                    _ => 4,
                };
                product = product.saturating_mul(d.max(1));
            }
            product.min(input_est.max(1)).max(1)
        };
        plan = Plan::new(
            PlanNode::Aggregate {
                input: Box::new(plan),
                group_by: group_exprs,
                aggs: agg_specs,
                columns: agg_columns.clone(),
            },
            group_est,
        );
        input_est = group_est;
        if let Some(h) = having_bound {
            let sel = selectivity(&h, &ColumnStatsMap::for_table(0, agg_columns.len()), stats);
            let rows = ((input_est as f64) * sel).round() as u64;
            plan = Plan::new(
                PlanNode::Filter {
                    input: Box::new(plan),
                    predicate: h,
                },
                rows,
            );
            input_est = rows;
        }
    }

    if !sort_keys.is_empty() {
        plan = Plan::new(
            PlanNode::Sort {
                input: Box::new(plan),
                keys: sort_keys,
            },
            input_est,
        );
    }

    let mut project_items = Vec::with_capacity(bound_items.len());
    for (name, expr) in bound_items {
        let columns = if aggregate_mode {
            &agg_columns
        } else {
            &env.columns
        };
        let ty = expr.infer_type(columns).unwrap_or(DataType::Text);
        project_items.push(ProjectItem { name, expr, ty });
    }
    plan = Plan::new(
        PlanNode::Project {
            input: Box::new(plan),
            items: project_items,
        },
        input_est,
    );
    if sel.distinct {
        plan = Plan::new(
            PlanNode::Distinct {
                input: Box::new(plan),
            },
            input_est,
        );
    }
    if sel.limit.is_some() || sel.offset > 0 {
        let limited = sel
            .limit
            .map(|l| (input_est as usize).min(l))
            .unwrap_or(input_est as usize);
        plan = Plan::new(
            PlanNode::Limit {
                input: Box::new(plan),
                limit: sel.limit,
                offset: sel.offset,
            },
            limited as u64,
        );
    }
    Ok(plan)
}

fn table_columns(meta: &TableMeta) -> Vec<ColumnInfo> {
    meta.schema
        .columns
        .iter()
        .map(|c| ColumnInfo::new(Some(&meta.name), &c.name, c.ty))
        .collect()
}

pub fn plan_insert(ins: &Insert, catalog: &Catalog) -> Result<Plan> {
    let meta = catalog
        .table_by_name(&ins.table)
        .ok_or_else(|| Error::not_found(format!("table '{}'", ins.table)))?
        .clone();
    let indices: Vec<usize> = match &ins.columns {
        Some(cols) => {
            let mut out = Vec::new();
            for c in cols {
                let i = meta
                    .schema
                    .index_of(c)
                    .ok_or_else(|| Error::invalid(format!("unknown column '{}'", c)))?;
                if out.contains(&i) {
                    return Err(Error::invalid(format!("duplicate column '{c}'")));
                }
                out.push(i);
            }
            out
        }
        None => (0..meta.schema.columns.len()).collect(),
    };
    let env = Env::empty();
    let mut rows = Vec::with_capacity(ins.rows.len());
    for row in &ins.rows {
        if row.len() != indices.len() {
            return Err(Error::invalid(format!(
                "row has {} values but {} columns were specified",
                row.len(),
                indices.len()
            )));
        }
        let mut bound = Vec::with_capacity(row.len());
        for e in row {
            let b = bind_expr(e, &env)?;
            if b.contains_column() {
                return Err(Error::invalid("INSERT values cannot reference columns"));
            }
            bound.push(b);
        }
        rows.push(bound);
    }
    Ok(Plan::new(
        PlanNode::Insert {
            table_id: meta.id,
            table: meta.name.clone(),
            columns: indices,
            rows,
            table_columns: table_columns(&meta),
        },
        ins.rows.len() as u64,
    ))
}

pub fn plan_update(upd: &Update, catalog: &Catalog, stats: &StatsMap) -> Result<Plan> {
    let meta = catalog
        .table_by_name(&upd.table)
        .ok_or_else(|| Error::not_found(format!("table '{}'", upd.table)))?
        .clone();
    let env = build_env(
        &[FromItem {
            table: meta.name.clone(),
            alias: None,
            join: JoinKind::First,
            on: None,
        }],
        catalog,
    )?;
    let filter = match &upd.filter {
        Some(e) => Some(bind_expr(e, &env)?),
        None => None,
    };
    let mut scan = plan_table_scan(&env.sources[0], stats);
    if let Some(f) = &filter {
        let filters = split_conjuncts(f);
        scan = apply_scan_filter(&env.sources[0], scan, &filters, stats)?;
    }
    let mut assignments = Vec::new();
    for (name, expr) in &upd.assignments {
        let idx = meta
            .schema
            .index_of(name)
            .ok_or_else(|| Error::invalid(format!("unknown column '{name}'")))?;
        if assignments.iter().any(|(i, _): &(usize, BExpr)| *i == idx) {
            return Err(Error::invalid(format!("column '{name}' assigned twice")));
        }
        let b = bind_expr(expr, &env)?;
        assignments.push((idx, b));
    }
    let est = scan.est_rows;
    Ok(Plan::new(
        PlanNode::Update {
            table_id: meta.id,
            table: meta.name.clone(),
            assignments,
            filter,
            scan: Box::new(scan),
        },
        est,
    ))
}

pub fn plan_delete(del: &Delete, catalog: &Catalog, stats: &StatsMap) -> Result<Plan> {
    let meta = catalog
        .table_by_name(&del.table)
        .ok_or_else(|| Error::not_found(format!("table '{}'", del.table)))?
        .clone();
    let env = build_env(
        &[FromItem {
            table: meta.name.clone(),
            alias: None,
            join: JoinKind::First,
            on: None,
        }],
        catalog,
    )?;
    let filter = match &del.filter {
        Some(e) => Some(bind_expr(e, &env)?),
        None => None,
    };
    let mut scan = plan_table_scan(&env.sources[0], stats);
    if let Some(f) = &filter {
        let filters = split_conjuncts(f);
        scan = apply_scan_filter(&env.sources[0], scan, &filters, stats)?;
    }
    let est = scan.est_rows;
    Ok(Plan::new(
        PlanNode::Delete {
            table_id: meta.id,
            table: meta.name.clone(),
            filter,
            scan: Box::new(scan),
        },
        est,
    ))
}

pub fn plan_statement(stmt: &Statement, catalog: &Catalog, stats: &StatsMap) -> Result<Plan> {
    match stmt {
        Statement::Select(s) => plan_select(s, catalog, stats),
        Statement::Insert(i) => plan_insert(i, catalog),
        Statement::Update(u) => plan_update(u, catalog, stats),
        Statement::Delete(d) => plan_delete(d, catalog, stats),
        other => Err(Error::invalid(format!(
            "{} is handled by the engine, not the planner",
            other.kind()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_sql;
    use cairn_pager::types::Column;
    use cairn_pager::types::Schema;

    fn catalog() -> Catalog {
        let mut c = Catalog::default();
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("name", DataType::Text, true),
            Column::new("age", DataType::Int, true),
        ])
        .unwrap();
        let t = c.create_table("users", schema, 2).unwrap();
        c.add_index("users", "users_id", 0, 9, true).unwrap();
        let _ = t;
        c
    }

    fn stats() -> StatsMap {
        let mut m = StatsMap::new();
        let mut s = TableStats::default();
        s.rows = 100;
        s.distinct.insert(0, 100);
        s.distinct.insert(2, 20);
        m.insert(1, s);
        m
    }

    fn select(sql: &str) -> Plan {
        let stmt = parse_sql(sql).unwrap();
        let Statement::Select(s) = stmt else { panic!() };
        plan_select(&s, &catalog(), &stats()).unwrap()
    }

    #[test]
    fn simple_select_with_pushdown_and_index() {
        let p = select("SELECT name FROM users WHERE id = 7");
        let text = p.explain();
        assert!(text.contains("index=users_id"));
        assert!(text.contains("Project"));
    }

    #[test]
    fn aggregate_plan() {
        let p =
            select("SELECT age, count(*), avg(age) FROM users GROUP BY age HAVING count(*) > 1");
        let text = p.explain();
        assert!(text.contains("Aggregate"));
        assert!(text.contains("Filter"));
        assert!(text.contains("count(*)"));
    }

    #[test]
    fn order_limit_distinct() {
        let p = select("SELECT DISTINCT name FROM users ORDER BY name LIMIT 5");
        let text = p.explain();
        assert!(text.contains("Distinct"));
        assert!(text.contains("Sort"));
        assert!(text.contains("Limit"));
    }

    #[test]
    fn join_plan() {
        let p = select("SELECT users.name FROM users JOIN users u2 ON u2.id = users.id");
        let text = p.explain();
        assert!(text.contains("Join"));
    }

    #[test]
    fn unknown_columns_and_tables_error() {
        let c = catalog();
        let st = parse_sql("SELECT nope FROM users").unwrap();
        let Statement::Select(s) = st else { panic!() };
        assert!(plan_select(&s, &c, &stats()).is_err());
        let st = parse_sql("SELECT * FROM nope").unwrap();
        let Statement::Select(s) = st else { panic!() };
        assert!(plan_select(&s, &c, &stats()).is_err());
    }

    #[test]
    fn join_order_uses_estimated_cardinality() {
        let mut c = Catalog::default();
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("fk", DataType::Int, false),
        ])
        .unwrap();
        c.create_table("a", schema.clone(), 2).unwrap();
        c.create_table("b", schema.clone(), 3).unwrap();
        c.create_table("c", schema, 4).unwrap();
        let mut m = StatsMap::new();
        for (id, rows) in [(1u64, 1000u64), (2, 10), (3, 100)] {
            let mut st = TableStats::default();
            st.rows = rows;
            st.distinct.insert(0, rows);
            st.distinct.insert(1, 10);
            m.insert(id, st);
        }
        let stmt =
            parse_sql("SELECT a.id FROM a JOIN b ON b.fk = a.id JOIN c ON c.fk = a.id").unwrap();
        let Statement::Select(sel) = stmt else {
            panic!()
        };
        let plan = plan_select(&sel, &c, &m).unwrap();
        let text = plan.explain();
        let pos_a = text.find("table=a").unwrap();
        let pos_b = text.find("table=b").unwrap();
        let pos_c = text.find("table=c").unwrap();
        assert!(
            pos_b < pos_a && pos_b < pos_c,
            "expected the smallest table b first:\n{text}"
        );
    }

    #[test]
    fn wildcard_expands() {
        let p = select("SELECT * FROM users");
        assert_eq!(p.columns().len(), 3);
    }
}
