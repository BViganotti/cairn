# SQL surface

Cairn implements a deliberate relational subset with a hand-written lexer and
recursive-descent parser. All parsing has hard limits: 256 KiB input, 200,000
tokens, 96 nested expressions, 256 select/column items, 1,024 list elements, and
1,000 VALUES rows. Malformed input returns a positioned error, never a panic.

## Statements

```sql
CREATE TABLE [IF NOT EXISTS] name (
  column TYPE [NOT NULL | NULL] [PRIMARY KEY],
  ...
  [, PRIMARY KEY (column)]
);
DROP TABLE [IF EXISTS] name;
CREATE [UNIQUE] INDEX [IF NOT EXISTS] name ON table (column);
DROP INDEX [IF EXISTS] name;

INSERT INTO table [(columns...)] VALUES (expr, ...), ...;
UPDATE table SET column = expr, ... [WHERE expr];
DELETE FROM table [WHERE expr];

SELECT [DISTINCT] items
  FROM table [alias] [, ... | [INNER|LEFT] JOIN table [alias] ON expr ...]
  [WHERE expr]
  [GROUP BY expr, ...] [HAVING expr]
  [ORDER BY expr [ASC|DESC] [NULLS FIRST|LAST], ...]
  [LIMIT n [OFFSET m]];

BEGIN [TRANSACTION]; COMMIT; ROLLBACK;

EXPLAIN [ANALYZE] statement;
VACUUM [table];
CHECKPOINT;
SHOW TABLES;
DESCRIBE table;
```

Types: `INT`/`INTEGER`/`BIGINT`, `TEXT`/`VARCHAR`/`CHAR`, `BOOL`/`BOOLEAN`,
`FLOAT`/`REAL`/`DOUBLE`.

## Expressions

- literals: integers, floats, strings with `''` escaping, `TRUE`, `FALSE`, `NULL`;
- column references, qualified with a table name or alias;
- arithmetic `+ - * / %`, string concatenation `||`;
- comparisons `= != <> < <= > >=`, three-valued `AND`/`OR`/`NOT`;
- `IS [NOT] NULL`, `[NOT] IN (...)`, `[NOT] BETWEEN ... AND ...`, `[NOT] LIKE`;
- scalar functions: `lower`, `upper`, `trim`, `length`, `abs`, `round`,
  `coalesce`, `ifnull`, `nullif`, `substr`;
- aggregates: `count(*)`, `count(expr)`, `sum`, `avg`, `min`, `max`, with
  `DISTINCT` except for `count(*)` which the binder rejects when combined with
  `DISTINCT`.

`LIKE` supports `%` and `_`. There is no `ESCAPE` clause. String comparisons are
bytewise UTF-8. Arithmetic is checked; overflow and division by zero are errors.

## Semantics

- `NULL` propagates through arithmetic, comparisons, and most functions.
- A row passes `WHERE`/`HAVING`/`ON` only when the expression is exactly `TRUE`.
- `DISTINCT` compares values with a total order (NULL equals NULL for grouping).
- `ORDER BY` defaults to `ASC`; NULLs default to last for ASC and first for DESC,
  and can be overridden with `NULLS FIRST/LAST`.
- `GROUP BY` accepts expressions. Every non-aggregate select expression must
  match a grouping expression or be built from one.
- Aliases can be used in `ORDER BY`.
- `LIMIT` without `ORDER BY` is legal but the physical row order is then an
  implementation detail.

## Deliberate omissions

No subqueries, CTEs, window functions, foreign keys, CHECK constraints, triggers,
views, stored procedures, `ALTER TABLE`, composite indexes, or composite primary
keys. DDL runs outside explicit transactions and auto-commits.
