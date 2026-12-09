//! Minimal JSON with hard limits. Used by the HTTP API only.

use cairn_pager::error::{Error, Result};
use std::collections::BTreeMap;

pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_DEPTH: usize = 64;
pub const MAX_VALUES: usize = 1_000_000;
pub const MAX_STRING: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    pub fn object(pairs: Vec<(&str, Json)>) -> Json {
        let mut m = BTreeMap::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), v);
        }
        Json::Object(m)
    }

    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    pub fn int(n: i64) -> Json {
        Json::Int(n)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(m) => m.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::Float(f) if f.fract() == 0.0 => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().filter(|n| *n >= 0).map(|n| n as u64)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn encode(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Float(f) => {
                if f.is_finite() {
                    if f.fract() == 0.0 && f.abs() < 1e15 {
                        out.push_str(&format!("{f:.1}"));
                    } else {
                        out.push_str(&format!("{f}"));
                    }
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_string(s, out),
            Json::Array(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Object(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn parse(input: &str) -> Result<Json> {
    if input.len() > MAX_JSON_BYTES {
        return Err(Error::limit("JSON request too large"));
    }
    let mut p = Parser {
        b: input.as_bytes(),
        i: 0,
        count: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return Err(Error::invalid("trailing bytes in JSON"));
    }
    Ok(v)
}

pub fn parse_bytes(input: &[u8]) -> Result<Json> {
    let s = std::str::from_utf8(input).map_err(|_| Error::invalid("JSON is not UTF-8"))?;
    parse(s)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
    count: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH {
            return Err(Error::limit("JSON nesting limit exceeded"));
        }
        self.count += 1;
        if self.count > MAX_VALUES {
            return Err(Error::limit("JSON value count limit exceeded"));
        }
        if self.i >= self.b.len() {
            return Err(Error::invalid("unexpected end of JSON"));
        }
        match self.b[self.i] {
            b'n' => {
                self.expect(b"null")?;
                Ok(Json::Null)
            }
            b't' => {
                self.expect(b"true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.expect(b"false")?;
                Ok(Json::Bool(false))
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b'[' => self.array(depth),
            b'{' => self.object(depth),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(Error::invalid("invalid JSON token")),
        }
    }

    fn expect(&mut self, lit: &[u8]) -> Result<()> {
        if self.b[self.i..].starts_with(lit) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(Error::invalid("invalid JSON literal"))
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json> {
        self.i += 1;
        self.ws();
        let mut out = Vec::new();
        if self.i < self.b.len() && self.b[self.i] == b']' {
            self.i += 1;
            return Ok(Json::Array(out));
        }
        loop {
            self.ws();
            out.push(self.value(depth + 1)?);
            self.ws();
            if self.i >= self.b.len() {
                return Err(Error::invalid("unterminated JSON array"));
            }
            match self.b[self.i] {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    break;
                }
                _ => return Err(Error::invalid("expected ',' or ']' in JSON array")),
            }
        }
        Ok(Json::Array(out))
    }

    fn object(&mut self, depth: usize) -> Result<Json> {
        self.i += 1;
        self.ws();
        let mut out = BTreeMap::new();
        if self.i < self.b.len() && self.b[self.i] == b'}' {
            self.i += 1;
            return Ok(Json::Object(out));
        }
        loop {
            self.ws();
            if self.i >= self.b.len() || self.b[self.i] != b'"' {
                return Err(Error::invalid("expected string key in JSON object"));
            }
            let key = self.string()?;
            self.ws();
            if self.i >= self.b.len() || self.b[self.i] != b':' {
                return Err(Error::invalid("expected ':' in JSON object"));
            }
            self.i += 1;
            self.ws();
            let val = self.value(depth + 1)?;
            out.insert(key, val);
            self.ws();
            if self.i >= self.b.len() {
                return Err(Error::invalid("unterminated JSON object"));
            }
            match self.b[self.i] {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    break;
                }
                _ => return Err(Error::invalid("expected ',' or '}' in JSON object")),
            }
        }
        Ok(Json::Object(out))
    }

    fn string(&mut self) -> Result<String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            if self.i >= self.b.len() {
                return Err(Error::invalid("unterminated JSON string"));
            }
            let c = self.b[self.i];
            if c == b'"' {
                self.i += 1;
                if out.len() > MAX_STRING {
                    return Err(Error::limit("JSON string too large"));
                }
                return Ok(out);
            }
            if c == b'\\' {
                self.i += 1;
                if self.i >= self.b.len() {
                    return Err(Error::invalid("unterminated JSON escape"));
                }
                let e = self.b[self.i];
                self.i += 1;
                match e {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let cp = self.hex4()?;
                        if (0xD800..0xDC00).contains(&cp) {
                            if self.b.get(self.i) != Some(&b'\\')
                                || self.b.get(self.i + 1) != Some(&b'u')
                            {
                                return Err(Error::invalid("unpaired JSON surrogate"));
                            }
                            self.i += 2;
                            let lo = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&lo) {
                                return Err(Error::invalid("bad JSON surrogate pair"));
                            }
                            let c = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                            out.push(
                                char::from_u32(c)
                                    .ok_or_else(|| Error::invalid("bad JSON codepoint"))?,
                            );
                        } else {
                            out.push(
                                char::from_u32(cp)
                                    .ok_or_else(|| Error::invalid("bad JSON codepoint"))?,
                            );
                        }
                    }
                    _ => return Err(Error::invalid("unknown JSON escape")),
                }
            } else if c < 0x20 {
                return Err(Error::invalid("control character in JSON string"));
            } else {
                let ch = std::str::from_utf8(&self.b[self.i..])
                    .map_err(|_| Error::invalid("JSON is not UTF-8"))?
                    .chars()
                    .next()
                    .ok_or_else(|| Error::invalid("bad JSON character"))?;
                out.push(ch);
                self.i += ch.len_utf8();
            }
            if out.len() > MAX_STRING {
                return Err(Error::limit("JSON string too large"));
            }
        }
    }

    fn hex4(&mut self) -> Result<u32> {
        if self.i + 4 > self.b.len() {
            return Err(Error::invalid("truncated JSON unicode escape"));
        }
        let mut v = 0u32;
        for _ in 0..4 {
            let c = self.b[self.i];
            let d = match c {
                b'0'..=b'9' => (c - b'0') as u32,
                b'a'..=b'f' => (c - b'a' + 10) as u32,
                b'A'..=b'F' => (c - b'A' + 10) as u32,
                _ => return Err(Error::invalid("bad JSON unicode escape")),
            };
            v = v * 16 + d;
            self.i += 1;
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Json> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        let mut digits = 0;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
            digits += 1;
        }
        if digits == 0 {
            return Err(Error::invalid("invalid JSON number"));
        }
        let mut float = false;
        if self.i < self.b.len() && self.b[self.i] == b'.' {
            float = true;
            self.i += 1;
            let mut d = 0;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                self.i += 1;
                d += 1;
            }
            if d == 0 {
                return Err(Error::invalid("invalid JSON fraction"));
            }
        }
        if self.i < self.b.len() && (self.b[self.i] == b'e' || self.b[self.i] == b'E') {
            float = true;
            self.i += 1;
            if self.i < self.b.len() && (self.b[self.i] == b'+' || self.b[self.i] == b'-') {
                self.i += 1;
            }
            let mut d = 0;
            while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
                self.i += 1;
                d += 1;
            }
            if d == 0 {
                return Err(Error::invalid("invalid JSON exponent"));
            }
        }
        let text = std::str::from_utf8(&self.b[start..self.i])
            .map_err(|_| Error::invalid("bad JSON number"))?;
        if float {
            let f: f64 = text
                .parse()
                .map_err(|_| Error::invalid("bad JSON number"))?;
            if !f.is_finite() {
                return Err(Error::invalid("JSON number is not finite"));
            }
            Ok(Json::Float(f))
        } else {
            text.parse::<i64>()
                .map(Json::Int)
                .map_err(|_| Error::invalid("JSON integer out of range"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let text = r#"{"a":1,"b":[true,null,"x\n"],"c":{"d":-2.5}}"#;
        let j = parse(text).unwrap();
        let encoded = j.encode();
        let j2 = parse(&encoded).unwrap();
        assert_eq!(j, j2);
        assert_eq!(j.get("a").unwrap().as_i64(), Some(1));
        assert_eq!(j.get("b").unwrap().as_array().unwrap().len(), 3);
    }

    #[test]
    fn rejects_malformed() {
        for s in [
            "",
            "{",
            "[1,]",
            "{\"a\":}",
            "tru",
            "\"\\uD800\"",
            "1e9999",
            "[1]x",
            "\"\\q\"",
        ] {
            assert!(parse(s).is_err(), "should reject {s}");
        }
        assert!(parse(&"[".repeat(100)).is_err());
    }

    #[test]
    fn unicode_escapes() {
        let j = parse(r#""\u00e9 \ud83d\ude00""#).unwrap();
        assert_eq!(j.as_str().unwrap(), "é 😀");
    }
}
