//! The message format of texpresso's editor protocol.
//!
//! Each message is one line. By default it is an s-expression, such as
//! `(open "a.tex" "text")`. With texpresso's `-json` flag it is a JSON array,
//! such as `["open", "a.tex", "text"]`.

use std::fmt::Write as _;

/// One value of a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    List(Vec<Value>),
    Str(String),
    /// A quoted string whose bytes are not valid UTF-8, such as half of a
    /// split multi-byte character.
    Bytes(Vec<u8>),
    Int(i64),
    Float(f64),
    /// A bare word such as `open`, `t` or `nil`. In JSON these are strings,
    /// `true`, `false` or `null`.
    Symbol(String),
    /// A JSON object, with its members in order. Only the JSON format has
    /// these.
    Object(Vec<(String, Value)>),
}

/// The two ways texpresso writes messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Sexp,
    Json,
}

impl Value {
    /// Returns the name of a message: the first element of the list.
    pub fn verb(&self) -> Option<&str> {
        match self {
            Value::List(items) => match items.first()? {
                Value::Symbol(name) | Value::Str(name) => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// Returns the arguments of a message: the elements after the first.
    pub fn args(&self) -> &[Value] {
        match self {
            Value::List(items) if !items.is_empty() => &items[1..],
            _ => &[],
        }
    }

    /// Returns the member `key` of an object.
    pub fn member(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Returns the member `key` of an object for changing it.
    pub fn member_mut(&mut self, key: &str) -> Option<&mut Value> {
        match self {
            Value::Object(members) => members.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Str(text) => Some(text.as_bytes()),
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// Builds a string value from raw bytes, keeping valid UTF-8 as
    /// [`Value::Str`] and invalid UTF-8 as [`Value::Bytes`].
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(text) => Self::Str(text),
            Err(error) => Self::Bytes(error.into_bytes()),
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            // texpresso reads numbers as floats and truncates them where
            // it needs an integer.
            Value::Float(f) => Some(f.trunc() as i64),
            _ => None,
        }
    }

    /// Builds a message from its name and arguments. The name is a symbol
    /// in s-expressions and a string in JSON.
    pub fn message(verb: &str, args: Vec<Value>, format: Format) -> Value {
        let verb = match format {
            Format::Sexp => Value::Symbol(verb.to_owned()),
            Format::Json => Value::Str(verb.to_owned()),
        };
        Value::List(std::iter::once(verb).chain(args).collect())
    }
}

/// Parses one message from its raw wire bytes.
pub fn parse_bytes(line: &[u8], format: Format) -> Result<Value, String> {
    let mut parser = Parser {
        bytes: line,
        pos: 0,
        depth: 0,
    };
    let value = match format {
        Format::Sexp => parser.sexp()?,
        Format::Json => parser.json()?,
    };
    parser.skip_space();
    if parser.pos == parser.bytes.len() {
        Ok(value)
    } else {
        Err(format!("unexpected text at byte {}", parser.pos))
    }
}

/// Parses one message.
#[cfg(test)]
pub fn parse(line: &str, format: Format) -> Result<Value, String> {
    parse_bytes(line.as_bytes(), format)
}

/// Writes one message, without the line break.
pub fn print(value: &Value, format: Format) -> String {
    let mut out = String::new();
    match format {
        Format::Sexp => print_sexp(value, &mut out),
        Format::Json => print_json(value, &mut out),
    }
    out
}

fn print_sexp(value: &Value, out: &mut String) {
    match value {
        // S-expressions have no objects. This form only matters for
        // messages that came in as JSON, which are printed as JSON.
        Value::Object(members) => {
            let pairs = members
                .iter()
                .map(|(k, v)| Value::List(vec![Value::Str(k.clone()), v.clone()]))
                .collect();
            print_sexp(&Value::List(pairs), out);
        }
        Value::List(items) => {
            out.push('(');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                print_sexp(item, out);
            }
            out.push(')');
        }
        Value::Str(text) => {
            out.push('"');
            write_sexp_str(text, out);
            out.push('"');
        }
        Value::Bytes(bytes) => {
            out.push('"');
            for chunk in bytes.utf8_chunks() {
                write_sexp_str(chunk.valid(), out);
                for &byte in chunk.invalid() {
                    let _ = write!(out, "\\{byte:03o}");
                }
            }
            out.push('"');
        }
        Value::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Float(f) => {
            let _ = write!(out, "{f:?}");
        }
        Value::Symbol(name) => out.push_str(name),
    }
}

fn write_sexp_str(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
}

fn print_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(members) => {
            out.push('{');
            for (i, (key, member)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_str(key, out);
                out.push(':');
                print_json(member, out);
            }
            out.push('}');
        }
        Value::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                print_json(item, out);
            }
            out.push(']');
        }
        Value::Str(text) => write_json_str(text, out),
        Value::Bytes(bytes) => write_json_str(&String::from_utf8_lossy(bytes), out),
        Value::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Float(f) => {
            let _ = write!(out, "{f:?}");
        }
        Value::Symbol(name) => match name.as_str() {
            "t" | "true" => out.push_str("true"),
            "nil" | "false" => out.push_str("false"),
            "null" => out.push_str("null"),
            _ => write_json_str(name, out),
        },
    }
}

fn write_json_str(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

const MAX_DEPTH: usize = 128;

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn descend<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        if self.depth >= MAX_DEPTH {
            return Err("message nesting is too deep".to_owned());
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn sexp(&mut self) -> Result<Value, String> {
        self.skip_space();
        let start = self.pos;
        let b = self.peek().ok_or_else(ended)?;
        match b {
            b'(' => self.descend(|parser| {
                parser.pos += 1;
                let mut items = Vec::new();
                loop {
                    parser.skip_space();
                    match parser.peek() {
                        Some(b')') => {
                            parser.pos += 1;
                            return Ok(Value::List(items));
                        }
                        Some(_) => items.push(parser.sexp()?),
                        None => return Err(ended()),
                    }
                }
            }),
            b'"' => self.sexp_string(),
            b')' => Err(format!("unexpected ) at byte {start}")),
            _ => {
                while let Some(b) = self.peek() {
                    if b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'"') {
                        break;
                    }
                    self.pos += 1;
                }
                let word = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| format!("invalid UTF-8 at byte {start}"))?;
                Ok(atom(word))
            }
        }
    }

    /// Reads a quoted s-expression string, with texpresso's escapes. The
    /// parser must be at the opening quote.
    ///
    /// `\n`, `\r` and `\t` stand for control characters, and one to three
    /// octal digits stand for a byte. A backslash before a space, a tab or a
    /// line break is dropped together with that character. Before any other
    /// character, the backslash is dropped and the character is kept.
    fn sexp_string(&mut self) -> Result<Value, String> {
        self.pos += 1;
        let mut bytes = Vec::new();
        loop {
            let b = self.next().ok_or_else(ended)?;
            match b {
                b'"' => return Ok(Value::from_bytes(bytes)),
                b'\\' => {
                    let escaped = self.next().ok_or_else(ended)?;
                    match escaped {
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        b' ' | b'\t' | b'\n' | b'\r' => {}
                        b'0'..=b'7' => {
                            let mut value = u32::from(escaped - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(digit @ b'0'..=b'7') => {
                                        value = value * 8 + u32::from(digit - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            bytes.push(value as u8);
                        }
                        other => bytes.push(other),
                    }
                }
                _ => bytes.push(b),
            }
        }
    }

    /// Reads a quoted JSON string. The parser must be at the opening quote.
    fn json_string(&mut self) -> Result<Value, String> {
        self.pos += 1;
        let mut bytes = Vec::new();
        loop {
            let b = self.next().ok_or_else(ended)?;
            match b {
                b'"' => return Ok(Value::from_bytes(bytes)),
                b'\\' => {
                    let escaped = self.next().ok_or_else(ended)?;
                    match escaped {
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        b'b' => bytes.push(0x08),
                        b'f' => bytes.push(0x0c),
                        b'u' => {
                            let mut encoded = [0; 4];
                            let text = self.unicode_escape()?.encode_utf8(&mut encoded);
                            bytes.extend_from_slice(text.as_bytes());
                        }
                        other => bytes.push(other),
                    }
                }
                _ => bytes.push(b),
            }
        }
    }

    /// Reads the four hex digits of a JSON `\u` escape, and a second escape
    /// for a surrogate pair.
    fn unicode_escape(&mut self) -> Result<char, String> {
        let read_hex = |parser: &mut Self| -> Result<u32, String> {
            let mut value = 0;
            for _ in 0..4 {
                let b = parser.next().ok_or_else(ended)?;
                let digit = char::from(b).to_digit(16).ok_or("bad \\u escape")?;
                value = value * 16 + digit;
            }
            Ok(value)
        };
        let first = read_hex(self)?;
        if (0xd800..0xdc00).contains(&first) {
            let backslash = self.next();
            let u = self.next();
            if backslash != Some(b'\\') || u != Some(b'u') {
                return Err("unpaired surrogate in \\u escape".to_owned());
            }
            let second = read_hex(self)?;
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err("bad low surrogate in \\u escape".to_owned());
            }
            let code = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
            return char::from_u32(code).ok_or_else(|| "bad \\u escape".to_owned());
        }
        Ok(char::from_u32(first).unwrap_or('\u{fffd}'))
    }

    fn json(&mut self) -> Result<Value, String> {
        self.skip_space();
        let start = self.pos;
        let b = self.peek().ok_or_else(ended)?;
        match b {
            b'[' => self.descend(Self::json_array),
            b'{' => self.descend(Self::json_object),
            b'"' => self.json_string(),
            _ => {
                while let Some(b) = self.peek() {
                    if b.is_ascii_whitespace()
                        || matches!(b, b',' | b']' | b'[' | b'}' | b'{' | b':')
                    {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(format!("unexpected character at byte {start}"));
                }
                let word = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| format!("invalid UTF-8 at byte {start}"))?;
                Ok(match word {
                    "true" => Value::Symbol("t".to_owned()),
                    "false" => Value::Symbol("nil".to_owned()),
                    word => atom(word),
                })
            }
        }
    }

    /// Reads a JSON array starting at `[`.
    fn json_array(&mut self) -> Result<Value, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::List(items));
        }
        loop {
            items.push(self.json()?);
            self.skip_space();
            let i = self.pos;
            match self.next() {
                Some(b',') => {}
                Some(b']') => return Ok(Value::List(items)),
                Some(_) => return Err(format!("expected , or ] at byte {i}")),
                None => return Err(ended()),
            }
        }
    }

    /// Reads a JSON object starting at `{`.
    fn json_object(&mut self) -> Result<Value, String> {
        self.pos += 1;
        let mut members = Vec::new();
        self.skip_space();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(members));
        }
        loop {
            self.skip_space();
            let key_pos = self.pos;
            let key = match self.peek() {
                Some(b'"') => match self.json_string()? {
                    Value::Str(key) => key,
                    Value::Bytes(_) => {
                        return Err(format!("invalid UTF-8 key at byte {key_pos}"));
                    }
                    _ => unreachable!("json_string() returns string values"),
                },
                Some(_) => return Err(format!("expected a key at byte {key_pos}")),
                None => return Err(ended()),
            };
            self.skip_space();
            let colon_pos = self.pos;
            match self.next() {
                Some(b':') => {}
                Some(_) => return Err(format!("expected : at byte {colon_pos}")),
                None => return Err(ended()),
            }
            members.push((key, self.json()?));
            self.skip_space();
            let sep_pos = self.pos;
            match self.next() {
                Some(b',') => {}
                Some(b'}') => return Ok(Value::Object(members)),
                Some(_) => return Err(format!("expected , or }} at byte {sep_pos}")),
                None => return Err(ended()),
            }
        }
    }
}

fn ended() -> String {
    "the message ends too early".to_owned()
}

/// Reads a bare word as a number if it is one, and as a symbol otherwise.
fn atom(word: &str) -> Value {
    if let Ok(n) = word.parse::<i64>() {
        Value::Int(n)
    } else if let Ok(f) = word.parse::<f64>() {
        Value::Float(f)
    } else {
        Value::Symbol(word.to_owned())
    }
}

/// Decodes standard base64, ignoring whitespace. Returns `None` for invalid
/// input.
pub fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0;
    for &c in text {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_s_expressions() {
        let line = r#"(open "a b.tex" "x \"q\"\n\\y") 3"#;
        assert!(parse(line, Format::Sexp).is_err());
        let line = r#"(change "a.tex" 3 -1 "x\ty" 1.5 nil)"#;
        let value = parse(line, Format::Sexp).unwrap();
        assert_eq!(value.verb(), Some("change"));
        assert_eq!(value.args()[1], Value::Int(3));
        assert_eq!(value.args()[3].as_str(), Some("x\ty"));
        assert_eq!(print(&value, Format::Sexp), line);
    }

    #[test]
    fn round_trips_json() {
        let line = r#"["synctex", "/a/\"b\".tex", 12, 0, true]"#;
        let value = parse(line, Format::Json).unwrap();
        assert_eq!(value.verb(), Some("synctex"));
        assert_eq!(value.args()[0].as_str(), Some("/a/\"b\".tex"));
        assert_eq!(print(&value, Format::Json), line);
        let escaped = parse(r#"["x", "é😀"]"#, Format::Json).unwrap();
        assert_eq!(escaped.args()[0].as_str(), Some("é😀"));
    }

    #[test]
    fn reads_texpresso_escapes_in_s_expressions() {
        let value = parse(r#"(open "a" "\303\251\x\ y")"#, Format::Sexp).unwrap();
        assert_eq!(value.args()[1].as_str(), Some("éxy"));

        let raw = parse(r#"(append out "\3031")"#, Format::Sexp).unwrap();
        assert_eq!(raw.args()[1].as_bytes(), Some(&[0xc3, b'1'][..]));
        assert_eq!(print(&raw, Format::Sexp), r#"(append out "\3031")"#);
    }

    #[test]
    fn rejects_malformed_json_instead_of_looping() {
        assert!(parse("[,]", Format::Json).is_err());
        assert!(parse("[1,,2]", Format::Json).is_err());
    }

    #[test]
    fn round_trips_json_objects() {
        let line = r#"["preview-inverse-result",3,1,2,0,{"file":"/a/b.tex","line":12,"column":-1,"word":"x"}]"#;
        let value = parse(line, Format::Json).unwrap();
        let location = &value.args()[4];
        assert_eq!(location.member("line"), Some(&Value::Int(12)));
        assert_eq!(
            location.member("file").and_then(Value::as_str),
            Some("/a/b.tex")
        );
        assert_eq!(print(&value, Format::Json).replace(", ", ","), line);
        assert!(parse(r#"[{"a" 1}]"#, Format::Json).is_err());
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(decode_base64(b"aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64(b"aGVs\nbG8h").unwrap(), b"hello!");
        assert!(decode_base64(b"a*b").is_none());
    }

    #[test]
    fn rejects_bad_low_surrogates_and_deep_nesting() {
        assert!(parse(r#"["\ud800\u0041"]"#, Format::Json).is_err());
        let deep_json = format!("{}{}", "[".repeat(200), "]".repeat(200));
        assert!(parse(&deep_json, Format::Json).is_err());
        let deep_sexp = format!("{}{}", "(".repeat(200), ")".repeat(200));
        assert!(parse(&deep_sexp, Format::Sexp).is_err());
    }

    #[test]
    fn reads_literal_non_utf8_bytes_from_the_wire() {
        let sexp_val = parse_bytes(b"(append out \"caf\xe9X\\n\")", Format::Sexp).unwrap();
        assert_eq!(sexp_val.args()[1], Value::Bytes(b"caf\xe9X\n".to_vec()));
        assert_eq!(
            print(&sexp_val, Format::Sexp),
            r#"(append out "caf\351X\n")"#
        );

        let json_val =
            parse_bytes(b"[\"append\", \"out\", \"caf\xe9X\\n\"]", Format::Json).unwrap();
        assert_eq!(json_val.args()[1], Value::Bytes(b"caf\xe9X\n".to_vec()));

        assert!(parse_bytes(b"(open \xe9)", Format::Sexp).is_err());
        assert!(parse_bytes(b"[{\"\xe9\": 1}]", Format::Json).is_err());
    }
}
