//! Runs texpresso and passes messages between it and the editor through a
//! [`Session`].

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::wire::{self, Format};
use super::{Message, Session};
use crate::Options;
use crate::project::Files;

/// Returns the root document among texpresso's arguments: the last one that
/// is neither a flag nor the directory after `-I`.
pub fn root_argument(args: &[String]) -> Option<&str> {
    let mut root = None;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
        } else if arg == "-I" {
            skip_next = true;
        } else if !arg.starts_with('-') {
            root = Some(arg.as_str());
        }
    }
    root
}

/// Returns the directories that follow `-I` among texpresso's arguments.
fn include_dirs(args: &[String]) -> Vec<PathBuf> {
    args.windows(2)
        .filter(|pair| pair[0] == "-I")
        .map(|pair| PathBuf::from(&pair[1]))
        .collect()
}

/// How long texpresso may take to read its remaining input after the editor
/// leaves, before it is ended.
const GRACE_PERIOD: Duration = Duration::from_millis(500);

/// Something that arrived on one of the two input streams.
enum Event {
    /// A line from the editor, or `None` when the editor closed its side.
    Editor(Option<Vec<u8>>),
    /// A line from texpresso, or `None` when texpresso ended.
    Texpresso(Option<Vec<u8>>),
    /// An image of the headless preview: its header line, line break and
    /// body, exactly as texpresso wrote them.
    TexpressoImage(Vec<u8>),
}

/// Starts `texpresso` with `args` and passes messages between it and the
/// editor on standard input and output. `old` gives the old version of the
/// files, relative to the root document's directory.
///
/// It stops when texpresso ends or when the editor closes its side. In the
/// second case, the messages that already arrived are still delivered, and
/// then texpresso is ended, because its window would otherwise keep it
/// running. Returns texpresso's exit code.
pub fn run(
    texpresso: &str,
    args: &[String],
    old: Box<dyn Files>,
    options: Options,
) -> io::Result<i32> {
    let root = root_argument(args).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "texpresso's arguments name no document",
        )
    })?;
    let format = if args.iter().any(|a| a == "-json") {
        Format::Json
    } else {
        Format::Sexp
    };
    let mut session = Session::new(Path::new(root), old, options, format);
    session.set_include_dirs(include_dirs(args));

    let child = Command::new(texpresso)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot start {texpresso}: {error}"))
        })?;
    // From here on, every way out of this function ends and reaps texpresso,
    // also an early return with `?`.
    let mut child = KillOnDrop(child);
    let child_stdin = child.0.stdin.take().expect("stdin is piped");
    let child_stdout = child.0.stdout.take().expect("stdout is piped");

    // Writing to texpresso happens on its own thread, so that a texpresso
    // that is slow to read never stops the proxy from reading.
    let (to_texpresso, lines_for_texpresso) = mpsc::channel::<Vec<u8>>();
    let writer = thread::spawn(move || {
        let mut stdin = child_stdin;
        for line in lines_for_texpresso {
            if stdin
                .write_all(&line)
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
        // Dropping `stdin` closes texpresso's input.
    });

    let (sender, events) = mpsc::channel();
    let editor_sender = sender.clone();
    thread::spawn(move || {
        read_lines(io::stdin().lock(), |line| {
            editor_sender.send(Event::Editor(line))
        });
    });
    thread::spawn(move || read_texpresso(BufReader::new(child_stdout), &sender));

    let mut to_editor = io::stdout().lock();
    let mut messages = session.start();
    report_warnings(&mut session);
    deliver(&mut messages, format, &to_texpresso, &mut to_editor)?;

    // Messages that arrive together are handled together, and the files are
    // compared once afterwards. A burst of edits thus leads to one
    // comparison.
    let mut editor_closed = false;
    let mut texpresso_ended = false;
    while let Ok(first) = events.recv() {
        for event in std::iter::once(first).chain(events.try_iter()) {
            match event {
                Event::Editor(Some(line)) => match wire::parse_bytes(&line, format) {
                    Ok(value) => messages.extend(session.handle_editor(value)),
                    Err(_) => messages.push(Message::RawToTexpresso(line)),
                },
                Event::Editor(None) => editor_closed = true,
                Event::Texpresso(Some(mut line)) => match wire::parse_bytes(&line, format) {
                    Ok(value) => messages.extend(session.handle_texpresso(value)),
                    Err(_) => {
                        line.push(b'\n');
                        messages.push(Message::RawToEditor(line));
                    }
                },
                Event::TexpressoImage(bytes) => {
                    messages.push(Message::RawToEditor(translate_image(&session, bytes)));
                }
                Event::Texpresso(None) => texpresso_ended = true,
            }
        }
        messages.extend(session.flush());
        report_warnings(&mut session);
        deliver(&mut messages, format, &to_texpresso, &mut to_editor)?;
        if editor_closed || texpresso_ended {
            break;
        }
    }

    // Let the writer send what is left and close texpresso's input, and give
    // texpresso a moment to read the rest and end by itself. The writer is
    // not joined first, because a texpresso that stops reading would block
    // it forever. texpresso also gets this moment when it closed its output,
    // so that the proxy cannot wait forever for a process that keeps
    // running.
    drop(to_texpresso);
    let deadline = Instant::now() + GRACE_PERIOD;
    while child.0.try_wait()?.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.0.kill();
    let status = child.0.wait()?;
    // With texpresso gone, a write to its input fails, and the writer stops.
    // A process that texpresso started may still hold its input open, so the
    // writer gets only a bounded time. If it is still blocked after that, it
    // is left behind and ends with the proxy.
    let deadline = Instant::now() + GRACE_PERIOD;
    while !writer.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if writer.is_finished() {
        let _ = writer.join();
    }
    Ok(status.code().unwrap_or(if editor_closed { 0 } else { 1 }))
}

/// Owns the texpresso process and kills and reaps it when dropped. Rust does
/// not end a child process when its handle is dropped, so without this an
/// early return would leave texpresso running.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // After a successful `wait`, `try_wait` returns the saved status, and
        // the process is not killed again.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Shows the session's new warnings on standard error, where difftexr
/// writes its other notes. The editor's side of the protocol stays
/// untouched.
fn report_warnings(session: &mut Session) {
    for warning in session.take_warnings() {
        eprintln!("difftexr: warning: {warning}");
    }
}

/// Reads lines as raw bytes until the end of `input` and hands each (without
/// its line break) to `send`, then `None`. Stops early if `send` fails.
fn read_lines<E>(mut input: impl BufRead, mut send: impl FnMut(Option<Vec<u8>>) -> Result<(), E>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                pop_line_end(&mut line);
                if send(Some(line.clone())).is_err() {
                    return;
                }
            }
        }
    }
    let _ = send(None);
}

/// Reads texpresso's output and hands it to the main loop line by line.
///
/// In the headless preview of the texpresso fork for VS Code, an image is a
/// JSON header line, `["preview-image", {..., "byteLength": n}]`, followed
/// directly by `n` bytes of image data. Those bytes are not text, so they
/// are read by count and passed on whole.
fn read_texpresso(mut input: impl BufRead, events: &Sender<Event>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let event = match image_length(&line) {
            Some(length) => {
                let mut bytes = std::mem::take(&mut line);
                let header = bytes.len();
                bytes.resize(header + length, 0);
                if input.read_exact(&mut bytes[header..]).is_err() {
                    break;
                }
                Event::TexpressoImage(bytes)
            }
            None => {
                pop_line_end(&mut line);
                Event::Texpresso(Some(line.clone()))
            }
        };
        if events.send(event).is_err() {
            return;
        }
    }
    let _ = events.send(Event::Texpresso(None));
}

fn pop_line_end(line: &mut Vec<u8>) {
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
}

/// Returns the length of the image data that follows `line`, if `line` is
/// the header of an image of the headless preview.
fn image_length(line: &[u8]) -> Option<usize> {
    if !line.starts_with(b"[\"preview-image\"") {
        return None;
    }
    let header = wire::parse_bytes(line, Format::Json).ok()?;
    let length = header.args().first()?.member("byteLength")?.as_int()?;
    usize::try_from(length).ok()
}

/// Translates the source lines in the header of an image of the headless
/// preview. The image data after the header stays as it is. An image whose
/// header cannot be read is passed on unchanged.
fn translate_image(session: &Session, bytes: Vec<u8>) -> Vec<u8> {
    let Some(end) = bytes.iter().position(|&b| b == b'\n') else {
        return bytes;
    };
    let header = std::str::from_utf8(&bytes[..end])
        .ok()
        .and_then(|line| wire::parse_bytes(line.as_bytes(), Format::Json).ok());
    let Some(header) = header else {
        return bytes;
    };
    let mut translated = wire::print(&session.image_header(header), Format::Json).into_bytes();
    translated.extend_from_slice(&bytes[end..]);
    translated
}

/// Writes the messages to their side and empties the list.
fn deliver(
    messages: &mut Vec<Message>,
    format: Format,
    to_texpresso: &Sender<Vec<u8>>,
    to_editor: &mut impl Write,
) -> io::Result<()> {
    for message in messages.drain(..) {
        match message {
            // If texpresso has ended, the writer has stopped, and the next
            // event says so.
            Message::ToTexpresso(value) => {
                let _ = to_texpresso.send(wire::print(&value, format).into_bytes());
            }
            Message::ToEditor(value) => writeln!(to_editor, "{}", wire::print(&value, format))?,
            Message::RawToTexpresso(line) => {
                let _ = to_texpresso.send(line);
            }
            Message::RawToEditor(bytes) => to_editor.write_all(&bytes)?,
        }
    }
    to_editor.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn passes_images_through_unchanged() {
        let body = [0u8, 159, 146, 150, b'\n', 255];
        let header = br#"["preview-image",{"requestId":1,"byteLength":6}]"#;
        let mut stream = header.to_vec();
        stream.push(b'\n');
        stream.extend_from_slice(&body);
        stream.extend_from_slice(b"[\"flush\"]\n");

        let (sender, events) = mpsc::channel();
        read_texpresso(stream.as_slice(), &sender);
        let events: Vec<Event> = events.try_iter().collect();
        match &events[0] {
            Event::TexpressoImage(bytes) => assert_eq!(bytes[header.len() + 1..], body),
            _ => panic!("the image was not read whole"),
        }
        assert!(matches!(&events[1], Event::Texpresso(Some(line)) if line == b"[\"flush\"]"));
        assert!(matches!(&events[2], Event::Texpresso(None)));
    }

    #[test]
    fn finds_the_root_document_and_include_directories() {
        let list = args(&["-json", "-I", "build", "main.tex"]);
        assert_eq!(root_argument(&list), Some("main.tex"));
        assert_eq!(include_dirs(&list), [PathBuf::from("build")]);
        assert_eq!(root_argument(&args(&["-I", "build"])), None);
    }

    #[test]
    fn reads_literal_non_utf8_bytes_without_replacement() {
        let raw = b"(append out \"caf\xe9X\\n\")\r\n(truncate out 5)\n";

        let mut editor_lines = Vec::new();
        read_lines(raw.as_slice(), |line| -> Result<(), ()> {
            editor_lines.push(line);
            Ok(())
        });
        assert_eq!(
            editor_lines,
            [
                Some(b"(append out \"caf\xe9X\\n\")".to_vec()),
                Some(b"(truncate out 5)".to_vec()),
                None,
            ]
        );

        let (sender, events) = mpsc::channel();
        read_texpresso(raw.as_slice(), &sender);
        let events: Vec<Event> = events.try_iter().collect();
        assert!(matches!(
            &events[0],
            Event::Texpresso(Some(line)) if line == b"(append out \"caf\xe9X\\n\")"
        ));
        assert!(matches!(
            &events[1],
            Event::Texpresso(Some(line)) if line == b"(truncate out 5)"
        ));
        assert!(matches!(&events[2], Event::Texpresso(None)));
    }
}
