//! Runs texpresso and passes messages between it and the editor through a
//! [`Session`].

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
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
/// leaves, before it is ended. Afterwards, the threads that write to
/// texpresso and to standard error get the same time to finish, and so does
/// the thread that writes to the editor once the editor's input has ended.
const GRACE_PERIOD: Duration = Duration::from_millis(500);

/// How often the proxy checks whether texpresso has ended while no message
/// arrives. A process that texpresso started may keep its output open, and
/// then the end of that output never comes.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long the proxy still takes texpresso's output after texpresso has
/// ended, if the output stays open.
const DRAIN_TIME: Duration = Duration::from_millis(200);

/// How long the proxy waits for texpresso to go away after killing it.
const REAP_TIME: Duration = Duration::from_secs(2);

/// Something that the main loop has to handle: input from one of the two
/// sides, or a failed write.
enum Event {
    /// A line from the editor, or `None` when the editor closed its side.
    Editor(Option<Vec<u8>>),
    /// A line from texpresso, or `None` when texpresso ended.
    Texpresso(Option<Vec<u8>>),
    /// An image of the headless preview: its header line, line break and
    /// body, exactly as texpresso wrote them.
    TexpressoImage(Vec<u8>),
    /// Writing to the editor failed.
    EditorFailed(io::Error),
}

/// Starts `texpresso` with `args` and passes messages between it and the
/// editor on standard input and output. `old` gives the old version of the
/// files, relative to the root document's directory.
///
/// It stops when texpresso ends or when the editor closes its side. In the
/// second case, the messages that already arrived are still delivered, and
/// then texpresso is ended, because its window would otherwise keep it
/// running. Returns texpresso's exit code. Returns an error if output for
/// the editor could not be written or had to be dropped.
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

    let (sender, events) = mpsc::channel();

    // Writing happens on threads of their own, one for texpresso, one for
    // the editor and one for standard error. A reader that is slow or that
    // stops reading then blocks only its thread, and the proxy keeps
    // reading and can always shut down.
    let (to_texpresso, texpresso_writer) = spawn_writer(move || child_stdin, |_| {});
    let editor_failed = sender.clone();
    let (to_editor, editor_writer) = spawn_writer(
        || io::stdout().lock(),
        move |error| {
            let _ = editor_failed.send(Event::EditorFailed(error));
        },
    );
    let (to_stderr, stderr_writer) = spawn_writer(io::stderr, |_| {});

    let editor_sender = sender.clone();
    thread::spawn(move || {
        read_lines(io::stdin().lock(), |line| {
            editor_sender.send(Event::Editor(line))
        });
    });
    thread::spawn(move || read_texpresso(BufReader::new(child_stdout), &sender));

    let mut messages = session.start();
    report_warnings(&mut session, &to_stderr);
    deliver(&mut messages, format, &to_texpresso, &to_editor);

    // Messages that arrive together are handled together, and the files are
    // compared once afterwards. A burst of edits thus leads to one
    // comparison. A batch lasts at most `POLL_INTERVAL`, so the checks of
    // texpresso's status and of the editor's end run at least that often,
    // also while messages keep arriving. A git read inside the session
    // that blocks, for example to fetch an object in a partial clone, can
    // still delay them, because the session runs on this thread.
    let mut editor_closed = false;
    let mut texpresso_ended = false;
    let mut texpresso_exited: Option<Instant> = None;
    loop {
        let mut next = match events.recv_timeout(POLL_INTERVAL) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if next.is_some() {
            let batch_end = Instant::now() + POLL_INTERVAL;
            while let Some(event) = next {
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
                    // The guard ends texpresso.
                    Event::EditorFailed(error) => return Err(error),
                }
                // Once the editor has left, shutdown starts at once. The
                // editor's lines arrive in order, so all that it sent before
                // it left has been handled by now.
                if editor_closed || Instant::now() >= batch_end {
                    break;
                }
                next = events.try_recv().ok();
            }
            messages.extend(session.flush());
            report_warnings(&mut session, &to_stderr);
            deliver(&mut messages, format, &to_texpresso, &to_editor);
        }
        // A process that texpresso started may hold its output open after
        // texpresso has ended, so its end is also checked directly. What
        // texpresso wrote before it ended still gets a moment to arrive.
        if texpresso_exited.is_none() && child.0.try_wait()?.is_some() {
            texpresso_exited = Some(Instant::now());
        }
        let drained = texpresso_exited.is_some_and(|exited| exited.elapsed() >= DRAIN_TIME);
        if editor_closed || texpresso_ended || drained {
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
    let status = stop(&mut child.0)?;
    // With texpresso gone, a write to its input fails, and that writer stops.
    // Output to the editor is never dropped silently. See
    // `finish_editor_output` for how long it may take. Standard error and
    // texpresso's input then get a bounded time to take what is left. A
    // writer that is still blocked after that is left behind, and what it
    // holds is dropped when the proxy ends.
    drop(to_editor);
    drop(to_stderr);
    finish_editor_output(editor_writer, &events, editor_closed)?;
    let deadline = Instant::now() + GRACE_PERIOD;
    for writer in [texpresso_writer, stderr_writer] {
        while !writer.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if writer.is_finished() {
            let _ = writer.join();
        }
    }
    Ok(status.code().unwrap_or(if editor_closed { 0 } else { 1 }))
}

/// Waits until the editor's writer has passed on all that is left, and
/// returns an error if any of it could not be written.
///
/// While the editor's input is still open, for example because texpresso
/// ended by itself, the editor is there and reading, so the wait has no
/// time limit. Once the editor's input has ended, whether before this call
/// (`editor_closed`) or during the wait, the rest gets `GRACE_PERIOD`. If
/// the editor has not taken it by then, it is dropped, and that is an
/// error too.
fn finish_editor_output(
    writer: JoinHandle<io::Result<()>>,
    events: &Receiver<Event>,
    editor_closed: bool,
) -> io::Result<()> {
    let mut deadline = editor_closed.then(|| Instant::now() + GRACE_PERIOD);
    let mut events_open = true;
    while !writer.is_finished() {
        match deadline {
            Some(deadline) if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the editor did not read texpresso's last output, which was dropped",
                ));
            }
            // Other events are no longer handled. A failed write shows in
            // the writer's result.
            None if events_open => match events.recv_timeout(Duration::from_millis(10)) {
                Ok(Event::Editor(None)) => deadline = Some(Instant::now() + GRACE_PERIOD),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => events_open = false,
            },
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    writer.join().unwrap_or_else(|_| {
        Err(io::Error::other(
            "the thread that writes to the editor panicked",
        ))
    })
}

/// Starts a thread that writes each byte string that it gets to the output
/// that `open` returns, and flushes the output whenever it has nothing more
/// to write. If writing fails, the thread passes a copy of the error to
/// `failed`, stops and returns the error. The thread also stops once the
/// returned sender is dropped and everything is written.
///
/// The output is opened on the thread, so that it can be a lock on
/// standard output, which holds the lock for the life of the thread.
fn spawn_writer<W: Write>(
    open: impl FnOnce() -> W + Send + 'static,
    failed: impl FnOnce(io::Error) + Send + 'static,
) -> (Sender<Vec<u8>>, JoinHandle<io::Result<()>>) {
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    let thread = thread::spawn(move || {
        let mut output = open();
        while let Ok(first) = receiver.recv() {
            let written = std::iter::once(first)
                .chain(receiver.try_iter())
                .try_for_each(|bytes| output.write_all(&bytes))
                .and_then(|()| output.flush());
            if let Err(error) = written {
                failed(io::Error::new(error.kind(), error.to_string()));
                return Err(error);
            }
        }
        Ok(())
    });
    (sender, thread)
}

/// Owns the texpresso process and kills and reaps it when dropped. Rust does
/// not end a child process when its handle is dropped, so without this an
/// early return would leave texpresso running.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // After `stop` has reaped texpresso, `try_wait` returns the saved
        // status, and the process is not killed again.
        let _ = stop(&mut self.0);
    }
}

/// Kills `child` unless it has already ended, and reaps it. The process is
/// killed also when asking for its status fails. The wait is bounded, so
/// that a process that does not go away cannot block the proxy forever.
fn stop(child: &mut Child) -> io::Result<ExitStatus> {
    if let Ok(Some(status)) = child.try_wait() {
        return Ok(status);
    }
    let killed = child.kill();
    let deadline = Instant::now() + REAP_TIME;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(killed.err().unwrap_or_else(|| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "texpresso did not end after it was killed",
                )
            }));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Shows the session's new warnings on standard error, where difftexr
/// writes its other notes. The editor's side of the protocol stays
/// untouched.
fn report_warnings(session: &mut Session, to_stderr: &Sender<Vec<u8>>) {
    for warning in session.take_warnings() {
        let _ = to_stderr.send(format!("difftexr: warning: {warning}\n").into_bytes());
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

/// Hands the messages to the writers of their side and empties the list.
/// This never blocks.
fn deliver(
    messages: &mut Vec<Message>,
    format: Format,
    to_texpresso: &Sender<Vec<u8>>,
    to_editor: &Sender<Vec<u8>>,
) {
    let line = |text: String| {
        let mut bytes = text.into_bytes();
        bytes.push(b'\n');
        bytes
    };
    // If a writer has stopped, sending to it fails. The proxy learns why
    // from the next event, as texpresso's end or as a failed write to the
    // editor.
    for message in messages.drain(..) {
        let _ = match message {
            Message::ToTexpresso(value) => to_texpresso.send(line(wire::print(&value, format))),
            Message::ToEditor(value) => to_editor.send(line(wire::print(&value, format))),
            Message::RawToTexpresso(mut bytes) => {
                bytes.push(b'\n');
                to_texpresso.send(bytes)
            }
            Message::RawToEditor(bytes) => to_editor.send(bytes),
        };
    }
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
