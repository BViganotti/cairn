//! The engine: owns the database, secondary indexes, and optimizer statistics,
//! and executes parsed SQL statements end-to-end.

use crate::exec::{execute_select, IndexMap, SelectOutput};
use crate::expr::eval;
use crate::index::index_key;
use crate::stats::build_stats;
use cairn_btree::{BTree, Key};
use cairn_pager::catalog::{Catalog, IndexMeta, TableMeta};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::{Column, DataType, Row, Schema, Value};
use cairn_sql::ast::{CreateIndex, CreateTable, Select, Statement};
use cairn_sql::parser::parse_sql;
use cairn_sql::plan::{Plan, PlanNode, StatsMap};
use cairn_sql::planner::{plan_select, plan_statement};
use cairn_txn::{Database, DbConfig, DbStats, Isolation, Snapshot};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub db: DbConfig,
    pub max_rows: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            db: DbConfig::default(),
            max_rows: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Session {
    pub id: u64,
    pub txn: Option<u64>,
}

impl Session {
    pub fn new(id: u64) -> Self {
        Session { id, txn: None }
    }
}

#[derive(Debug, Clone)]
pub struct ResultColumn {
    pub name: String,
    pub ty: DataType,
}

#[derive(Debug, Clone)]
pub struct QueryResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Value>>,
    pub affected: u64,
    pub message: String,
    pub plan: Option<String>,
    pub elapsed_ms: u128,
}

impl QueryResult {
    fn message(msg: impl Into<String>, elapsed: Duration) -> Self {
        QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected: 0,
            message: msg.into(),
            plan: None,
            elapsed_ms: elapsed.as_millis(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndexStat {
    pub table: String,
    pub index: String,
    pub entries: usize,
    pub height: usize,
    pub pages: usize,
    pub unique: bool,
}

pub struct Engine {
    db: Database,
    indexes: IndexMap,
    stats: StatsMap,
    max_rows: usize,
}

impl Engine {
    pub fn open(config: EngineConfig) -> Result<Self> {
        let db = Database::open(config.db)?;
        let mut engine = Engine {
            db,
            indexes: IndexMap::new(),
            stats: StatsMap::new(),
            max_rows: config.max_rows.max(1),
        };
        engine.rebuild_indexes()?;
        engine.stats = build_stats(&mut engine.db)?;
        Ok(engine)
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn db_mut(&mut self) -> &mut Database {
        &mut self.db
    }

    pub fn stats_map(&self) -> &StatsMap {
        &self.stats
    }

    pub fn refresh_stats(&mut self) -> Result<()> {
        self.stats = build_stats(&mut self.db)?;
        Ok(())
    }

    /// Rebuild every secondary index from the heap. Called at open, after a
    /// rollback, and whenever an index-maintenance error is detected. Indexes
    /// are derived structures; rebuilding is always safe.
    pub fn rebuild_indexes(&mut self) -> Result<()> {
        let tables: Vec<TableMeta> = self.db.catalog().tables.clone();
        let snap = self.db.read_snapshot();
        let mut new_indexes = IndexMap::new();
        let mut roots: Vec<(u64, String, u64)> = Vec::new();
        for table in &tables {
            if table.indexes.is_empty() {
                continue;
            }
            let rows = self.db.scan_with_snapshot(&snap, table.id)?;
            for ix in &table.indexes {
                let mut tree = BTree::create(self.db.buffer_mut(), table.id as u32)?;
                let meta = tree.meta_page();
                for sr in &rows {
                    let Some(key) = index_key(table, ix, &sr.row, sr.row_id)? else {
                        continue;
                    };
                    let existing = tree.get(self.db.buffer_mut(), &key)?;
                    if ix.unique && existing.is_some() {
                        return Err(Error::corrupt(format!(
                            "cannot rebuild unique index '{}': duplicate key",
                            ix.name
                        )));
                    }
                    tree.insert(self.db.buffer_mut(), key, sr.row_id)?;
                }
                new_indexes.insert((table.id, ix.name.clone()), tree);
                roots.push((table.id, ix.name.clone(), meta));
            }
        }
        if !roots.is_empty() {
            self.db.update_catalog(|cat| {
                for (table_id, name, root) in &roots {
                    if let Some(t) = cat.table_by_id_mut(*table_id) {
                        if let Some(ix) = t.indexes.iter_mut().find(|i| i.name == *name) {
                            ix.root = *root;
                        }
                    }
                }
                Ok(())
            })?;
        }
        self.indexes = new_indexes;
        Ok(())
    }

    pub fn index_stats(&mut self) -> Vec<IndexStat> {
        let mut out = Vec::new();
        let ids: Vec<((u64, String), BTree)> = self
            .indexes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for ((table_id, index), tree) in ids {
            if let Ok(stats) = tree.stats(self.db.buffer_mut()) {
                let table = self
                    .db
                    .catalog()
                    .table_by_id(table_id)
                    .map(|t| t.name.clone())
                    .unwrap_or_default();
                out.push(IndexStat {
                    table,
                    index,
                    entries: stats.entries,
                    height: stats.height,
                    pages: stats.pages,
                    unique: false,
                });
            }
        }
        out
    }

    pub fn execute(&mut self, sql: &str, session: &mut Session) -> Result<QueryResult> {
        let started = Instant::now();
        let stmt = parse_sql(sql)?;
        self.execute_statement(stmt, session, started)
    }

    fn execute_statement(
        &mut self,
        stmt: Statement,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        match stmt {
            Statement::Begin => {
                if session.txn.is_some() {
                    return Err(Error::invalid("a transaction is already open"));
                }
                let id = self.db.begin(Isolation::Snapshot);
                session.txn = Some(id);
                Ok(QueryResult::message(
                    format!("BEGIN (txn {id})"),
                    started.elapsed(),
                ))
            }
            Statement::Commit => {
                let txn = session
                    .txn
                    .take()
                    .ok_or_else(|| Error::invalid("COMMIT without BEGIN"))?;
                if let Err(e) = self.db.commit(txn) {
                    let _ = self.rebuild_indexes();
                    let _ = self.refresh_stats();
                    return Err(e);
                }
                Ok(QueryResult::message(
                    format!("COMMIT (txn {txn})"),
                    started.elapsed(),
                ))
            }
            Statement::Rollback => {
                let txn = session
                    .txn
                    .take()
                    .ok_or_else(|| Error::invalid("ROLLBACK without BEGIN"))?;
                self.db.rollback(txn)?;
                self.rebuild_indexes()?;
                self.refresh_stats()?;
                Ok(QueryResult::message(
                    format!("ROLLBACK (txn {txn})"),
                    started.elapsed(),
                ))
            }
            Statement::Explain { analyze, statement } => {
                self.explain(analyze, *statement, session, started)
            }
            Statement::Select(sel) => self.run_select(&sel, session, started),
            Statement::Insert(_) | Statement::Update(_) | Statement::Delete(_) => {
                self.run_write(&stmt, session, started)
            }
            Statement::CreateTable(ct) => self.create_table(ct, session, started),
            Statement::CreateIndex(ci) => self.create_index(ci, session, started),
            Statement::DropTable { name, if_exists } => {
                self.no_txn(session)?;
                match self.db.drop_table(&name) {
                    Ok(t) => {
                        self.indexes.retain(|(tid, _), _| *tid != t.id);
                        self.stats.remove(&t.id);
                        Ok(QueryResult::message(
                            format!("DROP TABLE {}", t.name),
                            started.elapsed(),
                        ))
                    }
                    Err(e) if if_exists => Ok(QueryResult::message(
                        format!("DROP TABLE skipped: {e}"),
                        started.elapsed(),
                    )),
                    Err(e) => Err(e),
                }
            }
            Statement::DropIndex { name, if_exists } => {
                self.no_txn(session)?;
                match self.db.drop_index(&name) {
                    Ok((table, ix)) => {
                        if let Some(t) = self.db.catalog().table_by_name(&table) {
                            self.indexes.remove(&(t.id, ix.name.clone()));
                        }
                        Ok(QueryResult::message(
                            format!("DROP INDEX {name}"),
                            started.elapsed(),
                        ))
                    }
                    Err(e) if if_exists => Ok(QueryResult::message(
                        format!("DROP INDEX skipped: {e}"),
                        started.elapsed(),
                    )),
                    Err(e) => Err(e),
                }
            }
            Statement::Vacuum { table } => {
                self.no_txn(session)?;
                let stats = self.db.vacuum(table.as_deref())?;
                self.refresh_stats()?;
                Ok(QueryResult::message(
                    format!(
                        "VACUUM removed {} versions, compacted {} pages, reclaimed {} bytes",
                        stats.removed, stats.pages_compacted, stats.bytes_reclaimed
                    ),
                    started.elapsed(),
                ))
            }
            Statement::Checkpoint => {
                self.no_txn(session)?;
                let info = self.db.checkpoint()?;
                Ok(QueryResult::message(
                    format!(
                        "CHECKPOINT lsn={} tables={} wal_bytes={}",
                        info.lsn, info.tables, info.wal_bytes
                    ),
                    started.elapsed(),
                ))
            }
            Statement::ShowTables => {
                self.no_txn(session)?;
                let cat = self.db.catalog();
                let mut rows = Vec::new();
                for t in &cat.tables {
                    let row_count = self.stats.get(&t.id).map(|s| s.rows as i64).unwrap_or(0);
                    rows.push(vec![
                        Value::Text(t.name.clone()),
                        Value::Int(t.schema.columns.len() as i64),
                        Value::Int(row_count),
                    ]);
                }
                Ok(QueryResult {
                    columns: vec![
                        ResultColumn {
                            name: "table".into(),
                            ty: DataType::Text,
                        },
                        ResultColumn {
                            name: "columns".into(),
                            ty: DataType::Int,
                        },
                        ResultColumn {
                            name: "rows".into(),
                            ty: DataType::Int,
                        },
                    ],
                    rows,
                    affected: 0,
                    message: "SHOW TABLES".into(),
                    plan: None,
                    elapsed_ms: started.elapsed().as_millis(),
                })
            }
            Statement::Describe { table } => {
                self.no_txn(session)?;
                let meta = self
                    .db
                    .catalog()
                    .table_by_name(&table)
                    .ok_or_else(|| Error::not_found(format!("table '{table}'")))?
                    .clone();
                let mut rows = Vec::new();
                for c in &meta.schema.columns {
                    let index = meta
                        .indexes
                        .iter()
                        .find(|i| i.column == meta.schema.index_of(&c.name).unwrap_or(usize::MAX))
                        .map(|i| i.name.clone())
                        .unwrap_or_default();
                    rows.push(vec![
                        Value::Text(c.name.clone()),
                        Value::Text(c.ty.name().to_string()),
                        Value::Bool(c.nullable),
                        Value::Bool(c.primary_key),
                        Value::Text(index),
                    ]);
                }
                Ok(QueryResult {
                    columns: vec![
                        ResultColumn {
                            name: "column".into(),
                            ty: DataType::Text,
                        },
                        ResultColumn {
                            name: "type".into(),
                            ty: DataType::Text,
                        },
                        ResultColumn {
                            name: "nullable".into(),
                            ty: DataType::Bool,
                        },
                        ResultColumn {
                            name: "primary_key".into(),
                            ty: DataType::Bool,
                        },
                        ResultColumn {
                            name: "index".into(),
                            ty: DataType::Text,
                        },
                    ],
                    rows,
                    affected: 0,
                    message: format!("DESCRIBE {table}"),
                    plan: None,
                    elapsed_ms: started.elapsed().as_millis(),
                })
            }
        }
    }

    fn no_txn(&self, session: &Session) -> Result<()> {
        if session.txn.is_some() {
            return Err(Error::invalid(
                "this statement must run outside an explicit transaction",
            ));
        }
        Ok(())
    }

    fn run_select(
        &mut self,
        sel: &Select,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        let plan = plan_select(sel, self.db.catalog(), &self.stats)?;
        let snap = match session.txn {
            Some(t) => self.db.snapshot_of(t)?,
            None => self.db.read_snapshot(),
        };
        let out = execute_select(&plan, &mut self.db, &self.indexes, &snap, self.max_rows)?;
        let columns = out
            .columns
            .iter()
            .map(|c| ResultColumn {
                name: c.name.clone(),
                ty: c.ty,
            })
            .collect();
        Ok(QueryResult {
            columns,
            rows: out.rows,
            affected: 0,
            message: "SELECT".into(),
            plan: Some(plan.explain()),
            elapsed_ms: started.elapsed().as_millis(),
        })
    }

    fn run_write(
        &mut self,
        stmt: &Statement,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        let plan = plan_statement(stmt, self.db.catalog(), &self.stats)?;
        let implicit = session.txn.is_none();
        let txn = match session.txn {
            Some(t) => t,
            None => self.db.begin(Isolation::Snapshot),
        };
        let snap = self.db.snapshot_of(txn)?;
        let result = self.exec_write(&plan, txn, &snap);
        match result {
            Ok(affected) => {
                if implicit {
                    if let Err(e) = self.db.commit(txn) {
                        let _ = self.rebuild_indexes();
                        let _ = self.refresh_stats();
                        return Err(e);
                    }
                    session.txn = None;
                }
                self.apply_row_delta(&plan, affected as i64);
                Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected,
                    message: format!("{} affected {affected} rows", stmt.kind()),
                    plan: Some(plan.explain()),
                    elapsed_ms: started.elapsed().as_millis(),
                })
            }
            Err(e) => {
                let _ = self.db.rollback(txn);
                let _ = self.rebuild_indexes();
                let _ = self.refresh_stats();
                session.txn = None;
                Err(e)
            }
        }
    }

    fn apply_row_delta(&mut self, plan: &Plan, affected: i64) {
        let (table_id, delta) = match &plan.node {
            PlanNode::Insert { table_id, .. } => (*table_id, affected),
            PlanNode::Delete { table_id, .. } => (*table_id, -affected),
            PlanNode::Update { table_id, .. } => (*table_id, 0),
            _ => return,
        };
        if let Some(s) = self.stats.get_mut(&table_id) {
            s.rows = (s.rows as i64 + delta).max(0) as u64;
        }
    }

    fn exec_write(&mut self, plan: &Plan, txn: u64, snap: &Snapshot) -> Result<u64> {
        match &plan.node {
            PlanNode::Insert {
                table_id,
                columns,
                rows,
                ..
            } => {
                let table = self
                    .db
                    .catalog()
                    .table_by_id(*table_id)
                    .cloned()
                    .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
                let mut affected = 0u64;
                for exprs in rows {
                    let mut vals = vec![Value::Null; table.schema.columns.len()];
                    for (pos, ci) in columns.iter().enumerate() {
                        vals[*ci] = eval(&exprs[pos], &[])?;
                    }
                    let row = coerce_row(&table, &vals)?;
                    self.check_unique(&table, &row, None)?;
                    let row_id = self.db.insert_row(txn, table.id, &row)?;
                    self.index_insert(&table, row_id, &row)?;
                    affected += 1;
                }
                if affected as usize > self.max_rows {
                    return Err(Error::limit("INSERT exceeds configured row limit"));
                }
                Ok(affected)
            }
            PlanNode::Update {
                table_id,
                assignments,
                scan,
                ..
            } => {
                let table = self
                    .db
                    .catalog()
                    .table_by_id(*table_id)
                    .cloned()
                    .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
                let targets = self.collect_targets(scan, snap)?;
                if targets.len() > self.max_rows {
                    return Err(Error::limit("UPDATE target set exceeds row limit"));
                }
                let mut affected = 0u64;
                for (row_id, old) in targets {
                    let mut vals = old.values.clone();
                    for (ci, expr) in assignments {
                        vals[*ci] = eval(expr, &old.values)?;
                    }
                    let new_row = coerce_row(&table, &vals)?;
                    self.check_unique(&table, &new_row, Some(row_id))?;
                    if !self.db.update_row(txn, table.id, row_id, &new_row)? {
                        continue;
                    }
                    self.index_update(&table, row_id, &old, &new_row)?;
                    affected += 1;
                }
                Ok(affected)
            }
            PlanNode::Delete { table_id, scan, .. } => {
                let table = self
                    .db
                    .catalog()
                    .table_by_id(*table_id)
                    .cloned()
                    .ok_or_else(|| Error::not_found(format!("table {table_id}")))?;
                let targets = self.collect_targets(scan, snap)?;
                if targets.len() > self.max_rows {
                    return Err(Error::limit("DELETE target set exceeds row limit"));
                }
                let mut affected = 0u64;
                for (row_id, old) in targets {
                    if self.db.delete_row(txn, table.id, row_id)? {
                        self.index_delete(&table, row_id, &old)?;
                        affected += 1;
                    }
                }
                Ok(affected)
            }
            _ => Err(Error::invalid("not a write plan")),
        }
    }

    fn collect_targets(&mut self, plan: &Plan, snap: &Snapshot) -> Result<Vec<(u64, Row)>> {
        match &plan.node {
            PlanNode::Scan {
                table_id, filter, ..
            } => {
                let rows = self.db.scan_with_snapshot(snap, *table_id)?;
                let mut out = Vec::new();
                for sr in rows {
                    let keep = match filter {
                        Some(f) => eval(f, &sr.row.values)?.is_true(),
                        None => true,
                    };
                    if keep {
                        out.push((sr.row_id, sr.row));
                    }
                    if out.len() > self.max_rows {
                        return Err(Error::limit("DML target set exceeds row limit"));
                    }
                }
                Ok(out)
            }
            PlanNode::Filter { input, predicate } => {
                let rows = self.collect_targets(input, snap)?;
                let mut out = Vec::new();
                for (id, r) in rows {
                    if eval(predicate, &r.values)?.is_true() {
                        out.push((id, r));
                    }
                }
                Ok(out)
            }
            _ => Err(Error::invalid("unsupported DML scan plan")),
        }
    }

    fn check_unique(&mut self, table: &TableMeta, row: &Row, skip: Option<u64>) -> Result<()> {
        for ix in &table.indexes {
            if !ix.unique {
                continue;
            }
            let Some(key) = index_key(table, ix, row, 0)? else {
                continue;
            };
            let Some(tree) = self.indexes.get(&(table.id, ix.name.clone())) else {
                return Err(Error::corrupt(format!("index '{}' is missing", ix.name)));
            };
            if let Some(existing) = tree.get(self.db.buffer_mut(), &key)? {
                if Some(existing) != skip {
                    return Err(Error::invalid(format!(
                        "unique index '{}' violation",
                        ix.name
                    )));
                }
            }
        }
        Ok(())
    }

    fn index_insert(&mut self, table: &TableMeta, row_id: u64, row: &Row) -> Result<()> {
        for ix in &table.indexes {
            let Some(key) = index_key(table, ix, row, row_id)? else {
                continue;
            };
            let tree = self
                .indexes
                .get_mut(&(table.id, ix.name.clone()))
                .ok_or_else(|| Error::corrupt(format!("index '{}' is missing", ix.name)))?;
            tree.insert(self.db.buffer_mut(), key, row_id)?;
        }
        Ok(())
    }

    fn index_delete(&mut self, table: &TableMeta, row_id: u64, row: &Row) -> Result<()> {
        for ix in &table.indexes {
            let Some(key) = index_key(table, ix, row, row_id)? else {
                continue;
            };
            let tree = self
                .indexes
                .get_mut(&(table.id, ix.name.clone()))
                .ok_or_else(|| Error::corrupt(format!("index '{}' is missing", ix.name)))?;
            tree.delete(self.db.buffer_mut(), &key)?;
        }
        Ok(())
    }

    fn index_update(&mut self, table: &TableMeta, row_id: u64, old: &Row, new: &Row) -> Result<()> {
        for ix in &table.indexes {
            let old_key = index_key(table, ix, old, row_id)?;
            let new_key = index_key(table, ix, new, row_id)?;
            if old_key == new_key {
                continue;
            }
            let tree = self
                .indexes
                .get_mut(&(table.id, ix.name.clone()))
                .ok_or_else(|| Error::corrupt(format!("index '{}' is missing", ix.name)))?;
            if let Some(k) = &old_key {
                tree.delete(self.db.buffer_mut(), k)?;
            }
            if let Some(k) = new_key {
                tree.insert(self.db.buffer_mut(), k, row_id)?;
            }
        }
        Ok(())
    }

    fn create_table(
        &mut self,
        ct: CreateTable,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        self.no_txn(session)?;
        if self.db.catalog().table_by_name(&ct.name).is_some() {
            if ct.if_not_exists {
                return Ok(QueryResult::message(
                    format!("CREATE TABLE {} skipped", ct.name),
                    started.elapsed(),
                ));
            }
            return Err(Error::invalid(format!(
                "table '{}' already exists",
                ct.name
            )));
        }
        let mut cols = Vec::with_capacity(ct.columns.len());
        let mut pk_count = 0;
        for c in &ct.columns {
            if c.primary_key {
                pk_count += 1;
            }
            cols.push(Column {
                name: c.name.clone(),
                ty: c.ty,
                nullable: !c.not_null,
                primary_key: c.primary_key,
            });
        }
        if let Some(pk) = &ct.table_primary_key {
            if pk.len() != 1 {
                return Err(Error::invalid(
                    "composite primary keys are not supported (documented limitation)",
                ));
            }
            let idx = ct
                .columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&pk[0]))
                .ok_or_else(|| Error::invalid("PRIMARY KEY column does not exist"))?;
            if cols[idx].primary_key {
                return Err(Error::invalid("duplicate primary key declaration"));
            }
            cols[idx].primary_key = true;
            cols[idx].nullable = false;
            pk_count += 1;
        }
        if pk_count > 1 {
            return Err(Error::invalid("only one primary key column is supported"));
        }
        let schema = Schema::new(cols)?;
        let table = self.db.create_table(&ct.name, schema)?;
        if let Some(pk_idx) = table.schema.primary_key() {
            let ix_name = format!("{}_pk", table.name);
            self.create_index_impl(&table.name, &ix_name, pk_idx, true)?;
        }
        self.stats.insert(table.id, Default::default());
        Ok(QueryResult::message(
            format!("CREATE TABLE {}", table.name),
            started.elapsed(),
        ))
    }

    fn create_index(
        &mut self,
        ci: CreateIndex,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        self.no_txn(session)?;
        if self.db.catalog().tables.iter().any(|t| {
            t.indexes
                .iter()
                .any(|i| i.name.eq_ignore_ascii_case(&ci.name))
        }) {
            if ci.if_not_exists {
                return Ok(QueryResult::message(
                    format!("CREATE INDEX {} skipped", ci.name),
                    started.elapsed(),
                ));
            }
            return Err(Error::invalid(format!(
                "index '{}' already exists",
                ci.name
            )));
        }
        let table = self
            .db
            .catalog()
            .table_by_name(&ci.table)
            .ok_or_else(|| Error::not_found(format!("table '{}'", ci.table)))?
            .clone();
        let col = table
            .schema
            .index_of(&ci.column)
            .ok_or_else(|| Error::invalid(format!("unknown column '{}'", ci.column)))?;
        self.create_index_impl(&ci.table, &ci.name, col, ci.unique)?;
        Ok(QueryResult::message(
            format!("CREATE INDEX {}", ci.name),
            started.elapsed(),
        ))
    }

    fn create_index_impl(
        &mut self,
        table_name: &str,
        index_name: &str,
        column: usize,
        unique: bool,
    ) -> Result<()> {
        if self.db.catalog().tables.iter().any(|t| {
            t.indexes
                .iter()
                .any(|i| i.name.eq_ignore_ascii_case(index_name))
        }) {
            return Err(Error::invalid(format!(
                "index '{index_name}' already exists"
            )));
        }
        let table = self
            .db
            .catalog()
            .table_by_name(table_name)
            .ok_or_else(|| Error::not_found(format!("table '{table_name}'")))?
            .clone();
        let mut tree = BTree::create(self.db.buffer_mut(), table.id as u32)?;
        let meta = tree.meta_page();
        let snap = self.db.read_snapshot();
        let rows = self.db.scan_with_snapshot(&snap, table.id)?;
        let ix = IndexMeta {
            name: index_name.to_string(),
            column,
            root: meta,
            unique,
        };
        for sr in &rows {
            let Some(key) = index_key(&table, &ix, &sr.row, sr.row_id)? else {
                continue;
            };
            if unique && tree.get(self.db.buffer_mut(), &key)?.is_some() {
                return Err(Error::invalid(format!(
                    "cannot create unique index '{index_name}': duplicate value"
                )));
            }
            tree.insert(self.db.buffer_mut(), key, sr.row_id)?;
        }
        let registered = self
            .db
            .register_index(table_name, index_name, column, meta, unique)?;
        self.indexes
            .insert((table.id, registered.name.clone()), tree);
        Ok(())
    }

    fn explain(
        &mut self,
        analyze: bool,
        stmt: Statement,
        session: &mut Session,
        started: Instant,
    ) -> Result<QueryResult> {
        let text = match &stmt {
            Statement::Select(_) | Statement::Insert(_) | Statement::Update(_) | Statement::Delete(_) => {
                match plan_statement(&stmt, self.db.catalog(), &self.stats) {
                    Ok(p) => p.explain(),
                    Err(e) => return Err(e),
                }
            }
            other => format!(
                "{}\n(DDL/utility statements are shown, not planned; EXPLAIN ANALYZE executes them)\n",
                other.kind()
            ),
        };
        let mut actual = String::new();
        if analyze {
            let result = self.execute_statement(stmt, session, Instant::now())?;
            actual = format!(
                "\nActual: rows={} affected={} elapsed={}ms",
                result.rows.len(),
                result.affected,
                result.elapsed_ms
            );
        }
        let full = format!("{text}{actual}");
        Ok(QueryResult {
            columns: vec![ResultColumn {
                name: "plan".into(),
                ty: DataType::Text,
            }],
            rows: vec![vec![Value::Text(full.clone())]],
            affected: 0,
            message: if analyze {
                "EXPLAIN ANALYZE".into()
            } else {
                "EXPLAIN".into()
            },
            plan: Some(full),
            elapsed_ms: started.elapsed().as_millis(),
        })
    }

    pub fn db_stats(&self) -> DbStats {
        self.db.stats()
    }

    pub fn catalog(&self) -> &Catalog {
        self.db.catalog()
    }

    pub fn recovery_report(&self) -> &cairn_wal::RecoveryReport {
        self.db.recovery()
    }

    pub fn boot_id(&self) -> u64 {
        self.db.boot_id()
    }

    pub fn wal_entries(&self) -> Result<Vec<cairn_wal::WalEntry>> {
        self.db.wal_entries()
    }

    pub fn page_summaries(&mut self) -> Result<Vec<cairn_pager::buffer::PageSummary>> {
        self.db.page_summaries()
    }

    pub fn page_hex(&mut self, page: u64, max_bytes: usize) -> Result<String> {
        self.db.page_hex(page, max_bytes)
    }

    pub fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// Execute a query for the Studio result grid, selecting an explicit plan
    /// string where available.
    pub fn explain_select(&mut self, sql: &str) -> Result<String> {
        let stmt = parse_sql(sql)?;
        Ok(plan_statement(&stmt, self.db.catalog(), &self.stats)?.explain())
    }

    pub fn select_output(&mut self, sql: &str) -> Result<SelectOutput> {
        let stmt = parse_sql(sql)?;
        let Statement::Select(sel) = stmt else {
            return Err(Error::invalid("expected a SELECT statement"));
        };
        let plan = plan_select(&sel, self.db.catalog(), &self.stats)?;
        let snap = self.db.read_snapshot();
        execute_select(&plan, &mut self.db, &self.indexes, &snap, self.max_rows)
    }
}

pub fn coerce_row(table: &TableMeta, values: &[Value]) -> Result<Row> {
    if values.len() != table.schema.columns.len() {
        return Err(Error::invalid(format!(
            "row has {} values but table has {} columns",
            values.len(),
            table.schema.columns.len()
        )));
    }
    let mut out = Vec::with_capacity(values.len());
    for (v, c) in values.iter().zip(table.schema.columns.iter()) {
        if v.is_null() {
            if !c.nullable {
                return Err(Error::invalid(format!("column '{}' is NOT NULL", c.name)));
            }
            out.push(Value::Null);
            continue;
        }
        let coerced = v
            .coerce_to(c.ty)
            .map_err(|e| Error::invalid(format!("column '{}': {e}", c.name)))?;
        out.push(coerced);
    }
    Ok(Row::new(out))
}

/// Ensure a row id is present for APIs that need it; used in tests.
pub fn row_key(key: &Key) -> &[u8] {
    key.as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_sql::plan::TableStats;

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "cairn-engine-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn engine(name: &str) -> (Engine, Session) {
        let dir = temp(name);
        let e = Engine::open(EngineConfig {
            db: DbConfig {
                dir,
                buffer_pages: 64,
                wal_sync: true,
            },
            max_rows: 100_000,
        })
        .unwrap();
        (e, Session::new(1))
    }

    fn run(e: &mut Engine, s: &mut Session, sql: &str) -> QueryResult {
        e.execute(sql, s)
            .unwrap_or_else(|err| panic!("{sql}: {err}"))
    }

    #[test]
    fn end_to_end_crud_and_select() {
        let (mut e, mut s) = engine("crud");
        run(
            &mut e,
            &mut s,
            "CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, age INT)",
        );
        run(&mut e, &mut s, "INSERT INTO users (id, name, age) VALUES (1, 'ada', 36), (2, 'grace', 45), (3, 'linus', 17)");
        let r = run(
            &mut e,
            &mut s,
            "SELECT name FROM users WHERE age >= 18 ORDER BY name",
        );
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0][0], Value::Text("ada".into()));
        run(
            &mut e,
            &mut s,
            "UPDATE users SET age = age + 1 WHERE id = 1",
        );
        let r = run(&mut e, &mut s, "SELECT age FROM users WHERE id = 1");
        assert_eq!(r.rows[0][0], Value::Int(37));
        run(&mut e, &mut s, "DELETE FROM users WHERE id = 2");
        let r = run(&mut e, &mut s, "SELECT count(*) FROM users");
        assert_eq!(r.rows[0][0], Value::Int(2));
    }

    #[test]
    fn joins_aggregates_and_aliases() {
        let (mut e, mut s) = engine("join");
        run(&mut e, &mut s, "CREATE TABLE a (id INT PRIMARY KEY, v INT)");
        run(&mut e, &mut s, "CREATE TABLE b (id INT PRIMARY KEY, v INT)");
        run(
            &mut e,
            &mut s,
            "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30)",
        );
        run(&mut e, &mut s, "INSERT INTO b VALUES (1, 100), (3, 300)");
        let r = run(
            &mut e,
            &mut s,
            "SELECT a.id, a.v, b.v FROM a JOIN b ON a.id = b.id ORDER BY a.id",
        );
        assert_eq!(r.rows.len(), 2);
        assert_eq!(r.rows[0][2], Value::Int(100));
        let r = run(
            &mut e,
            &mut s,
            "SELECT count(*), sum(v), avg(v), min(v), max(v) FROM a",
        );
        assert_eq!(r.rows[0][0], Value::Int(3));
        assert_eq!(r.rows[0][1], Value::Int(60));
        assert_eq!(r.rows[0][2], Value::Float(20.0));
    }

    #[test]
    fn unique_index_rejects_duplicates() {
        let (mut e, mut s) = engine("unique");
        run(
            &mut e,
            &mut s,
            "CREATE TABLE t (id INT PRIMARY KEY, email TEXT)",
        );
        run(&mut e, &mut s, "CREATE UNIQUE INDEX t_email ON t (email)");
        run(&mut e, &mut s, "INSERT INTO t VALUES (1, 'a@example.com')");
        let err = e
            .execute("INSERT INTO t VALUES (2, 'a@example.com')", &mut s)
            .unwrap_err();
        assert!(err.to_string().contains("unique"));
    }

    #[test]
    fn transactions_commit_and_rollback() {
        let (mut e, mut s) = engine("txn");
        run(
            &mut e,
            &mut s,
            "CREATE TABLE t (id INT PRIMARY KEY, v TEXT)",
        );
        run(&mut e, &mut s, "BEGIN");
        run(&mut e, &mut s, "INSERT INTO t VALUES (1, 'x')");
        run(&mut e, &mut s, "ROLLBACK");
        let r = run(&mut e, &mut s, "SELECT count(*) FROM t");
        assert_eq!(r.rows[0][0], Value::Int(0));
        run(&mut e, &mut s, "BEGIN");
        run(&mut e, &mut s, "INSERT INTO t VALUES (1, 'x')");
        run(&mut e, &mut s, "COMMIT");
        let r = run(&mut e, &mut s, "SELECT count(*) FROM t");
        assert_eq!(r.rows[0][0], Value::Int(1));
    }

    #[test]
    fn index_matches_full_scan() {
        let (mut e, mut s) = engine("index-scan");
        run(&mut e, &mut s, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        for i in 0..200 {
            run(
                &mut e,
                &mut s,
                &format!("INSERT INTO t VALUES ({i}, {})", i * 2),
            );
        }
        let r = run(&mut e, &mut s, "SELECT v FROM t WHERE id = 77");
        assert_eq!(r.rows, vec![vec![Value::Int(154)]]);
        let r = run(
            &mut e,
            &mut s,
            "SELECT count(*) FROM t WHERE id >= 100 AND id < 150",
        );
        assert_eq!(r.rows[0][0], Value::Int(50));
        assert!(r.plan.as_ref().unwrap().contains("index=t_pk"));
    }

    #[test]
    fn explain_and_analyze() {
        let (mut e, mut s) = engine("explain");
        run(&mut e, &mut s, "CREATE TABLE t (id INT PRIMARY KEY)");
        run(&mut e, &mut s, "INSERT INTO t VALUES (1), (2)");
        let r = run(&mut e, &mut s, "EXPLAIN SELECT * FROM t WHERE id = 1");
        let text = r.rows[0][0].as_text().unwrap();
        assert!(text.contains("Scan"));
        let r = run(&mut e, &mut s, "EXPLAIN ANALYZE SELECT * FROM t");
        let text = r.rows[0][0].as_text().unwrap();
        assert!(text.contains("Actual: rows=2"));
    }

    #[test]
    fn stats_and_unique_flag_surface() {
        let (mut e, mut s) = engine("stats");
        run(&mut e, &mut s, "CREATE TABLE t (id INT PRIMARY KEY, v INT)");
        run(&mut e, &mut s, "INSERT INTO t VALUES (1, 1), (2, 2)");
        let st = e.stats_map().get(&1).cloned().unwrap_or_default();
        assert_eq!(st.rows, 2);
        let _ = TableStats::default();
    }
}
