//! Planner explain output: index ranges, pushed filters, and left-join order.

use cairn_pager::catalog::Catalog;
use cairn_pager::types::{Column, DataType, Schema};
use cairn_sql::parser::parse_sql;
use cairn_sql::plan::{StatsMap, TableStats};
use cairn_sql::planner::plan_select;
use cairn_sql::Statement;

fn setup() -> (Catalog, StatsMap) {
    let mut c = Catalog::default();
    let schema = Schema::new(vec![
        Column::new("id", DataType::Int, false),
        Column::new("v", DataType::Int, true),
    ])
    .unwrap();
    c.create_table("big", schema.clone(), 2).unwrap();
    c.create_table("small", schema, 3).unwrap();
    c.add_index("big", "big_id", 0, 9, true).unwrap();
    let mut stats = StatsMap::new();
    let mut big = TableStats::default();
    big.rows = 10_000;
    big.distinct.insert(0, 10_000);
    big.distinct.insert(1, 100);
    stats.insert(1, big);
    let mut small = TableStats::default();
    small.rows = 5;
    small.distinct.insert(0, 5);
    small.distinct.insert(1, 5);
    stats.insert(2, small);
    (c, stats)
}

fn plan(sql: &str) -> String {
    let (c, stats) = setup();
    let stmt = parse_sql(sql).unwrap();
    let Statement::Select(sel) = stmt else {
        panic!()
    };
    plan_select(&sel, &c, &stats).unwrap().explain()
}

#[test]
fn index_range_and_residual_filter_are_visible() {
    let text = plan("SELECT id FROM big WHERE id >= 10 AND id < 20");
    assert!(text.contains("index=big_id"), "{text}");
    assert!(text.contains("range="), "{text}");
    assert!(text.contains("Filter"), "{text}");
}

#[test]
fn single_table_predicate_is_pushed_into_scan() {
    let text = plan("SELECT big.id FROM big JOIN small ON small.v = big.v WHERE big.id = 7");
    let big_pos = text.find("Scan table=big").unwrap();
    let line = text[big_pos..].lines().next().unwrap_or("");
    assert!(line.contains("index=big_id"), "{text}");
}

#[test]
fn left_join_preserves_written_order() {
    let text = plan("SELECT big.id FROM small LEFT JOIN big ON big.id = small.id");
    let small_pos = text.find("table=small").unwrap();
    let big_pos = text.find("table=big").unwrap();
    assert!(small_pos < big_pos, "{text}");
}

#[test]
fn inner_join_orders_smallest_table_first() {
    let text = plan("SELECT big.id FROM big JOIN small ON small.id = big.id");
    let small_pos = text.find("table=small").unwrap();
    let big_pos = text.find("table=big").unwrap();
    assert!(small_pos < big_pos, "{text}");
}
