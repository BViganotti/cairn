//! SQL lexer, parser, AST, binder, logical planner, and cost-based optimizer.

pub mod ast;
pub mod lexer;
pub mod optimizer;
pub mod parser;
pub mod plan;
pub mod planner;

pub use ast::Statement;
pub use parser::{parse_sql, MAX_DEPTH};
pub use plan::{Plan, PlanNode, StatsMap, TableStats};
pub use planner::{plan_delete, plan_insert, plan_select, plan_statement, plan_update};
