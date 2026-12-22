use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ParseDiagnostic {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdxOp {
    Eq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    ExistsEq,
}

impl PdxOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::NotEq => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::ExistsEq => "?=",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NodeItem {
    Entry {
        key: String,
        op: PdxOp,
        value: PdxValue,
    },
    Bare(PdxValue),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PdxValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Ident(String),
    InlineMath(String),
    Block(Vec<NodeItem>),
    TaggedBlock { tag: String, items: Vec<NodeItem> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdxDocument {
    pub source_file: String,
    pub constants: BTreeMap<String, PdxValue>,
    pub items: Vec<NodeItem>,
    pub diagnostics: Vec<ParseDiagnostic>,
}

impl PdxValue {
    pub fn as_block(&self) -> Option<&[NodeItem]> {
        match self {
            Self::Block(items) | Self::TaggedBlock { items, .. } => Some(items),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            Self::Str(s) | Self::Ident(s) => s.parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            Self::Float(f) => Some(*f as i64),
            Self::Str(s) | Self::Ident(s) => s.parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Ident(s) | Self::Str(s) => match s.as_str() {
                "yes" | "true" => Some(true),
                "no" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Str(s) | Self::Ident(s) | Self::InlineMath(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn get_first(&self, key: &str) -> Option<&PdxValue> {
        self.as_block()?.iter().find_map(|item| match item {
            NodeItem::Entry { key: k, value, .. } if k == key => Some(value),
            _ => None,
        })
    }

    pub fn get_all<'a>(&'a self, key: &str) -> Vec<&'a PdxValue> {
        match self.as_block() {
            Some(items) => items
                .iter()
                .filter_map(|item| match item {
                    NodeItem::Entry { key: k, value, .. } if k == key => Some(value),
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn query_path(&self, path: &str) -> Vec<&PdxValue> {
        let mut current = vec![self];
        for seg in path.split('.').filter(|s| !s.is_empty()) {
            let mut next = Vec::new();
            for v in current {
                if let Ok(idx) = seg.parse::<usize>() {
                    if let Some(items) = v.as_block() {
                        if let Some(item) = items.get(idx) {
                            match item {
                                NodeItem::Bare(bv) => next.push(bv),
                                NodeItem::Entry { value, .. } => next.push(value),
                            }
                        }
                    }
                } else {
                    next.extend(v.get_all(seg));
                }
            }
            current = next;
        }
        current
    }

    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::Bool(b) => JsonValue::Bool(*b),
            Self::Int(i) => JsonValue::from(*i),
            Self::Float(f) => serde_json::Number::from_f64(*f)
                .map(JsonValue::Number)
                .unwrap_or_else(|| JsonValue::String(f.to_string())),
            Self::Str(s) | Self::Ident(s) | Self::InlineMath(s) => JsonValue::String(s.clone()),
            Self::Block(items) => items_to_json(items),
            Self::TaggedBlock { tag, items } => {
                let mut m = Map::new();
                m.insert("_tag".to_string(), JsonValue::String(tag.clone()));
                m.insert("items".to_string(), items_to_json(items));
                JsonValue::Object(m)
            }
        }
    }

    pub fn to_json_resolved(&self, constants: &BTreeMap<String, PdxValue>) -> JsonValue {
        match self {
            Self::Ident(s) if s.starts_with('@') => constants
                .get(s)
                .map(|cv| cv.to_json())
                .unwrap_or_else(|| JsonValue::String(s.clone())),
            Self::Block(items) => items_to_json_resolved(items, constants),
            Self::TaggedBlock { tag, items } => {
                let mut m = Map::new();
                m.insert("_tag".to_string(), JsonValue::String(tag.clone()));
                m.insert("items".to_string(), items_to_json_resolved(items, constants));
                JsonValue::Object(m)
            }
            other => other.to_json(),
        }
    }
}

pub fn items_to_json(items: &[NodeItem]) -> JsonValue {
    items_to_json_resolved(items, &BTreeMap::new())
}

pub fn items_to_json_resolved(
    items: &[NodeItem],
    constants: &BTreeMap<String, PdxValue>,
) -> JsonValue {
    if items.is_empty() {
        return JsonValue::Object(Map::new());
    }
    let has_entry = items.iter().any(|it| matches!(it, NodeItem::Entry { .. }));
    let has_bare = items.iter().any(|it| matches!(it, NodeItem::Bare(_)));

    if !has_entry && has_bare {
        return JsonValue::Array(
            items
                .iter()
                .filter_map(|it| match it {
                    NodeItem::Bare(v) => Some(v.to_json_resolved(constants)),
                    _ => None,
                })
                .collect(),
        );
    }

    let mut map = Map::new();
    let mut bare_vals = Vec::new();
    for it in items {
        match it {
            NodeItem::Entry { key, op, value } => {
                let vj = if *op == PdxOp::Eq {
                    value.to_json_resolved(constants)
                } else {
                    let mut obj = Map::new();
                    obj.insert("_op".to_string(), JsonValue::String(op.as_str().to_string()));
                    obj.insert("value".to_string(), value.to_json_resolved(constants));
                    JsonValue::Object(obj)
                };
                if let Some(existing) = map.get_mut(key) {
                    match existing {
                        JsonValue::Array(arr) => arr.push(vj),
                        _ => {
                            let prev = existing.clone();
                            *existing = JsonValue::Array(vec![prev, vj]);
                        }
                    }
                } else {
                    map.insert(key.clone(), vj);
                }
            }
            NodeItem::Bare(v) => bare_vals.push(v.to_json_resolved(constants)),
        }
    }
    if !bare_vals.is_empty() {
        map.insert("_items".to_string(), JsonValue::Array(bare_vals));
    }
    JsonValue::Object(map)
}

impl PdxDocument {
    pub fn resolve_const<'a>(&'a self, name: &str) -> Option<&'a PdxValue> {
        self.constants.get(name)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, PdxOp, &PdxValue)> {
        self.items.iter().filter_map(|it| match it {
            NodeItem::Entry { key, op, value } => Some((key.as_str(), *op, value)),
            NodeItem::Bare(_) => None,
        })
    }

    pub fn to_json(&self) -> JsonValue {
        items_to_json_resolved(&self.items, &self.constants)
    }
}

#[derive(Debug, Clone)]
enum TokenKind {
    Ident(String),
    Str(String),
    InlineMath(String),
    LBrace,
    RBrace,
    Op(PdxOp),
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
}

fn lex(src: &str, file: &str, diagnostics: &mut Vec<ParseDiagnostic>) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;
    let mut tokens = Vec::new();

    // Strip UTF-8 BOM if present
    if src.starts_with('\u{FEFF}') {
        i = 3;
    }

    let is_delim = |b: u8| -> bool {
        matches!(
            b,
            b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'=' | b'<' | b'>' | b'#' | b'"'
        )
    };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' => {
                i += 1;
                col += 1;
            }
            b'\n' => {
                i += 1;
                line += 1;
                col = 1;
            }
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => {
                tokens.push(Token {
                    kind: TokenKind::LBrace,
                    line,
                    col,
                });
                i += 1;
                col += 1;
            }
            b'}' => {
                tokens.push(Token {
                    kind: TokenKind::RBrace,
                    line,
                    col,
                });
                i += 1;
                col += 1;
            }
            b'=' => {
                tokens.push(Token {
                    kind: TokenKind::Op(PdxOp::Eq),
                    line,
                    col,
                });
                i += 1;
                col += 1;
            }
            b'?' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                tokens.push(Token {
                    kind: TokenKind::Op(PdxOp::ExistsEq),
                    line,
                    col,
                });
                i += 2;
                col += 2;
            }
            b'!' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                tokens.push(Token {
                    kind: TokenKind::Op(PdxOp::NotEq),
                    line,
                    col,
                });
                i += 2;
                col += 2;
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Op(PdxOp::Le),
                        line,
                        col,
                    });
                    i += 2;
                    col += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Op(PdxOp::Lt),
                        line,
                        col,
                    });
                    i += 1;
                    col += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    tokens.push(Token {
                        kind: TokenKind::Op(PdxOp::Ge),
                        line,
                        col,
                    });
                    i += 2;
                    col += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Op(PdxOp::Gt),
                        line,
                        col,
                    });
                    i += 1;
                    col += 1;
                }
            }
            b'"' => {
                let start_line = line;
                let start_col = col;
                i += 1;
                col += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = src[i..].chars().next().unwrap();
                    let clen = ch.len_utf8();
                    i += clen;
                    if ch == '\\' && i < bytes.len() {
                        let next_ch = src[i..].chars().next().unwrap();
                        i += next_ch.len_utf8();
                        match next_ch {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => {
                                s.push('\\');
                                s.push(other);
                            }
                        }
                        col += 2;
                    } else if ch == '"' {
                        col += 1;
                        closed = true;
                        break;
                    } else {
                        if ch == '\n' {
                            line += 1;
                            col = 1;
                        } else {
                            col += 1;
                        }
                        s.push(ch);
                    }
                }
                if !closed {
                    diagnostics.push(ParseDiagnostic {
                        file: file.to_string(),
                        line: start_line,
                        col: start_col,
                        message: "Unterminated quoted string".to_string(),
                    });
                }
                tokens.push(Token {
                    kind: TokenKind::Str(s),
                    line: start_line,
                    col: start_col,
                });
            }
            b'@' if i + 1 < bytes.len() && bytes[i + 1] == b'[' => {
                let start_line = line;
                let start_col = col;
                let start = i;
                i += 2;
                col += 2;
                let mut depth = 1usize;
                while i < bytes.len() && depth > 0 {
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    match ch {
                        '[' => depth += 1,
                        ']' => depth -= 1,
                        '\n' => {
                            line += 1;
                            col = 0;
                        }
                        _ => {}
                    }
                    col += 1;
                }
                if depth > 0 {
                    diagnostics.push(ParseDiagnostic {
                        file: file.to_string(),
                        line: start_line,
                        col: start_col,
                        message: "Unterminated inline math @[...]".to_string(),
                    });
                }
                tokens.push(Token {
                    kind: TokenKind::InlineMath(src[start..i].to_string()),
                    line: start_line,
                    col: start_col,
                });
            }
            _ => {
                let start_line = line;
                let start_col = col;
                let start = i;
                while i < bytes.len() {
                    let cur = bytes[i];
                    if is_delim(cur) {
                        break;
                    }
                    // Handle operator chars embedded immediately after an identifier
                    if (cur == b'?' || cur == b'!') && i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                        break;
                    }
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    col += 1;
                }
                if i == start {
                    // Single stray character fallback
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    col += 1;
                    tokens.push(Token {
                        kind: TokenKind::Ident(ch.to_string()),
                        line: start_line,
                        col: start_col,
                    });
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Ident(src[start..i].to_string()),
                        line: start_line,
                        col: start_col,
                    });
                }
            }
        }
    }

    tokens
}

fn classify_ident(s: String) -> PdxValue {
    match s.as_str() {
        "yes" => PdxValue::Bool(true),
        "no" => PdxValue::Bool(false),
        _ => {
            if let Ok(iv) = s.parse::<i64>() {
                PdxValue::Int(iv)
            } else if !s.contains('/')
                && !s.contains(':')
                && (s.contains('.') || s.contains('e') || s.contains('E'))
                && s.parse::<f64>().is_ok()
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E'))
            {
                // Avoid turning dates like 1337.4.1 into float (parse::<f64> already rejects two dots)
                PdxValue::Float(s.parse::<f64>().unwrap())
            } else {
                PdxValue::Ident(s)
            }
        }
    }
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    file: &'a str,
    diagnostics: &'a mut Vec<ParseDiagnostic>,
}

impl<'a> Parser<'a> {
    fn peek(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos + offset)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_items(&mut self, stop_on_rbrace: bool) -> Vec<NodeItem> {
        let mut items = Vec::new();
        while let Some(tok) = self.peek(0) {
            match &tok.kind {
                TokenKind::RBrace => {
                    if stop_on_rbrace {
                        self.next();
                        return items;
                    } else {
                        self.diagnostics.push(ParseDiagnostic {
                            file: self.file.to_string(),
                            line: tok.line,
                            col: tok.col,
                            message: "Unexpected '}' at top level".to_string(),
                        });
                        self.next();
                    }
                }
                TokenKind::LBrace => {
                    let val = self.parse_value();
                    items.push(NodeItem::Bare(val));
                }
                TokenKind::Op(op) => {
                    self.diagnostics.push(ParseDiagnostic {
                        file: self.file.to_string(),
                        line: tok.line,
                        col: tok.col,
                        message: format!("Unexpected operator '{}' without key", op.as_str()),
                    });
                    self.next();
                }
                TokenKind::Ident(key) | TokenKind::Str(key) => {
                    // Check if followed by an operator
                    if let Some(Token {
                        kind: TokenKind::Op(op),
                        ..
                    }) = self.peek(1)
                    {
                        let key_s = key.clone();
                        let op_v = *op;
                        self.next(); // key
                        self.next(); // op
                        if let Some(next_tok) = self.peek(0) {
                            if matches!(next_tok.kind, TokenKind::RBrace) {
                                self.diagnostics.push(ParseDiagnostic {
                                    file: self.file.to_string(),
                                    line: next_tok.line,
                                    col: next_tok.col,
                                    message: format!("Missing value for key '{}'", key_s),
                                });
                                continue;
                            }
                        } else {
                            self.diagnostics.push(ParseDiagnostic {
                                file: self.file.to_string(),
                                line: tok.line,
                                col: tok.col,
                                message: format!("Unexpected EOF after key '{}'", key_s),
                            });
                            break;
                        }
                        let val = self.parse_value();
                        items.push(NodeItem::Entry {
                            key: key_s,
                            op: op_v,
                            value: val,
                        });
                    } else if let Some(Token {
                        kind: TokenKind::LBrace,
                        ..
                    }) = self.peek(1)
                    {
                        // Tagged block like `rgb { 10 20 30 }` or `hsv360 { ... }`
                        let tag = key.clone();
                        self.next(); // tag
                        self.next(); // '{'
                        let inner = self.parse_items(true);
                        items.push(NodeItem::Bare(PdxValue::TaggedBlock { tag, items: inner }));
                    } else {
                        let val = self.parse_value();
                        items.push(NodeItem::Bare(val));
                    }
                }
                TokenKind::InlineMath(_) => {
                    let val = self.parse_value();
                    items.push(NodeItem::Bare(val));
                }
            }
        }
        if stop_on_rbrace {
            let (line, col) = self
                .tokens
                .last()
                .map(|t| (t.line, t.col))
                .unwrap_or((1, 1));
            self.diagnostics.push(ParseDiagnostic {
                file: self.file.to_string(),
                line,
                col,
                message: "Unclosed '{' block at EOF".to_string(),
            });
        }
        items
    }

    fn parse_value(&mut self) -> PdxValue {
        let Some(tok) = self.next() else {
            return PdxValue::Ident(String::new());
        };
        match &tok.kind {
            TokenKind::Str(s) => PdxValue::Str(s.clone()),
            TokenKind::InlineMath(m) => PdxValue::InlineMath(m.clone()),
            TokenKind::Ident(s) => {
                // Support tagged block nested as value: `color = rgb { 1 2 3 }`
                if let Some(Token {
                    kind: TokenKind::LBrace,
                    ..
                }) = self.peek(0)
                {
                    let tag = s.clone();
                    self.next(); // '{'
                    let items = self.parse_items(true);
                    PdxValue::TaggedBlock { tag, items }
                } else {
                    classify_ident(s.clone())
                }
            }
            TokenKind::LBrace => {
                let items = self.parse_items(true);
                PdxValue::Block(items)
            }
            TokenKind::RBrace => {
                self.diagnostics.push(ParseDiagnostic {
                    file: self.file.to_string(),
                    line: tok.line,
                    col: tok.col,
                    message: "Unexpected '}' where value was expected".to_string(),
                });
                PdxValue::Ident(String::new())
            }
            TokenKind::Op(op) => {
                self.diagnostics.push(ParseDiagnostic {
                    file: self.file.to_string(),
                    line: tok.line,
                    col: tok.col,
                    message: format!("Unexpected operator '{}' where value was expected", op.as_str()),
                });
                PdxValue::Ident(op.as_str().to_string())
            }
        }
    }
}

pub fn parse_pdx_str(src: &str, source_file: impl Into<String>) -> PdxDocument {
    let file = source_file.into();
    let mut diagnostics = Vec::new();
    let tokens = lex(src, &file, &mut diagnostics);
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        file: &file,
        diagnostics: &mut diagnostics,
    };
    let raw_items = parser.parse_items(false);

    let mut constants = BTreeMap::new();
    let mut items = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        if let NodeItem::Entry {
            ref key,
            op: PdxOp::Eq,
            ref value,
        } = item
        {
            if key.starts_with('@') {
                constants.insert(key.clone(), value.clone());
                continue;
            }
        }
        items.push(item);
    }

    PdxDocument {
        source_file: file,
        constants,
        items,
        diagnostics,
    }
}

pub fn parse_pdx_file(path: &Path) -> std::io::Result<PdxDocument> {
    let bytes = fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(parse_pdx_str(&text, path.to_string_lossy().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bom_duplicates_inline_math_and_tagged_blocks() {
        let src = "\u{FEFF}@base = 10\n\
guild_max_level = {\n\
  add = { desc = \"BUILDING_LEVEL_BASE\" value = @base }\n\
  add = { desc = \"SECOND\" value = @[ 2 + 3 ] }\n\
  color = rgb { 120 80 40 }\n\
  if = { limit = { location_rank ?= location_rank:city } add = 5 }\n\
}\n";
        let doc = parse_pdx_str(src, "test.txt");
        assert!(doc.diagnostics.is_empty(), "diags: {:?}", doc.diagnostics);
        assert_eq!(doc.resolve_const("@base").and_then(|v| v.as_i64()), Some(10));
        let (_, _, val) = doc.entries().next().unwrap();
        assert_eq!(val.get_all("add").len(), 2);
        let color = val.get_first("color").unwrap();
        assert!(matches!(color, PdxValue::TaggedBlock { tag, .. } if tag == "rgb"));
    }

    #[test]
    fn parses_dates_as_ident_not_float() {
        let doc = parse_pdx_str("START_DATE = 1337.4.1\nRATIO = 0.25\nFLAG = yes\n", "d.txt");
        assert!(doc.diagnostics.is_empty());
        assert_eq!(
            doc.entries().next().unwrap().2.as_text(),
            Some("1337.4.1")
        );
        let vals: Vec<_> = doc.entries().collect();
        assert_eq!(vals[1].2.as_f64(), Some(0.25));
        assert_eq!(vals[2].2.as_bool(), Some(true));
    }

    #[test]
    fn parses_all_operators_mixed_blocks_and_query_path() {
        let src = "ops = { a = 1 b != 2 c < 3 d <= 4 e > 5 f >= 6 g ?= 7 }\n\
mixed = { bare1 bare2 k = v }\n\
arr = { first second third }\n";
        let doc = parse_pdx_str(src, "ops.txt");
        assert!(doc.diagnostics.is_empty(), "diags: {:?}", doc.diagnostics);

        let root = PdxValue::Block(doc.items);
        let ops = root.query_path("ops").into_iter().next().unwrap();
        let ops_json = ops.to_json();
        assert_eq!(ops_json["a"], 1);
        assert_eq!(ops_json["b"]["_op"], "!=");
        assert_eq!(ops_json["c"]["_op"], "<");
        assert_eq!(ops_json["d"]["_op"], "<=");
        assert_eq!(ops_json["e"]["_op"], ">");
        assert_eq!(ops_json["f"]["_op"], ">=");
        assert_eq!(ops_json["g"]["_op"], "?=");

        let mixed = root.query_path("mixed").into_iter().next().unwrap().to_json();
        assert_eq!(mixed["k"], "v");
        assert_eq!(mixed["_items"].as_array().unwrap().len(), 2);

        assert_eq!(root.query_path("arr.1")[0].as_text(), Some("second"));
        assert!(root.query_path("missing.deep").is_empty());
    }

    #[test]
    fn recovers_gracefully_from_syntax_errors() {
        let src = "}\n= 1\nempty = }\na = \"unterminated\nopen = { x = 1\n";
        let doc = parse_pdx_str(src, "bad.txt");
        assert!(doc.diagnostics.len() >= 4, "expected diagnostics, got {:?}", doc.diagnostics);
    }
}
