//! Runs texpresso and passes messages between it and the editor through a
//! [`Session`].

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
/// leaves, before it is ended. Afterwards, the thread that writes to
/// texpresso gets the same time to finish. Once the editor's input has
/// ended, the output for the editor and for standard error may stand still
/// for this long, in place of `STALL_TIME`.
const GRACE_PERIOD: Duration = Duration::from_millis(500);

/// How often the proxy checks whether texpresso has ended while no message
/// arrives. A process that texpresso started may keep its output open, and
/// then the end of that output never comes.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long the output may stand still after texpresso has ended before the
/// proxy gives up on it. The output moves while bytes arrive from texpresso
/// and while the editor or standard error takes bytes. So a slow editor gets
/// all of the output as long as it keeps reading, and an editor that stops
/// reading, or a process that holds texpresso's output open without writing
/// to it, cannot keep the proxy running for longer than this.
const STALL_TIME: Duration = Duration::from_secs(5);

/// Sets `STALL_TIME` in milliseconds, so that tests can use a shorter time.
/// It is not meant for users and not documented for them.
const STALL_TIME_VARIABLE: &str = "DIFFTEXR_TEST_STALL_MS";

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
/// first case, texpresso's output is still passed on for as long as it keeps
/// moving (see `STALL_TIME`). In the second case, the messages that already
/// arrived are still delivered, and then texpresso is ended, because its
/// window would otherwise keep it running. Returns texpresso's exit code.
/// Returns an error if output for the editor could not be written, or if
/// output for the editor or for standard error had to be dropped.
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
    let stall_time = std::env::var(STALL_TIME_VARIABLE)
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(STALL_TIME, Duration::from_millis);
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
    let to_texpresso = spawn_writer(move || child_stdin, |_| {});
    let editor_failed = sender.clone();
    let to_editor = spawn_writer(
        || io::stdout().lock(),
        move |error| {
            let _ = editor_failed.send(Event::EditorFailed(error));
        },
    );
    let to_stderr = spawn_writer(io::stderr, |_| {});

    let editor_sender = sender.clone();
    thread::spawn(move || {
        read_lines(io::stdin().lock(), |line| {
            editor_sender.send(Event::Editor(line))
        });
    });
    let from_texpresso = Arc::new(ReadProgress::default());
    let progress = Arc::clone(&from_texpresso);
    thread::spawn(move || {
        let counter = Arc::clone(&progress);
        let input = Counted::new(child_stdout, move |n| {
            counter.read.fetch_add(n, Ordering::Relaxed);
        });
        read_texpresso(BufReader::new(input), &sender, &progress);
    });

    // The output has moved when one of these counts changes: the bytes read
    // from texpresso, and the bytes that the editor and standard error took.
    let editor_progress = Arc::clone(&to_editor.progress);
    let stderr_progress = Arc::clone(&to_stderr.progress);
    let moved = |read_from_texpresso: u64| {
        [
            read_from_texpresso,
            editor_progress.written.load(Ordering::Relaxed),
            stderr_progress.written.load(Ordering::Relaxed),
        ]
    };
    let mut stall = Stall::new();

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
    let mut texpresso_exited = false;
    // The number of texpresso's messages and images handled so far.
    let mut handled = 0;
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
                    Event::Texpresso(Some(mut line)) => {
                        handled += 1;
                        match wire::parse_bytes(&line, format) {
                            Ok(value) => messages.extend(session.handle_texpresso(value)),
                            Err(_) => {
                                line.push(b'\n');
                                messages.push(Message::RawToEditor(line));
                            }
                        }
                    }
                    Event::TexpressoImage(bytes) => {
                        handled += 1;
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
        if editor_closed || texpresso_ended {
            break;
        }
        // A process that texpresso started may hold its output open after
        // texpresso has ended, so its end is also checked directly. The
        // output is then still passed on for as long as it moves. The proxy
        // stops waiting for its end once it has stood still for
        // `stall_time` and every message that arrived has been handled.
        if !texpresso_exited && child.0.try_wait()?.is_some() {
            texpresso_exited = true;
            // What texpresso wrote last may still be on its way.
            stall.restart();
        }
        let still = stall.still_for(moved(from_texpresso.read()));
        if texpresso_exited && still >= stall_time && from_texpresso.events() == handled {
            break;
        }
    }
    // When texpresso's output ended or stood still in the middle of a
    // message, such as an image with fewer bytes than its header gives, that
    // message is dropped. The rest of the output is still passed on first,
    // and the proxy then ends with an error. Once texpresso's output has
    // ended, a partial message is always cut. Before that, a message can be
    // partial only because the editor left while texpresso was still
    // writing, which is not an error.
    let cut =
        from_texpresso.holds_partial() && (texpresso_ended || (texpresso_exited && !editor_closed));
    // texpresso's output is no longer passed on, so bytes that still come
    // from it do not count as moving output any more.
    let read_at_end = from_texpresso.read();

    // Let the writer send what is left and close texpresso's input, and give
    // texpresso a moment to read the rest and end by itself. The writer is
    // not joined first, because a texpresso that stops reading would block
    // it forever. texpresso also gets this moment when it closed its output,
    // so that the proxy cannot wait forever for a process that keeps
    // running.
    let texpresso_writer = to_texpresso.close();
    let deadline = Instant::now() + GRACE_PERIOD;
    while child.0.try_wait()?.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let status = stop(&mut child.0)?;
    // With texpresso gone, a write to its input fails, and that writer stops.
    // Output for the editor and for standard error is never dropped
    // silently. See `finish_output` for how long the proxy waits for it.
    // texpresso's input then gets a bounded time to take what is left. If
    // its writer is still blocked after that, it is left behind, and what it
    // holds is dropped when the proxy ends.
    finish_output(
        to_editor.close(),
        to_stderr.close(),
        &events,
        editor_closed,
        &mut stall,
        stall_time,
        || moved(read_at_end),
    )?;
    let deadline = Instant::now() + GRACE_PERIOD;
    while !texpresso_writer.thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if texpresso_writer.thread.is_finished() {
        let _ = texpresso_writer.join();
    }
    if cut {
        return Err(dropped_message());
    }
    Ok(status.code().unwrap_or(if editor_closed { 0 } else { 1 }))
}

/// Waits until the writers for the editor and for standard error have passed
/// on all that they got. Returns an error if output for the editor could not
/// be written, or if output for either had to be dropped.
///
/// The wait lasts for as long as the output keeps moving. It ends with an
/// error once the output has stood still for `stall_time`, or for
/// `GRACE_PERIOD` once the editor's input has ended, whether before this
/// call (`editor_closed`) or during the wait. `stall` goes on from the main
/// loop, so that output that stood still there already does not get the
/// full time again. A failed write to standard error is not reported,
/// because the report would have to go to standard error too.
fn finish_output(
    editor: ClosedWriter,
    stderr: ClosedWriter,
    events: &Receiver<Event>,
    mut editor_closed: bool,
    stall: &mut Stall,
    stall_time: Duration,
    moved: impl Fn() -> [u64; 3],
) -> io::Result<()> {
    if editor_closed {
        stall.restart();
    }
    let mut events_open = true;
    while editor.pending() || stderr.pending() {
        let limit = if editor_closed {
            GRACE_PERIOD
        } else {
            stall_time
        };
        if stall.still_for(moved()) >= limit {
            let message = if editor.pending() {
                "the editor did not read texpresso's last output, which was dropped"
            } else {
                "standard error was not read, and difftexr's last notes were dropped"
            };
            return Err(io::Error::new(io::ErrorKind::TimedOut, message));
        }
        if events_open {
            // Other events are no longer handled. A failed write shows in
            // the writer's result.
            match events.recv_timeout(Duration::from_millis(10)) {
                Ok(Event::Editor(None)) => {
                    editor_closed = true;
                    stall.restart();
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => events_open = false,
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    // Both writers have written all that they got, or they have stopped, so
    // their threads end at once.
    let _ = stderr.join();
    editor.join()
}

/// Tells how long the output has stood still, from counts of the bytes that
/// moved.
struct Stall {
    counts: [u64; 3],
    since: Instant,
}

impl Stall {
    fn new() -> Self {
        Self {
            counts: [0; 3],
            since: Instant::now(),
        }
    }

    /// Counts the time from now, as if the output had just moved.
    fn restart(&mut self) {
        self.since = Instant::now();
    }

    /// Takes the current counts and returns how long they have stayed the
    /// same.
    fn still_for(&mut self, counts: [u64; 3]) -> Duration {
        if counts != self.counts {
            self.counts = counts;
            self.since = Instant::now();
        }
        self.since.elapsed()
    }
}

/// A reader or writer that reports how many bytes pass through it.
///
/// A large write is split into pieces of at most `WRITE_PIECE` bytes. A
/// write to a pipe returns only once all of its bytes are in the pipe, so
/// without the split, the count would not move while a slow reader takes a
/// large image bit by bit.
struct Counted<T, F> {
    inner: T,
    count: F,
}

/// The largest piece that `Counted` writes at once. A pipe takes a write of
/// this size only when it has room for all of it, so the piece is kept
/// small enough that a reader that takes little at a time still shows
/// progress. A pipe frees room only by whole pages, though, so a reader that
/// takes less than one page, usually 4 KiB, within the stall time counts as
/// standing still.
const WRITE_PIECE: usize = 1024;

impl<T, F: FnMut(u64)> Counted<T, F> {
    fn new(inner: T, count: F) -> Self {
        Self { inner, count }
    }
}

impl<T: Read, F: FnMut(u64)> Read for Counted<T, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        (self.count)(n as u64);
        Ok(n)
    }
}

impl<T: Write, F: FnMut(u64)> Write for Counted<T, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(&buf[..buf.len().min(WRITE_PIECE)])?;
        (self.count)(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Counts of texpresso's output, which the thread that reads it keeps and
/// the main loop looks at.
#[derive(Default)]
struct ReadProgress {
    /// The bytes read from texpresso's output.
    read: AtomicU64,
    /// The bytes of the messages and images sent to the main loop. Fewer
    /// bytes than were read means that the thread holds part of a message.
    taken: AtomicU64,
    /// The number of messages and images sent to the main loop.
    events: AtomicU64,
}

impl ReadProgress {
    fn read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    fn taken(&self) -> u64 {
        self.taken.load(Ordering::Relaxed)
    }

    fn events(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
    }

    /// Returns whether bytes were read that no message or image has taken,
    /// which means that the reader holds part of a message.
    fn holds_partial(&self) -> bool {
        self.read() != self.taken()
    }
}

/// The error for a message from texpresso that did not arrive whole.
fn dropped_message() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "texpresso's output stopped in the middle of a message, which was dropped",
    )
}

/// Counts of the bytes that a writer thread got and wrote.
#[derive(Default)]
struct WriteProgress {
    /// The bytes handed to the thread.
    queued: AtomicU64,
    /// The bytes that the output took so far. This count also grows during
    /// a long write.
    written: AtomicU64,
    /// The bytes that are written and flushed.
    done: AtomicU64,
}

/// A thread that writes to one output, started by `spawn_writer`.
struct Writer {
    sender: Sender<Vec<u8>>,
    thread: JoinHandle<io::Result<()>>,
    progress: Arc<WriteProgress>,
}

impl Writer {
    /// Hands `bytes` to the thread. If the thread has stopped, they are
    /// dropped. The proxy learns why from the next event, as texpresso's end
    /// or as a failed write to the editor.
    fn send(&self, bytes: Vec<u8>) {
        // The count grows first, so that the bytes can never look written
        // before they were handed over.
        let length = bytes.len() as u64;
        self.progress.queued.fetch_add(length, Ordering::Relaxed);
        let _ = self.sender.send(bytes);
    }

    /// Tells the thread that nothing more comes. It ends once it has written
    /// the rest.
    fn close(self) -> ClosedWriter {
        ClosedWriter {
            thread: self.thread,
            progress: self.progress,
        }
    }
}

/// A writer thread that gets nothing more.
struct ClosedWriter {
    thread: JoinHandle<io::Result<()>>,
    progress: Arc<WriteProgress>,
}

impl ClosedWriter {
    /// Returns whether the thread still has bytes to write. A thread that
    /// has stopped has none, also when it stopped because of an error.
    fn pending(&self) -> bool {
        !self.thread.is_finished()
            && self.progress.queued.load(Ordering::Relaxed)
                > self.progress.done.load(Ordering::Relaxed)
    }

    /// Waits for the thread to end and returns its result.
    fn join(self) -> io::Result<()> {
        self.thread.join().unwrap_or_else(|_| {
            Err(io::Error::other(
                "a thread that writes the proxy's output panicked",
            ))
        })
    }
}

/// Starts a thread that writes each byte string that it gets to the output
/// that `open` returns, and flushes the output whenever it has nothing more
/// to write. If writing fails, the thread passes a copy of the error to
/// `failed`, stops and returns the error. The thread also stops once the
/// writer is closed and everything is written.
///
/// The output is opened on the thread, so that it can be a lock on
/// standard output, which holds the lock for the life of the thread.
fn spawn_writer<W: Write>(
    open: impl FnOnce() -> W + Send + 'static,
    failed: impl FnOnce(io::Error) + Send + 'static,
) -> Writer {
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    let progress = Arc::new(WriteProgress::default());
    let counts = Arc::clone(&progress);
    let thread = thread::spawn(move || {
        let counter = Arc::clone(&counts);
        let mut output = Counted::new(open(), move |n| {
            counter.written.fetch_add(n, Ordering::Relaxed);
        });
        while let Ok(first) = receiver.recv() {
            let mut length = 0;
            let written = std::iter::once(first)
                .chain(receiver.try_iter())
                .try_for_each(|bytes| {
                    length += bytes.len() as u64;
                    output.write_all(&bytes)
                })
                .and_then(|()| output.flush());
            if let Err(error) = written {
                failed(io::Error::new(error.kind(), error.to_string()));
                return Err(error);
            }
            counts.done.fetch_add(length, Ordering::Relaxed);
        }
        Ok(())
    });
    Writer {
        sender,
        thread,
        progress,
    }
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
fn report_warnings(session: &mut Session, to_stderr: &Writer) {
    for warning in session.take_warnings() {
        to_stderr.send(format!("difftexr: warning: {warning}\n").into_bytes());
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
///
/// `progress` counts the bytes and the events that were sent.
fn read_texpresso(mut input: impl BufRead, events: &Sender<Event>, progress: &ReadProgress) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let (event, length) = match image_length(&line) {
            Some(length) => {
                let mut bytes = std::mem::take(&mut line);
                let header = bytes.len();
                bytes.resize(header + length, 0);
                if input.read_exact(&mut bytes[header..]).is_err() {
                    break;
                }
                let length = bytes.len();
                (Event::TexpressoImage(bytes), length)
            }
            None => {
                let length = line.len();
                pop_line_end(&mut line);
                (Event::Texpresso(Some(line.clone())), length)
            }
        };
        progress.taken.fetch_add(length as u64, Ordering::Relaxed);
        progress.events.fetch_add(1, Ordering::Relaxed);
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
fn deliver(messages: &mut Vec<Message>, format: Format, to_texpresso: &Writer, to_editor: &Writer) {
    let line = |text: String| {
        let mut bytes = text.into_bytes();
        bytes.push(b'\n');
        bytes
    };
    // If a writer has stopped, what it gets is dropped (see `Writer::send`).
    for message in messages.drain(..) {
        match message {
            Message::ToTexpresso(value) => to_texpresso.send(line(wire::print(&value, format))),
            Message::ToEditor(value) => to_editor.send(line(wire::print(&value, format))),
            Message::RawToTexpresso(mut bytes) => {
                bytes.push(b'\n');
                to_texpresso.send(bytes);
            }
            Message::RawToEditor(bytes) => to_editor.send(bytes),
        }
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
        let progress = ReadProgress::default();
        read_texpresso(stream.as_slice(), &sender, &progress);
        let events: Vec<Event> = events.try_iter().collect();
        match &events[0] {
            Event::TexpressoImage(bytes) => assert_eq!(bytes[header.len() + 1..], body),
            _ => panic!("the image was not read whole"),
        }
        assert!(matches!(&events[1], Event::Texpresso(Some(line)) if line == b"[\"flush\"]"));
        assert!(matches!(&events[2], Event::Texpresso(None)));
        assert_eq!(progress.taken(), stream.len() as u64);
        assert_eq!(progress.events(), 2);
    }

    #[test]
    fn counts_the_bytes_of_a_message_that_did_not_arrive_whole() {
        // An image of 6 bytes, of which only 3 arrive.
        let mut stream = br#"["preview-image",{"requestId":1,"byteLength":6}]"#.to_vec();
        stream.extend_from_slice(b"\nabc");

        let (sender, events) = mpsc::channel();
        let progress = ReadProgress::default();
        let input = Counted::new(stream.as_slice(), |n| {
            progress.read.fetch_add(n, Ordering::Relaxed);
        });
        read_texpresso(BufReader::new(input), &sender, &progress);
        let events: Vec<Event> = events.try_iter().collect();
        assert!(matches!(&events[..], [Event::Texpresso(None)]));
        assert_eq!(progress.read(), stream.len() as u64);
        assert_eq!(progress.taken(), 0);
        assert_eq!(progress.events(), 0);
    }

    #[test]
    fn a_writer_counts_what_it_got_and_wrote() {
        let writer = spawn_writer(Vec::new, |_| {});
        writer.send(b"one\n".to_vec());
        writer.send(b"two\n".to_vec());
        let progress = Arc::clone(&writer.progress);
        let closed = writer.close();
        while closed.pending() {
            thread::sleep(Duration::from_millis(1));
        }
        closed.join().unwrap();
        assert_eq!(progress.queued.load(Ordering::Relaxed), 8);
        assert_eq!(progress.written.load(Ordering::Relaxed), 8);
        assert_eq!(progress.done.load(Ordering::Relaxed), 8);
    }

    #[test]
    fn a_stall_counts_from_the_last_change() {
        let mut stall = Stall::new();
        thread::sleep(Duration::from_millis(30));
        assert!(stall.still_for([0; 3]) >= Duration::from_millis(30));
        assert!(stall.still_for([0, 1, 0]) < Duration::from_millis(30));
        thread::sleep(Duration::from_millis(30));
        assert!(stall.still_for([0, 1, 0]) >= Duration::from_millis(30));
        stall.restart();
        assert!(stall.still_for([0, 1, 0]) < Duration::from_millis(30));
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
        read_texpresso(raw.as_slice(), &sender, &ReadProgress::default());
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
