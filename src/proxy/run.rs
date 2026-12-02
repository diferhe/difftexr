//! Runs texpresso and passes messages between it and the editor through a
//! [`Session`].

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
    Editor(Option<String>),
    /// A line from texpresso, or `None` when texpresso ended.
    Texpresso(Option<String>),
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

    let mut child = Command::new(texpresso)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot start {texpresso}: {error}"))
        })?;
    let child_stdin = child.stdin.take().expect("stdin is piped");
    let child_stdout = child.stdout.take().expect("stdout is piped");

    // Writing to texpresso happens on its own thread, so that a texpresso
    // that is slow to read never stops the proxy from reading.
    let (to_texpresso, lines_for_texpresso) = mpsc::channel::<String>();
    let writer = thread::spawn(move || {
        let mut stdin = child_stdin;
        for line in lines_for_texpresso {
            if writeln!(stdin, "{line}")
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
    thread::spawn(move || {
        read_lines(BufReader::new(child_stdout), |line| {
            sender.send(Event::Texpresso(line))
        });
    });

    let mut to_editor = io::stdout().lock();
    let mut messages = session.start();
    deliver(&mut messages, format, &to_texpresso, &mut to_editor)?;

    // Messages that arrive together are handled together, and the files are
    // compared once afterwards. A burst of edits thus leads to one
    // comparison.
    let mut editor_closed = false;
    let mut texpresso_ended = false;
    while let Ok(first) = events.recv() {
        for event in std::iter::once(first).chain(events.try_iter()) {
            match event {
                Event::Editor(Some(line)) => match wire::parse(&line, format) {
                    Ok(value) => messages.extend(session.from_editor(value)),
                    Err(_) => {
                        let _ = to_texpresso.send(line);
                    }
                },
                Event::Editor(None) => editor_closed = true,
                Event::Texpresso(Some(line)) => match wire::parse(&line, format) {
                    Ok(value) => messages.extend(session.from_texpresso(value)),
                    Err(_) => writeln!(to_editor, "{line}")?,
                },
                Event::Texpresso(None) => texpresso_ended = true,
            }
        }
        messages.extend(session.flush());
        deliver(&mut messages, format, &to_texpresso, &mut to_editor)?;
        if editor_closed || texpresso_ended {
            break;
        }
    }

    // Let the writer send what is left and close texpresso's input. Then
    // give texpresso a moment to read the rest before it is ended.
    drop(to_texpresso);
    let _ = writer.join();
    if !texpresso_ended {
        let deadline = Instant::now() + GRACE_PERIOD;
        while child.try_wait()?.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
    }
    let status = child.wait()?;
    Ok(status.code().unwrap_or(if editor_closed { 0 } else { 1 }))
}

/// Reads lines until the end of `input` and hands each to `send`, then
/// `None`. Invalid UTF-8 is replaced. Stops early if `send` fails.
fn read_lines<E>(mut input: impl BufRead, send: impl Fn(Option<String>) -> Result<(), E>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\n', '\r']).to_owned();
                if send(Some(text)).is_err() {
                    return;
                }
            }
        }
    }
    let _ = send(None);
}

/// Writes the messages to their side and empties the list.
fn deliver(
    messages: &mut Vec<Message>,
    format: Format,
    to_texpresso: &Sender<String>,
    to_editor: &mut impl Write,
) -> io::Result<()> {
    for message in messages.drain(..) {
        match message {
            // If texpresso has ended, the writer has stopped, and the next
            // event says so.
            Message::ToTexpresso(value) => {
                let _ = to_texpresso.send(wire::print(&value, format));
            }
            Message::ToEditor(value) => writeln!(to_editor, "{}", wire::print(&value, format))?,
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
    fn finds_the_root_document_and_include_directories() {
        let list = args(&["-json", "-I", "build", "main.tex"]);
        assert_eq!(root_argument(&list), Some("main.tex"));
        assert_eq!(include_dirs(&list), [PathBuf::from("build")]);
        assert_eq!(root_argument(&args(&["-I", "build"])), None);
    }
}
