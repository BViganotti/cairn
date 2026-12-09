//! Catalog mutation rules and bounds.

use cairn_pager::catalog::{Catalog, IndexMeta};
use cairn_pager::types::{Column, DataType, Schema};

fn schema() -> Schema {
    Schema::new(vec![
        Column::new("id", DataType::Int, false),
        Column::new("name", DataType::Text, true),
    ])
    .unwrap()
}

#[test]
fn drop_table_removes_indexes_with_it() {
    let mut c = Catalog::default();
    c.create_table("t", schema(), 2).unwrap();
    c.add_index("t", "t_id", 0, 10, true).unwrap();
    assert_eq!(c.total_indexes(), 1);
    let dropped = c.drop_table("t").unwrap();
    assert_eq!(dropped.name, "t");
    assert_eq!(dropped.indexes.len(), 1);
    assert_eq!(c.total_indexes(), 0);
    assert!(c.table_by_name("T").is_none());
}

#[test]
fn drop_index_searches_all_tables() {
    let mut c = Catalog::default();
    c.create_table("a", schema(), 2).unwrap();
    c.create_table("b", schema(), 3).unwrap();
    c.add_index("b", "b_name", 1, 20, false).unwrap();
    let (table, ix): (String, IndexMeta) = c.drop_index("B_NAME").unwrap();
    assert_eq!(table, "b");
    assert_eq!(ix.root, 20);
    assert!(c.drop_index("b_name").is_err());
}

#[test]
fn table_ids_are_monotonic_and_unique_after_reload() {
    let mut c = Catalog::default();
    let a = c.create_table("a", schema(), 2).unwrap();
    let b = c.create_table("b", schema(), 3).unwrap();
    assert!(b > a);
    let encoded = c.encode().unwrap();
    let decoded = Catalog::decode(&encoded).unwrap();
    assert_eq!(decoded.next_table_id, c.next_table_id);
    assert!(decoded.table_by_id(a).is_some());
    assert!(decoded.table_by_id(b).is_some());
}
