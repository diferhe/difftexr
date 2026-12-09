//! Rewrites line numbers in texpresso's `out` and `log` streams so that they
//! point at the user's files instead of the marked-up text.
//!
//! texpresso streams TeX's terminal output (`out`) and log file (`log`) to the
//! editor with `append` and `truncate`, or line by line with `append-lines` and
//! `truncate-lines` when started with `-lines`. Rewriting a line number can
//! change the byte length of a line, while later `truncate` messages still give
//! byte offsets in texpresso's raw bytes. [`ByteStream`] keeps the raw and
//! translated end offsets of each completed line, together with the
//! file-tracking state at that point. Bytes of an unfinished last line are sent
//! raw as they arrive (holding back an incomplete trailing UTF-8 character in
//! JSON mode) so that each `append` does work proportional to the new bytes.
//! Once `\n` arrives, the completed line is rewritten once and reconciled
//! against the trailing bytes that were already sent to the editor.
//!
//! A `file:line:` message names its file directly. Messages without a file name
//! on the same line, such as `l.42`, `on input line 42` and TeX's box warnings,
//! need to know which file TeX was reading:
//!
//! * While an error is open (between a `file:line:` or `! ` header and its
//!   `l.42` line), continuation lines and `l.42` use that error's file. If the
//!   error named an untracked file such as a `.sty` package, those lines are
//!   left alone even when a tracked `.tex` file included the package.
//! * Otherwise, the file comes from TeX's `(file ...)` open and close markers
//!   in the stream. Parentheses inside echoed error context lines and inside
//!   ordinary remarks such as `(Font)` or `("hello")` are kept separate from
//!   file markers so that they do not close an open file.
//! * If neither rule identifies a tracked file, the number is left as it is.
//!
//! This tracking has three limits. TeX does not escape parentheses in its log,
//! so unbalanced parentheses printed by `\typeout` or `\message` can make the
//! `(file ...)` nesting wrong. A file path that TeX wraps across a 79-column
//! line break is not recognised as a single path. Finally, if an environment is
//! opened in one file and reported as unclosed in another file, its `on input
//! line` number is mapped using the file where TeX reports the error.

use std::fmt::Write as _;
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
            (Some("append"), [_, data]) => match data.as_bytes() {
                Some([]) => vec![Message::ToEditor(message)],
                Some(bytes) => stream.bytes.append(bytes, channel, format, lookup),
                None => vec![Message::ToEditor(message)],
            },
            (Some("truncate"), [_, size]) => match size.as_int() {
                Some(size) => stream.bytes.truncate(size, channel, format, lookup),
                None => vec![Message::ToEditor(message)],
            },
            (Some("append-lines"), [_, rest @ ..])
                if rest.iter().all(|item| item.as_bytes().is_some()) =>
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
    /// How many bytes of `raw` are currently represented in `sent`. In JSON
    /// mode this trails `raw.len()` by 1 to 3 bytes when `raw` ends in an
    /// incomplete UTF-8 character.
    sent_raw_end: usize,
    /// Bytes currently held by the editor, in the wire encoding of the session
    /// format.
    sent: Vec<u8>,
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
        chunk: &[u8],
        channel: Channel,
        format: Format,
        lookup: &impl Lookup,
    ) -> Vec<Message> {
        self.raw.extend_from_slice(chunk);

        // An unfinished line is sent raw until its `\n` arrives, so an append
        // without `\n` only checks whether new complete bytes are ready after
        // `self.sent_raw_end`.
        if !chunk.contains(&b'\n') {
            let raw_pos = self.done.last().map_or(0, |line| line.raw_end);
            let ready_end = self.raw.len() - trailing_holdback(&self.raw[raw_pos..], format);
            if ready_end <= self.sent_raw_end {
                return Vec::new();
            }
            let added =
                wire_bytes_for_format(self.raw[self.sent_raw_end..ready_end].to_vec(), format);
            self.sent_raw_end = ready_end;
            self.sent.extend_from_slice(&added);
            return vec![Message::ToEditor(Value::message(
                "append",
                vec![channel.to_value(format), Value::from_bytes(added)],
                format,
            ))];
        }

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

    /// Rewrites newly completed lines in `raw`, appends any ready raw bytes of
    /// a new unfinished line, and emits the `truncate` and `append` messages
    /// needed to bring `sent` in line with the result.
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

        let mut new_tail = Vec::new();
        while let Some(rel_nl) = self.raw[raw_pos..].iter().position(|&b| b == b'\n') {
            let raw_end = raw_pos + rel_nl + 1;
            let translated = rewrite_line(&self.raw[raw_pos..raw_end], &mut state, lookup);
            let encoded = wire_bytes_for_format(translated, format);
            new_tail.extend_from_slice(&encoded);
            self.done.push(DoneLine {
                raw_end,
                sent_end: base_sent + new_tail.len(),
                state: state.clone(),
            });
            raw_pos = raw_end;
        }
        let ready_end = if raw_pos < self.raw.len() {
            let unfinished = &self.raw[raw_pos..];
            let ready = unfinished.len() - trailing_holdback(unfinished, format);
            let encoded = wire_bytes_for_format(unfinished[..ready].to_vec(), format);
            new_tail.extend_from_slice(&encoded);
            raw_pos + ready
        } else {
            raw_pos
        };
        self.sent_raw_end = ready_end;

        let old_tail = &self.sent[base_sent..];
        let local_common = common_byte_prefix(old_tail, &new_tail, format);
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
            let added = new_tail[local_common..].to_vec();
            self.sent.extend_from_slice(&added);
            messages.push(Message::ToEditor(Value::message(
                "append",
                vec![channel.to_value(format), Value::from_bytes(added)],
                format,
            )));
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
            let line = item.as_bytes().expect("checked by caller");
            let translated = rewrite_line(line, &mut state, lookup);
            let encoded = wire_bytes_for_format(translated, format);
            self.states.push(state.clone());
            args.push(Value::from_bytes(encoded));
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

/// Returns the exact bytes that the editor receives when `bytes` are sent in
/// `format`. S-expressions carry raw non-UTF-8 bytes through octal escapes,
/// whereas JSON strings replace invalid UTF-8 sequences with U+FFFD (three
/// bytes).
fn wire_bytes_for_format(bytes: Vec<u8>, format: Format) -> Vec<u8> {
    match format {
        Format::Sexp => bytes,
        Format::Json => match String::from_utf8(bytes) {
            Ok(text) => text.into_bytes(),
            Err(error) => String::from_utf8_lossy(error.as_bytes())
                .into_owned()
                .into_bytes(),
        },
    }
}

/// Returns how many bytes (0 to 3) at the end of `bytes` must wait for more
/// input before being sent. S-expressions carry raw bytes directly, whereas
/// JSON strings cannot represent half of a multi-byte UTF-8 character.
fn trailing_holdback(bytes: &[u8], format: Format) -> usize {
    match format {
        Format::Sexp => 0,
        Format::Json => trailing_incomplete_utf8(bytes),
    }
}

/// Returns how many bytes (0 to 3) at the end of `bytes` form an incomplete
/// UTF-8 character that a following `append` could still complete.
fn trailing_incomplete_utf8(bytes: &[u8]) -> usize {
    let tail_start = bytes.len().saturating_sub(3);
    for i in (tail_start..bytes.len()).rev() {
        if (bytes[i] & 0xC0) != 0x80 {
            return match std::str::from_utf8(&bytes[i..]) {
                Err(error) if error.error_len().is_none() => bytes.len() - i,
                _ => 0,
            };
        }
    }
    0
}

/// Returns the length in bytes of the longest common prefix of `a` and `b`,
/// without cutting inside a multi-byte UTF-8 character in JSON mode.
fn common_byte_prefix(a: &[u8], b: &[u8], format: Format) -> usize {
    let len = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let split = trailing_holdback(&a[..len], format).max(trailing_holdback(&b[..len], format));
    len - split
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
    /// A parenthesis in normal log text, such as `(Font)` or `("hello")`.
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

    /// Returns the tracked file that applies to inline phrases on the current
    /// line: the open error's file if an error has not reached its `l.<n>`
    /// line yet, and the innermost open file on the stack otherwise.
    fn active_file(&self) -> Option<&Path> {
        match &self.pending_error {
            Some(file) => file.as_deref(),
            None => self.stack_file(),
        }
    }

    fn open_paren(&mut self, paren: Paren) {
        if matches!(paren, Paren::File(_)) {
            self.pending_error = None;
        }
        self.stack.push(paren);
    }
}

/// Rewrites any line numbers on a completed `line` that refer to tracked files
/// and advances `state`. Non-ASCII bytes are copied unchanged so raw byte
/// lengths stay faithful even when `line` is not UTF-8.
fn rewrite_line(line: &[u8], state: &mut StreamState, lookup: &impl Lookup) -> Vec<u8> {
    let (body, ending) = split_line_ending(line);

    match state.echo {
        Echo::RunawayBody => {
            state.echo = Echo::None;
            return line.to_vec();
        }
        Echo::Continuation => {
            state.echo = Echo::None;
            // TeX indents the second half of a context line by at least the
            // width of its prefix, such as `l.1 ` or `<*> ` (four spaces).
            if body.is_empty() || body.starts_with(b"   ") {
                return line.to_vec();
            }
        }
        Echo::None => {}
    }

    if body == b"Runaway argument?" {
        state.echo = Echo::RunawayBody;
        return line.to_vec();
    }

    if let Some(after_prefix) = body.strip_prefix(b"l.") {
        let digits_len = after_prefix
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len > 0 {
            let digits_end = 2 + digits_len;
            if digits_end == body.len() || matches!(body[digits_end], b' ' | b'\t') {
                let target = match state.pending_error.take() {
                    Some(file) => file,
                    None => state.stack_file().map(Path::to_owned),
                };
                state.echo = Echo::Continuation;
                if let Some(source) = target
                    && let Some(marked) = parse_usize(&body[2..digits_end])
                    && let Some(real) = lookup.real_line(&source, marked)
                {
                    let mut out = Vec::with_capacity(line.len());
                    write_ascii_decimal(&mut out, b"l.", real);
                    out.extend_from_slice(&body[digits_end..]);
                    out.extend_from_slice(ending);
                    return out;
                }
                return line.to_vec();
            }
        }
    }

    if is_context_tag_line(body)
        || (state.pending_error.is_some()
            && (contains_subslice(body, b"->") || body.trim_ascii() == b"..."))
    {
        if body.starts_with(b"<*>") {
            state.pending_error = None;
        }
        state.echo = Echo::Continuation;
        return line.to_vec();
    }

    if let Some(mut rewritten) = try_file_line(body, state, lookup) {
        rewritten.extend_from_slice(ending);
        return rewritten;
    }

    if body == b"!" || body.starts_with(b"! ") {
        let active = state.stack_file().map(Path::to_owned);
        state.pending_error = Some(active.clone());
        let mut rewritten = match active {
            Some(source) => rewrite_inline_phrases(body, &source, lookup),
            None => body.to_vec(),
        };
        rewritten.extend_from_slice(ending);
        return rewritten;
    }

    if starts_non_error_diagnostic(body) {
        state.pending_error = None;
    }

    let mut rewritten = scan_and_rewrite_normal_line(body, state, lookup);
    rewritten.extend_from_slice(ending);
    rewritten
}

fn split_line_ending(line: &[u8]) -> (&[u8], &[u8]) {
    if let Some(body) = line.strip_suffix(b"\r\n") {
        (body, b"\r\n")
    } else if let Some(body) = line.strip_suffix(b"\n") {
        (body, b"\n")
    } else {
        (line, b"")
    }
}

/// Returns true if `body` begins a standalone warning, info or box message,
/// which cannot be a continuation line of an earlier TeX error.
fn starts_non_error_diagnostic(body: &[u8]) -> bool {
    const HEADERS: &[&[u8]] = &[
        b"LaTeX Warning:",
        b"LaTeX Font Warning:",
        b"LaTeX Info:",
        b"LaTeX Font Info:",
        b"Overfull \\",
        b"Underfull \\",
        b"Loose \\",
        b"Tight \\",
    ];
    if HEADERS.iter().any(|header| body.starts_with(header)) {
        return true;
    }
    (body.starts_with(b"Package ") || body.starts_with(b"Class "))
        && (contains_subslice(body, b" Warning:") || contains_subslice(body, b" Info:"))
}

/// Returns true if `body` starts with one of the token-list labels that TeX's
/// `show_context` prints while unwinding the input stack.
fn is_context_tag_line(body: &[u8]) -> bool {
    const TAGS: &[&[u8]] = &[
        b"<*>",
        b"<argument>",
        b"<recently read>",
        b"<to be read again>",
        b"<inserted text>",
        b"<output>",
        b"<everypar>",
        b"<everymath>",
        b"<everydisplay>",
        b"<everyhbox>",
        b"<everyvbox>",
        b"<everyjob>",
        b"<everycr>",
        b"<mark>",
        b"<write>",
        b"<read>",
    ];
    TAGS.iter().any(|tag| {
        body.strip_prefix(*tag)
            .is_some_and(|rest| rest.is_empty() || matches!(rest[0], b' ' | b'\t'))
    })
}

/// Checks whether `body` is a `file:line:` error line at column 0. If so,
/// updates `state.pending_error` and rewrites the line when `file` is tracked.
fn try_file_line(body: &[u8], state: &mut StreamState, lookup: &impl Lookup) -> Option<Vec<u8>> {
    let first = *body.first()?;
    if first.is_ascii_whitespace() || matches!(first, b'!' | b'(') {
        return None;
    }
    let mut search = 0;
    while let Some(rel) = body[search..].iter().position(|&b| b == b':') {
        let colon1 = search + rel;
        search = colon1 + 1;
        if colon1 == 0 {
            continue;
        }
        let after1 = colon1 + 1;
        let digits_len = body[after1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            continue;
        }
        let colon2 = after1 + digits_len;
        if body.get(colon2) != Some(&b':') {
            continue;
        }
        let after_colons = &body[colon2 + 1..];
        if !after_file_line_colons(after_colons) {
            continue;
        }
        let raw_file = &body[..colon1];
        let (clean_file, quoted) = match raw_file
            .strip_prefix(b"\"")
            .and_then(|s| s.strip_suffix(b"\""))
        {
            Some(inner) => (inner, true),
            None => (raw_file, false),
        };
        if let Ok(clean_str) = std::str::from_utf8(clean_file)
            && let Some(source) = lookup.tracked_source(clean_str)
        {
            state.pending_error = Some(Some(source.clone()));
            let number = &body[after1..colon2];
            let mapped = parse_usize(number).and_then(|marked| lookup.real_line(&source, marked));
            let rest = rewrite_inline_phrases(after_colons, &source, lookup);
            let mut out = Vec::with_capacity(body.len());
            out.extend_from_slice(raw_file);
            out.push(b':');
            match mapped {
                Some(real) => write_ascii_decimal(&mut out, b"", real),
                None => out.extend_from_slice(number),
            }
            out.push(b':');
            out.extend_from_slice(&rest);
            return Some(out);
        }
        if looks_like_untracked_error_file(clean_file, quoted) {
            state.pending_error = Some(None);
            return Some(body.to_vec());
        }
    }
    None
}

/// Returns true if `rest` (the bytes after `file:line:`) has the separator
/// that follows a `file:line:` or `file:line:column:` prefix.
fn after_file_line_colons(rest: &[u8]) -> bool {
    if rest.is_empty() || rest.starts_with(b" ") {
        return true;
    }
    let col_digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    col_digits > 0
        && rest.get(col_digits) == Some(&b':')
        && (rest.len() == col_digits + 1 || rest[col_digits + 1..].starts_with(b" "))
}

/// Scans a normal output line from left to right, updating open and closed
/// parentheses in `state` and rewriting inline line-number phrases where a
/// tracked file is active.
fn scan_and_rewrite_normal_line(
    body: &[u8],
    state: &mut StreamState,
    lookup: &impl Lookup,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut copied = 0;
    let mut i = 0;
    while i < body.len() {
        match body[i] {
            b'(' => {
                let can_open_file = i == 0 || matches!(body[i - 1], b' ' | b'\t' | b')' | b']');
                if can_open_file {
                    if body.get(i + 1) == Some(&b'"') {
                        if let Some(end_quote) = body[i + 2..].iter().position(|&b| b == b'"') {
                            let name = &body[i + 2..i + 2 + end_quote];
                            let paren = classify_paren_file(name, lookup);
                            if matches!(paren, Paren::File(_)) {
                                state.open_paren(paren);
                                i = i + 2 + end_quote + 1;
                                continue;
                            }
                        }
                    } else {
                        let name_end = i
                            + 1
                            + body[i + 1..]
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
                    i == 0 || body[i - 1].is_ascii_whitespace() || body[i - 1] == b'(';
                if at_word_start
                    && let Some((consumed, replacement)) =
                        match_inline_phrase(&body[i..], state.active_file(), lookup)
                {
                    if let Some(rep) = replacement {
                        out.extend_from_slice(&body[copied..i]);
                        out.extend_from_slice(&rep);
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
        body.to_vec()
    } else {
        out.extend_from_slice(&body[copied..]);
        out
    }
}

/// Rewrites inline line-number phrases in `text` using `source`, without
/// changing the file stack.
fn rewrite_inline_phrases(text: &[u8], source: &Path, lookup: &impl Lookup) -> Vec<u8> {
    let mut out = Vec::new();
    let mut copied = 0;
    let mut i = 0;
    while i < text.len() {
        let at_word_start = i == 0 || text[i - 1].is_ascii_whitespace() || text[i - 1] == b'(';
        if at_word_start
            && let Some((consumed, replacement)) =
                match_inline_phrase(&text[i..], Some(source), lookup)
        {
            if let Some(rep) = replacement {
                out.extend_from_slice(&text[copied..i]);
                out.extend_from_slice(&rep);
                copied = i + consumed;
            }
            i += consumed;
            continue;
        }
        i += 1;
    }
    if copied == 0 {
        text.to_vec()
    } else {
        out.extend_from_slice(&text[copied..]);
        out
    }
}

const SINGLE_LINE_PREFIXES: &[&[u8]] = &[
    b"on input line ",
    b"input line ",
    b"detected at line ",
    b"on line ",
];

const LINE_RANGE_PREFIXES: &[&[u8]] = &[
    b"on input lines ",
    b"input lines ",
    b"in paragraph at lines ",
    b"in alignment at lines ",
];

/// Matches an inline line-number phrase at the start of `rest`. Returns how
/// many bytes of `rest` were matched (ending right after the digits) and, if
/// `active_file` is `Some` and a number changed, the rewritten bytes.
fn match_inline_phrase(
    rest: &[u8],
    active_file: Option<&Path>,
    lookup: &impl Lookup,
) -> Option<(usize, Option<Vec<u8>>)> {
    for &prefix in LINE_RANGE_PREFIXES {
        if let Some(after_prefix) = rest.strip_prefix(prefix) {
            let d1 = after_prefix
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if d1 == 0 {
                return None;
            }
            let n1 = &after_prefix[..d1];
            let tail1 = &after_prefix[d1..];
            let sep: Option<&[u8]> = if tail1.starts_with(b"--") {
                Some(b"--")
            } else if tail1.starts_with(b"-") {
                Some(b"-")
            } else {
                None
            };
            if let Some(sep) = sep {
                let tail2 = &tail1[sep.len()..];
                let d2 = tail2.iter().take_while(|b| b.is_ascii_digit()).count();
                if d2 == 0 || !valid_number_end(&tail2[d2..]) {
                    return None;
                }
                let n2 = &tail2[..d2];
                let consumed = prefix.len() + d1 + sep.len() + d2;
                let replacement = active_file.and_then(|source| {
                    let r1 = parse_usize(n1).and_then(|marked| lookup.real_line(source, marked));
                    let r2 = parse_usize(n2).and_then(|marked| lookup.real_line(source, marked));
                    (r1.is_some() || r2.is_some()).then(|| {
                        let mut buf = Vec::with_capacity(consumed + 4);
                        buf.extend_from_slice(prefix);
                        match r1 {
                            Some(real) => write_ascii_decimal(&mut buf, b"", real),
                            None => buf.extend_from_slice(n1),
                        }
                        buf.extend_from_slice(sep);
                        match r2 {
                            Some(real) => write_ascii_decimal(&mut buf, b"", real),
                            None => buf.extend_from_slice(n2),
                        }
                        buf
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
                    parse_usize(n1).and_then(|marked| lookup.real_line(source, marked))
                })
                .map(|real| {
                    let mut buf = Vec::with_capacity(consumed + 4);
                    write_ascii_decimal(&mut buf, prefix, real);
                    buf
                });
            return Some((consumed, replacement));
        }
    }

    for &prefix in SINGLE_LINE_PREFIXES {
        if let Some(after_prefix) = rest.strip_prefix(prefix) {
            let d1 = after_prefix
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if d1 == 0 {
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
                    parse_usize(n1).and_then(|marked| lookup.real_line(source, marked))
                })
                .map(|real| {
                    let mut buf = Vec::with_capacity(consumed + 4);
                    write_ascii_decimal(&mut buf, prefix, real);
                    buf
                });
            return Some((consumed, replacement));
        }
    }

    None
}

fn parse_usize(digits: &[u8]) -> Option<usize> {
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn write_ascii_decimal(out: &mut Vec<u8>, prefix: &[u8], value: usize) {
    out.extend_from_slice(prefix);
    let mut text = String::new();
    let _ = write!(text, "{value}");
    out.extend_from_slice(text.as_bytes());
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Returns true if `tail` can follow a line number without making it part of
/// another token such as `42pt` or `42.5`.
fn valid_number_end(tail: &[u8]) -> bool {
    match tail {
        [] => true,
        [b'.', next, ..] if next.is_ascii_digit() => false,
        [first, ..] => !first.is_ascii_alphanumeric() && *first != b'_',
    }
}

fn classify_paren_file(name: &[u8], lookup: &impl Lookup) -> Paren {
    if name.is_empty() {
        return Paren::Other;
    }
    if let Ok(name_str) = std::str::from_utf8(name)
        && let Some(source) = lookup.tracked_source(name_str)
    {
        return Paren::File(Some(source));
    }
    if looks_like_tex_file(name) {
        Paren::File(None)
    } else {
        Paren::Other
    }
}

fn looks_like_untracked_error_file(name: &[u8], quoted: bool) -> bool {
    if !quoted
        && (contains_subslice(name, b": ") || name.iter().any(|&b| matches!(b, b'`' | b'\'')))
    {
        return false;
    }
    looks_like_tex_file(name)
}

/// Returns true if `name` has the shape of a file path that TeX reads, such
/// as `/nix/store/.../article.cls`, `./main.aux` or `hyperref.sty`, rather
/// than a word or dimension inside parentheses such as `Font` or `12.34pt`.
fn looks_like_tex_file(name: &[u8]) -> bool {
    if name.is_empty() || name.iter().any(u8::is_ascii_control) {
        return false;
    }
    if name.starts_with(b"/")
        || name.starts_with(b"./")
        || name.starts_with(b"../")
        || name.starts_with(b"\\")
        || name.starts_with(b".\\")
        || name.starts_with(b"..\\")
        || is_windows_drive_path(name)
    {
        return true;
    }
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let stem = &name[..dot];
    let ext = &name[dot + 1..];
    !stem.is_empty()
        && (2..=8).contains(&ext.len())
        && ext.first().is_some_and(u8::is_ascii_alphabetic)
        && ext.iter().all(u8::is_ascii_alphanumeric)
}

fn is_windows_drive_path(name: &[u8]) -> bool {
    matches!(
        name,
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()
    )
}
