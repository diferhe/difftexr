//! A proxy between an editor and texpresso that shows the changes against
//! an older version while the user types.
//!
//! texpresso renders a LaTeX document live and talks to the editor through
//! a line-based protocol (see texpresso's `EDITOR-PROTOCOL.md`). The editor
//! sends the text of the files that it has open, and texpresso reports
//! positions in the rendered document. The proxy sits between them:
//!
//! * It keeps the current text of each `.tex` file of the document. That is
//!   the editor's buffer if the editor has opened the file, and the file on
//!   the disk otherwise.
//! * Instead of the text itself, it gives texpresso the difference between
//!   the old version of the file and the current one, under the name that
//!   texpresso uses for the file. texpresso therefore renders the marked-up
//!   document.
//! * Line numbers in SyncTeX messages refer to the marked-up text on
//!   texpresso's side and to the real text on the editor's side. The proxy
//!   translates them in both directions.
//! * Line numbers of TeX errors and warnings in texpresso's `out` and `log`
//!   streams are translated back to the real text when the proxy can tell
//!   which tracked file TeX was reading.
//!
//! The proxy's session logic can be tested independently of input and output.

mod buffer;
mod log;
mod run;
mod wire;

pub use run::{root_argument, run};

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::project::{self, Disk, Files, directory_of, line_at, line_starts, path_for_tex, tidy};
use crate::{Options, align::Budget, diff_with_budget};
use buffer::Buffer;
use wire::{Format, Value};

/// A message for one side of the proxy.
#[derive(Debug, Clone, PartialEq)]
enum Message {
    ToTexpresso(Value),
    ToEditor(Value),
    /// A line that is passed on to texpresso exactly as it came, without its
    /// line break.
    RawToTexpresso(Vec<u8>),
    /// Bytes that are passed on to the editor exactly as they came, such as
    /// an image of the headless preview.
    RawToEditor(Vec<u8>),
}

/// The state of the proxy.
struct Session {
    /// The directory of the root document, with symbolic links resolved.
    /// texpresso resolves the names of files from here.
    root_dir: PathBuf,
    /// The root document, relative to `root_dir`.
    root: PathBuf,
    /// Directories given to texpresso with `-I`, where it also looks for
    /// files.
    include_dirs: Vec<PathBuf>,
    /// The old version of the files, with paths relative to `root_dir`.
    old: Box<dyn Files>,
    options: Options,
    format: Format,
    /// The files whose marked-up version texpresso gets, by their path
    /// relative to `root_dir`. The path may start with `..`.
    files: BTreeMap<PathBuf, Tracked>,
    /// Files whose marked-up version must be sent again.
    dirty: BTreeSet<PathBuf>,
    /// The state of texpresso's `out` and `log` streams.
    streams: log::Streams,
    /// Warnings for the user that have not been taken yet.
    warnings: Vec<String>,
    /// Every warning given so far. A file is compared again after each
    /// edit, and the same problem is reported only once.
    warned: BTreeSet<String>,
}

/// A file whose marked-up version texpresso gets.
#[derive(Debug, Default)]
struct Tracked {
    /// The editor's text, if the editor has opened the file.
    buffer: Option<Buffer>,
    /// The name that the editor uses for the file.
    editor_name: Option<String>,
    /// The names under which texpresso reads the file, such as
    /// `/doc/ch.tex` and `/doc/chapters/../ch.tex`. Each gets the marked-up
    /// text.
    names: BTreeSet<String>,
    /// The name that texpresso used last, for forward search.
    latest_name: Option<String>,
    /// For each line of the marked-up text sent last, the line of the
    /// current text that it comes from, counted from 1.
    lines: Vec<usize>,
    /// The byte where each line of the marked-up text sent last starts.
    line_starts: Vec<usize>,
}

impl Session {
    /// Creates a session for the root document `root` (a path as texpresso
    /// gets it). `old` gives the old version of the files, with paths
    /// relative to the directory of the root document after symbolic links
    /// are resolved.
    fn new(root: &Path, old: Box<dyn Files>, options: Options, format: Format) -> Self {
        // texpresso resolves symbolic links in the whole root path.
        let root = canonical_for_wire(root.to_owned());
        let root_dir = directory_of(&root);
        let root_name = root.file_name().map_or_else(PathBuf::new, PathBuf::from);
        Self {
            root_dir,
            root: root_name,
            include_dirs: Vec::new(),
            old,
            options,
            format,
            files: BTreeMap::new(),
            dirty: BTreeSet::new(),
            streams: log::Streams::default(),
            warnings: Vec::new(),
            warned: BTreeSet::new(),
        }
    }

    /// Returns the warnings for the user that arrived since the last call.
    /// The session does no output itself, so the caller shows them.
    fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// Adds a warning for the user, unless the same one was given before.
    fn warn(&mut self, message: String) {
        if self.warned.insert(message.clone()) {
            self.warnings.push(message);
        }
    }

    /// Sets the directories that texpresso gets with `-I`.
    fn set_include_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.include_dirs = dirs.into_iter().map(canonical_for_wire).collect();
    }

    /// Starts tracking the root document and the files that it includes,
    /// so that texpresso gets their marked-up versions from the start.
    fn start(&mut self) -> Vec<Message> {
        let disk = Disk::new(&self.root_dir);
        let included = project::read(&disk, &self.root, true)
            .map(|flattened| flattened.files)
            .unwrap_or_else(|_| vec![self.root.clone()]);
        for file in included {
            let name = self.wire_name(&file);
            self.track(tidy(&file), name);
        }
        self.flush()
    }

    /// Handles a message from the editor.
    fn handle_editor(&mut self, message: Value) -> Vec<Message> {
        let verb = message.verb().unwrap_or("").to_owned();
        // Forward searches name a file and a line of the text as it is
        // now. `preview-search` and `preview-search-precise` come from the
        // headless preview of the texpresso fork for VS Code.
        match verb.as_str() {
            "synctex-forward" => return self.forward_search(message, 0, None),
            "preview-search" => return self.forward_search(message, 1, None),
            "preview-search-precise" => return self.forward_search(message, 1, Some(4)),
            "preview-prepare" => return self.prepare_edit(message),
            _ => {}
        }
        let args = message.args();
        let named = args
            .first()
            .and_then(Value::as_str)
            .and_then(|name| self.source_of(name).map(|source| (name.to_owned(), source)));
        let Some((name, source)) = named else {
            return self.pass_editor_message(&verb, message);
        };

        match verb.as_str() {
            // A file outside the document directory is only marked up once
            // the document is known to use it. Other files that the editor
            // has open stay as they are.
            "open" | "open-base64"
                if args.len() == 2
                    && (self.files.contains_key(&source) || !source.starts_with("..")) =>
            {
                let bytes = if verb == "open" {
                    args[1].as_bytes().map(<[u8]>::to_vec)
                } else {
                    args[1].as_bytes().and_then(wire::decode_base64)
                };
                let Some(bytes) = bytes else {
                    return vec![Message::ToTexpresso(message)];
                };
                let wire_name = self.wire_name(&source);
                let tracked = self.track(source.clone(), wire_name);
                tracked.buffer = Some(Buffer::new(bytes));
                tracked.editor_name = Some(name);
                self.dirty.insert(source);
                Vec::new()
            }
            "change" | "change-lines" | "change-range" if self.files.contains_key(&source) => {
                let edited = self
                    .files
                    .get_mut(&source)
                    .and_then(|tracked| tracked.buffer.as_mut())
                    .is_some_and(|buffer| apply_edit(buffer, &verb, args));
                // An edit of a file that the editor has not opened cannot be
                // applied, because its offsets refer to text that the proxy
                // does not have. It must not reach texpresso either, because
                // there it would change the marked-up text.
                if edited {
                    self.dirty.insert(source);
                }
                Vec::new()
            }
            // The editor closed the file, so texpresso gets the marked-up
            // version of the file on the disk. Passing on `close` would make
            // texpresso read the file without markup.
            "close" if args.len() == 1 && self.files.contains_key(&source) => {
                if let Some(tracked) = self.files.get_mut(&source) {
                    tracked.buffer = None;
                }
                self.dirty.insert(source);
                Vec::new()
            }
            _ => self.pass_editor_message(&verb, message),
        }
    }

    /// Translates a forward search. The file name is argument `path`, the
    /// line the argument after it, and `column`, if given, the argument that
    /// holds a column, which no longer applies in the marked-up text.
    fn forward_search(
        &mut self,
        message: Value,
        path: usize,
        column: Option<usize>,
    ) -> Vec<Message> {
        // The line refers to the text as it is now, so texpresso must have
        // its marked-up version before the search.
        let mut messages = self.flush();
        let Value::List(mut items) = message else {
            messages.push(Message::ToTexpresso(message));
            return messages;
        };
        // `items[0]` is the verb, so argument `i` is `items[i + 1]`.
        let resolved = items
            .get(path + 1)
            .and_then(Value::as_str)
            .and_then(|name| self.tracked_for_editor(name));
        let line = items.get(path + 2).and_then(Value::as_int);
        if let (Some((tracked, target)), Some(line)) = (resolved, line) {
            let marked = tracked.marked_line(line.max(1) as usize) as i64;
            items[path + 1] = Value::Str(target);
            items[path + 2] = Value::Int(marked);
            if let Some(slot) = column.and_then(|c| items.get_mut(c + 1)) {
                *slot = Value::Int(0);
            }
        }
        messages.push(Message::ToTexpresso(Value::List(items)));
        messages
    }

    /// Translates `["preview-prepare", id, path, offset, revision,
    /// sequence]`, with which the headless preview asks texpresso to get
    /// ready for an edit at byte `offset` of the editor's text. The offset
    /// becomes the start of the first marked-up line that comes from the
    /// same line. That point lies at or before the edit in the marked-up
    /// text, so texpresso prepares from a point that the edit does not
    /// change.
    fn prepare_edit(&mut self, message: Value) -> Vec<Message> {
        let mut messages = self.flush();
        let Value::List(mut items) = message else {
            messages.push(Message::ToTexpresso(message));
            return messages;
        };
        // `items[0]` is the verb, so argument `i` is `items[i + 1]`.
        let resolved = items
            .get(2)
            .and_then(Value::as_str)
            .and_then(|name| self.tracked_for_editor(name));
        let offset = items.get(3).and_then(Value::as_int);
        if let (Some((tracked, target)), Some(offset)) = (resolved, offset) {
            let real = tracked
                .buffer
                .as_ref()
                .map_or(1, |buffer| buffer.line_at(offset.max(0) as usize));
            let marked = tracked.marked_line(real);
            let start = tracked.line_starts.get(marked - 1).copied().unwrap_or(0);
            items[2] = Value::Str(target);
            items[3] = Value::Int(start as i64);
        }
        messages.push(Message::ToTexpresso(Value::List(items)));
        messages
    }

    /// Passes on a message from the editor that the proxy does not change.
    /// texpresso first gets the marked-up text of any pending edits, so that
    /// a message such as a preview barrier, which marks a point in the
    /// sequence of edits, arrives after them.
    fn pass_editor_message(&mut self, verb: &str, message: Value) -> Vec<Message> {
        if verb == "rescan" {
            // texpresso does not check the disk for files that it has from
            // the proxy, so the proxy reads them again itself.
            let on_disk: Vec<PathBuf> = self
                .files
                .iter()
                .filter(|(_, tracked)| tracked.buffer.is_none())
                .map(|(source, _)| source.clone())
                .collect();
            self.dirty.extend(on_disk);
        }
        let mut messages = self.flush();
        messages.push(Message::ToTexpresso(message));
        messages
    }

    /// Translates the header of an image of the headless preview. Its
    /// `annotations.figures` list the TikZ pictures on the page, each with
    /// a `file`, the `line` of its `\begin` and the line after its `\end`
    /// as `endLine`. The extension looks these lines up in the editor's
    /// text, so they are mapped back to it. A picture whose range maps to
    /// no lines is left out.
    fn image_header(&self, mut header: Value) -> Value {
        let figures = match &mut header {
            Value::List(items) => items
                .get_mut(1)
                .and_then(|info| info.member_mut("annotations"))
                .and_then(|annotations| annotations.member_mut("figures")),
            _ => None,
        };
        let Some(Value::List(figures)) = figures else {
            return header;
        };
        figures.retain_mut(|figure| {
            let translated = (|| {
                let name = figure.member("file")?.as_str()?;
                let line = figure.member("line")?.as_int()?;
                let end = figure.member("endLine")?.as_int()?;
                let (tracked, name) = self.tracked_for_texpresso(name)?;
                let line = tracked.real_line(line.max(1) as usize);
                let end = tracked.real_line((end - 1).max(1) as usize) + 1;
                Some((name, line, end))
            })();
            let Some((name, line, end)) = translated else {
                return true;
            };
            if end <= line {
                return false;
            }
            for (key, value) in [
                ("file", Value::Str(name)),
                ("line", Value::Int(line as i64)),
                ("endLine", Value::Int(end as i64)),
            ] {
                if let Some(slot) = figure.member_mut(key) {
                    *slot = value;
                }
            }
            true
        });
        header
    }

    /// Handles a message from texpresso.
    fn handle_texpresso(&mut self, message: Value) -> Vec<Message> {
        let args = message.args();
        match message.verb() {
            Some("synctex") => {
                let translated = args
                    .first()
                    .and_then(Value::as_str)
                    .zip(args.get(1).and_then(Value::as_int))
                    .and_then(|(name, line)| self.translate_to_editor(name, line));
                match translated {
                    Some((name, real_line)) => {
                        // The column refers to the marked-up line, so it is
                        // reported as unknown (-1). Further fields, such as
                        // the clicked word that the texpresso fork adds, are
                        // kept.
                        let mut fields = vec![
                            Value::Str(name),
                            Value::Int(real_line as i64),
                            Value::Int(-1),
                        ];
                        fields.extend(args.iter().skip(3).cloned());
                        vec![Message::ToEditor(Value::message(
                            "synctex",
                            fields,
                            self.format,
                        ))]
                    }
                    None => vec![Message::ToEditor(message)],
                }
            }
            // The answer to an inverse search of the headless preview:
            // `[verb, id, revision, sequence, page, location]`, where the
            // location is an object with `file`, `line`, `column` and `word`.
            Some("preview-inverse-result") => {
                let Value::List(mut items) = message else {
                    return vec![Message::ToEditor(message)];
                };
                let translated = items.get(5).and_then(|location| {
                    let name = location.member("file")?.as_str()?;
                    let line = location.member("line")?.as_int()?;
                    self.translate_to_editor(name, line)
                });
                if let (Some((name, line)), Some(location)) = (translated, items.get_mut(5)) {
                    if let Some(file) = location.member_mut("file") {
                        *file = Value::Str(name);
                    }
                    if let Some(slot) = location.member_mut("line") {
                        *slot = Value::Int(line as i64);
                    }
                    if let Some(slot) = location.member_mut("column") {
                        *slot = Value::Int(-1);
                    }
                }
                vec![Message::ToEditor(Value::List(items))]
            }
            // texpresso read a source file, so that name needs markup too.
            Some("input-file") => {
                if let Some(name) = args.get(1).and_then(Value::as_str)
                    && let Some(source) = self.source_of(name)
                    && self.root_dir.join(&source).is_file()
                {
                    let wire_name = self.wire_name(Path::new(name));
                    let known = self
                        .files
                        .get(&source)
                        .is_some_and(|t| t.names.contains(&wire_name));
                    let tracked = self.track(source.clone(), wire_name.clone());
                    tracked.latest_name = Some(wire_name);
                    if !known {
                        self.dirty.insert(source);
                    }
                }
                vec![Message::ToEditor(message)]
            }
            // texpresso lost the files that it was given, so it gets them
            // again.
            Some("reset-sync") => {
                self.dirty.extend(self.files.keys().cloned());
                vec![Message::ToEditor(message)]
            }
            Some("append" | "truncate" | "append-lines" | "truncate-lines") => {
                let mut streams = std::mem::take(&mut self.streams);
                let messages = streams.handle(message, self.format, self);
                self.streams = streams;
                messages
            }
            _ => vec![Message::ToEditor(message)],
        }
    }

    /// Sends texpresso the new marked-up version of every file that changed.
    /// Call it after handling the messages that arrived together, so that a
    /// burst of edits leads to one comparison.
    fn flush(&mut self) -> Vec<Message> {
        if self.dirty.is_empty() {
            return Vec::new();
        }
        self.flush_with_budget(Budget::new(self.options.time_limit))
    }

    fn flush_with_budget(&mut self, budget: Budget) -> Vec<Message> {
        let dirty = std::mem::take(&mut self.dirty);
        let mut root_commands: Option<Vec<crate::TextCommand>> = None;
        let mut messages = Vec::new();
        for source in dirty {
            let extra = if source == self.root {
                &[][..]
            } else {
                root_commands
                    .get_or_insert_with(|| self.root_text_commands())
                    .as_slice()
            };
            messages.extend(self.render(&source, budget, extra));
        }
        messages
    }

    /// Returns the macros with a text argument that the preamble of the root
    /// document defines, as the editor or the disk has it now.
    fn root_text_commands(&self) -> Vec<crate::TextCommand> {
        let text = match self.files.get(&self.root).and_then(|t| t.buffer.as_ref()) {
            Some(buffer) => buffer.text(),
            None => Disk::new(&self.root_dir)
                .read(&self.root)
                .unwrap_or_default(),
        };
        crate::preamble_of(&text).map_or_else(Vec::new, crate::text_commands)
    }

    /// Compares the current text of `source` with its old version and
    /// returns an `open` message with the result for each name of the file.
    /// A file that is gone from the disk is closed and no longer tracked.
    fn render(
        &mut self,
        source: &Path,
        budget: Budget,
        root_text_commands: &[crate::TextCommand],
    ) -> Vec<Message> {
        let Some(tracked) = self.files.get(source) else {
            return Vec::new();
        };
        let new = match &tracked.buffer {
            Some(buffer) => buffer.text(),
            None => match Disk::new(&self.root_dir).read(source) {
                Ok(text) => text,
                Err(_) => {
                    let tracked = self.files.remove(source).expect("checked above");
                    let format = self.format;
                    return tracked
                        .names
                        .into_iter()
                        .map(|name| {
                            let close = Value::message("close", vec![Value::Str(name)], format);
                            Message::ToTexpresso(close)
                        })
                        .collect();
                }
            },
        };
        // A file that the old version does not have counts as empty, so
        // that all of it shows as added. Any other error is reported, and
        // the file is shown without changes, because showing all of it as
        // added would claim something that is not known.
        let old = match self.old.read(source) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                self.warn(format!(
                    "cannot read the old version of {}: {error}; it is shown without changes",
                    source.display()
                ));
                new.clone()
            }
        };
        // A file that the root document includes has no preamble of its
        // own, so its macros with text arguments come from the root's.
        let options = if root_text_commands.is_empty() {
            self.options.clone()
        } else {
            let mut options = self.options.clone();
            options.text_commands.extend_from_slice(root_text_commands);
            options
        };
        let result = diff_with_budget(&old, &new, &options, None, budget);
        let lines = real_lines(&result, &new);
        let format = self.format;
        let tracked = self.files.get_mut(source).expect("checked above");
        tracked.lines = lines;
        tracked.line_starts = line_starts(&result.text);
        tracked
            .names
            .iter()
            .map(|name| {
                Message::ToTexpresso(Value::message(
                    "open",
                    vec![Value::Str(name.clone()), Value::Str(result.text.clone())],
                    format,
                ))
            })
            .collect()
    }

    /// Starts tracking `source` if it is not tracked yet, and adds `name` to
    /// the names that texpresso uses for it.
    fn track(&mut self, source: PathBuf, name: String) -> &mut Tracked {
        if !self.files.contains_key(&source) {
            self.dirty.insert(source.clone());
        }
        let tracked = self.files.entry(source).or_default();
        tracked.names.insert(name);
        tracked
    }

    /// Returns the name under which texpresso knows the file at `relative`
    /// (relative to the root directory). It is the root directory joined
    /// with `relative`, without resolving `..`. texpresso accepts such
    /// absolute names, but not relative ones.
    fn wire_name(&self, relative: &Path) -> String {
        String::from_utf8_lossy(&path_for_tex(&self.root_dir.join(relative))).into_owned()
    }

    /// Returns the identity of the file named `name` in a message: its path
    /// relative to the root directory, with `.` and `..` resolved where
    /// possible. A name that texpresso resolves through a `-I` directory
    /// leads to the file there. Only `.tex` files and the root document are
    /// tracked.
    fn source_of(&self, name: &str) -> Option<PathBuf> {
        let path = Path::new(name);
        let relative = if path.is_absolute() {
            relative_to(path, &self.root_dir)?
        } else if path.has_root() {
            return None;
        } else {
            path.to_owned()
        };
        let mut source = tidy(&relative);
        if !self.root_dir.join(&source).is_file() {
            let found = self
                .include_dirs
                .iter()
                .map(|dir| dir.join(&relative))
                .find(|candidate| candidate.is_file());
            if let Some(found) = found.and_then(|p| relative_to(&p, &self.root_dir)) {
                source = tidy(&found);
            }
        }
        let is_tex = source.extension().is_some_and(|e| e == "tex");
        (is_tex || source == self.root).then_some(source)
    }

    /// Looks up a tracked file named by the editor and returns its state
    /// together with the name that texpresso uses for it.
    fn tracked_for_editor(&self, name: &str) -> Option<(&Tracked, String)> {
        let source = self.source_of(name)?;
        let tracked = self.files.get(&source)?;
        let target = tracked
            .latest_name
            .clone()
            .unwrap_or_else(|| self.wire_name(&source));
        Some((tracked, target))
    }

    /// Looks up a tracked file named by texpresso and returns its state
    /// together with the name that the editor uses for it.
    fn tracked_for_texpresso(&self, name: &str) -> Option<(&Tracked, String)> {
        let source = self.source_of(name)?;
        let tracked = self.files.get(&source)?;
        let editor_name = tracked
            .editor_name
            .clone()
            .unwrap_or_else(|| name.to_owned());
        Some((tracked, editor_name))
    }

    /// Maps a file name and 1-based marked-up line from texpresso back to the
    /// editor's file name and current line.
    fn translate_to_editor(&self, name: &str, marked_line: i64) -> Option<(String, usize)> {
        let (tracked, editor_name) = self.tracked_for_texpresso(name)?;
        Some((editor_name, tracked.real_line(marked_line.max(1) as usize)))
    }
}

impl log::Lookup for Session {
    fn tracked_source(&self, name: &str) -> Option<PathBuf> {
        if let Some(source) = self.source_of(name)
            && self.files.contains_key(&source)
        {
            return Some(source);
        }
        self.files
            .iter()
            .find(|(_, tracked)| {
                tracked.names.contains(name) || tracked.editor_name.as_deref() == Some(name)
            })
            .map(|(source, _)| source.clone())
    }

    fn real_line(&self, source: &Path, marked: usize) -> Option<usize> {
        if marked == 0 {
            return None;
        }
        self.files
            .get(source)
            .map(|tracked| tracked.real_line(marked))
    }
}

/// Applies an edit message to `buffer`, with the arguments that texpresso
/// expects. Returns false if the message is malformed or the edit invalid.
fn apply_edit(buffer: &mut Buffer, verb: &str, args: &[Value]) -> bool {
    let int = |i: usize| args.get(i).and_then(Value::as_int);
    let bytes = |i: usize| args.get(i).and_then(Value::as_bytes);
    match (verb, args.len()) {
        ("change", 4) => match (int(1), int(2), bytes(3)) {
            (Some(offset), Some(length), Some(data)) => buffer.change(offset, length, data),
            _ => false,
        },
        ("change-lines", 4) => match (int(1), int(2), bytes(3)) {
            (Some(line), Some(count), Some(data)) => buffer.change_lines(line, count, data),
            _ => false,
        },
        ("change-range", 6) => match (int(1), int(2), int(3), int(4), bytes(5)) {
            (Some(sl), Some(sc), Some(el), Some(ec), Some(data)) => {
                buffer.change_range(sl, sc, el, ec, data)
            }
            _ => false,
        },
        _ => false,
    }
}

impl Tracked {
    /// Returns the line of the current text that line `marked` of the
    /// marked-up text comes from.
    fn real_line(&self, marked: usize) -> usize {
        self.lines
            .get(marked - 1)
            .or(self.lines.last())
            .copied()
            .unwrap_or(marked)
    }

    /// Returns the first line of the marked-up text that comes from line
    /// `real` of the current text, or the closest line after it.
    fn marked_line(&self, real: usize) -> usize {
        self.lines
            .iter()
            .position(|&line| line >= real)
            .map_or(self.lines.len().max(1), |index| index + 1)
    }
}

/// Returns, for each line of the marked-up text, the line of `new` that it
/// comes from, counted from 1.
fn real_lines(result: &crate::Diff, new: &str) -> Vec<usize> {
    let new_starts = line_starts(new);
    result
        .line_source_positions()
        .into_iter()
        .map(|source| line_at(&new_starts, source))
        .collect()
}

fn canonical_for_wire(path: PathBuf) -> PathBuf {
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    #[cfg(windows)]
    let path = PathBuf::from(String::from_utf8_lossy(&path_for_tex(&path)).into_owned());
    path
}

/// Returns `path` relative to `base`, with `..` where `path` lies outside
/// `base`. Both must be absolute.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || !base.is_absolute() {
        return None;
    }
    let path = tidy(path);
    let base = tidy(base);
    let path: Vec<Component> = path.components().collect();
    let base: Vec<Component> = base.components().collect();
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut relative = PathBuf::new();
    for _ in common..base.len() {
        relative.push("..");
    }
    for component in &path[common..] {
        relative.push(component);
    }
    Some(relative)
}

#[cfg(test)]
mod tests;
