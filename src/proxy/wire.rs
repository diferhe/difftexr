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
    /// A quoted s-expression string whose bytes are not valid UTF-8, such as
    /// half of a split multi-byte character.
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

    #[cfg(test)]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the text of a string value, replacing invalid UTF-8 bytes.
    pub fn as_lossy_str(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Value::Str(text) => Some(std::borrow::Cow::Borrowed(text)),
            Value::Bytes(bytes) => Some(String::from_utf8_lossy(bytes)),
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

/// Parses one message.
pub fn parse(line: &str, format: Format) -> Result<Value, String> {
    let mut parser = Parser {
        chars: line.char_indices().peekable(),
        text: line,
        depth: 0,
    };
    let value = match format {
        Format::Sexp => parser.sexp()?,
        Format::Json => parser.json()?,
    };
    parser.skip_space();
    match parser.chars.peek() {
        None => Ok(value),
        Some(&(i, _)) => Err(format!("unexpected text at byte {i}")),
    }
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
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    text: &'a str,
    depth: usize,
}

impl Parser<'_> {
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
        while self.chars.peek().is_some_and(|&(_, c)| c.is_whitespace()) {
            self.chars.next();
        }
    }

    fn sexp(&mut self) -> Result<Value, String> {
        self.skip_space();
        let &(start, c) = self.chars.peek().ok_or_else(ended)?;
        match c {
            '(' => self.descend(|parser| {
                parser.chars.next();
                let mut items = Vec::new();
                loop {
                    parser.skip_space();
                    match parser.chars.peek() {
                        Some(&(_, ')')) => {
                            parser.chars.next();
                            return Ok(Value::List(items));
                        }
                        Some(_) => items.push(parser.sexp()?),
                        None => return Err(ended()),
                    }
                }
            }),
            '"' => self.sexp_string(),
            ')' => Err(format!("unexpected ) at byte {start}")),
            _ => {
                let mut end = start;
                while let Some(&(i, c)) = self.chars.peek() {
                    if c.is_whitespace() || c == '(' || c == ')' || c == '"' {
                        break;
                    }
                    end = i + c.len_utf8();
                    self.chars.next();
                }
                if end == start {
                    return Err(format!("unexpected character at byte {start}"));
                }
                Ok(atom(&self.text[start..end]))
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
        self.chars.next();
        let mut bytes = Vec::new();
        loop {
            let (_, c) = self.chars.next().ok_or_else(ended)?;
            match c {
                '"' => return Ok(Value::from_bytes(bytes)),
                '\\' => {
                    let (_, escaped) = self.chars.next().ok_or_else(ended)?;
                    match escaped {
                        'n' => bytes.push(b'\n'),
                        'r' => bytes.push(b'\r'),
                        't' => bytes.push(b'\t'),
                        ' ' | '\t' | '\n' | '\r' => {}
                        '0'..='7' => {
                            let mut value = escaped as u32 - '0' as u32;
                            for _ in 0..2 {
                                match self.chars.peek() {
                                    Some(&(_, digit @ '0'..='7')) => {
                                        value = value * 8 + (digit as u32 - '0' as u32);
                                        self.chars.next();
                                    }
                                    _ => break,
                                }
                            }
                            bytes.push(value as u8);
                        }
                        other => {
                            let mut encoded = [0; 4];
                            bytes.extend_from_slice(other.encode_utf8(&mut encoded).as_bytes());
                        }
                    }
                }
                _ => {
                    let mut encoded = [0; 4];
                    bytes.extend_from_slice(c.encode_utf8(&mut encoded).as_bytes());
                }
            }
        }
    }

    /// Reads a quoted JSON string. The parser must be at the opening quote.
    fn string(&mut self) -> Result<Value, String> {
        self.chars.next();
        let mut text = String::new();
        loop {
            let (_, c) = self.chars.next().ok_or_else(ended)?;
            match c {
                '"' => return Ok(Value::Str(text)),
                '\\' => {
                    let (_, escaped) = self.chars.next().ok_or_else(ended)?;
                    match escaped {
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        'b' => text.push('\u{8}'),
                        'f' => text.push('\u{c}'),
                        'u' => text.push(self.unicode_escape()?),
                        other => text.push(other),
                    }
                }
                _ => text.push(c),
            }
        }
    }

    /// Reads the four hex digits of a JSON `\u` escape, and a second escape
    /// for a surrogate pair.
    fn unicode_escape(&mut self) -> Result<char, String> {
        let read_hex = |parser: &mut Self| -> Result<u32, String> {
            let mut value = 0;
            for _ in 0..4 {
                let (_, c) = parser.chars.next().ok_or_else(ended)?;
                value = value * 16 + c.to_digit(16).ok_or("bad \\u escape")?;
            }
            Ok(value)
        };
        let first = read_hex(self)?;
        if (0xd800..0xdc00).contains(&first) {
            let backslash = self.chars.next().map(|(_, c)| c);
            let u = self.chars.next().map(|(_, c)| c);
            if backslash != Some('\\') || u != Some('u') {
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
        let &(start, c) = self.chars.peek().ok_or_else(ended)?;
        match c {
            '[' => self.descend(Self::json_array),
            '{' => self.descend(Self::json_object),
            '"' => self.string(),
            _ => {
                let mut end = start;
                while let Some(&(i, c)) = self.chars.peek() {
                    if c.is_whitespace() || matches!(c, ',' | ']' | '[' | '}' | '{' | ':') {
                        break;
                    }
                    end = i + c.len_utf8();
                    self.chars.next();
                }
                Ok(match &self.text[start..end] {
                    "" => return Err(format!("unexpected character at byte {start}")),
                    "true" => Value::Symbol("t".to_owned()),
                    "false" => Value::Symbol("nil".to_owned()),
                    word => atom(word),
                })
            }
        }
    }

    /// Reads a JSON array starting at `[`.
    fn json_array(&mut self) -> Result<Value, String> {
        self.chars.next();
        let mut items = Vec::new();
        self.skip_space();
        if let Some(&(_, ']')) = self.chars.peek() {
            self.chars.next();
            return Ok(Value::List(items));
        }
        loop {
            items.push(self.json()?);
            self.skip_space();
            match self.chars.next() {
                Some((_, ',')) => {}
                Some((_, ']')) => return Ok(Value::List(items)),
                Some((i, _)) => return Err(format!("expected , or ] at byte {i}")),
                None => return Err(ended()),
            }
        }
    }

    /// Reads a JSON object starting at `{`.
    fn json_object(&mut self) -> Result<Value, String> {
        self.chars.next();
        let mut members = Vec::new();
        self.skip_space();
        if let Some(&(_, '}')) = self.chars.peek() {
            self.chars.next();
            return Ok(Value::Object(members));
        }
        loop {
            self.skip_space();
            let key = match self.chars.peek() {
                Some(&(_, '"')) => match self.string()? {
                    Value::Str(key) => key,
                    _ => unreachable!("string() returns strings"),
                },
                Some(&(i, _)) => return Err(format!("expected a key at byte {i}")),
                None => return Err(ended()),
            };
            self.skip_space();
            match self.chars.next() {
                Some((_, ':')) => {}
                Some((i, _)) => return Err(format!("expected : at byte {i}")),
                None => return Err(ended()),
            }
            members.push((key, self.json()?));
            self.skip_space();
            match self.chars.next() {
                Some((_, ',')) => {}
                Some((_, '}')) => return Ok(Value::Object(members)),
                Some((i, _)) => return Err(format!("expected , or }} at byte {i}")),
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
}
