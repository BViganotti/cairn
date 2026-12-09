-- Seed corpus of malformed or adversarial SQL. Each line is fed to the parser
-- as a separate input by the fuzz harness (one statement per line).
SELECT
SELECT * FROM
SELECT (((((((((((((((((((((1))))))))))))))))))))))
SELECT * FROM t WHERE x IN (
SELECT * FROM t WHERE x BETWEEN 1
INSERT INTO
INSERT INTO t VALUES (
UPDATE t SET
DELETE FROM
CREATE TABLE
CREATE TABLE t (
CREATE INDEX
DROP
EXPLAIN
BEGIN BEGIN
SELECT 'unterminated
SELECT "unterminated
SELECT * FROM t LIMIT 999999999999999999999999
SELECT 1e999999
/* unterminated comment
SELECT * FROM t WHERE a NOT IN ();
SELECT count(*, 1) FROM t;
SELECT * FROM t JOIN u ON u.x = t.x JOIN v ON v.y = t.y JOIN w ON w.z = t.z;
