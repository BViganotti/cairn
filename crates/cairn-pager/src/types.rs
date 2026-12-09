//! SQL value model shared by the storage, SQL, and execution layers.

use crate::error::{Error, Result};
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

pub const MAX_COLUMNS: usize = 256;
pub const MAX_TEXT_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataType {
    Int,
    Float,
    Bool,
    Text,
}

impl DataType {
    pub fn name(self) -> &'static str {
        match self {
            DataType::Int => "INT",
            DataType::Float => "FLOAT",
            DataType::Bool => "BOOL",
            DataType::Text => "TEXT",
        }
    }

    pub fn code(self) -> u8 {
        match self {
            DataType::Int => 1,
            DataType::Float => 2,
            DataType::Bool => 3,
            DataType::Text => 4,
        }
    }

    pub fn from_code(code: u8) -> Result<Self> {
        match code {
            1 => Ok(DataType::Int),
            2 => Ok(DataType::Float),
            3 => Ok(DataType::Bool),
            4 => Ok(DataType::Text),
            _ => Err(Error::corrupt(format!("unknown type code {code}"))),
        }
    }

    pub fn is_numeric(self) -> bool {
        matches!(self, DataType::Int | DataType::Float)
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
}

impl Value {
    pub fn data_type(&self) -> Option<DataType> {
        match self {
            Value::Null => None,
            Value::Int(_) => Some(DataType::Int),
            Value::Float(_) => Some(DataType::Float),
            Value::Bool(_) => Some(DataType::Bool),
            Value::Text(_) => Some(DataType::Text),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::Float(v) if v.is_finite() => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(v) => Some(v),
            _ => None,
        }
    }

    /// SQL truth: only TRUE passes a WHERE clause.
    pub fn is_true(&self) -> bool {
        matches!(self, Value::Bool(true))
    }

    pub fn sql_literal(&self) -> String {
        match self {
            Value::Null => "NULL".to_string(),
            Value::Int(v) => v.to_string(),
            Value::Float(v) => format!("{v}"),
            Value::Bool(v) => if *v { "TRUE" } else { "FALSE" }.to_string(),
            Value::Text(v) => format!("'{}'", v.replace('\'', "''")),
        }
    }

    pub fn type_rank(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Int(_) | Value::Float(_) => 1,
            Value::Bool(_) => 2,
            Value::Text(_) => 3,
        }
    }

    /// Total order for ORDER BY, indexes, and deterministic sorting.
    pub fn total_cmp(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Less,
            (_, Value::Null) => Ordering::Greater,
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Float(a), Value::Float(b)) => a.total_cmp(b),
            (Value::Int(a), Value::Float(b)) => (*a as f64).total_cmp(b),
            (Value::Float(a), Value::Int(b)) => a.total_cmp(&(*b as f64)),
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Text(a), Value::Text(b)) => a.cmp(b),
            _ => self.type_rank().cmp(&other.type_rank()),
        }
    }

    /// Coerce to the declared column type, rejecting lossy or impossible casts.
    pub fn coerce_to(&self, ty: DataType) -> Result<Value> {
        if self.is_null() {
            return Ok(Value::Null);
        }
        match ty {
            DataType::Int => match self {
                Value::Int(v) => Ok(Value::Int(*v)),
                Value::Float(v)
                    if v.fract() == 0.0 && *v >= i64::MIN as f64 && *v <= i64::MAX as f64 =>
                {
                    Ok(Value::Int(*v as i64))
                }
                Value::Text(s) => s
                    .trim()
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| Error::invalid(format!("cannot cast '{s}' to INT"))),
                _ => Err(Error::invalid("cannot cast value to INT")),
            },
            DataType::Float => match self {
                Value::Float(v) => Ok(Value::Float(*v)),
                Value::Int(v) => Ok(Value::Float(*v as f64)),
                Value::Text(s) => s
                    .trim()
                    .parse::<f64>()
                    .map(Value::Float)
                    .map_err(|_| Error::invalid(format!("cannot cast '{s}' to FLOAT"))),
                _ => Err(Error::invalid("cannot cast value to FLOAT")),
            },
            DataType::Bool => match self {
                Value::Bool(v) => Ok(Value::Bool(*v)),
                Value::Int(v) => Ok(Value::Bool(*v != 0)),
                Value::Text(s) if s.eq_ignore_ascii_case("true") => Ok(Value::Bool(true)),
                Value::Text(s) if s.eq_ignore_ascii_case("false") => Ok(Value::Bool(false)),
                _ => Err(Error::invalid("cannot cast value to BOOL")),
            },
            DataType::Text => match self {
                Value::Text(v) => Ok(Value::Text(v.clone())),
                Value::Int(v) => Ok(Value::Text(v.to_string())),
                Value::Float(v) => Ok(Value::Text(v.to_string())),
                Value::Bool(v) => Ok(Value::Text(v.to_string())),
                Value::Null => Ok(Value::Null),
            },
        }
    }

    /// Order-preserving byte encoding for B+tree keys. Integers use a flipped
    /// sign bit so unsigned byte comparison equals signed numeric comparison.
    pub fn encode_key(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(12);
        match self {
            Value::Int(v) => {
                out.push(1);
                out.extend_from_slice(&((*v as u64) ^ (1u64 << 63)).to_be_bytes());
            }
            Value::Text(s) => {
                if s.len() > 512 {
                    return Err(Error::limit("index key text exceeds 512 bytes"));
                }
                out.push(3);
                out.extend_from_slice(s.as_bytes());
            }
            Value::Bool(v) => {
                out.push(2);
                out.push(*v as u8);
            }
            Value::Null => out.push(0),
            Value::Float(_) => return Err(Error::invalid("FLOAT columns cannot be indexed")),
        }
        Ok(out)
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.total_cmp(other) == Ordering::Equal
    }
}
impl Eq for Value {}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.total_cmp(other))
    }
}
impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        self.total_cmp(other)
    }
}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Value::Null => 0u8.hash(state),
            Value::Int(v) => {
                1u8.hash(state);
                v.hash(state);
            }
            Value::Float(v) => {
                2u8.hash(state);
                v.to_bits().hash(state);
            }
            Value::Bool(v) => {
                3u8.hash(state);
                v.hash(state);
            }
            Value::Text(v) => {
                4u8.hash(state);
                v.hash(state);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub ty: DataType,
    pub nullable: bool,
    pub primary_key: bool,
}

impl Column {
    pub fn new(name: impl Into<String>, ty: DataType, nullable: bool) -> Self {
        Column {
            name: name.into(),
            ty,
            nullable,
            primary_key: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Schema {
    pub columns: Vec<Column>,
}

impl Schema {
    pub fn new(columns: Vec<Column>) -> Result<Self> {
        if columns.is_empty() {
            return Err(Error::invalid("table must have at least one column"));
        }
        if columns.len() > MAX_COLUMNS {
            return Err(Error::limit("too many columns"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for c in &columns {
            if c.name.is_empty() || c.name.len() > 128 {
                return Err(Error::invalid("column name must be 1..128 bytes"));
            }
            if !seen.insert(c.name.to_ascii_lowercase()) {
                return Err(Error::invalid(format!("duplicate column '{}'", c.name)));
            }
        }
        Ok(Schema { columns })
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn primary_key(&self) -> Option<usize> {
        self.columns.iter().position(|c| c.primary_key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    pub values: Vec<Value>,
}

impl Row {
    pub fn new(values: Vec<Value>) -> Self {
        Row { values }
    }

    pub fn encode(&self, schema: &Schema) -> Result<Vec<u8>> {
        if self.values.len() != schema.columns.len() {
            return Err(Error::invalid(format!(
                "row has {} values but table has {} columns",
                self.values.len(),
                schema.columns.len()
            )));
        }
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&(schema.columns.len() as u16).to_le_bytes());
        let bitmap_len = (schema.columns.len() + 7) / 8;
        let mut bitmap = vec![0u8; bitmap_len];
        for (i, v) in self.values.iter().enumerate() {
            if v.is_null() {
                bitmap[i / 8] |= 1 << (i % 8);
            }
        }
        out.extend_from_slice(&bitmap);
        for (i, v) in self.values.iter().enumerate() {
            if v.is_null() {
                continue;
            }
            match v {
                Value::Null => {}
                Value::Int(n) => out.extend_from_slice(&n.to_le_bytes()),
                Value::Float(n) => out.extend_from_slice(&n.to_bits().to_le_bytes()),
                Value::Bool(b) => out.push(*b as u8),
                Value::Text(s) => {
                    if s.len() > MAX_TEXT_BYTES {
                        return Err(Error::limit("text value exceeds 1 MiB"));
                    }
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    out.extend_from_slice(s.as_bytes());
                }
            }
            let _ = i;
        }
        if out.len() > 3500 {
            return Err(Error::limit("row does not fit on a 4 KB page"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8], schema: &Schema) -> Result<Self> {
        if bytes.len() < 2 {
            return Err(Error::corrupt("row payload too short"));
        }
        let n = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
        if n != schema.columns.len() {
            return Err(Error::corrupt("row column count does not match schema"));
        }
        if n > MAX_COLUMNS {
            return Err(Error::corrupt("row column count exceeds limit"));
        }
        let bitmap_len = (n + 7) / 8;
        if bytes.len() < 2 + bitmap_len {
            return Err(Error::corrupt("row null bitmap truncated"));
        }
        let bitmap = &bytes[2..2 + bitmap_len];
        let mut pos = 2 + bitmap_len;
        let mut values = Vec::with_capacity(n);
        for (i, col) in schema.columns.iter().enumerate() {
            let is_null = bitmap[i / 8] & (1 << (i % 8)) != 0;
            if is_null {
                values.push(Value::Null);
                continue;
            }
            match col.ty {
                DataType::Int => {
                    if pos + 8 > bytes.len() {
                        return Err(Error::corrupt("int value truncated"));
                    }
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&bytes[pos..pos + 8]);
                    values.push(Value::Int(i64::from_le_bytes(b)));
                    pos += 8;
                }
                DataType::Float => {
                    if pos + 8 > bytes.len() {
                        return Err(Error::corrupt("float value truncated"));
                    }
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&bytes[pos..pos + 8]);
                    values.push(Value::Float(f64::from_bits(u64::from_le_bytes(b))));
                    pos += 8;
                }
                DataType::Bool => {
                    if pos + 1 > bytes.len() {
                        return Err(Error::corrupt("bool value truncated"));
                    }
                    values.push(Value::Bool(bytes[pos] != 0));
                    pos += 1;
                }
                DataType::Text => {
                    if pos + 4 > bytes.len() {
                        return Err(Error::corrupt("text length truncated"));
                    }
                    let mut b = [0u8; 4];
                    b.copy_from_slice(&bytes[pos..pos + 4]);
                    let len = u32::from_le_bytes(b) as usize;
                    pos += 4;
                    if len > MAX_TEXT_BYTES || pos + len > bytes.len() {
                        return Err(Error::corrupt("text value length out of bounds"));
                    }
                    let s = std::str::from_utf8(&bytes[pos..pos + len])
                        .map_err(|_| Error::corrupt("text value is not utf-8"))?;
                    values.push(Value::Text(s.to_string()));
                    pos += len;
                }
            }
        }
        if pos != bytes.len() {
            return Err(Error::corrupt("trailing bytes in row payload"));
        }
        Ok(Row { values })
    }
}

/// Encode a schema (used by the catalog).
pub fn encode_schema(schema: &Schema) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&(schema.columns.len() as u16).to_le_bytes());
    for c in &schema.columns {
        if c.name.len() > 128 {
            return Err(Error::limit("column name too long"));
        }
        out.push(c.name.len() as u8);
        out.extend_from_slice(c.name.as_bytes());
        out.push(c.ty.code());
        out.push(u8::from(c.nullable) | (u8::from(c.primary_key) << 1));
    }
    Ok(out)
}

pub fn decode_schema(bytes: &[u8]) -> Result<Schema> {
    if bytes.len() < 2 {
        return Err(Error::corrupt("schema truncated"));
    }
    let n = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
    if n == 0 || n > MAX_COLUMNS {
        return Err(Error::corrupt("schema column count out of bounds"));
    }
    let mut pos = 2;
    let mut cols = Vec::with_capacity(n);
    for _ in 0..n {
        if pos >= bytes.len() {
            return Err(Error::corrupt("schema column truncated"));
        }
        let name_len = bytes[pos] as usize;
        pos += 1;
        if name_len == 0 || name_len > 128 || pos + name_len + 2 > bytes.len() {
            return Err(Error::corrupt("schema column name out of bounds"));
        }
        let name = std::str::from_utf8(&bytes[pos..pos + name_len])
            .map_err(|_| Error::corrupt("schema column name is not utf-8"))?
            .to_string();
        pos += name_len;
        let ty = DataType::from_code(bytes[pos])?;
        pos += 1;
        let flags = bytes[pos];
        pos += 1;
        cols.push(Column {
            name,
            ty,
            nullable: flags & 1 != 0,
            primary_key: flags & 2 != 0,
        });
    }
    if pos != bytes.len() {
        return Err(Error::corrupt("trailing bytes in schema"));
    }
    Schema::new(cols)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema::new(vec![
            Column::new("id", DataType::Int, false),
            Column::new("name", DataType::Text, true),
            Column::new("score", DataType::Float, true),
            Column::new("ok", DataType::Bool, true),
        ])
        .unwrap()
    }

    #[test]
    fn row_round_trip() {
        let row = Row::new(vec![
            Value::Int(-5),
            Value::Text("héllo".into()),
            Value::Float(1.5),
            Value::Null,
        ]);
        let bytes = row.encode(&schema()).unwrap();
        assert_eq!(Row::decode(&bytes, &schema()).unwrap(), row);
    }

    #[test]
    fn key_order_matches_integer_order() {
        let mut vals = vec![i64::MIN, -100, -1, 0, 1, 100, i64::MAX];
        let mut keys: Vec<Vec<u8>> = vals
            .iter()
            .map(|v| Value::Int(*v).encode_key().unwrap())
            .collect();
        keys.sort();
        vals.sort();
        let decoded: Vec<Value> = keys
            .iter()
            .map(|k| {
                let mut b = [0u8; 8];
                b.copy_from_slice(&k[1..9]);
                Value::Int((u64::from_be_bytes(b) ^ (1u64 << 63)) as i64)
            })
            .collect();
        assert_eq!(
            decoded,
            vals.into_iter().map(Value::Int).collect::<Vec<_>>()
        );
    }

    #[test]
    fn schema_round_trip() {
        let s = schema();
        assert_eq!(decode_schema(&encode_schema(&s).unwrap()).unwrap(), s);
    }

    #[test]
    fn corrupt_payloads_do_not_panic() {
        let s = schema();
        let bytes = Row::new(vec![Value::Int(1), Value::Null, Value::Null, Value::Null])
            .encode(&s)
            .unwrap();
        for n in 0..bytes.len() {
            let _ = Row::decode(&bytes[..n], &s);
        }
        let _ = Row::decode(&[0xff; 64], &s);
    }

    #[test]
    fn nulls_sort_first_and_float_total_order() {
        assert!(Value::Null < Value::Int(0));
        assert!(Value::Float(f64::NAN).total_cmp(&Value::Float(1.0)).is_gt());
    }
}
