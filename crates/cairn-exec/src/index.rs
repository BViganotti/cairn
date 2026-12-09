//! Secondary-index key construction.

use cairn_btree::Key;
use cairn_pager::catalog::{IndexMeta, TableMeta};
use cairn_pager::error::Result;
use cairn_pager::types::Row;

/// Build the key for one row. NULL values are not indexed (SQL equality with
/// NULL is never true, and unique indexes allow multiple NULLs). Non-unique
/// indexes append the row id so duplicate values remain distinct entries.
pub fn index_key(table: &TableMeta, ix: &IndexMeta, row: &Row, row_id: u64) -> Result<Option<Key>> {
    let _ = table;
    let value = row
        .values
        .get(ix.column)
        .ok_or_else(|| cairn_pager::error::Error::invalid("index column out of range"))?;
    if value.is_null() {
        return Ok(None);
    }
    let key = Key::from_value(value)?;
    Ok(Some(if ix.unique {
        key
    } else {
        key.with_row_id(row_id)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairn_pager::catalog::Catalog;
    use cairn_pager::types::{Column, DataType, Schema, Value};

    #[test]
    fn unique_and_composite_keys() {
        let schema = Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("v", DataType::Text, true),
        ])
        .unwrap();
        let mut cat = Catalog::default();
        cat.create_table("t", schema, 2).unwrap();
        cat.add_index("t", "u", 0, 5, true).unwrap();
        cat.add_index("t", "n", 1, 6, false).unwrap();
        let t = cat.tables[0].clone();
        let row = Row::new(vec![Value::Int(7), Value::Text("x".into())]);
        let u = index_key(&t, &t.indexes[0], &row, 1).unwrap().unwrap();
        let n = index_key(&t, &t.indexes[1], &row, 1).unwrap().unwrap();
        assert!(n.as_bytes().len() > u.as_bytes().len());
        assert_eq!(u, Key::int(7));
        let null = Row::new(vec![Value::Int(1), Value::Null]);
        assert_eq!(index_key(&t, &t.indexes[1], &null, 1).unwrap(), None);
    }
}
