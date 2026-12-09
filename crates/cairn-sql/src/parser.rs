//! Recursive-descent SQL parser with hard bounds on depth, tokens, and list
//! sizes. It never panics on malformed input.

use crate::ast::*;
use crate::lexer::{tokenize, Token, TokenKind};
use cairn_pager::error::{Error, Result};
use cairn_pager::types::{DataType, Value};

pub const MAX_DEPTH: usize = 96;
pub const MAX_LIST: usize = 1024;
pub const MAX_INSERT_ROWS: usize = 1000;
pub const MAX_INSERT_COLUMNS: usize = 256;

pub fn parse_sql(input: &str) -> Result<Statement> {
    let tokens = tokenize(input)?;
    let mut p = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let stmt = p.parse_statement()?;
    while p.eat_sym(";") {}
    if !p.at_eof() {
        return Err(p.err("unexpected trailing input"));
    }
    Ok(stmt)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_n(&self, n: usize) -> &Token {
        &self.tokens[(self.pos + n).min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Token {
        let t = self.peek().clone();
        if !matches!(t.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        t
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn err(&self, msg: impl Into<String>) -> Error {
        Error::invalid(format!(
            "SQL parse error near byte {}: {}",
            self.peek().pos,
            msg.into()
        ))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.peek().is_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(self.err(format!(
                "expected {}, found {}",
                kw.to_uppercase(),
                self.peek().describe()
            )))
        }
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        if self.peek().is_sym(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: &str) -> Result<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(self.err(format!("expected '{s}', found {}", self.peek().describe())))
        }
    }

    fn expect_ident(&mut self) -> Result<String> {
        match &self.peek().kind {
            TokenKind::Ident(s) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => Err(self.err(format!(
                "expected identifier, found {}",
                self.peek().describe()
            ))),
        }
    }

    fn parse_statement(&mut self) -> Result<Statement> {
        if self.peek().is_kw("create") {
            self.parse_create()
        } else if self.peek().is_kw("drop") {
            self.parse_drop()
        } else if self.peek().is_kw("insert") {
            self.parse_insert()
        } else if self.peek().is_kw("update") {
            self.parse_update()
        } else if self.peek().is_kw("delete") {
            self.parse_delete()
        } else if self.peek().is_kw("select") {
            Ok(Statement::Select(Box::new(self.parse_select()?)))
        } else if self.eat_kw("begin") {
            let _ = self.eat_kw("transaction") || self.eat_kw("work");
            Ok(Statement::Begin)
        } else if self.eat_kw("commit") {
            let _ = self.eat_kw("transaction") || self.eat_kw("work");
            Ok(Statement::Commit)
        } else if self.eat_kw("rollback") {
            let _ = self.eat_kw("transaction") || self.eat_kw("work");
            Ok(Statement::Rollback)
        } else if self.eat_kw("explain") {
            let analyze = self.eat_kw("analyze");
            let inner = self.parse_statement()?;
            Ok(Statement::Explain {
                analyze,
                statement: Box::new(inner),
            })
        } else if self.eat_kw("vacuum") {
            let table = if self.at_eof() || self.peek().is_sym(";") {
                None
            } else {
                Some(self.expect_ident()?)
            };
            Ok(Statement::Vacuum { table })
        } else if self.eat_kw("checkpoint") {
            Ok(Statement::Checkpoint)
        } else if self.eat_kw("show") {
            self.expect_kw("tables")?;
            Ok(Statement::ShowTables)
        } else if self.eat_kw("describe") || self.eat_kw("desc") {
            Ok(Statement::Describe {
                table: self.expect_ident()?,
            })
        } else {
            Err(self.err(format!(
                "unrecognized statement starting with {}",
                self.peek().describe()
            )))
        }
    }

    fn parse_create(&mut self) -> Result<Statement> {
        self.expect_kw("create")?;
        let unique = self.eat_kw("unique");
        if self.eat_kw("index") {
            return self.parse_create_index(unique);
        }
        if unique {
            return Err(self.err("UNIQUE is only valid before INDEX"));
        }
        self.expect_kw("table")?;
        let if_not_exists = self.parse_if_not_exists()?;
        let name = self.expect_ident()?;
        self.expect_sym("(")?;
        let mut columns = Vec::new();
        let mut table_pk: Option<Vec<String>> = None;
        loop {
            if self.eat_kw("primary") {
                self.expect_kw("key")?;
                self.expect_sym("(")?;
                let mut cols = vec![self.expect_ident()?];
                while self.eat_sym(",") {
                    cols.push(self.expect_ident()?);
                }
                self.expect_sym(")")?;
                if table_pk.is_some() {
                    return Err(self.err("table has more than one PRIMARY KEY"));
                }
                table_pk = Some(cols);
            } else {
                let cname = self.expect_ident()?;
                let ty = self.parse_type()?;
                let mut not_null = false;
                let mut primary_key = false;
                loop {
                    if self.eat_kw("not") {
                        self.expect_kw("null")?;
                        not_null = true;
                    } else if self.eat_kw("primary") {
                        self.expect_kw("key")?;
                        primary_key = true;
                        not_null = true;
                    } else if self.eat_kw("null") {
                    } else if self.eat_kw("unique") {
                        return Err(self.err("UNIQUE columns are not supported; use CREATE INDEX"));
                    } else {
                        break;
                    }
                }
                columns.push(ColumnDef {
                    name: cname,
                    ty,
                    not_null,
                    primary_key,
                });
            }
            if columns.len() > 256 {
                return Err(self.err("too many columns"));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_sym(")")?;
        if columns.is_empty() {
            return Err(self.err("CREATE TABLE requires at least one column"));
        }
        Ok(Statement::CreateTable(CreateTable {
            name,
            if_not_exists,
            columns,
            table_primary_key: table_pk,
        }))
    }

    fn parse_create_index(&mut self, unique: bool) -> Result<Statement> {
        let if_not_exists = self.parse_if_not_exists()?;
        let name = self.expect_ident()?;
        self.expect_kw("on")?;
        let table = self.expect_ident()?;
        self.expect_sym("(")?;
        let column = self.expect_ident()?;
        self.expect_sym(")")?;
        Ok(Statement::CreateIndex(CreateIndex {
            name,
            table,
            column,
            unique,
            if_not_exists,
        }))
    }

    fn parse_if_not_exists(&mut self) -> Result<bool> {
        if self.eat_kw("if") {
            self.expect_kw("not")?;
            self.expect_kw("exists")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn parse_type(&mut self) -> Result<DataType> {
        let name = self.expect_ident()?;
        let ty = match name.to_ascii_lowercase().as_str() {
            "int" | "integer" | "bigint" | "smallint" => DataType::Int,
            "text" | "varchar" | "char" | "string" => DataType::Text,
            "float" | "real" | "double" | "numeric" | "decimal" => DataType::Float,
            "bool" | "boolean" => DataType::Bool,
            other => return Err(self.err(format!("unknown type '{other}'"))),
        };
        if self.eat_sym("(") {
            let _ = self.parse_number_usize()?;
            if self.eat_sym(",") {
                let _ = self.parse_number_usize()?;
            }
            self.expect_sym(")")?;
        }
        Ok(ty)
    }

    fn parse_drop(&mut self) -> Result<Statement> {
        self.expect_kw("drop")?;
        if self.eat_kw("table") {
            let if_exists = self.parse_if_exists()?;
            Ok(Statement::DropTable {
                name: self.expect_ident()?,
                if_exists,
            })
        } else if self.eat_kw("index") {
            let if_exists = self.parse_if_exists()?;
            Ok(Statement::DropIndex {
                name: self.expect_ident()?,
                if_exists,
            })
        } else {
            Err(self.err("expected TABLE or INDEX after DROP"))
        }
    }

    fn parse_if_exists(&mut self) -> Result<bool> {
        if self.eat_kw("if") {
            self.expect_kw("exists")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn parse_insert(&mut self) -> Result<Statement> {
        self.expect_kw("insert")?;
        self.expect_kw("into")?;
        let table = self.expect_ident()?;
        let mut columns = None;
        if self.eat_sym("(") {
            let mut cols = Vec::new();
            loop {
                cols.push(self.expect_ident()?);
                if cols.len() > MAX_INSERT_COLUMNS {
                    return Err(self.err("too many insert columns"));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            columns = Some(cols);
        }
        self.expect_kw("values")?;
        let mut rows = Vec::new();
        loop {
            self.expect_sym("(")?;
            let mut row = Vec::new();
            loop {
                row.push(self.parse_expr(0)?);
                if row.len() > MAX_INSERT_COLUMNS {
                    return Err(self.err("too many values in row"));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
            rows.push(row);
            if rows.len() > MAX_INSERT_ROWS {
                return Err(self.err("too many VALUES rows"));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(Statement::Insert(Insert {
            table,
            columns,
            rows,
        }))
    }

    fn parse_update(&mut self) -> Result<Statement> {
        self.expect_kw("update")?;
        let table = self.expect_ident()?;
        self.expect_kw("set")?;
        let mut assignments = Vec::new();
        loop {
            let col = self.expect_ident()?;
            self.expect_sym("=")?;
            let expr = self.parse_expr(0)?;
            assignments.push((col, expr));
            if assignments.len() > 256 {
                return Err(self.err("too many SET assignments"));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let filter = if self.eat_kw("where") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        Ok(Statement::Update(Update {
            table,
            assignments,
            filter,
        }))
    }

    fn parse_delete(&mut self) -> Result<Statement> {
        self.expect_kw("delete")?;
        self.expect_kw("from")?;
        let table = self.expect_ident()?;
        let filter = if self.eat_kw("where") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        Ok(Statement::Delete(Delete { table, filter }))
    }

    fn parse_select(&mut self) -> Result<Select> {
        self.expect_kw("select")?;
        let distinct = self.eat_kw("distinct");
        let mut items = Vec::new();
        loop {
            if self.eat_sym("*") {
                items.push(SelectItem::Wildcard { table: None });
            } else if matches!(&self.peek().kind, TokenKind::Ident(_))
                && self.peek_n(1).is_sym(".")
                && self.peek_n(2).is_sym("*")
            {
                let table = self.expect_ident()?;
                self.expect_sym(".")?;
                self.expect_sym("*")?;
                items.push(SelectItem::Wildcard { table: Some(table) });
            } else {
                let expr = self.parse_expr(0)?;
                let alias = if self.eat_kw("as") {
                    Some(self.expect_ident()?)
                } else if self.can_be_alias() {
                    Some(self.expect_ident()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if items.len() > 256 {
                return Err(self.err("too many select items"));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let mut from = Vec::new();
        if self.eat_kw("from") {
            from.push(self.parse_from_item(true)?);
            loop {
                if self.eat_sym(",") {
                    let mut item = self.parse_from_item(false)?;
                    item.join = JoinKind::Cross;
                    item.on = None;
                    from.push(item);
                } else if self.peek().is_kw("join")
                    || self.peek().is_kw("inner")
                    || self.peek().is_kw("left")
                    || self.peek().is_kw("cross")
                {
                    let mut item = self.parse_from_item(false)?;
                    if item.join == JoinKind::First {
                        item.join = JoinKind::Inner;
                    }
                    from.push(item);
                } else {
                    break;
                }
                if from.len() > 16 {
                    return Err(self.err("too many joined tables"));
                }
            }
        }
        let filter = if self.eat_kw("where") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        let mut group_by = Vec::new();
        if self.eat_kw("group") {
            self.expect_kw("by")?;
            loop {
                group_by.push(self.parse_expr(0)?);
                if group_by.len() > 256 {
                    return Err(self.err("too many GROUP BY expressions"));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let having = if self.eat_kw("having") {
            Some(self.parse_expr(0)?)
        } else {
            None
        };
        let mut order_by = Vec::new();
        if self.eat_kw("order") {
            self.expect_kw("by")?;
            loop {
                let expr = self.parse_expr(0)?;
                let asc = if self.eat_kw("asc") {
                    true
                } else if self.eat_kw("desc") {
                    false
                } else {
                    true
                };
                let mut nulls_first = !asc;
                if self.eat_kw("nulls") {
                    if self.eat_kw("first") {
                        nulls_first = true;
                    } else {
                        self.expect_kw("last")?;
                        nulls_first = false;
                    }
                }
                order_by.push(OrderItem {
                    expr,
                    asc,
                    nulls_first,
                });
                if order_by.len() > 256 {
                    return Err(self.err("too many ORDER BY items"));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let mut limit = None;
        let mut offset = 0usize;
        if self.eat_kw("limit") {
            limit = Some(self.parse_number_usize()?);
            if self.eat_kw("offset") {
                offset = self.parse_number_usize()?;
            }
        } else if self.eat_kw("offset") {
            offset = self.parse_number_usize()?;
            if self.eat_kw("limit") {
                limit = Some(self.parse_number_usize()?);
            }
        }
        Ok(Select {
            distinct,
            items,
            from,
            filter,
            group_by,
            having,
            order_by,
            limit,
            offset,
        })
    }

    fn parse_from_item(&mut self, first: bool) -> Result<FromItem> {
        let mut join = JoinKind::First;
        let mut on = None;
        if !first {
            if self.eat_kw("cross") {
                self.expect_kw("join")?;
                join = JoinKind::Cross;
            } else if self.eat_kw("left") {
                let _ = self.eat_kw("outer");
                self.expect_kw("join")?;
                join = JoinKind::Left;
            } else if self.eat_kw("inner") {
                self.expect_kw("join")?;
                join = JoinKind::Inner;
            } else if self.eat_kw("join") {
                join = JoinKind::Inner;
            }
        }
        let table = self.expect_ident()?;
        let alias = if self.eat_kw("as") {
            Some(self.expect_ident()?)
        } else if self.can_be_alias() {
            Some(self.expect_ident()?)
        } else {
            None
        };
        if !first && join != JoinKind::Cross {
            if self.eat_kw("on") {
                on = Some(self.parse_expr(0)?);
            } else if join == JoinKind::Inner {
                // INNER JOIN without ON becomes a cross join.
                join = JoinKind::Cross;
            }
        }
        Ok(FromItem {
            table,
            alias,
            join,
            on,
        })
    }

    fn can_be_alias(&self) -> bool {
        match &self.peek().kind {
            TokenKind::Ident(s) => {
                let kw = s.to_ascii_lowercase();
                !matches!(
                    kw.as_str(),
                    "where"
                        | "group"
                        | "having"
                        | "order"
                        | "limit"
                        | "offset"
                        | "join"
                        | "inner"
                        | "left"
                        | "right"
                        | "full"
                        | "cross"
                        | "on"
                        | "union"
                        | "as"
                        | "nulls"
                        | "asc"
                        | "desc"
                        | "from"
                        | "set"
                        | "values"
                        | "and"
                        | "or"
                )
            }
            _ => false,
        }
    }

    fn parse_number_usize(&mut self) -> Result<usize> {
        match &self.peek().kind {
            TokenKind::Number(n) => {
                let n = n.clone();
                self.pos += 1;
                n.parse::<usize>()
                    .map_err(|_| self.err("expected non-negative integer"))
            }
            _ => Err(self.err(format!("expected number, found {}", self.peek().describe()))),
        }
    }

    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err(self.err("expression nesting limit exceeded"));
        }
        let result = self.parse_expr_inner(min_prec);
        self.depth -= 1;
        result
    }

    fn parse_expr_inner(&mut self, min_prec: u8) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            // Postfix comparison constructs.
            if min_prec <= 4 {
                let negated = self.peek().is_kw("not")
                    && (self.peek_n(1).is_kw("in")
                        || self.peek_n(1).is_kw("between")
                        || self.peek_n(1).is_kw("like"));
                if negated {
                    self.pos += 1;
                    if self.eat_kw("in") {
                        left = self.parse_in(left, true)?;
                        continue;
                    } else if self.eat_kw("between") {
                        left = self.parse_between(left, true)?;
                        continue;
                    } else if self.eat_kw("like") {
                        let pattern = self.parse_expr(5)?;
                        left = Expr::Like {
                            expr: Box::new(left),
                            pattern: Box::new(pattern),
                            negated: true,
                        };
                        continue;
                    }
                }
                if self.eat_kw("in") {
                    left = self.parse_in(left, false)?;
                    continue;
                }
                if self.eat_kw("between") {
                    left = self.parse_between(left, false)?;
                    continue;
                }
                if self.eat_kw("like") {
                    let pattern = self.parse_expr(5)?;
                    left = Expr::Like {
                        expr: Box::new(left),
                        pattern: Box::new(pattern),
                        negated: false,
                    };
                    continue;
                }
                if self.eat_kw("is") {
                    let negated = self.eat_kw("not");
                    self.expect_kw("null")?;
                    left = Expr::IsNull {
                        expr: Box::new(left),
                        negated,
                    };
                    continue;
                }
            }
            let (op, prec, right_min) = match &self.peek().kind {
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("or") => (BinaryOp::Or, 1, 2),
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("and") => (BinaryOp::And, 2, 3),
                TokenKind::Symbol(s) if s == "=" => (BinaryOp::Eq, 4, 5),
                TokenKind::Symbol(s) if s == "!=" || s == "<>" => (BinaryOp::NotEq, 4, 5),
                TokenKind::Symbol(s) if s == "<" => (BinaryOp::Lt, 4, 5),
                TokenKind::Symbol(s) if s == "<=" => (BinaryOp::LtEq, 4, 5),
                TokenKind::Symbol(s) if s == ">" => (BinaryOp::Gt, 4, 5),
                TokenKind::Symbol(s) if s == ">=" => (BinaryOp::GtEq, 4, 5),
                TokenKind::Symbol(s) if s == "||" => (BinaryOp::Concat, 5, 6),
                TokenKind::Symbol(s) if s == "+" => (BinaryOp::Add, 5, 6),
                TokenKind::Symbol(s) if s == "-" => (BinaryOp::Sub, 5, 6),
                TokenKind::Symbol(s) if s == "*" => (BinaryOp::Mul, 6, 7),
                TokenKind::Symbol(s) if s == "/" => (BinaryOp::Div, 6, 7),
                TokenKind::Symbol(s) if s == "%" => (BinaryOp::Mod, 6, 7),
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            let right = self.parse_expr(right_min)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_in(&mut self, left: Expr, negated: bool) -> Result<Expr> {
        self.expect_sym("(")?;
        let mut list = Vec::new();
        if !self.eat_sym(")") {
            loop {
                list.push(self.parse_expr(0)?);
                if list.len() > MAX_LIST {
                    return Err(self.err("IN list too long"));
                }
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
        }
        Ok(Expr::InList {
            expr: Box::new(left),
            list,
            negated,
        })
    }

    fn parse_between(&mut self, left: Expr, negated: bool) -> Result<Expr> {
        let low = self.parse_expr(5)?;
        self.expect_kw("and")?;
        let high = self.parse_expr(5)?;
        Ok(Expr::Between {
            expr: Box::new(left),
            low: Box::new(low),
            high: Box::new(high),
            negated,
        })
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        if self.eat_kw("not") {
            let expr = self.parse_expr(3)?;
            return Ok(Expr::Unary {
                op: UnaryOp::Not,
                expr: Box::new(expr),
            });
        }
        if self.eat_sym("-") {
            let expr = self.parse_expr(7)?;
            return Ok(Expr::Unary {
                op: UnaryOp::Negate,
                expr: Box::new(expr),
            });
        }
        if self.eat_sym("+") {
            let expr = self.parse_expr(7)?;
            return Ok(Expr::Unary {
                op: UnaryOp::Plus,
                expr: Box::new(expr),
            });
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Number(n) => {
                if n.contains('.') || n.contains('e') || n.contains('E') {
                    let v: f64 = n.parse().map_err(|_| self.err("invalid float literal"))?;
                    if !v.is_finite() {
                        return Err(self.err("float literal is not finite"));
                    }
                    Ok(Expr::Literal(Value::Float(v)))
                } else {
                    let v: i64 = n
                        .parse()
                        .map_err(|_| self.err("integer literal out of range"))?;
                    Ok(Expr::Literal(Value::Int(v)))
                }
            }
            TokenKind::String(s) => Ok(Expr::Literal(Value::Text(s))),
            TokenKind::Symbol(s) if s == "(" => {
                let e = self.parse_expr(0)?;
                self.expect_sym(")")?;
                Ok(e)
            }
            TokenKind::Ident(s) => {
                let lower = s.to_ascii_lowercase();
                if lower == "null" {
                    return Ok(Expr::Literal(Value::Null));
                }
                if lower == "true" {
                    return Ok(Expr::Literal(Value::Bool(true)));
                }
                if lower == "false" {
                    return Ok(Expr::Literal(Value::Bool(false)));
                }
                if self.eat_sym("(") {
                    let distinct = self.eat_kw("distinct");
                    let mut args = Vec::new();
                    if self.eat_sym("*") {
                        args.push(Expr::Star);
                        self.expect_sym(")")?;
                    } else if !self.eat_sym(")") {
                        loop {
                            args.push(self.parse_expr(0)?);
                            if args.len() > 64 {
                                return Err(self.err("too many function arguments"));
                            }
                            if !self.eat_sym(",") {
                                break;
                            }
                        }
                        self.expect_sym(")")?;
                    }
                    return Ok(Expr::Function {
                        name: lower,
                        args,
                        distinct,
                    });
                }
                if self.eat_sym(".") {
                    let name = self.expect_ident()?;
                    return Ok(Expr::Column {
                        table: Some(s),
                        name,
                    });
                }
                Ok(Expr::Column {
                    table: None,
                    name: s,
                })
            }
            _ => Err(self.err(format!("unexpected token {}", tok.describe()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Statement {
        parse_sql(s).unwrap_or_else(|e| panic!("parse failed for {s}: {e}"))
    }

    #[test]
    fn parses_select_surface() {
        let s = parse(
            "SELECT DISTINCT u.id, upper(u.name) AS n, count(*) FROM users u \
             LEFT JOIN orders o ON o.uid = u.id \
             WHERE u.age >= 18 AND u.name LIKE 'a%' \
             GROUP BY u.id, u.name HAVING count(*) > 1 \
             ORDER BY n DESC NULLS LAST LIMIT 10 OFFSET 2",
        );
        let Statement::Select(sel) = s else {
            panic!("not select")
        };
        assert!(sel.distinct);
        assert_eq!(sel.items.len(), 3);
        assert_eq!(sel.from.len(), 2);
        assert_eq!(sel.limit, Some(10));
        assert_eq!(sel.offset, 2);
        assert_eq!(sel.order_by.len(), 1);
    }

    #[test]
    fn parses_ddl_and_dml() {
        let Statement::CreateTable(c) = parse(
            "CREATE TABLE IF NOT EXISTS t (id INT PRIMARY KEY, name TEXT NOT NULL, score FLOAT)",
        ) else {
            panic!()
        };
        assert!(c.if_not_exists);
        assert_eq!(c.columns.len(), 3);
        assert!(c.columns[0].primary_key);
        let Statement::Insert(i) = parse("INSERT INTO t (id, name) VALUES (1, 'a'), (2, 'b')")
        else {
            panic!()
        };
        assert_eq!(i.rows.len(), 2);
        let Statement::Update(u) = parse("UPDATE t SET name = 'x', id = id + 1 WHERE id = 2")
        else {
            panic!()
        };
        assert_eq!(u.assignments.len(), 2);
        assert!(parse_sql("DELETE FROM t WHERE id < 3").is_ok());
        assert!(parse_sql("CREATE UNIQUE INDEX ix ON t (id)").is_ok());
    }

    #[test]
    fn parses_expressions_and_precedence() {
        let Statement::Select(s) = parse("SELECT 1 + 2 * 3 = 7 OR NOT false") else {
            panic!()
        };
        let SelectItem::Expr { expr, .. } = &s.items[0] else {
            panic!()
        };
        assert!(matches!(
            expr,
            Expr::Binary {
                op: BinaryOp::Or,
                ..
            }
        ));
        let Statement::Select(s) = parse("SELECT * FROM t WHERE a NOT BETWEEN 1 AND 3") else {
            panic!()
        };
        let Some(Expr::Between { negated, .. }) = &s.filter else {
            panic!()
        };
        assert!(*negated);
        assert!(parse_sql("SELECT (1 + 2").is_err());
    }

    #[test]
    fn rejects_malformed_without_panicking() {
        let inputs = [
            "",
            "SELECT",
            "SELECT FROM",
            "INSERT INTO",
            "CREATE TABLE",
            "SELECT * FROM t WHERE",
            "SELECT 1e999999",
            "SELECT 'x' 'y'",
            "SELECT * FROM t LIMIT -1",
            "UPDATE t SET",
            "DELETE t",
            "SELECT count(",
            "SELECT a,,b FROM t",
        ];
        for s in inputs {
            let _ = parse_sql(s);
        }
        assert!(parse_sql("").is_err());
        assert!(parse_sql("SELECT 1; SELECT 2").is_err());
    }

    #[test]
    fn depth_limit_is_enforced() {
        let deep = format!("SELECT {}1{}", "(".repeat(200), ")".repeat(200));
        assert!(parse_sql(&deep).is_err());
        let ok = format!("SELECT {}1{}", "(".repeat(10), ")".repeat(10));
        assert!(parse_sql(&ok).is_ok());
    }

    #[test]
    fn list_limits_are_enforced() {
        let many = format!(
            "SELECT * FROM t WHERE x IN ({})",
            (0..2000)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(parse_sql(&many).is_err());
        let rows = format!(
            "INSERT INTO t VALUES {}",
            (0..1100).map(|_| "(1)").collect::<Vec<_>>().join(",")
        );
        assert!(parse_sql(&rows).is_err());
    }

    #[test]
    fn explain_and_utility_statements() {
        assert!(parse_sql("EXPLAIN ANALYZE SELECT * FROM t").is_ok());
        assert!(parse_sql("VACUUM").is_ok());
        assert!(parse_sql("CHECKPOINT").is_ok());
        assert!(parse_sql("SHOW TABLES").is_ok());
        assert!(parse_sql("DESCRIBE t").is_ok());
        assert!(parse_sql("BEGIN TRANSACTION").is_ok());
        assert!(parse_sql("ROLLBACK").is_ok());
    }
}
