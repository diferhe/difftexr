//! Streams texpresso's `out` and `log` channels to the editor while
//! translating TeX line numbers through [`crate::log`].
//!
//! texpresso streams TeX's terminal output (`out`) and log file (`log`) to the
//! editor with `append` and `truncate`, or line by line with `append-lines` and
//! `truncate-lines` when started with `-lines`. Rewriting a line number can
//! change the byte length of a line, while later `truncate` messages still give
//! byte offsets in texpresso's raw bytes. [`ByteStream`] keeps the raw and
//! translated end offsets of each completed line, together with the
//! file-tracking state at that point. Bytes of an unfinished last line are sent
//! raw as they arrive, holding back an incomplete trailing UTF-8 character in
//! JSON mode, so that each `append` does work proportional to the new bytes.
//! Once `\n` arrives, the completed line is rewritten once and reconciled
//! against the trailing bytes that were already sent to the editor.

pub(super) use crate::log::Lookup;
use crate::log::{StreamState, rewrite_line};

use super::Message;
use super::wire::{Format, Value};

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
