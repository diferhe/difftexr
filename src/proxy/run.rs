//! Runs texpresso and passes messages between it and the editor through a
//! [`Session`].

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;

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

/// Something that arrived on one of the two input streams.
enum Event {
    /// A line from the editor, or `None` when the editor closed its side.
    Editor(Option<String>),
    /// A line from texpresso, or `None` when texpresso ended.
    Texpresso(Option<String>),
}

/// Starts `texpresso` with `args` and passes messages between it and the
/// editor on standard input and output until texpresso ends. `old` gives
/// the old version of the files, relative to the root document's directory.
/// Returns texpresso's exit code.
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

    let mut child = Command::new(texpresso)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("cannot start {texpresso}: {error}"))
        })?;
    let mut to_texpresso = Some(child.stdin.take().expect("stdin is piped"));
    let from_texpresso = child.stdout.take().expect("stdout is piped");

    let (sender, events) = mpsc::channel();
    let editor_sender = sender.clone();
    thread::spawn(move || {
        read_lines(io::stdin().lock(), |line| {
            editor_sender.send(Event::Editor(line))
        })
    });
    thread::spawn(move || {
        read_lines(BufReader::new(from_texpresso), |line| {
            sender.send(Event::Texpresso(line))
        });
    });

    let mut to_editor = io::stdout().lock();
    let mut messages = session.start();
    deliver(&mut messages, format, &mut to_texpresso, &mut to_editor)?;

    // Messages that arrive together are handled together, and the files are
    // compared once afterwards. A burst of edits thus leads to one
    // comparison.
    while let Ok(first) = events.recv() {
        let mut texpresso_ended = false;
        for event in std::iter::once(first).chain(events.try_iter()) {
            match event {
                Event::Editor(Some(line)) => match wire::parse(&line, format) {
                    Ok(value) => messages.extend(session.from_editor(value)),
                    Err(_) => send_raw(&mut to_texpresso, &line)?,
                },
                // The editor is gone: closing texpresso's input ends it.
                Event::Editor(None) => to_texpresso = None,
                Event::Texpresso(Some(line)) => match wire::parse(&line, format) {
                    Ok(value) => messages.extend(session.from_texpresso(value)),
                    Err(_) => writeln!(to_editor, "{line}")?,
                },
                Event::Texpresso(None) => texpresso_ended = true,
            }
        }
        messages.extend(session.flush());
        deliver(&mut messages, format, &mut to_texpresso, &mut to_editor)?;
        if texpresso_ended {
            break;
        }
    }
    drop(to_texpresso);
    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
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
    to_texpresso: &mut Option<ChildStdin>,
    to_editor: &mut impl Write,
) -> io::Result<()> {
    for message in messages.drain(..) {
        match message {
            Message::ToTexpresso(value) => send_raw(to_texpresso, &wire::print(&value, format))?,
            Message::ToEditor(value) => writeln!(to_editor, "{}", wire::print(&value, format))?,
        }
    }
    to_editor.flush()?;
    if let Some(stdin) = to_texpresso {
        // texpresso may have ended. The next read of its output will show that.
        let _ = stdin.flush();
    }
    Ok(())
}

/// Writes a line to texpresso, if its input is still open.
fn send_raw(to_texpresso: &mut Option<ChildStdin>, line: &str) -> io::Result<()> {
    if let Some(stdin) = to_texpresso
        && writeln!(stdin, "{line}").is_err()
    {
        // texpresso has ended, so stop writing to it.
        *to_texpresso = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_root_document() {
        let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            root_argument(&args(&["-json", "-I", "build", "main.tex"])),
            Some("main.tex")
        );
        assert_eq!(root_argument(&args(&["-I", "build"])), None);
    }
}
