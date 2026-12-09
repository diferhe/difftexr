//! Rewrites line numbers in texpresso's `out` and `log` streams so that they
//! point at the user's files instead of the marked-up text.
//!
//! texpresso streams TeX's terminal output (`out`) and log file (`log`) to the
//! editor with `append` and `truncate`, or line by line with `append-lines` and
//! `truncate-lines` when started with `-lines`. Rewriting a line number can
//! change the byte length of a line, while later `truncate` messages still give
//! byte offsets in texpresso's raw text. [`ByteStream`] keeps the raw and
//! translated end offsets of each completed line, together with the
//! file-tracking state at that point, and updates the trailing text against the
//! bytes that were already sent to the editor.
//!
//! A `file:line:` message names its file directly. Messages without a file name
//! on the same line, such as `l.42`, `on input line 42` and TeX's box warnings,
//! need to know which file TeX was reading:
//!
//! * For `l.42`, the file named by the preceding `file:line:` error line is
//!   used first. If that error named an untracked file such as a `.sty`
//!   package, `l.42` is left alone even when a tracked `.tex` file included the
//!   package.
//! * Otherwise, the file comes from TeX's `(file ...)` open and close markers
//!   in the stream. Parentheses inside echoed error context lines and inside
//!   ordinary remarks such as `(Font)` are kept separate from file markers so
//!   that they do not close an open file.
//! * If neither rule identifies a tracked file, the number is left as it is.
//!
//! This tracking has three limits. TeX does not escape parentheses in its log,
//! so unbalanced parentheses printed by `\typeout` or `\message` can make the
//! `(file ...)` nesting wrong. A file path that TeX wraps across a 79-column
//! line break is not recognised as a single path. Finally, if an environment is
//! opened in one file and reported as unclosed in another file, its `on input
//! line` number is mapped using the file where TeX reports the error.

use std::path::{Path, PathBuf};

use super::Message;
use super::wire::{Format, Value};

/// Looks up tracked files and their line mappings in [`super::Session`].
pub(super) trait Lookup {
    /// If `name` refers to a file that the proxy tracks, returns its key in
    /// the session's file table.
    fn tracked_source(&self, name: &str) -> Option<PathBuf>;

    /// Maps a 1-based line of the marked-up text of `source` to the 1-based
    /// line of the user's current text.
    fn real_line(&self, source: &Path, marked: usize) -> Option<usize>;
}

/// The two output streams that texpresso sends to the editor.
#[derive(Debug, Default)]
pub(super) struct Streams {
    out: OutputStream,
    log: OutputStream,
}

#[derive(Debug, Default)]
struct OutputStream {
    bytes: ByteStream,
    lines: LineStream,
}

/// One of texpresso's two stream names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Out,
    Log,
}

impl Channel {
    fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Symbol(name) | Value::Str(name) => match name.as_str() {
                "out" => Some(Self::Out),
                "log" => Some(Self::Log),
                _ => None,
            },
            _ => None,
        }
    }

    fn to_value(self, format: Format) -> Value {
        let name = match self {
            Self::Out => "out",
            Self::Log => "log",
        };
        match format {
            Format::Sexp => Value::Symbol(name.to_owned()),
            Format::Json => Value::Str(name.to_owned()),
        }
    }
}

impl Streams {
    /// Translates an `append`, `truncate`, `append-lines` or `truncate-lines`
    /// message from texpresso. Malformed messages are passed on unchanged.
    pub(super) fn handle(
        &mut self,
        message: Value,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        let args = message.args();
        let Some(channel) = args.first().and_then(Channel::from_value) else {
            return vec![Message::ToEditor(message)];
        };
        let stream = match channel {
            Channel::Out => &mut self.out,
            Channel::Log => &mut self.log,
        };
        match (message.verb(), args) {
            (Some("append"), [_, Value::Str(text)]) => {
                if text.is_empty() {
                    vec![Message::ToEditor(message)]
                } else {
                    stream.bytes.append(text, channel, format, lookup)
                }
            }
            (Some("truncate"), [_, size]) => match size.as_int() {
                Some(size) => stream.bytes.truncate(size, channel, format, lookup),
                None => vec![Message::ToEditor(message)],
            },
            (Some("append-lines"), [_, rest @ ..])
                if rest.iter().all(|item| item.as_str().is_some()) =>
            {
                stream.lines.append_lines(rest, channel, format, lookup)
            }
            (Some("truncate-lines"), [_, count]) => match count.as_int() {
                Some(count) => {
                    stream.lines.truncate_lines(count);
                    vec![Message::ToEditor(message)]
                }
                None => vec![Message::ToEditor(message)],
            },
            _ => vec![Message::ToEditor(message)],
        }
    }
}

/// Tracks one stream in byte mode (`append` and `truncate`).
#[derive(Debug, Default)]
struct ByteStream {
    /// Raw bytes received from texpresso.
    raw: Vec<u8>,
    /// Translated text currently held by the editor.
    sent: String,
    /// Completed lines (ending in `\n`) in `raw`.
    done: Vec<DoneLine>,
}

#[derive(Debug, Clone)]
struct DoneLine {
    /// Byte offset in `raw` right after this line's `\n`.
    raw_end: usize,
    /// Byte offset in `sent` right after this line's translated `\n`.
    sent_end: usize,
    /// File-tracking state after reading this line.
    state: StreamState,
}

impl ByteStream {
    fn append(
        &mut self,
        chunk: &str,
        channel: Channel,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        self.raw.extend_from_slice(chunk.as_bytes());
        self.sync(false, channel, format, lookup)
    }

    fn truncate(
        &mut self,
        size: i64,
        channel: Channel,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        let target = usize::try_from(size.max(0))
            .unwrap_or(usize::MAX)
            .min(self.raw.len());
        self.raw.truncate(target);
        let keep = self.done.partition_point(|line| line.raw_end <= target);
        self.done.truncate(keep);
        self.sync(true, channel, format, lookup)
    }

    /// Translates any text in `raw` after the last completed line and emits
    /// the `truncate` and `append` messages needed to bring `sent` in line
    /// with the result.
    fn sync(
        &mut self,
        force_truncate: bool,
        channel: Channel,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        let mut raw_pos = self.done.last().map_or(0, |line| line.raw_end);
        let base_sent = self.done.last().map_or(0, |line| line.sent_end);
        let mut state = self
            .done
            .last()
            .map_or_else(StreamState::default, |line| line.state.clone());

        let mut new_tail = String::new();
        while let Some(rel_nl) = self.raw[raw_pos..].iter().position(|&b| b == b'\n') {
            let raw_end = raw_pos + rel_nl + 1;
            let line = decode_raw(&self.raw[raw_pos..raw_end], true);
            let translated = rewrite_line(&line, true, &mut state, lookup);
            new_tail.push_str(&translated);
            self.done.push(DoneLine {
                raw_end,
                sent_end: base_sent + new_tail.len(),
                state: state.clone(),
            });
            raw_pos = raw_end;
        }
        if raw_pos < self.raw.len() {
            let line = decode_raw(&self.raw[raw_pos..], false);
            let mut preview_state = state;
            let translated = rewrite_line(&line, false, &mut preview_state, lookup);
            new_tail.push_str(&translated);
        }

        let old_tail = &self.sent[base_sent..];
        let local_common = common_utf8_prefix(old_tail, &new_tail);
        let common = base_sent + local_common;

        let mut messages = Vec::new();
        if force_truncate || common < self.sent.len() {
            messages.push(Message::ToEditor(Value::message(
                "truncate",
                vec![channel.to_value(format), Value::Int(common as i64)],
                format,
            )));
            self.sent.truncate(common);
        }
        if local_common < new_tail.len() {
            let added = &new_tail[local_common..];
            messages.push(Message::ToEditor(Value::message(
                "append",
                vec![channel.to_value(format), Value::Str(added.to_owned())],
                format,
            )));
            self.sent.push_str(added);
        }
        messages
    }
}

/// Tracks one stream in line mode (`append-lines` and `truncate-lines`).
#[derive(Debug, Default)]
struct LineStream {
    /// File-tracking state after each line currently in the stream.
    states: Vec<StreamState>,
}

impl LineStream {
    fn append_lines(
        &mut self,
        lines: &[Value],
        channel: Channel,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        let mut state = self.states.last().cloned().unwrap_or_default();
        let mut args = Vec::with_capacity(lines.len() + 1);
        args.push(channel.to_value(format));
        for item in lines {
            let line = item.as_str().expect("checked by caller");
            let translated = rewrite_line(line, true, &mut state, lookup);
            self.states.push(state.clone());
            args.push(Value::Str(translated));
        }
        vec![Message::ToEditor(Value::message(
            "append-lines",
            args,
            format,
        ))]
    }

    fn truncate_lines(&mut self, count: i64) {
        let keep = usize::try_from(count.max(0))
            .unwrap_or(usize::MAX)
            .min(self.states.len());
        self.states.truncate(keep);
    }
}

/// Decodes `bytes` as UTF-8. An incomplete multi-byte character at the end of
/// a partial line is left out rather than turned into a replacement character.
fn decode_raw(bytes: &[u8], ended: bool) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(error) if !ended && error.error_len().is_none() => std::borrow::Cow::Borrowed(
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
        ),
        Err(_) => String::from_utf8_lossy(bytes),
    }
}

/// Returns the length in bytes of the longest common prefix of `a` and `b`
/// that ends on a character boundary in both strings.
fn common_utf8_prefix(a: &str, b: &str) -> usize {
    let mut len = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(len) || !b.is_char_boundary(len) {
        len -= 1;
    }
    len
}

/// Which file TeX is reading at the current point in an output stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StreamState {
    /// Open parentheses in the stream, outermost first.
    stack: Vec<Paren>,
    /// The file from an error header (`file:line:` or `! `) whose `l.<n>`
    /// line has not arrived yet. `Some(None)` means the error came from a
    /// file that the proxy does not track.
    pending_error: Option<Option<PathBuf>>,
    /// Whether the next line is echoed TeX source from an error display.
    echo: Echo,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Echo {
    #[default]
    None,
    /// The next line is the echoed text after `Runaway argument?`.
    RunawayBody,
    /// The next line, if blank or indented like TeX's `show_context` output,
    /// is the second half of an echoed context line such as `l.42 ...`.
    Continuation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Paren {
    /// TeX opened a file: `Some(source)` if tracked, `None` if untracked.
    File(Option<PathBuf>),
    /// A parenthesis in normal log text, such as `(Font)`.
    Other,
}

impl StreamState {
    /// Returns the innermost open file if it is tracked by the proxy.
    fn stack_file(&self) -> Option<&Path> {
        let file = self.stack.iter().rev().find_map(|entry| match entry {
            Paren::File(file) => Some(file.as_deref()),
            Paren::Other => None,
        });
        file.flatten()
    }

    fn open_paren(&mut self, paren: Paren) {
        if matches!(paren, Paren::File(_)) {
            self.pending_error = None;
        }
        self.stack.push(paren);
    }
}

/// Rewrites any line numbers on `line` that refer to tracked files and
/// advances `state`. `complete` is false only for a trailing line in byte
/// mode that has not seen its `\n` yet.
fn rewrite_line(
    line: &str,
    complete: bool,
    state: &mut StreamState,
    lookup: &impl Lookup,
) -> String {
    let (body, ending) = split_line_ending(line);
    let ended = complete || !ending.is_empty();

    match state.echo {
        Echo::RunawayBody => {
            state.echo = Echo::None;
            return line.to_owned();
        }
        Echo::Continuation => {
            state.echo = Echo::None;
            // TeX indents the second half of a context line by at least the
            // width of its prefix, such as `l.1 ` or `<*> ` (four spaces).
            if body.is_empty() || body.starts_with("   ") {
                return line.to_owned();
            }
        }
        Echo::None => {}
    }

    if body == "Runaway argument?" && ended {
        state.echo = Echo::RunawayBody;
        return line.to_owned();
    }

    if let Some(after_prefix) = body.strip_prefix("l.") {
        let digits_len = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 {
            let digits_end = 2 + digits_len;
            if digits_end == body.len() && !ended {
                return line.to_owned();
            }
            if digits_end == body.len() || matches!(body.as_bytes()[digits_end], b' ' | b'\t') {
                let target = match state.pending_error.take() {
                    Some(file) => file,
                    None => state.stack_file().map(Path::to_owned),
                };
                state.echo = Echo::Continuation;
                if let Some(source) = target
                    && let Ok(marked) = body[2..digits_end].parse::<usize>()
                    && let Some(real) = lookup.real_line(&source, marked)
                {
                    return format!("l.{real}{}{ending}", &body[digits_end..]);
                }
                return line.to_owned();
            }
        }
    }

    if is_context_tag_line(body)
        || (state.pending_error.is_some() && (body.contains("->") || body.trim() == "..."))
    {
        if body.starts_with("<*>") {
            state.pending_error = None;
        }
        state.echo = Echo::Continuation;
        return line.to_owned();
    }

    if let Some(rewritten) = try_file_line(body, ended, state, lookup) {
        return format!("{rewritten}{ending}");
    }

    if body == "!" || body.starts_with("! ") {
        let active = state.stack_file().map(Path::to_owned);
        state.pending_error = Some(active.clone());
        let rewritten = match active {
            Some(source) => rewrite_inline_phrases(body, ended, &source, lookup),
            None => body.to_owned(),
        };
        return format!("{rewritten}{ending}");
    }

    let rewritten = scan_and_rewrite_normal_line(body, ended, state, lookup);
    format!("{rewritten}{ending}")
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// Returns true if `body` starts with one of the token-list labels that TeX's
/// `show_context` prints while unwinding the input stack.
fn is_context_tag_line(body: &str) -> bool {
    const TAGS: &[&str] = &[
        "<*>",
        "<argument>",
        "<recently read>",
        "<to be read again>",
        "<inserted text>",
        "<output>",
        "<everypar>",
        "<everymath>",
        "<everydisplay>",
        "<everyhbox>",
        "<everyvbox>",
        "<everyjob>",
        "<everycr>",
        "<mark>",
        "<write>",
        "<read>",
    ];
    TAGS.iter().any(|tag| {
        body.strip_prefix(tag)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    })
}

/// Checks whether `body` is a `file:line:` error line at column 0. If so,
/// updates `state.pending_error` and rewrites the line when `file` is tracked.
fn try_file_line(
    body: &str,
    ended: bool,
    state: &mut StreamState,
    lookup: &impl Lookup,
) -> Option<String> {
    let bytes = body.as_bytes();
    let first = *bytes.first()?;
    if first.is_ascii_whitespace() || matches!(first, b'!' | b'(') {
        return None;
    }
    let mut search = 0;
    while let Some(rel) = body[search..].find(':') {
        let colon1 = search + rel;
        search = colon1 + 1;
        if colon1 == 0 {
            continue;
        }
        let after1 = colon1 + 1;
        let digits_len = bytes[after1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            continue;
        }
        let colon2 = after1 + digits_len;
        if bytes.get(colon2) != Some(&b':') {
            continue;
        }
        let raw_file = &body[..colon1];
        let (clean_file, quoted) =
            match raw_file.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                Some(inner) => (inner, true),
                None => (raw_file, false),
            };
        let after_colons = &bytes[colon2 + 1..];
        if !after_file_line_colons(after_colons, ended) {
            continue;
        }
        if let Some(source) = lookup.tracked_source(clean_file) {
            state.pending_error = Some(Some(source.clone()));
            let number = &body[after1..colon2];
            let mapped = number
                .parse::<usize>()
                .ok()
                .and_then(|marked| lookup.real_line(&source, marked));
            let rest = rewrite_inline_phrases(&body[colon2 + 1..], ended, &source, lookup);
            return Some(match mapped {
                Some(real) => format!("{raw_file}:{real}:{rest}"),
                None => format!("{raw_file}:{number}:{rest}"),
            });
        }
        if looks_like_untracked_error_file(clean_file, quoted) {
            state.pending_error = Some(None);
            return Some(body.to_owned());
        }
    }
    None
}

/// Returns true if `rest` (the bytes after `file:line:`) has the separator
/// that follows a `file:line:` or `file:line:column:` prefix.
fn after_file_line_colons(rest: &[u8], allow_end: bool) -> bool {
    if rest.starts_with(b" ") || (rest.is_empty() && allow_end) {
        return true;
    }
    let col_digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    col_digits > 0
        && rest.get(col_digits) == Some(&b':')
        && (rest[col_digits + 1..].starts_with(b" ") || (rest.len() == col_digits + 1 && allow_end))
}

/// Scans a normal output line from left to right, updating open and closed
/// parentheses in `state` and rewriting inline line-number phrases where a
/// tracked file is open.
fn scan_and_rewrite_normal_line(
    body: &str,
    ended: bool,
    state: &mut StreamState,
    lookup: &impl Lookup,
) -> String {
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => {
                let can_open_file = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b')' | b']');
                if can_open_file {
                    if bytes.get(i + 1) == Some(&b'"') {
                        if let Some(end_quote) = body[i + 2..].find('"') {
                            let name = &body[i + 2..i + 2 + end_quote];
                            let paren = classify_paren_file(name, lookup);
                            let is_file = matches!(paren, Paren::File(_));
                            state.open_paren(paren);
                            if is_file {
                                i = i + 2 + end_quote + 1;
                                continue;
                            }
                        }
                    } else {
                        let name_end = i
                            + 1
                            + bytes[i + 1..]
                                .iter()
                                .take_while(|&&b| !matches!(b, b' ' | b'\t' | b'(' | b')'))
                                .count();
                        let name = &body[i + 1..name_end];
                        let paren = classify_paren_file(name, lookup);
                        if matches!(paren, Paren::File(_)) {
                            state.open_paren(paren);
                            i = name_end;
                            continue;
                        }
                    }
                }
                state.stack.push(Paren::Other);
                i += 1;
            }
            b')' => {
                if let Some(Paren::File(_)) = state.stack.pop() {
                    state.pending_error = None;
                }
                i += 1;
            }
            _ => {
                let at_word_start =
                    i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(';
                if at_word_start
                    && let Some((consumed, replacement)) =
                        match_inline_phrase(&body[i..], ended, state.stack_file(), lookup)
                {
                    if let Some(rep) = replacement {
                        out.push_str(&body[copied..i]);
                        out.push_str(&rep);
                        copied = i + consumed;
                    }
                    i += consumed;
                    continue;
                }
                i += 1;
            }
        }
    }
    if copied == 0 {
        body.to_owned()
    } else {
        out.push_str(&body[copied..]);
        out
    }
}

/// Rewrites inline line-number phrases in `text` using `source`, without
/// changing the file stack.
fn rewrite_inline_phrases(text: &str, ended: bool, source: &Path, lookup: &impl Lookup) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        let at_word_start = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(';
        if at_word_start
            && let Some((consumed, replacement)) =
                match_inline_phrase(&text[i..], ended, Some(source), lookup)
        {
            if let Some(rep) = replacement {
                out.push_str(&text[copied..i]);
                out.push_str(&rep);
                copied = i + consumed;
            }
            i += consumed;
            continue;
        }
        i += 1;
    }
    if copied == 0 {
        text.to_owned()
    } else {
        out.push_str(&text[copied..]);
        out
    }
}

const SINGLE_LINE_PREFIXES: &[&str] = &[
    "on input line ",
    "input line ",
    "detected at line ",
    "on line ",
];

const LINE_RANGE_PREFIXES: &[&str] = &[
    "on input lines ",
    "input lines ",
    "in paragraph at lines ",
    "in alignment at lines ",
];

/// Matches an inline line-number phrase at the start of `rest`. Returns how
/// many bytes of `rest` were matched (ending right after the digits) and, if
/// `active_file` is `Some` and a number changed, the rewritten text.
fn match_inline_phrase(
    rest: &str,
    ended: bool,
    active_file: Option<&Path>,
    lookup: &impl Lookup,
) -> Option<(usize, Option<String>)> {
    for &prefix in LINE_RANGE_PREFIXES {
        if let Some(after_prefix) = rest.strip_prefix(prefix) {
            let d1 = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if d1 == 0 || (d1 == after_prefix.len() && !ended) {
                return None;
            }
            let n1 = &after_prefix[..d1];
            let tail1 = &after_prefix[d1..];
            let sep = if tail1.starts_with("--") {
                Some("--")
            } else if tail1.starts_with('-') {
                if tail1.len() == 1 && !ended {
                    return None;
                }
                Some("-")
            } else {
                None
            };
            if let Some(sep) = sep {
                let tail2 = &tail1[sep.len()..];
                let d2 = tail2.bytes().take_while(u8::is_ascii_digit).count();
                if d2 == 0 {
                    return None;
                }
                if d2 == tail2.len() && !ended {
                    return None;
                }
                if !valid_number_end(&tail2[d2..]) {
                    return None;
                }
                let n2 = &tail2[..d2];
                let consumed = prefix.len() + d1 + sep.len() + d2;
                let replacement = active_file.and_then(|source| {
                    let r1 = n1
                        .parse::<usize>()
                        .ok()
                        .and_then(|marked| lookup.real_line(source, marked));
                    let r2 = n2
                        .parse::<usize>()
                        .ok()
                        .and_then(|marked| lookup.real_line(source, marked));
                    (r1.is_some() || r2.is_some()).then(|| {
                        let s1 = r1.map_or_else(|| n1.to_owned(), |n| n.to_string());
                        let s2 = r2.map_or_else(|| n2.to_owned(), |n| n.to_string());
                        format!("{prefix}{s1}{sep}{s2}")
                    })
                });
                return Some((consumed, replacement));
            }
            if !valid_number_end(tail1) {
                return None;
            }
            let consumed = prefix.len() + d1;
            let replacement = active_file
                .and_then(|source| {
                    n1.parse::<usize>()
                        .ok()
                        .and_then(|marked| lookup.real_line(source, marked))
                })
                .map(|real| format!("{prefix}{real}"));
            return Some((consumed, replacement));
        }
    }

    for &prefix in SINGLE_LINE_PREFIXES {
        if let Some(after_prefix) = rest.strip_prefix(prefix) {
            let d1 = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if d1 == 0 || (d1 == after_prefix.len() && !ended) {
                return None;
            }
            let tail1 = &after_prefix[d1..];
            if !valid_number_end(tail1) {
                return None;
            }
            let n1 = &after_prefix[..d1];
            let consumed = prefix.len() + d1;
            let replacement = active_file
                .and_then(|source| {
                    n1.parse::<usize>()
                        .ok()
                        .and_then(|marked| lookup.real_line(source, marked))
                })
                .map(|real| format!("{prefix}{real}"));
            return Some((consumed, replacement));
        }
    }

    None
}

/// Returns true if `tail` can follow a line number without making it part of
/// another token such as `42pt` or `42.5`.
fn valid_number_end(tail: &str) -> bool {
    match tail.as_bytes() {
        [] => true,
        [b'.', next, ..] if next.is_ascii_digit() => false,
        [first, ..] => !first.is_ascii_alphanumeric() && *first != b'_',
    }
}

fn classify_paren_file(name: &str, lookup: &impl Lookup) -> Paren {
    if name.is_empty() {
        return Paren::Other;
    }
    if let Some(source) = lookup.tracked_source(name) {
        return Paren::File(Some(source));
    }
    if looks_like_tex_file(name) {
        Paren::File(None)
    } else {
        Paren::Other
    }
}

fn looks_like_untracked_error_file(name: &str, quoted: bool) -> bool {
    if !quoted && (name.contains(": ") || name.contains(['`', '\''])) {
        return false;
    }
    looks_like_tex_file(name)
}

/// Returns true if `name` has the shape of a file path that TeX reads, such
/// as `/nix/store/.../article.cls`, `./main.aux` or `hyperref.sty`, rather
/// than a word or dimension inside parentheses such as `Font` or `12.34pt`.
fn looks_like_tex_file(name: &str) -> bool {
    if name.is_empty() || name.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    if name.starts_with('/')
        || name.starts_with("./")
        || name.starts_with("../")
        || name.starts_with('\\')
        || name.starts_with(".\\")
        || name.starts_with("..\\")
        || is_windows_drive_path(name)
    {
        return true;
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && (2..=8).contains(&ext.len())
        && ext.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_windows_drive_path(name: &str) -> bool {
    matches!(
        name.as_bytes(),
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()
    )
}
