//! Execution engine: expressions, scans, joins, aggregates, DML, DDL, and the
//! public `Engine` used by the server and tests.

pub mod agg;
pub mod engine;
pub mod exec;
pub mod expr;
pub mod index;
pub mod join;
pub mod sort;
pub mod stats;

pub use engine::{
    coerce_row, coerce_row as validate_row, Engine, EngineConfig, QueryResult, ResultColumn,
    Session,
};
pub use exec::{execute_select, IndexMap, SelectOutput};
pub use expr::eval;
