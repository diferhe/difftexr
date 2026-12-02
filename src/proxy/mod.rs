//! A proxy between an editor and texpresso that shows the changes against
//! an older version while the user types.
//!
//! texpresso renders a LaTeX document live and talks to the editor through
//! a line-based protocol (see texpresso's `EDITOR-PROTOCOL.md`). The editor
//! sends the text of the files that it has open, and texpresso reports
//! positions in the rendered document. The proxy sits between them:
//!
//! * It keeps the current text of each `.tex` file of the document: the
//!   editor's buffer if the editor has opened it, the file on the disk
//!   otherwise.
//! * Instead of the text itself, it gives texpresso the difference between
//!   the old version of the file and the current one, under the same name.
//!   texpresso therefore renders the marked-up document.
//! * Line numbers in SyncTeX messages refer to the marked-up text on
//!   texpresso's side and to the real text on the editor's side. The proxy
//!   translates them in both directions.
//!
//! [`Session`] holds this logic without any input or output, so that it can
//! be tested on its own.

mod buffer;
mod run;
pub mod wire;

pub use run::{root_argument, run};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::project::{self, Disk, Files};
use crate::{Options, diff};
use buffer::Buffer;
use wire::{Format, Value};

/// A message for one side of the proxy.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    ToTexpresso(Value),
    ToEditor(Value),
}

/// The state of the proxy.
pub struct Session {
    /// The directory of the root document. texpresso resolves relative
    /// paths from here, and so does the proxy.
    root_dir: PathBuf,
    /// The root document, relative to `root_dir`.
    root: PathBuf,
    /// The old version of the files.
    old: Box<dyn Files>,
    options: Options,
    format: Format,
    /// The files whose marked-up version texpresso gets, by their path
    /// relative to `root_dir`.
    files: BTreeMap<PathBuf, Tracked>,
    /// Files whose marked-up version must be sent again.
    dirty: BTreeSet<PathBuf>,
}

/// A file whose marked-up version texpresso gets.
#[derive(Debug, Default)]
struct Tracked {
    /// The editor's text, if the editor has opened the file.
    buffer: Option<Buffer>,
    /// The name the editor uses for the file, which texpresso also gets.
    name: Option<String>,
    /// For each line of the marked-up text sent last, the line of the
    /// current text that it comes from, counted from 1.
    lines: Vec<usize>,
}

impl Session {
    /// Creates a session for the root document `root` (a path as texpresso
    /// gets it). `old` gives the old version of the files, with paths
    /// relative to the root document's directory.
    pub fn new(root: &Path, old: Box<dyn Files>, options: Options, format: Format) -> Self {
        let root_dir = match root.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_owned(),
            _ => PathBuf::from("."),
        };
        let root_dir = std::fs::canonicalize(&root_dir).unwrap_or(root_dir);
        let root_name = root.file_name().map_or_else(PathBuf::new, PathBuf::from);
        Self {
            root_dir,
            root: root_name,
            old,
            options,
            format,
            files: BTreeMap::new(),
            dirty: BTreeSet::new(),
        }
    }

    /// Starts tracking the root document and the files that it includes,
    /// so that texpresso gets their marked-up versions from the start.
    pub fn start(&mut self) -> Vec<Message> {
        let disk = Disk::new(&self.root_dir);
        let included = project::read(&disk, &self.root, true)
            .map(|flattened| flattened.files)
            .unwrap_or_else(|_| vec![self.root.clone()]);
        for file in included {
            self.track(file);
        }
        self.flush()
    }

    /// Handles a message from the editor.
    pub fn from_editor(&mut self, message: Value) -> Vec<Message> {
        let verb = message.verb().unwrap_or("").to_owned();
        let args = message.args();
        let tracked_path = args
            .first()
            .and_then(Value::as_str)
            .and_then(|name| self.trackable(name).map(|path| (name.to_owned(), path)));

        match (verb.as_str(), tracked_path) {
            ("open" | "open-base64", Some((name, path))) => {
                let data = args.get(1).and_then(Value::as_str).unwrap_or("");
                let bytes = if verb == "open" {
                    Some(data.as_bytes().to_vec())
                } else {
                    wire::decode_base64(data)
                };
                let Some(bytes) = bytes else {
                    return vec![Message::ToTexpresso(message)];
                };
                let tracked = self.track(path.clone());
                tracked.buffer = Some(Buffer::new(bytes));
                tracked.name = Some(name);
                self.dirty.insert(path);
                Vec::new()
            }
            ("change" | "change-lines" | "change-range", Some((_, path)))
                if self.files.get(&path).is_some_and(|t| t.buffer.is_some()) =>
            {
                let numbers: Vec<usize> = args[1..]
                    .iter()
                    .filter_map(Value::as_int)
                    .filter_map(|n| usize::try_from(n).ok())
                    .collect();
                let data = args.last().and_then(Value::as_str).unwrap_or("");
                let buffer = self
                    .files
                    .get_mut(&path)
                    .and_then(|t| t.buffer.as_mut())
                    .expect("checked above");
                let applied = match (verb.as_str(), numbers.as_slice()) {
                    ("change", [offset, length]) => buffer.change(*offset, *length, data),
                    ("change-lines", [line, count]) => buffer.change_lines(*line, *count, data),
                    ("change-range", [sl, sc, el, ec]) => {
                        buffer.change_range(*sl, *sc, *el, *ec, data)
                    }
                    _ => false,
                };
                if applied {
                    self.dirty.insert(path);
                }
                Vec::new()
            }
            // The editor closed the file: texpresso gets the marked-up
            // version of the file on the disk. Passing on `close` would make
            // texpresso read the file without markup.
            ("close", Some((_, path))) if self.files.contains_key(&path) => {
                if let Some(tracked) = self.files.get_mut(&path) {
                    tracked.buffer = None;
                }
                self.dirty.insert(path);
                Vec::new()
            }
            ("synctex-forward", Some((name, path))) if self.files.contains_key(&path) => {
                let line = args.get(1).and_then(Value::as_int).unwrap_or(1);
                let marked_line = self.files[&path].marked_line(line.max(1) as usize);
                vec![Message::ToTexpresso(Value::message(
                    "synctex-forward",
                    vec![Value::Str(name), Value::Int(marked_line as i64)],
                    self.format,
                ))]
            }
            _ => vec![Message::ToTexpresso(message)],
        }
    }

    /// Handles a message from texpresso.
    pub fn from_texpresso(&mut self, message: Value) -> Vec<Message> {
        let args = message.args();
        match message.verb() {
            Some("synctex") => {
                let target = args
                    .first()
                    .and_then(Value::as_str)
                    .and_then(|name| self.trackable(name).map(|path| (name.to_owned(), path)));
                let line = args.get(1).and_then(Value::as_int);
                match (target, line) {
                    (Some((name, path)), Some(line)) if self.files.contains_key(&path) => {
                        let real_line = self.files[&path].real_line(line.max(1) as usize);
                        vec![Message::ToEditor(Value::message(
                            "synctex",
                            vec![
                                Value::Str(name),
                                Value::Int(real_line as i64),
                                Value::Int(0),
                            ],
                            self.format,
                        ))]
                    }
                    _ => vec![Message::ToEditor(message)],
                }
            }
            // texpresso read another source file: it needs markup too.
            Some("input-file") => {
                let path = args
                    .get(1)
                    .and_then(Value::as_str)
                    .and_then(|name| self.trackable(name));
                if let Some(path) = path
                    && !self.files.contains_key(&path)
                    && self.root_dir.join(&path).is_file()
                {
                    self.track(path);
                }
                vec![Message::ToEditor(message)]
            }
            // texpresso lost the files it was given: give them again.
            Some("reset-sync") => {
                self.dirty.extend(self.files.keys().cloned());
                vec![Message::ToEditor(message)]
            }
            _ => vec![Message::ToEditor(message)],
        }
    }

    /// Sends texpresso the new marked-up version of every file that changed.
    /// Call it after handling the messages that arrived together, so that a
    /// burst of edits leads to one comparison.
    pub fn flush(&mut self) -> Vec<Message> {
        let dirty = std::mem::take(&mut self.dirty);
        let mut messages = Vec::new();
        for path in dirty {
            if let Some(message) = self.render(&path) {
                messages.push(Message::ToTexpresso(message));
            }
        }
        messages
    }

    /// Compares the current text of `path` with its old version and returns
    /// the `open` message with the result.
    fn render(&mut self, path: &Path) -> Option<Value> {
        let tracked = self.files.get(path)?;
        let new = match &tracked.buffer {
            Some(buffer) => buffer.text(),
            None => Disk::new(&self.root_dir).read(path).ok()?,
        };
        // A file that the old version does not have counts as empty, so
        // that all of it shows as added.
        let old = self.old.read(path).unwrap_or_default();
        let result = diff(&old, &new, &self.options);
        let lines = real_lines(&result, &new);
        let name = tracked
            .name
            .clone()
            .unwrap_or_else(|| self.root_dir.join(path).display().to_string());
        self.files.get_mut(path)?.lines = lines;
        Some(Value::message(
            "open",
            vec![Value::Str(name), Value::Str(result.text)],
            self.format,
        ))
    }

    /// Starts tracking `path` if it is not tracked yet, and returns it.
    fn track(&mut self, path: PathBuf) -> &mut Tracked {
        if !self.files.contains_key(&path) {
            self.dirty.insert(path.clone());
        }
        self.files.entry(path).or_default()
    }

    /// Returns the path, relative to the root directory, of a file named
    /// `name` in a message, if it is a `.tex` file inside the root directory.
    fn trackable(&self, name: &str) -> Option<PathBuf> {
        let path = Path::new(name);
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.root_dir)
                .ok()
                .map(Path::to_owned)
                .or_else(|| {
                    let canonical = std::fs::canonicalize(path).ok()?;
                    canonical
                        .strip_prefix(&self.root_dir)
                        .ok()
                        .map(Path::to_owned)
                })?
        } else {
            path.to_owned()
        };
        let relative = normalise(&relative)?;
        let is_tex = relative.extension().is_some_and(|e| e == "tex");
        (is_tex || relative == self.root).then_some(relative)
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
    let new_starts: Vec<usize> = std::iter::once(0)
        .chain(new.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let text = &result.text;
    let mut lines = Vec::new();
    let mut start = 0;
    while start < text.len() || lines.is_empty() {
        let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        let line = &text[start..end];
        let first = start + (line.len() - line.trim_start().len());
        let source = result.source_position(first);
        lines.push(new_starts.partition_point(|&s| s <= source).max(1));
        start = end + 1;
    }
    lines
}

/// Resolves `.` and `..` in a relative path. Returns `None` if the path
/// leaves its starting directory.
fn normalise(path: &Path) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.iter().collect())
}

#[cfg(test)]
mod tests;
