# Optimizer

The planner is in `cairn-sql`; statistics are built by `cairn-exec`.

## Statistics

For each table the engine scans visible rows and records:

- row count;
- NULL count per column;
- a bounded distinct count (up to 4096 values retained per column);
- min and max;
- a bounded reservoir sample (up to 4096 values per column) turned into a
  32-bucket equi-depth histogram with cumulative row counts.

Memory per column is bounded regardless of table size. Distinct counts saturate
at the bound, which can make equality estimates conservative; this is documented
in `LIMITATIONS.md`.

Statistics are rebuilt at open, after vacuum, and on demand. Row counts are
maintained incrementally after INSERT/DELETE so common plans do not require a full
rescan. Histograms are refreshed on the next open or stats refresh.

## Predicate pushdown

`WHERE` is split on `AND`. Conjuncts that reference exactly one table are rewritten
to that table's local column positions and attached to its scan. Multi-table
conjuncts are applied at the first join where all referenced tables are present.
`JOIN ON` conditions follow the same availability rule for inner joins. Left joins
keep their written order and attach their ON conditions at that join.

## Index selection

For every scan filter, the optimizer searches conjuncts for an indexed column
compared with a literal:

- `=`, `<`, `<=`, `>`, `>=`, `BETWEEN` become range bounds;
- the residual filter remains in the scan, so an index lookup can never change
  results;
- unique equality on a unique index estimates one row;
- otherwise selectivity comes from distinct counts and the histogram.

Non-unique indexes use `(value, row_id)` composite keys; range bounds expand to
the prefix's low/high composite keys.

## Join order

For inner/cross joins, the optimizer orders tables greedily:

1. start with the scan with the smallest estimated row count;
2. for each remaining table, estimate the intermediate cardinality after applying
   every condition that becomes available;
3. choose the smallest.

Join cardinality is `left * right * selectivity`, with selectivity from equality
distinct counts, histogram ranges, and conservative defaults for non-equality
predicates. The chosen tree is left-deep; the final projection restores the
original column order so later clauses stay positionally correct.

## Join algorithms

An equality predicate with one column from each side enables a hash join. Other
predicates use nested loops. Left joins pad unmatched right columns with NULLs in
both algorithms.

## Plan output

`EXPLAIN` prints a tree with table/alias, chosen index and bounds, join kind,
algorithm, grouping/aggregate names, sort keys, and estimated rows. `EXPLAIN
ANALYZE` executes the statement and appends actual row/affected counts and
elapsed milliseconds. The Studio shows the plan for every query, not only
`EXPLAIN`.
