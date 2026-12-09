//! The database catalog: tables, columns, indexes, and heap roots.
//!
//! The entire catalog is stored as a single checksummed record on page 1. That
//! keeps catalog updates atomic at page granularity and makes WAL redo simple.
//! The size limit (`MAX_RECORD_SIZE`) is a deliberate, documented bound.

use crate::buffer::BufferPool;
use crate::error::{Error, Result};
use crate::page::{Page, MAX_RECORD_SIZE, PAGE_CATALOG};
use crate::types::{decode_schema, encode_schema, Schema};

pub const MAX_TABLES: usize = 512;
pub const MAX_INDEXES_PER_TABLE: usize = 32;
pub const MAX_CATALOG_BYTES: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexMeta {
    pub name: String,
    pub column: usize,
    pub root: u64,
    pub unique: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableMeta {
    pub id: u64,
    pub name: String,
    pub schema: Schema,
    pub root: u64,
    pub last_page: u64,
    pub next_row_id: u64,
    pub indexes: Vec<IndexMeta>,
}

impl TableMeta {
    pub fn index_by_name(&self, name: &str) -> Option<&IndexMeta> {
        self.indexes
            .iter()
            .find(|i| i.name.eq_ignore_ascii_case(name))
    }

    pub fn index_for_column(&self, column: usize) -> Option<&IndexMeta> {
        self.indexes.iter().find(|i| i.column == column)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub tables: Vec<TableMeta>,
    pub next_table_id: u64,
}

impl Default for Catalog {
    fn default() -> Self {
        Catalog {
            tables: Vec::new(),
            next_table_id: 1,
        }
    }
}

impl Catalog {
    pub fn table_by_name(&self, name: &str) -> Option<&TableMeta> {
        self.tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
    }

    pub fn table_by_name_mut(&mut self, name: &str) -> Option<&mut TableMeta> {
        self.tables
            .iter_mut()
            .find(|t| t.name.eq_ignore_ascii_case(name))
    }

    pub fn table_by_id(&self, id: u64) -> Option<&TableMeta> {
        self.tables.iter().find(|t| t.id == id)
    }

    pub fn table_by_id_mut(&mut self, id: u64) -> Option<&mut TableMeta> {
        self.tables.iter_mut().find(|t| t.id == id)
    }

    pub fn create_table(&mut self, name: &str, schema: Schema, root: u64) -> Result<u64> {
        validate_identifier(name)?;
        if self.tables.len() >= MAX_TABLES {
            return Err(Error::limit("catalog table limit reached"));
        }
        if self.table_by_name(name).is_some() {
            return Err(Error::invalid(format!("table '{name}' already exists")));
        }
        let id = self.next_table_id;
        self.next_table_id += 1;
        self.tables.push(TableMeta {
            id,
            name: name.to_string(),
            schema,
            root,
            last_page: root,
            next_row_id: 1,
            indexes: Vec::new(),
        });
        self.validate_size()?;
        Ok(id)
    }

    pub fn drop_table(&mut self, name: &str) -> Result<TableMeta> {
        let pos = self
            .tables
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| Error::not_found(format!("table '{name}'")))?;
        Ok(self.tables.remove(pos))
    }

    pub fn add_index(
        &mut self,
        table: &str,
        index_name: &str,
        column: usize,
        root: u64,
        unique: bool,
    ) -> Result<()> {
        validate_identifier(index_name)?;
        let t = self
            .table_by_name_mut(table)
            .ok_or_else(|| Error::not_found(format!("table '{table}'")))?;
        if column >= t.schema.columns.len() {
            return Err(Error::invalid("index column does not exist"));
        }
        if t.indexes.len() >= MAX_INDEXES_PER_TABLE {
            return Err(Error::limit("index limit per table reached"));
        }
        if t.indexes
            .iter()
            .any(|i| i.name.eq_ignore_ascii_case(index_name))
        {
            return Err(Error::invalid(format!(
                "index '{index_name}' already exists"
            )));
        }
        t.indexes.push(IndexMeta {
            name: index_name.to_string(),
            column,
            root,
            unique,
        });
        self.validate_size()
    }

    pub fn drop_index(&mut self, index_name: &str) -> Result<(String, IndexMeta)> {
        for t in &mut self.tables {
            if let Some(pos) = t
                .indexes
                .iter()
                .position(|i| i.name.eq_ignore_ascii_case(index_name))
            {
                return Ok((t.name.clone(), t.indexes.remove(pos)));
            }
        }
        Err(Error::not_found(format!("index '{index_name}'")))
    }

    pub fn validate_size(&self) -> Result<()> {
        let bytes = self.encode()?;
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err(Error::limit(format!(
                "catalog image is {} bytes; limit is {} (drop an index or table)",
                bytes.len(),
                MAX_CATALOG_BYTES
            )));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.tables.len() > MAX_TABLES {
            return Err(Error::limit("too many tables"));
        }
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(b"CAT1");
        out.extend_from_slice(&self.next_table_id.to_le_bytes());
        out.extend_from_slice(&(self.tables.len() as u16).to_le_bytes());
        for t in &self.tables {
            out.extend_from_slice(&t.id.to_le_bytes());
            out.extend_from_slice(&t.root.to_le_bytes());
            out.extend_from_slice(&t.last_page.to_le_bytes());
            out.extend_from_slice(&t.next_row_id.to_le_bytes());
            put_str(&mut out, &t.name)?;
            let schema = encode_schema(&t.schema)?;
            out.extend_from_slice(&(schema.len() as u16).to_le_bytes());
            out.extend_from_slice(&schema);
            if t.indexes.len() > MAX_INDEXES_PER_TABLE {
                return Err(Error::limit("too many indexes on a table"));
            }
            out.extend_from_slice(&(t.indexes.len() as u16).to_le_bytes());
            for ix in &t.indexes {
                put_str(&mut out, &ix.name)?;
                out.extend_from_slice(&(ix.column as u16).to_le_bytes());
                out.extend_from_slice(&ix.root.to_le_bytes());
                out.push(u8::from(ix.unique));
            }
        }
        if out.len() > MAX_CATALOG_BYTES {
            return Err(Error::limit("catalog image too large"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 14 || &bytes[0..4] != b"CAT1" {
            return Err(Error::corrupt("bad catalog image header"));
        }
        let mut r = Reader { b: bytes, p: 4 };
        let next_table_id = r.u64()?;
        let n = r.u16()? as usize;
        if n > MAX_TABLES {
            return Err(Error::corrupt("catalog table count out of range"));
        }
        let mut tables = Vec::with_capacity(n);
        for _ in 0..n {
            let id = r.u64()?;
            let root = r.u64()?;
            let last_page = r.u64()?;
            let next_row_id = r.u64()?;
            let name = r.str()?;
            validate_identifier(&name).map_err(|_| Error::corrupt("bad table name in catalog"))?;
            let schema_len = r.u16()? as usize;
            if schema_len > MAX_RECORD_SIZE {
                return Err(Error::corrupt("catalog schema length out of range"));
            }
            let schema_bytes = r.take(schema_len)?;
            let schema = decode_schema(schema_bytes)?;
            let ic = r.u16()? as usize;
            if ic > MAX_INDEXES_PER_TABLE {
                return Err(Error::corrupt("catalog index count out of range"));
            }
            let mut indexes = Vec::with_capacity(ic);
            for _ in 0..ic {
                let name = r.str()?;
                validate_identifier(&name).map_err(|_| Error::corrupt("bad index name"))?;
                let column = r.u16()? as usize;
                if column >= schema.columns.len() {
                    return Err(Error::corrupt("index column out of range"));
                }
                let root = r.u64()?;
                let unique = r.u8()? != 0;
                indexes.push(IndexMeta {
                    name,
                    column,
                    root,
                    unique,
                });
            }
            if next_row_id == 0 {
                return Err(Error::corrupt("catalog next_row_id is zero"));
            }
            tables.push(TableMeta {
                id,
                name,
                schema,
                root,
                last_page,
                next_row_id,
                indexes,
            });
        }
        if r.p != bytes.len() {
            return Err(Error::corrupt("trailing bytes in catalog image"));
        }
        if tables.iter().any(|t| t.id >= next_table_id) {
            return Err(Error::corrupt("catalog table id exceeds next_table_id"));
        }
        Ok(Catalog {
            tables,
            next_table_id,
        })
    }

    pub fn load(bp: &mut BufferPool) -> Result<Self> {
        let page = bp.read(1)?;
        if page.page_type() != PAGE_CATALOG {
            return Err(Error::corrupt("catalog page has the wrong type"));
        }
        match page.get_record(0) {
            None => Ok(Catalog::default()),
            Some(bytes) => Catalog::decode(bytes),
        }
    }

    /// Save the catalog and make it durable. Callers should have appended a WAL
    /// record first; this function only owns the page write.
    pub fn store(bp: &mut BufferPool, catalog: &Catalog, lsn: u64) -> Result<()> {
        let bytes = catalog.encode()?;
        bp.modify(1, |p: &mut Page| {
            p.rebuild(PAGE_CATALOG)?;
            p.set_lsn(lsn);
            p.insert_record(&bytes)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn total_indexes(&self) -> usize {
        self.tables.iter().map(|t| t.indexes.len()).sum()
    }
}

impl TableMeta {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.schema.index_of(name)
    }

    pub fn primary_key(&self) -> Option<usize> {
        self.schema.primary_key()
    }

    /// Recompute the next row id from a set of observed row ids.
    pub fn observe_row_id(&mut self, row_id: u64) {
        if row_id >= self.next_row_id {
            self.next_row_id = row_id + 1;
        }
    }
}

pub fn validate_identifier(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 128 {
        return Err(Error::invalid("identifier must be 1..128 bytes"));
    }
    if !name
        .chars()
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_')
        .unwrap_or(false)
    {
        return Err(Error::invalid(
            "identifier must start with a letter or underscore",
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return Err(Error::invalid("identifier contains unsupported characters"));
    }
    Ok(())
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    if s.len() > 128 {
        return Err(Error::limit("catalog string too long"));
    }
    out.push(s.len() as u8);
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.p + n > self.b.len() {
            return Err(Error::corrupt("catalog image truncated"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    fn str(&mut self) -> Result<String> {
        let n = self.u8()? as usize;
        if n == 0 || n > 128 {
            return Err(Error::corrupt("catalog string length out of range"));
        }
        let b = self.take(n)?;
        std::str::from_utf8(b)
            .map(|s| s.to_string())
            .map_err(|_| Error::corrupt("catalog string is not utf-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Column, DataType};

    fn schema() -> Schema {
        Schema::new(vec![
            Column {
                name: "id".into(),
                ty: DataType::Int,
                nullable: false,
                primary_key: true,
            },
            Column {
                name: "name".into(),
                ty: DataType::Text,
                nullable: true,
                primary_key: false,
            },
        ])
        .unwrap()
    }

    #[test]
    fn catalog_round_trip() {
        let mut c = Catalog::default();
        let id = c.create_table("users", schema(), 2).unwrap();
        c.add_index("users", "users_pk", 0, 10, true).unwrap();
        c.table_by_id_mut(id).unwrap().next_row_id = 42;
        let bytes = c.encode().unwrap();
        let d = Catalog::decode(&bytes).unwrap();
        assert_eq!(c, d);
    }

    #[test]
    fn rejects_bad_images() {
        assert!(Catalog::decode(b"").is_err());
        assert!(Catalog::decode(b"CAT1xxxx").is_err());
        for n in 0..30 {
            let _ = Catalog::decode(&vec![0u8; n]);
        }
    }

    #[test]
    fn duplicate_tables_and_columns_rejected() {
        let mut c = Catalog::default();
        c.create_table("t", schema(), 2).unwrap();
        assert!(c.create_table("T", schema(), 3).is_err());
        assert!(Schema::new(vec![
            Column::new("a", DataType::Int, true),
            Column::new("A", DataType::Text, true)
        ])
        .is_err());
    }

    #[test]
    fn size_limit_is_enforced() {
        let mut c = Catalog::default();
        let mut i = 0;
        loop {
            let r = c.create_table(&format!("t{i}"), schema(), 2);
            if r.is_err() {
                break;
            }
            i += 1;
            assert!(i < 1000);
        }
        assert!(i > 1);
    }

    #[test]
    fn identifiers() {
        assert!(validate_identifier("users").is_ok());
        assert!(validate_identifier("_x1$").is_ok());
        assert!(validate_identifier("1x").is_err());
        assert!(validate_identifier("").is_err());
        assert!(validate_identifier("a b").is_err());
    }
}
