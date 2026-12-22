//! Reads the files of one version of a document and inlines the files that
//! it includes.
//!
//! A version comes either from the disk or from a git revision, and both
//! are read through [`Files`]. [`read`] can replace `\input`, `\include` and
//! `\subfile` with the contents of the files they name, so that a document
//! split over several files can be compared as one.

mod binary;

pub use binary::{ChildReader, FileError, Probe, hash_reader};

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::lex::{self, TokenKind};
use crate::parse::{self, Arg, ArgKind, Node, NodeKind};

/// A source of files for one version of a document. Relative paths are
/// relative to the directory of the main file, which is also where LaTeX
/// looks for included files.
pub trait Files {
    /// Reads a text file.
    fn read(&self, path: &Path) -> io::Result<String>;

    /// Reads an included file whose text is only used to find more includes.
    fn read_skipped(&self, path: &Path) -> Option<String> {
        self.read(path).ok()
    }

    /// Opens a file as bytes, such as an image, and streams it.
    fn open_binary(&self, path: &Path) -> Result<Box<dyn Read + '_>, FileError>;

    /// Says for each path whether a file is there, as for [`Files::read`].
    /// This opens each file in turn. A source that can answer for many paths
    /// at once should do so instead.
    fn probe(&self, paths: &[&Path]) -> Vec<Probe> {
        paths
            .iter()
            .map(|path| Probe::from(self.open_binary(path)))
            .collect()
    }

    /// Hashes each file with BLAKE3, as [`hash_reader`] does. This opens each
    /// file in turn. A source that can read many files at once should do so
    /// instead.
    fn digests(&self, paths: &[&Path]) -> Vec<Result<[u8; 32], String>> {
        paths
            .iter()
            .map(|path| {
                let mut reader = self.open_binary(path).map_err(|e| e.to_string())?;
                hash_reader(&mut reader).map_err(|e| e.to_string())
            })
            .collect()
    }
}

/// Files on the disk, relative to a directory.
#[derive(Debug, Clone)]
pub struct Disk {
    root: PathBuf,
}

impl Disk {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Files for Disk {
    fn read(&self, path: &Path) -> io::Result<String> {
        let bytes = std::fs::read(self.root.join(path))?;
        String::from_utf8(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not valid UTF-8", path.display()),
            )
        })
    }

    fn read_skipped(&self, path: &Path) -> Option<String> {
        // The check in open_binary keeps this scan from opening pipes or devices.
        let mut reader = self.open_binary(path).ok()?;
        let mut text = String::new();
        reader.read_to_string(&mut text).ok()?;
        Some(text)
    }

    fn open_binary(&self, path: &Path) -> Result<Box<dyn Read + '_>, FileError> {
        let full = self.root.join(path);
        // The type is checked before opening, because opening a named pipe
        // can wait forever, and reading a device may never reach an end.
        match std::fs::metadata(&full) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(FileError::Unsupported(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
            // A path through a file, such as `fig.pdf/x`, does not exist
            // either.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(FileError::NotFound);
            }
            Err(error) => return Err(FileError::Read(error)),
        }
        match std::fs::File::open(&full) {
            Ok(file) => Ok(Box::new(file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(FileError::NotFound),
            Err(error) => Err(FileError::Read(error)),
        }
    }
}

type CachedRead = Result<String, (io::ErrorKind, String)>;

/// Files as they were in one git commit.
#[derive(Debug, Clone)]
pub struct GitRevision {
    /// The top directory of the repository.
    top: PathBuf,
    /// The directory of the main file, relative to `top`.
    prefix: PathBuf,
    /// The commit, as an object ID, so that every file comes from the same
    /// commit even if a branch moves meanwhile.
    commit: String,
    /// Cached results of reading repository-relative paths from `commit`.
    /// Each path is read from git once and keeps that first result. Git
    /// applies replacement objects (see `git replace`) as usual. So if a
    /// replace ref is added, changed or removed during a session, paths
    /// that were already read keep the old result, while a path that is
    /// read for the first time afterwards can see the change.
    cache: Arc<Mutex<HashMap<String, CachedRead>>>,
}

impl GitRevision {
    /// Opens `revision` of the repository that contains `dir`. Paths given
    /// to [`Files::read`] are then relative to `dir`.
    ///
    /// `dir` does not need to exist any more: the repository is found from
    /// its closest existing parent.
    pub fn open(dir: &Path, revision: &str) -> io::Result<Self> {
        let mut existing = dir.to_owned();
        let mut missing = Vec::new();
        while !existing.is_dir() {
            let Some(name) = existing.file_name() else {
                break;
            };
            missing.push(name.to_owned());
            existing = directory_of(&existing);
        }
        let top = git_line(&existing, &["rev-parse", "--show-toplevel"])?;
        let mut prefix = PathBuf::from(git_line(&existing, &["rev-parse", "--show-prefix"])?);
        prefix.extend(missing.iter().rev());

        let not_a_commit = || {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{revision} is not a git commit"),
            )
        };
        let object = git_line(
            &existing,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                revision,
            ],
        )
        .map_err(|_| not_a_commit())?;
        let commit = git_line(
            &existing,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{object}^{{commit}}"),
            ],
        )
        .map_err(|_| not_a_commit())?;
        Ok(Self {
            top: PathBuf::from(top),
            prefix,
            commit,
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Returns the path inside the repository that `path` refers to.
    fn repository_path(&self, path: &Path) -> io::Result<String> {
        let joined = if path.is_absolute() {
            #[cfg(windows)]
            let ordinary = PathBuf::from(String::from_utf8_lossy(&path_for_tex(path)).into_owned());
            #[cfg(windows)]
            let path = ordinary.as_path();
            path.strip_prefix(&self.top).map(Path::to_owned).ok()
        } else {
            Some(self.prefix.join(path))
        };
        let inside = joined.and_then(|p| normalise(&p)).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is outside the repository", path.display()),
            )
        })?;
        Ok(inside
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"))
    }

    /// Returns the submodule that contains `path`, if any. Git cannot show
    /// files inside a submodule from the parent repository.
    fn submodule_of(&self, path: &str) -> Option<String> {
        let mut ancestor = path;
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            ancestor = parent;
            let entry = git(&self.top, &["ls-tree", &self.commit, "--", ancestor]).ok()?;
            if entry.starts_with("160000 ") {
                return Some(ancestor.to_owned());
            }
        }
        None
    }

    /// Turns the error of a failed `git cat-file blob` for `path` into the
    /// error that [`Files::read`] returns. Only a path that the commit does
    /// not have becomes [`io::ErrorKind::NotFound`]. Any other failure, such
    /// as a missing commit or a broken repository, stays a read error, so
    /// that the caller does not take the file as absent.
    fn explain_failed_read(&self, path: &str, error: io::Error) -> io::Error {
        // Git printed the file, but it is not UTF-8. The file is there.
        if error.kind() == io::ErrorKind::InvalidData {
            return error;
        }
        if let Some(submodule) = self.submodule_of(path) {
            return io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{path} is inside the submodule {submodule}, which difftexr cannot read from git"
                ),
            );
        }
        // `git ls-tree` prints nothing for a path that the commit lacks. It
        // fails if the commit or the repository is gone.
        match git(&self.top, &["ls-tree", &self.commit, "--", path]) {
            Ok(entry) if entry.is_empty() => {
                io::Error::new(io::ErrorKind::NotFound, error.to_string())
            }
            _ => error,
        }
    }
}

impl Files for GitRevision {
    fn read(&self, path: &Path) -> io::Result<String> {
        let path = self.repository_path(path)?;
        if let Ok(cache) = self.cache.lock()
            && let Some(cached) = cache.get(&path)
        {
            return match cached {
                Ok(text) => Ok(text.clone()),
                Err((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            };
        }
        // `git cat-file blob` takes only an object name and never a path
        // pattern, so a name such as `missing[ab].tex` stays one name.
        // Everything after the colon that follows the commit is the path,
        // also when it starts with a colon.
        let result = git(
            &self.top,
            &["cat-file", "blob", &format!("{}:{path}", self.commit)],
        )
        .map_err(|error| self.explain_failed_read(&path, error));
        let cacheable = match &result {
            Ok(_) => true,
            // The commit is an immutable object ID, so a path that it lacks
            // stays missing. Other failures, such as a git program that
            // cannot start, may go away, so they are tried again.
            Err(error) => matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::NotFound
            ),
        };
        if cacheable && let Ok(mut cache) = self.cache.lock() {
            let entry = match &result {
                Ok(text) => Ok(text.clone()),
                Err(error) => Err((error.kind(), error.to_string())),
            };
            cache.insert(path, entry);
        }
        result
    }

    fn open_binary(&self, path: &Path) -> Result<Box<dyn Read + '_>, FileError> {
        let name = self.blobs(&[path]).remove(0)?;
        Ok(Box::new(binary::open_blob(&self.top, &name)?))
    }

    fn probe(&self, paths: &[&Path]) -> Vec<Probe> {
        self.blobs(paths).into_iter().map(Probe::from).collect()
    }

    fn digests(&self, paths: &[&Path]) -> Vec<Result<[u8; 32], String>> {
        self.blobs(paths)
            .into_iter()
            .map(|blob| {
                let name = blob.map_err(|e| e.to_string())?;
                let mut reader = binary::open_blob(&self.top, &name).map_err(|e| e.to_string())?;
                hash_reader(&mut reader).map_err(|e| e.to_string())
            })
            .collect()
    }
}

impl GitRevision {
    /// Finds the commit-qualified name of each blob, asking git about all
    /// paths at once.
    fn blobs(&self, paths: &[&Path]) -> Vec<Result<String, FileError>> {
        let mut results: Vec<Result<String, FileError>> = Vec::with_capacity(paths.len());
        let mut asked = Vec::new();
        for path in paths {
            if climbs_back(path) {
                results.push(Err(FileError::Unsupported(format!(
                    "{} goes into a directory and back out with .., which a symbolic link would change",
                    path.display()
                ))));
                continue;
            }
            match self.repository_path(path) {
                // Names go to git one per line, so a line break cannot be sent.
                Ok(path) if path.contains(['\n', '\r']) => {
                    results.push(Err(FileError::Unsupported(
                        "a path with a line break cannot be read from git".to_owned(),
                    )))
                }
                Ok(path) => {
                    asked.push((results.len(), path));
                    results.push(Err(FileError::NotFound));
                }
                Err(error) => results.push(Err(FileError::Unsupported(error.to_string()))),
            }
        }
        let name = |path: &str| format!("{}:{path}", self.commit);
        let names: Vec<String> = asked.iter().map(|(_, path)| name(path)).collect();
        let entries = match self.batch(&names) {
            Ok(entries) => entries,
            Err(error) => {
                let message = error.to_string();
                for (index, _) in &asked {
                    results[*index] = Err(failed(&message));
                }
                return results;
            }
        };
        let mut missing = Vec::new();
        for ((index, path), entry) in asked.iter().zip(entries) {
            results[*index] = match entry {
                binary::Entry::Object { mode, kind } => match (mode.as_str(), kind.as_str()) {
                    ("120000", _) => Err(FileError::Unsupported(format!(
                        "{path} is a symbolic link in git"
                    ))),
                    (_, "blob") => Ok(name(path)),
                    (_, "tree") => Err(FileError::Unsupported(format!("{path} is a directory"))),
                    _ => Err(FileError::Unsupported(format!("{path} is a submodule"))),
                },
                binary::Entry::Submodule => {
                    Err(FileError::Unsupported(format!("{path} is a submodule")))
                }
                binary::Entry::Missing => {
                    missing.push((*index, path));
                    Err(FileError::NotFound)
                }
            };
        }
        // Git does not follow a symbolic link or enter a submodule on the way
        // to a file, as the disk would. A path through one is not known to be
        // missing.
        let mut ancestors: Vec<&str> = missing
            .iter()
            .flat_map(|(_, path)| path.match_indices('/').map(|(slash, _)| &path[..slash]))
            .collect();
        ancestors.sort_unstable();
        ancestors.dedup();
        if ancestors.is_empty() {
            return results;
        }
        let names: Vec<String> = ancestors.iter().map(|a| name(a)).collect();
        let entries = match self.batch(&names) {
            Ok(entries) => entries,
            Err(error) => {
                let message = error.to_string();
                for (index, _) in &missing {
                    results[*index] = Err(failed(&message));
                }
                return results;
            }
        };
        let special: Vec<&str> = ancestors
            .iter()
            .zip(entries)
            .filter(|(_, entry)| match entry {
                binary::Entry::Submodule => true,
                binary::Entry::Object { mode, .. } => mode == "120000" || mode == "160000",
                binary::Entry::Missing => false,
            })
            .map(|(ancestor, _)| *ancestor)
            .collect();
        for (index, path) in missing {
            if let Some(ancestor) = special
                .iter()
                .find(|a| path.starts_with(**a) && path[a.len()..].starts_with('/'))
            {
                results[index] = Err(FileError::Unsupported(format!(
                    "{path} lies under {ancestor}, which is a symbolic link or a submodule in git"
                )));
            }
        }
        results
    }
}

impl GitRevision {
    /// Asks git about `names` in one run, after the commit itself. Git says
    /// that a path is missing also when the commit is gone, so a missing
    /// commit makes the whole batch fail instead.
    fn batch(&self, names: &[String]) -> Result<Vec<binary::Entry>, FileError> {
        // Without names there is nothing to ask, so git is not started.
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::with_capacity(names.len() + 1);
        all.push(self.commit.clone());
        all.extend_from_slice(names);
        let mut entries = binary::batch_check(&self.top, &all)?;
        match entries.first() {
            Some(binary::Entry::Object { kind, .. }) if kind == "commit" => {
                entries.remove(0);
                Ok(entries)
            }
            _ => Err(failed(&format!("commit {} is not available", self.commit))),
        }
    }
}

/// Returns true if `path` goes into a directory and back out with `..`, as
/// in `link/../a.png`. On the disk the directory may be a symbolic link,
/// and `..` then leads somewhere else than in git.
fn climbs_back(path: &Path) -> bool {
    let mut entered = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => entered = true,
            Component::ParentDir if entered => return true,
            _ => {}
        }
    }
    false
}

/// Returns a read error with `message`, for each path of a batch that
/// failed.
fn failed(message: &str) -> FileError {
    FileError::Read(io::Error::other(message.to_owned()))
}

/// Returns a command that runs git in `dir`, for every git run that reads
/// a version of the files.
///
/// Git takes every path as a literal name, so that a name such as
/// `fig[1].tex` or `:x.tex` is not read as a pattern or as a magic word.
pub(super) fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--literal-pathspecs")
        .current_dir(dir)
        // Git refuses literal paths together with any of these settings.
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS");
    command
}

/// Runs git in `dir` and returns its output.
///
/// A failed run is an error of kind [`io::ErrorKind::Other`], whatever the
/// reason. Git fails for a missing path, but also for a missing commit or a
/// broken repository, so the caller has to find out which case it is.
/// Output that is not UTF-8 is an error of kind
/// [`io::ErrorKind::InvalidData`].
fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = git_command(dir)
        .args(args)
        .output()
        .map_err(|error| git_start_error(dir, error))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(message.trim().to_owned()));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "git printed invalid UTF-8"))
}

/// Explains why git could not be started in `dir`.
///
/// The error never has the kind [`io::ErrorKind::NotFound`]. That kind means
/// that a file is missing from a version, and a missing git program or a
/// missing directory says nothing about that.
fn git_start_error(dir: &Path, error: io::Error) -> io::Error {
    let dir_error = match std::fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {
            return if error.kind() == io::ErrorKind::NotFound {
                io::Error::other("cannot find the git executable")
            } else {
                error
            };
        }
        Ok(_) => io::Error::from(io::ErrorKind::NotADirectory),
        Err(error) => error,
    };
    io::Error::other(format!(
        "cannot run git in {}: {dir_error}",
        String::from_utf8_lossy(&path_for_tex(dir))
    ))
}

/// Returns whether `dir` lies inside a git work tree.
pub fn is_git_work_tree(dir: &Path) -> bool {
    git_line(dir, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|answer| answer == "true")
}

/// Runs git and returns its output without the final line break. Other
/// whitespace is kept, because a path may end in a space.
fn git_line(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = git(dir, args)?;
    #[cfg(windows)]
    if let Some(line) = output.strip_suffix("\r\n") {
        return Ok(line.to_owned());
    }
    Ok(output.strip_suffix('\n').unwrap_or(&output).to_owned())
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

/// Returns the parent directory of `path`, or `.` if `path` has none.
pub fn directory_of(path: &Path) -> PathBuf {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_owned(),
        _ => PathBuf::from("."),
    }
}

/// Formats a path for TeX tools. Windows drive and share paths use forward
/// slashes without the verbatim prefix that canonicalization adds.
pub(crate) fn path_for_tex(path: &Path) -> Cow<'_, [u8]> {
    let bytes = path.as_os_str().as_encoded_bytes();
    #[cfg(windows)]
    {
        use std::path::Prefix;

        let (prefix, rest): (&[u8], _) = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(_) => (b"", &bytes[4..]),
                Prefix::VerbatimUNC(..) => (b"//", &bytes[8..]),
                Prefix::Verbatim(_) | Prefix::DeviceNS(_) => return Cow::Borrowed(bytes),
                _ => (b"", bytes),
            },
            _ => (b"", bytes),
        };
        if !prefix.is_empty() || rest.contains(&b'\\') {
            Cow::Owned(
                prefix
                    .iter()
                    .copied()
                    .chain(rest.iter().map(|&b| if b == b'\\' { b'/' } else { b }))
                    .collect(),
            )
        } else {
            Cow::Borrowed(rest)
        }
    }
    #[cfg(not(windows))]
    Cow::Borrowed(bytes)
}

/// Resolves `.` and `..` where possible and keeps a leading `..`, so that
/// two names for the same file compare equal.
pub(crate) fn tidy(path: &Path) -> PathBuf {
    let mut parts: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if matches!(parts.last(), Some(Component::Normal(_))) => {
                parts.pop();
            }
            _ => parts.push(component),
        }
    }
    parts.iter().collect()
}

/// A document with its included files inlined.
#[derive(Debug, Clone, Default)]
pub struct Flattened {
    pub text: String,
    /// The main file followed by the files read for inlining.
    pub files: Vec<PathBuf>,
    /// Include paths that were tried but could not be read. They may exist.
    pub include_candidates: Vec<PathBuf>,
    /// Paths of skipped includes and their nested includes, including candidates
    /// that do not exist. They are protected from being overwritten and may
    /// overlap `files`.
    pub skipped_includes: Vec<PathBuf>,
    /// Problems that did not stop the flattening, such as a missing file.
    /// The command that names such a file is left as it is.
    pub warnings: Vec<String>,
    /// The pieces of `text` that were copied from the files, in order.
    origins: Vec<Origin>,
    /// The start of each line of each file in `files`.
    line_starts: Vec<Vec<usize>>,
    /// These parts of `text` come from a `\subfile` in another directory than
    /// the main file's. The subfiles package looks up the names inside them,
    /// such as image files, from that directory. They are sorted and do not
    /// overlap.
    pub relocated: Vec<std::ops::Range<usize>>,
}

/// A piece of the flattened text that is a copy of part of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Origin {
    /// Where the piece starts in the flattened text.
    output: usize,
    /// The index of the file in [`Flattened::files`].
    file: usize,
    /// Where the piece starts in that file.
    source: usize,
    len: usize,
}

impl Flattened {
    /// Returns true if the byte at `offset` of the text comes from a `\subfile`
    /// in another directory than the main file's.
    pub fn is_relocated(&self, offset: usize) -> bool {
        let index = self.relocated.partition_point(|r| r.start <= offset);
        index > 0 && self.relocated[index - 1].contains(&offset)
    }

    /// Returns the file (as an index into [`Flattened::files`]) and the line
    /// number, counted from 1, that the byte at `offset` of the text comes
    /// from. Text that difftexr added, such as the `\clearpage` of an
    /// `\include`, maps to the end of the copied text before it.
    pub fn locate(&self, offset: usize) -> (usize, usize) {
        let index = self.origins.partition_point(|o| o.output <= offset);
        let Some(origin) = index.checked_sub(1).map(|i| self.origins[i]) else {
            return (0, 1);
        };
        let source = origin.source + (offset - origin.output).min(origin.len);
        (origin.file, line_at(&self.line_starts[origin.file], source))
    }
}

/// Flattened text together with where its pieces came from.
#[derive(Debug, Default)]
struct Piece {
    text: String,
    origins: Vec<Origin>,
    /// See [`Flattened::relocated`].
    relocated: Vec<std::ops::Range<usize>>,
}

impl Piece {
    /// Appends `text`, which starts at byte `source` of file `file`.
    fn copy(&mut self, text: &str, file: usize, source: usize) {
        if !text.is_empty() {
            self.origins.push(Origin {
                output: self.text.len(),
                file,
                source,
                len: text.len(),
            });
        }
        self.text.push_str(text);
    }

    /// Appends text that is in none of the files.
    fn raw(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn append(&mut self, other: Piece) {
        let shift = self.text.len();
        self.origins
            .extend(other.origins.into_iter().map(|o| Origin {
                output: o.output + shift,
                ..o
            }));
        self.relocated.extend(
            other
                .relocated
                .into_iter()
                .map(|r| r.start + shift..r.end + shift),
        );
        self.text.push_str(&other.text);
    }
}

/// Returns the start of each line of `text`.
pub(crate) fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// Returns the 1-based line number that contains byte `offset`, using line
/// starts produced by [`line_starts`].
pub(crate) fn line_at(starts: &[usize], offset: usize) -> usize {
    starts.partition_point(|&s| s <= offset).max(1)
}

/// Reads the main file and, if `inline` is set, replaces `\input`,
/// `\include` and `\subfile` with the contents of the files they name.
/// Converts CRLF line endings to LF in every file it reads.
pub fn read(files: &dyn Files, main: &Path, inline: bool) -> io::Result<Flattened> {
    let text = read_tex(files, main)?;
    let mut flattener = Flattener {
        files,
        result: Flattened {
            files: vec![main.to_owned()],
            line_starts: vec![line_starts(&text)],
            ..Flattened::default()
        },
        stack: vec![tidy(main)],
        include_only: None,
    };
    let piece = if inline {
        flattener.expand(&text, Path::new(""), 0)
    } else {
        flattener.scan_skipped_includes(&text, Path::new(""));
        let mut piece = Piece::default();
        piece.copy(&text, 0, 0);
        piece
    };
    flattener.result.text = piece.text;
    flattener.result.origins = piece.origins;
    // Ranges of nested subfiles lie inside each other. Joined and sorted,
    // they can be searched by bisection.
    let mut relocated = piece.relocated;
    relocated.sort_by_key(|r| r.start);
    for range in relocated {
        match flattener.result.relocated.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => flattener.result.relocated.push(range),
        }
    }
    Ok(flattener.result)
}

fn read_tex(files: &dyn Files, path: &Path) -> io::Result<String> {
    let text = files.read(path)?;
    if text.contains("\r\n") {
        Ok(text.replace("\r\n", "\n"))
    } else {
        Ok(text)
    }
}

/// The maximum number of files that can be nested when inlining.
const MAX_DEPTH: usize = 32;

struct Flattener<'f> {
    files: &'f dyn Files,
    result: Flattened,
    /// The files being expanded or scanned, outermost first, to detect cycles.
    stack: Vec<PathBuf>,
    /// The names in the last `\includeonly` so far, without `.tex`.
    include_only: Option<HashSet<String>>,
}

/// Something in a file that changes how it is inlined.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    /// A command that includes another file.
    Inclusion { kind: Inclusion, name: String },
    /// `\includeonly{...}` with its list of names.
    IncludeOnly(Vec<String>),
    /// `\endinput`, which ends the file at the end of its line.
    EndInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Inclusion {
    Input,
    Include,
    Subfile,
    Import(PathBuf),
    SubImport(PathBuf),
}

impl Flattener<'_> {
    /// Returns `text` with its inclusions replaced by the included files.
    /// `base` is the directory that names in `text` are relative to.
    /// `file` is the index of the file that holds `text`.
    fn expand(&mut self, text: &str, base: &Path, file: usize) -> Piece {
        self.expand_at(text, base, file, 0)
    }

    /// Like [`Flattener::expand`] for part of a file: `text` starts at byte
    /// `offset` of file `file`.
    fn expand_at(&mut self, text: &str, base: &Path, file: usize, offset: usize) -> Piece {
        let mut out = Piece::default();
        let mut cursor = 0;
        for (span, found) in find(text) {
            out.copy(&text[cursor..span.start], file, offset + cursor);
            cursor = span.end;
            match found {
                Found::IncludeOnly(names) => {
                    let names = names.iter().map(|n| without_tex(n).to_owned()).collect();
                    self.include_only = Some(names);
                    out.copy(&text[span.clone()], file, offset + span.start);
                }
                Found::EndInput if self.stack.len() > 1 => {
                    // TeX still reads the rest of the line, then stops
                    // reading the file.
                    let line_end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
                    out.copy(&text[cursor..line_end], file, offset + cursor);
                    return out;
                }
                Found::EndInput => out.copy(&text[span.clone()], file, offset + span.start),
                Found::Inclusion { kind, name } => {
                    let rest_of_line = text[span.end..].split('\n').next().unwrap_or("");
                    let line_ends = rest_of_line.trim().is_empty();
                    match self.included(&kind, &name, base, line_ends) {
                        Some(contents) => out.append(contents),
                        None => out.copy(&text[span.clone()], file, offset + span.start),
                    }
                }
            }
        }
        out.copy(&text[cursor..], file, offset + cursor);
        out
    }

    /// Returns the text that replaces one inclusion, or `None` to keep the
    /// command as it is. `line_ends` is true if nothing but whitespace
    /// follows the command on its line.
    fn included(
        &mut self,
        kind: &Inclusion,
        name: &str,
        base: &Path,
        line_ends: bool,
    ) -> Option<Piece> {
        if let Inclusion::Import(directory) | Inclusion::SubImport(directory) = kind {
            self.skip_include(kind, name, base);
            self.warn(format!(
                "\\import and similar commands are not inlined ({})",
                directory.join(name).display()
            ));
            return None;
        }
        if *kind == Inclusion::Include
            && self
                .include_only
                .as_ref()
                .is_some_and(|only| !only.contains(without_tex(name)))
        {
            self.skip_include(kind, name, base);
            // LaTeX starts a new page for a file that \includeonly leaves
            // out. The braces end the command name before a following letter.
            let mut piece = Piece::default();
            piece.raw("\\clearpage{}");
            return Some(piece);
        }
        if self.stack.len() >= MAX_DEPTH {
            self.skip_include(kind, name, base);
            self.warn(format!("{name} is nested too deeply to be inlined"));
            return None;
        }

        let (path, text) = self.find_file(kind, name, base)?;
        if self.stack.contains(&path) {
            self.result.skipped_includes.push(path.clone());
            self.warn(format!(
                "{} includes itself and is not inlined again",
                path.display()
            ));
            return None;
        }
        let file = match self.result.files.iter().position(|f| *f == path) {
            Some(index) => index,
            None => {
                self.result.files.push(path.clone());
                self.result.line_starts.push(line_starts(&text));
                self.result.files.len() - 1
            }
        };
        // With the subfiles package, names inside a subfile are relative to
        // the subfile's directory.
        let (body, base) = match kind {
            Inclusion::Subfile => (
                document_body(&text),
                path.parent().map_or_else(PathBuf::new, Path::to_owned),
            ),
            _ => (text.as_str(), base.to_owned()),
        };
        let body_offset = body.as_ptr() as usize - text.as_ptr() as usize;
        self.stack.push(path);
        let mut contents = self.expand_at(body, &base, file, body_offset);
        self.stack.pop();
        contents.text = end_of_file(&contents.text, line_ends);
        // The end of the text may have lost a line break.
        let end = contents.text.len();
        contents.origins.retain(|o| o.output < end);
        for origin in &mut contents.origins {
            origin.len = origin.len.min(end - origin.output);
        }
        for range in &mut contents.relocated {
            range.end = range.end.min(end);
        }
        if *kind == Inclusion::Subfile && !base.as_os_str().is_empty() {
            contents.relocated.push(0..end);
        }
        Some(match kind {
            Inclusion::Include => {
                let mut piece = Piece::default();
                piece.raw("\\clearpage\n");
                piece.append(contents);
                piece.raw("\\clearpage{}");
                piece
            }
            _ => contents,
        })
    }

    /// Reads the file that `name` refers to, trying the names that LaTeX
    /// would try.
    fn find_file(
        &mut self,
        kind: &Inclusion,
        name: &str,
        base: &Path,
    ) -> Option<(PathBuf, String)> {
        for path in include_paths(kind, name, base) {
            match read_tex(self.files, &path) {
                Ok(text) => return Some((path, text)),
                Err(error) => {
                    self.result.include_candidates.push(path);
                    if error.kind() == io::ErrorKind::Unsupported {
                        self.warn(format!("{error}; {name} is not inlined"));
                        return None;
                    }
                }
            }
        }
        self.warn(format!("cannot read {name}; it is not inlined"));
        None
    }

    fn skip_include(&mut self, kind: &Inclusion, name: &str, base: &Path) {
        let lookup = match kind {
            Inclusion::Import(directory) => directory.clone(),
            Inclusion::SubImport(directory) => self
                .stack
                .last()
                .unwrap()
                .parent()
                .unwrap_or(base)
                .join(directory),
            _ => base.to_owned(),
        };
        for path in include_paths(kind, name, &lookup) {
            self.result.skipped_includes.push(path.clone());
            // Read the file at the inlining limit and record its immediate
            // includes before stopping the scan.
            if self.stack.len() > MAX_DEPTH || self.stack.contains(&path) {
                continue;
            }
            if let Some(text) = self.files.read_skipped(&path) {
                let base = match kind {
                    Inclusion::Subfile => path.parent().unwrap_or(base),
                    _ => &lookup,
                };
                self.stack.push(path.clone());
                self.scan_skipped_includes(&text, base);
                self.stack.pop();
            }
        }
    }

    fn scan_skipped_includes(&mut self, text: &str, base: &Path) {
        for (_, found) in find(text) {
            if let Found::Inclusion { kind, name } = found {
                self.skip_include(&kind, &name, base);
            }
        }
    }

    fn warn(&mut self, message: String) {
        if !self.result.warnings.contains(&message) {
            self.result.warnings.push(message);
        }
    }
}

fn include_paths(kind: &Inclusion, name: &str, base: &Path) -> impl Iterator<Item = PathBuf> {
    let has_tex = name.ends_with(".tex");
    let with_tex = (!has_tex).then(|| base.join(format!("{name}.tex")));
    let as_written = (*kind != Inclusion::Include || has_tex).then(|| base.join(name));
    with_tex.into_iter().chain(as_written).map(|p| tidy(&p))
}

fn without_tex(name: &str) -> &str {
    name.strip_suffix(".tex").unwrap_or(name)
}

/// Returns the inlined contents of a file with its end handled the way TeX
/// handles it.
///
/// When TeX reaches the end of an included file, it goes on with the rest
/// of the line that included it. The line break at the end of the file
/// therefore does not start a new line: it reads as a space, or as nothing
/// if the last line ends in a comment. Copying the line break as it is
/// could leave a blank line, which TeX would read as a paragraph break.
///
/// `line_ends` is true if the including line has nothing after the command.
fn end_of_file(contents: &str, line_ends: bool) -> String {
    let body = contents
        .strip_suffix('\n')
        .map_or(contents, |t| t.strip_suffix('\r').unwrap_or(t));
    let last_line_start = body.rfind('\n').map_or(0, |i| i + 1);
    let comment = lex::tokenize(&body[last_line_start..])
        .iter()
        .find(|t| t.kind == TokenKind::Comment)
        .map(|t| last_line_start + t.span.start);
    match comment {
        None => format!("{body} "),
        // The end of the including line reads as a space and also ends the
        // comment. The space goes before the comment.
        Some(start) if line_ends => format!("{} {}", &body[..start], &body[start..]),
        // The comment needs a line break of its own.
        Some(_) => format!("{body}\n"),
    }
}

/// Commands that define other commands. Their arguments hold code that is
/// run later, so an `\input` inside them is not inlined.
fn is_definition(name: &str) -> bool {
    matches!(
        name,
        "newcommand"
            | "renewcommand"
            | "providecommand"
            | "DeclareRobustCommand"
            | "NewDocumentCommand"
            | "RenewDocumentCommand"
            | "ProvideDocumentCommand"
            | "DeclareDocumentCommand"
            | "newenvironment"
            | "renewenvironment"
            | "NewDocumentEnvironment"
            | "RenewDocumentEnvironment"
            | "AtBeginDocument"
            | "AtEndDocument"
    )
}

/// Finds what matters for inlining in `text`: inclusions, `\includeonly`
/// and `\endinput`, in the order TeX reads them. Commands in comments,
/// verbatim text and definitions are left out.
fn find(text: &str) -> Vec<(Range<usize>, Found)> {
    let nodes = parse::parse(text);
    let mut found = Vec::new();
    walk(text, &nodes, &mut found);
    found
}

fn walk(text: &str, nodes: &[Node], found: &mut Vec<(Range<usize>, Found)>) {
    // After `\def`, the nodes up to the first group form the definition.
    let mut in_def = false;
    for node in nodes {
        if in_def {
            in_def = !(matches!(node.kind, NodeKind::Group(_))
                || node.as_command().is_some_and(|c| !c.args.is_empty()));
            continue;
        }
        match &node.kind {
            NodeKind::Command(command) => {
                let name = command.name.as_str();
                if matches!(name, "def" | "gdef" | "edef" | "xdef") {
                    in_def = true;
                } else if is_definition(name) {
                    // Skip the arguments.
                } else if let Some(item) = special_command(text, node) {
                    found.push(item);
                } else {
                    for arg in &command.args {
                        walk(text, &arg.body, found);
                    }
                }
            }
            NodeKind::Group(group) | NodeKind::DisplayMath(group) => {
                walk(text, &group.body, found);
            }
            NodeKind::Env(env) => walk(text, &env.body, found),
            _ => {}
        }
    }
}

/// If `node` is an inclusion, `\includeonly`, or `\endinput`, returns it
/// together with the source range that it covers.
fn special_command(text: &str, node: &Node) -> Option<(Range<usize>, Found)> {
    let command = node.as_command()?;
    let mut required = command.args.iter().filter(|a| a.kind == ArgKind::Required);
    let mut directory = || {
        let name = argument_text(text, required.next()?)?;
        (!name.contains('#')).then(|| PathBuf::from(name))
    };
    let kind = match command.name.as_str() {
        "input" => Inclusion::Input,
        "include" => Inclusion::Include,
        "subfile" => Inclusion::Subfile,
        "import" | "inputfrom" | "includefrom" => Inclusion::Import(directory()?),
        "subimport" | "subinputfrom" | "subincludefrom" => Inclusion::SubImport(directory()?),
        "includeonly" => {
            let names = argument_text(text, command.args.first()?)?;
            let names = names.split(',').map(|n| n.trim().to_owned()).collect();
            return Some((node.span.clone(), Found::IncludeOnly(names)));
        }
        "endinput" => return Some((node.span.clone(), Found::EndInput)),
        _ => return None,
    };
    let (span, name) = match required.next() {
        Some(arg) => (node.span.clone(), argument_text(text, arg)?),
        // `\input name`: TeX reads the file name up to the next space.
        None if kind == Inclusion::Input => {
            let rest = &text[node.span.end..];
            let start = node.span.end + (rest.len() - rest.trim_start_matches([' ', '\t']).len());
            let len = text[start..]
                .find(|c: char| c.is_whitespace() || "{}\\%".contains(c))
                .unwrap_or(text.len() - start);
            (
                node.span.start..start + len,
                text[start..start + len].to_owned(),
            )
        }
        None => return None,
    };
    // A name with `#` belongs to a macro, not to a file.
    if name.is_empty() || name.contains('#') {
        return None;
    }
    Some((span, Found::Inclusion { kind, name }))
}

/// Returns the text of an argument without comments and surrounding
/// spaces, or `None` if it contains commands.
fn argument_text(text: &str, arg: &Arg) -> Option<String> {
    let mut name = String::new();
    for node in &arg.body {
        match node.kind {
            NodeKind::Comment | NodeKind::Space => {}
            NodeKind::Word | NodeKind::Other => name.push_str(node.text(text)),
            _ => return None,
        }
    }
    Some(name.trim().to_owned())
}

/// Returns the text between `\begin{document}` and `\end{document}`, or
/// the whole text if it has no document environment.
fn document_body(text: &str) -> &str {
    let nodes = parse::parse(text);
    match parse::find_document(&nodes) {
        Some((_, node, env)) => {
            let end = env.end.as_ref().map_or(node.span.end, |e| e.start);
            &text[env.begin.end..end]
        }
        None => text,
    }
}

/// Files held in memory, for unit tests across modules.
#[cfg(test)]
pub(crate) struct MemoryFiles(std::collections::HashMap<PathBuf, String>);

#[cfg(test)]
impl MemoryFiles {
    pub(crate) fn from_slice(files: &[(&str, &str)]) -> Self {
        Self(
            files
                .iter()
                .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
                .collect(),
        )
    }
}

#[cfg(test)]
impl Files for MemoryFiles {
    fn read(&self, path: &Path) -> io::Result<String> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn open_binary(&self, path: &Path) -> Result<Box<dyn Read + '_>, FileError> {
        self.0
            .get(path)
            .map(|text| Box::new(io::Cursor::new(text.as_bytes())) as Box<dyn Read>)
            .ok_or(FileError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flatten(files: &[(&str, &str)]) -> Flattened {
        let memory = MemoryFiles::from_slice(files);
        read(&memory, Path::new("main.tex"), true).unwrap()
    }

    fn text(files: &[(&str, &str)]) -> String {
        flatten(files).text
    }

    #[test]
    fn locates_lines_in_the_original_files() {
        let result = flatten(&[
            ("main.tex", "a\nb \\input{ch/x}\nc\n"),
            ("ch/x.tex", "x1\nx2\n"),
        ]);
        let line_of = |needle: &str| {
            let (file, line) = result.locate(result.text.find(needle).unwrap());
            (result.files[file].as_path(), line)
        };
        assert_eq!(line_of("a"), (Path::new("main.tex"), 1));
        assert_eq!(line_of("x2"), (Path::new("ch/x.tex"), 2));
        assert_eq!(line_of("c"), (Path::new("main.tex"), 3));
    }

    #[test]
    fn inlines_input_and_keeps_surrounding_text() {
        let result = flatten(&[
            ("main.tex", "A \\input{part} B \\input{part.tex}C"),
            ("part.tex", "x\n"),
        ]);
        assert_eq!(result.text, "A x  B x C");
        assert_eq!(
            result.files,
            [PathBuf::from("main.tex"), PathBuf::from("part.tex")]
        );
    }

    #[test]
    fn records_unread_include_paths_without_adding_them_to_the_line_map() {
        let result = flatten(&[("main.tex", "\\input{ch/intro}\n\\include{ch/ending}\n")]);
        assert_eq!(result.files, [PathBuf::from("main.tex")]);
        assert_eq!(
            result.include_candidates,
            ["ch/intro.tex", "ch/intro", "ch/ending.tex"].map(PathBuf::from)
        );
    }

    #[test]
    fn ends_files_the_way_tex_does() {
        // The line break at the end of a file reads as a space.
        assert_eq!(
            text(&[("main.tex", "\\input{p}B"), ("p.tex", "\\LaTeX\n")]),
            "\\LaTeX B"
        );
        assert_eq!(
            text(&[("main.tex", "\\input{p}\nB"), ("p.tex", "A\n")]),
            "A \nB"
        );
        // After a comment it reads as nothing.
        assert_eq!(
            text(&[("main.tex", "\\input{p}B"), ("p.tex", "A%c\n")]),
            "A%c\nB"
        );
        // A comment at the end of the file must not leave a blank line.
        assert_eq!(
            text(&[("main.tex", "\\input{p}\nB"), ("p.tex", "A%c")]),
            "A %c\nB"
        );
    }

    #[test]
    fn resolves_nested_files_from_the_main_directory() {
        assert_eq!(
            text(&[
                ("main.tex", "\\input{ch/one}"),
                ("ch/one.tex", "one \\input{ch/two}"),
                ("ch/two.tex", "two"),
            ]),
            "one two  "
        );
    }

    #[test]
    fn resolves_subfile_names_from_the_subfile_directory() {
        assert_eq!(
            text(&[
                ("main.tex", "[\\subfile{ch/a}]"),
                (
                    "ch/a.tex",
                    "\\documentclass[../main]{subfiles}\n% \\begin{document} in a comment\n\\begin{document}\\input{piece}\\end{document}\n",
                ),
                ("ch/piece.tex", "P"),
            ]),
            "[P  ]"
        );
    }

    #[test]
    fn marks_what_comes_from_a_subfile_in_another_directory() {
        let result = flatten(&[
            ("main.tex", "A\\subfile{ch/a}B\\subfile{same}C"),
            (
                "ch/a.tex",
                "\\begin{document}X\\input{piece}\\end{document}",
            ),
            ("ch/piece.tex", "P"),
            ("same.tex", "\\begin{document}S\\end{document}"),
        ]);
        let relocated: Vec<&str> = result
            .relocated
            .iter()
            .map(|r| &result.text[r.clone()])
            .collect();
        assert_eq!(relocated.len(), 1, "{:?}", result.text);
        assert!(relocated[0].contains("XP"), "{relocated:?}");
        assert!(!relocated[0].contains('S'), "{relocated:?}");
    }

    #[test]
    fn allows_paths_outside_the_main_directory() {
        let result = flatten(&[("main.tex", "\\input{../shared}"), ("../shared.tex", "S")]);
        assert_eq!(result.text, "S ");
    }

    #[test]
    fn include_adds_page_breaks_and_respects_the_last_includeonly() {
        let result = flatten(&[
            (
                "main.tex",
                "\\includeonly{b}\\includeonly{a}\n\\include{a.tex}\\include{b}Text",
            ),
            ("a.tex", "A\n"),
            ("b.tex", "B\n\\input{nested}\n\\input{b.tex}"),
        ]);
        assert_eq!(
            result.text,
            "\\includeonly{b}\\includeonly{a}\n\\clearpage\nA \\clearpage{}\\clearpage{}Text"
        );
        assert_eq!(result.files, ["main.tex", "a.tex"].map(PathBuf::from));
        assert_eq!(
            result.skipped_includes,
            ["b.tex", "nested.tex", "nested", "b.tex"].map(PathBuf::from)
        );
        assert!(result.include_candidates.is_empty());
    }

    #[test]
    fn scans_the_skipped_file_at_the_depth_limit() {
        let files = MemoryFiles(
            (0..=MAX_DEPTH + 1)
                .map(|depth| {
                    (
                        PathBuf::from(format!("{depth}.tex")),
                        format!("\\input{{{}.tex}}", depth + 1),
                    )
                })
                .collect(),
        );
        let result = read(&files, Path::new("0.tex"), true).unwrap();
        assert_eq!(result.files.len(), MAX_DEPTH);
        assert_eq!(
            result.skipped_includes,
            [MAX_DEPTH, MAX_DEPTH + 1].map(|depth| PathBuf::from(format!("{depth}.tex")))
        );
        assert!(result.include_candidates.is_empty());
    }

    #[test]
    fn honours_endinput() {
        assert_eq!(
            text(&[
                ("main.tex", "\\input{p}TAIL"),
                ("p.tex", "A\n\\endinput rest of line\nIGNORED\n"),
            ]),
            "A\n rest of line TAIL"
        );
    }

    #[test]
    fn reads_unbraced_names_and_names_after_comments() {
        assert_eq!(
            text(&[
                ("main.tex", "\\input p\n\\input% c\n{p}\n\\input{p% c\n}"),
                ("p.tex", "x"),
            ]),
            "x \nx \nx "
        );
    }

    #[test]
    fn leaves_comments_definitions_and_cycles_alone() {
        let result = flatten(&[
            (
                "main.tex",
                "% \\input{gone}\n\\newcommand{\\load}{\\input{p}}\\def\\x#1{\\input{p}}\\input{loop}",
            ),
            ("loop.tex", "L\\input{loop}"),
        ]);
        assert_eq!(
            result.text,
            "% \\input{gone}\n\\newcommand{\\load}{\\input{p}}\\def\\x#1{\\input{p}}L\\input{loop} "
        );
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.skipped_includes, [PathBuf::from("loop.tex")]);
        assert!(result.include_candidates.is_empty());
    }

    #[test]
    fn keeps_missing_files_as_commands() {
        let result = flatten(&[("main.tex", "\\input{missing}")]);
        assert_eq!(result.text, "\\input{missing}");
        assert!(result.warnings[0].contains("missing"));
    }

    #[test]
    fn tidies_and_normalises_paths() {
        assert_eq!(
            normalise(Path::new("a/./b/../c")),
            Some(PathBuf::from("a/c"))
        );
        assert_eq!(normalise(Path::new("../x")), None);
        assert_eq!(tidy(Path::new("a/../../x")), PathBuf::from("../x"));
    }

    #[cfg(windows)]
    #[test]
    fn tex_paths_use_forward_slashes_for_drives_and_shares() {
        assert_eq!(
            path_for_tex(Path::new(r"\\?\C:\work\main.tex")).as_ref(),
            b"C:/work/main.tex"
        );
        assert_eq!(
            path_for_tex(Path::new(r"\\?\UNC\server\share\main.tex")).as_ref(),
            b"//server/share/main.tex"
        );
    }

    #[test]
    fn git_revision_caches_reads_and_missing_paths() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-git-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.tex"), "hello\n").unwrap();
        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["add", "-A"]);
        run_git(&["commit", "-qm", "init"]);

        let rev = GitRevision::open(&dir, "HEAD").unwrap();
        assert_eq!(rev.read(Path::new("a.tex")).unwrap(), "hello\n");
        assert!(rev.read(Path::new("missing.tex")).is_err());

        // Removing the repository proves subsequent reads come from the cache
        // and do not invoke git again.
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(rev.read(Path::new("a.tex")).unwrap(), "hello\n");
        assert!(rev.read(Path::new("missing.tex")).is_err());
    }

    /// Runs git in `dir`, as a test user, and asserts that it succeeds.
    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn read_all(mut reader: Box<dyn Read + '_>) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn opens_binary_files_from_git() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-git-binary-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("doc/fig")).unwrap();
        let image = [0x89, b'P', b'N', b'G', 0, 0xff, 0xfe, b'\n'];
        std::fs::write(dir.join("doc/fig/a.png"), image).unwrap();
        std::fs::write(dir.join("doc/main.tex"), "x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a.png", dir.join("doc/fig/link.png")).unwrap();
            std::os::unix::fs::symlink("fig", dir.join("doc/figlink")).unwrap();
        }
        // A repository inside the repository becomes a submodule entry.
        std::fs::create_dir_all(dir.join("doc/sub")).unwrap();
        run_git(&dir.join("doc/sub"), &["init", "-q"]);
        std::fs::write(dir.join("doc/sub/b.png"), "b").unwrap();
        run_git(&dir.join("doc/sub"), &["add", "-A"]);
        run_git(&dir.join("doc/sub"), &["commit", "-qm", "sub"]);
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["add", "-A"]);
        run_git(&dir, &["commit", "-qm", "init"]);

        let rev = GitRevision::open(&dir.join("doc"), "HEAD").unwrap();
        let open = |path: &str| rev.open_binary(Path::new(path));
        assert_eq!(read_all(open("fig/a.png").unwrap()).unwrap(), image);
        let absolute = std::fs::canonicalize(dir.join("doc/fig/a.png")).unwrap();
        assert_eq!(
            read_all(rev.open_binary(&absolute).unwrap()).unwrap(),
            image
        );
        assert!(matches!(open("fig/none.png"), Err(FileError::NotFound)));
        assert!(matches!(open("none/none.png"), Err(FileError::NotFound)));
        assert!(matches!(open("main.tex/x.png"), Err(FileError::NotFound)));
        for unsupported in [
            #[cfg(unix)]
            "fig/link.png",
            #[cfg(unix)]
            "figlink/a.png",
            "sub",
            "sub/b.png",
            "fig",
            "../../outside.png",
            "fig/a\nb.png",
        ] {
            assert!(
                matches!(open(unsupported), Err(FileError::Unsupported(_))),
                "{unsupported:?} gives {:?}",
                open(unsupported).map(|_| ())
            );
        }

        // Without the repository, git fails. That is a read error, not a
        // missing file.
        std::fs::remove_dir_all(&dir).unwrap();
        let Err(FileError::Read(error)) = open("fig/a.png") else {
            panic!("a missing repository should give a read error");
        };
        assert!(error.to_string().contains("cannot run git in "), "{error}");
        // A missing directory says nothing about a missing file, so the
        // error must not have the kind NotFound.
        let error = git(&dir, &["rev-parse", "HEAD"]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("cannot run git in "), "{error}");
    }

    #[test]
    fn git_image_reads_and_digests_use_checkout_line_endings() {
        let dir = std::env::temp_dir().join(format!(
            "difftexr-git-image-filters-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = Path::new("figure with spaces.eps");
        let checkout = b"%!PS\r\nshowpage\r\n";
        std::fs::write(dir.join(".gitattributes"), "*.eps text\n").unwrap();
        std::fs::write(dir.join(path), checkout).unwrap();
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "core.autocrlf", "true"]);
        run_git(&dir, &["add", "-A"]);
        run_git(&dir, &["commit", "-qm", "init"]);

        assert_eq!(
            git(&dir, &["show", "HEAD:figure with spaces.eps"]).unwrap(),
            "%!PS\nshowpage\n"
        );
        let revision = GitRevision::open(&dir, "HEAD").unwrap();
        assert_eq!(
            read_all(revision.open_binary(path).unwrap()).unwrap(),
            checkout
        );
        let disk = Disk::new(&dir);
        let expected = disk.digests(&[path])[0].clone().unwrap();
        let digests = revision.digests(&[path, Path::new("missing.eps"), path]);
        assert_eq!(
            digests,
            [
                Ok(expected),
                Err("the file does not exist".into()),
                Ok(expected)
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opens_binary_files_from_the_disk() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-disk-binary-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("fig")).unwrap();
        std::fs::write(dir.join("fig/a.png"), [0, 0xff]).unwrap();
        let disk = Disk::new(&dir);
        let open = |path: &str| disk.open_binary(Path::new(path));
        assert_eq!(read_all(open("fig/a.png").unwrap()).unwrap(), [0, 0xff]);
        assert!(matches!(open("fig/none.png"), Err(FileError::NotFound)));
        assert!(matches!(open("fig/a.png/x"), Err(FileError::NotFound)));
        assert!(matches!(open("fig"), Err(FileError::Unsupported(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn git_answers_many_paths_and_notices_a_missing_commit() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-git-batch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("fig")).unwrap();
        std::fs::write(dir.join("fig/a.png"), "a").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("fig", dir.join("link")).unwrap();
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["add", "-A"]);
        run_git(&dir, &["commit", "-qm", "first"]);
        let rev = GitRevision::open(&dir, "HEAD").unwrap();

        assert_eq!(
            rev.probe(&[Path::new("fig/a.png"), Path::new("fig/none.png")]),
            [Probe::File, Probe::Missing]
        );
        let unsupported = rev.probe(&[
            #[cfg(unix)]
            Path::new("link/a.png"),
            Path::new("fig/../fig/a.png"),
            Path::new("../outside.png"),
        ]);
        assert!(
            unsupported
                .iter()
                .all(|probe| matches!(probe, Probe::Unsupported(_)))
        );

        // A path with hundreds of missing directories makes git answer
        // hundreds of questions about them. That must not block.
        let deep = format!("{}x.png", "d/".repeat(800));
        let (sender, receiver) = std::sync::mpsc::channel();
        let rev_for_thread = rev.clone();
        std::thread::spawn(move || {
            let _ = sender.send(rev_for_thread.probe(&[Path::new(&deep)]));
        });
        let probes = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("asking git about many directories blocked");
        assert_eq!(probes, [Probe::Missing]);

        // Once the commit itself is gone, a path is not known to be missing.
        run_git(&dir, &["commit", "-q", "--amend", "-m", "second"]);
        run_git(&dir, &["reflog", "expire", "--expire=now", "--all"]);
        run_git(&dir, &["gc", "-q", "--prune=now"]);
        assert!(matches!(
            rev.probe(&[Path::new("fig/none.png")])[0],
            Probe::Error(_)
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn git_read_errors_are_not_missing_files() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-git-read-error-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.tex"), "hello\n").unwrap();
        std::fs::write(dir.join("latin1.tex"), b"caf\xe9\n").unwrap();
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["add", "-A"]);
        run_git(&dir, &["commit", "-qm", "init"]);
        let rev = GitRevision::open(&dir, "HEAD").unwrap();

        // Only a path that the commit lacks counts as missing.
        let kind = |path: &str| rev.read(Path::new(path)).unwrap_err().kind();
        assert_eq!(kind("missing.tex"), io::ErrorKind::NotFound);
        assert_eq!(kind("none/missing.tex"), io::ErrorKind::NotFound);
        // A file that is there but not UTF-8 is a read error.
        assert_eq!(kind("latin1.tex"), io::ErrorKind::InvalidData);

        // Without the repository, git fails. The file is not known to be
        // missing, so that is a read error too.
        let fresh = GitRevision::open(&dir, "HEAD").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let error = fresh.read(Path::new("a.tex")).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound, "{error}");
        let error = fresh.read(Path::new("missing.tex")).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound, "{error}");
    }

    // A colon cannot be part of a file name on Windows.
    #[cfg(unix)]
    #[test]
    fn git_reads_names_with_pattern_characters_literally() {
        let dir = std::env::temp_dir().join(format!("difftexr-git-literal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.tex"), "lib\n").unwrap();
        std::fs::write(dir.join("src/a.tex"), "a\n").unwrap();
        std::fs::write(dir.join("src/fig[1].tex"), "brackets\n").unwrap();
        std::fs::write(dir.join("src/:x.tex"), "colon\n").unwrap();
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["add", "-A"]);
        run_git(&dir, &["commit", "-qm", "init"]);
        let rev = GitRevision::open(&dir, "HEAD").unwrap();
        let read = |path: &str| rev.read(Path::new(path));

        // Names with special characters are read as they are.
        assert_eq!(read("src/fig[1].tex").unwrap(), "brackets\n");
        assert_eq!(read("src/:x.tex").unwrap(), "colon\n");
        // A pattern that matches a file, or a colon that git could take as
        // a magic word, does not make a missing name count as present.
        for missing in [
            "src/missing[ab].tex",
            "src/[al].tex",
            "src/*.tex",
            ":src/lib.tex",
            "src/:lib.tex",
            ":(glob)src/*.tex",
        ] {
            let error = read(missing).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{missing}: {error}");
        }
        let probes = rev.probe(&[
            Path::new("src/fig[1].tex"),
            Path::new("src/:x.tex"),
            Path::new("src/[al].tex"),
            Path::new(":src/lib.tex"),
        ]);
        assert_eq!(
            probes,
            [Probe::File, Probe::File, Probe::Missing, Probe::Missing]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_disk_does_not_open_pipes_or_devices() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-disk-fifo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let status = Command::new("mkfifo")
            .arg(dir.join("pipe.png"))
            .status()
            .unwrap();
        assert!(status.success());
        let disk = Disk::new(&dir);
        assert!(matches!(
            disk.open_binary(Path::new("pipe.png")),
            Err(FileError::Unsupported(_))
        ));
        assert!(matches!(
            Disk::new("/").open_binary(Path::new("dev/null")),
            Err(FileError::Unsupported(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
