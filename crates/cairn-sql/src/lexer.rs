//! Bounded SQL lexer.

use cairn_pager::error::{Error, Result};

pub const MAX_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_TOKENS: usize = 200_000;
pub const MAX_TOKEN_TEXT: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    Number(String),
    String(String),
    Symbol(String),
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub pos: usize,
}

impl Token {
    pub fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.kind, TokenKind::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    pub fn is_sym(&self, s: &str) -> bool {
        matches!(&self.kind, TokenKind::Symbol(x) if x == s)
    }

    pub fn ident(&self) -> Option<&str> {
        match &self.kind {
            TokenKind::Ident(s) => Some(s),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match &self.kind {
            TokenKind::Ident(s) => format!("identifier '{s}'"),
            TokenKind::Number(s) => format!("number {s}"),
            TokenKind::String(_) => "string literal".to_string(),
            TokenKind::Symbol(s) => format!("'{s}'"),
            TokenKind::Eof => "end of input".to_string(),
        }
    }
}

pub fn tokenize(input: &str) -> Result<Vec<Token>> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Error::limit(format!(
            "SQL input exceeds {} bytes",
            MAX_INPUT_BYTES
        )));
    }
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(Error::invalid(format!(
                    "unterminated block comment at byte {start}"
                )));
            }
            continue;
        }
        if b == b'\'' {
            let start = i;
            i += 1;
            let mut s = String::new();
            loop {
                if i >= bytes.len() {
                    return Err(Error::invalid(format!(
                        "unterminated string literal at byte {start}"
                    )));
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        s.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                let ch = input[i..]
                    .chars()
                    .next()
                    .ok_or_else(|| Error::invalid("bad utf-8"))?;
                s.push(ch);
                i += ch.len_utf8();
                if s.len() > MAX_TOKEN_TEXT {
                    return Err(Error::limit("string literal too large"));
                }
            }
            push(&mut out, TokenKind::String(s), start)?;
            continue;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            let mut s = String::new();
            loop {
                if i >= bytes.len() {
                    return Err(Error::invalid(format!(
                        "unterminated quoted identifier at byte {start}"
                    )));
                }
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        s.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                let ch = input[i..]
                    .chars()
                    .next()
                    .ok_or_else(|| Error::invalid("bad utf-8"))?;
                s.push(ch);
                i += ch.len_utf8();
            }
            if s.is_empty() || s.len() > 128 {
                return Err(Error::invalid("quoted identifier must be 1..128 bytes"));
            }
            push(&mut out, TokenKind::Ident(s), start)?;
            continue;
        }
        if b.is_ascii_digit()
            || (b == b'.'
                && bytes
                    .get(i + 1)
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false))
        {
            let start = i;
            let mut seen_dot = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                let save = i;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                let digits = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == digits {
                    i = save;
                }
            }
            if i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                return Err(Error::invalid(format!("malformed number at byte {start}")));
            }
            let text = &input[start..i];
            push(&mut out, TokenKind::Number(text.to_string()), start)?;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            let start = i;
            let ch = input[i..]
                .chars()
                .next()
                .ok_or_else(|| Error::invalid("bad utf-8"))?;
            if !(ch.is_alphabetic() || ch == '_') {
                return Err(Error::invalid(format!("unexpected character at byte {i}")));
            }
            i += ch.len_utf8();
            while i < bytes.len() {
                let ch = input[i..]
                    .chars()
                    .next()
                    .ok_or_else(|| Error::invalid("bad utf-8"))?;
                if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            let s = &input[start..i];
            if s.len() > 128 {
                return Err(Error::limit("identifier exceeds 128 bytes"));
            }
            push(&mut out, TokenKind::Ident(s.to_string()), start)?;
            continue;
        }
        let start = i;
        let two = if i + 1 < bytes.len() {
            &input[i..i + 2]
        } else {
            ""
        };
        if matches!(two, "<=" | ">=" | "<>" | "!=" | "||") {
            push(&mut out, TokenKind::Symbol(two.to_string()), start)?;
            i += 2;
            continue;
        }
        let ch = input[i..]
            .chars()
            .next()
            .ok_or_else(|| Error::invalid("bad utf-8"))?;
        if matches!(
            ch,
            '+' | '-' | '*' | '/' | '%' | '=' | '<' | '>' | '(' | ')' | ',' | ';' | '.'
        ) {
            push(&mut out, TokenKind::Symbol(ch.to_string()), start)?;
            i += ch.len_utf8();
            continue;
        }
        return Err(Error::invalid(format!(
            "unexpected character '{ch}' at byte {i}"
        )));
    }
    out.push(Token {
        kind: TokenKind::Eof,
        pos: input.len(),
    });
    Ok(out)
}

fn push(out: &mut Vec<Token>, kind: TokenKind, pos: usize) -> Result<()> {
    if out.len() >= MAX_TOKENS {
        return Err(Error::limit("SQL token limit exceeded"));
    }
    out.push(Token { kind, pos });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_basic_sql() {
        let toks = tokenize("SELECT a, 'it''s', 12.5 FROM t -- hi\nWHERE x <> 3;").unwrap();
        assert!(toks[0].is_kw("select"));
        assert_eq!(toks[1].ident(), Some("a"));
        assert!(matches!(&toks[3].kind, TokenKind::String(s) if s == "it's"));
        assert!(matches!(&toks[5].kind, TokenKind::Number(n) if n == "12.5"));
        assert!(toks.iter().any(|t| t.is_sym("<>")));
        assert!(toks.iter().any(|t| t.is_sym(";")));
    }

    #[test]
    fn comments_and_quoted_identifiers() {
        let toks = tokenize("/* block */ SELECT \"weird name\" FROM t").unwrap();
        assert_eq!(toks[1].ident(), Some("weird name"));
        assert!(tokenize("/* unterminated").is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(tokenize("SELECT 'unterminated").is_err());
        assert!(tokenize("SELECT @").is_err());
        assert!(tokenize("SELECT 12abc").is_err());
        assert!(tokenize(&"a ".repeat(MAX_INPUT_BYTES)).is_err());
    }

    #[test]
    fn string_limit_and_utf8() {
        assert!(tokenize("SELECT 'héllo'").is_ok());
        let long = format!("SELECT '{}'", "x".repeat(MAX_INPUT_BYTES));
        assert!(tokenize(&long).is_err());
    }
}
