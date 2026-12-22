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

    /// Returns the size of a file in bytes if it can be found without
    /// reading the file, so that inlining can stop before it reads a file
    /// that is too large. `None` means that the size is not known.
    fn size(&self, _path: &Path) -> Option<u64> {
        None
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

    fn size(&self, path: &Path) -> Option<u64> {
        let metadata = std::fs::metadata(self.root.join(path)).ok()?;
        metadata.is_file().then_some(metadata.len())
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
    /// The canonical form of `top`, to compare with the canonical form of
    /// an absolute path on systems where one directory has several names.
    #[cfg(any(windows, target_os = "macos"))]
    canonical_top: PathBuf,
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

        // Only a name that git cannot resolve is "not a git commit". Other
        // errors, such as a failure to start git, keep their own message.
        let object = resolve_revision(&existing, revision, revision)?;
        let commit = resolve_revision(&existing, &format!("{object}^{{commit}}"), revision)?;
        Ok(Self {
            #[cfg(any(windows, target_os = "macos"))]
            canonical_top: std::fs::canonicalize(&top).unwrap_or_else(|_| PathBuf::from(&top)),
            top: PathBuf::from(top),
            prefix,
            commit,
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Returns the path inside the repository that `path` refers to.
    fn repository_path(&self, path: &Path) -> io::Result<String> {
        let joined = if path.is_absolute() {
            self.strip_top(path)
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

    /// Returns the part of `path`, which is absolute, below the top directory
    /// of the repository, or `None` if `path` lies outside it.
    fn strip_top(&self, path: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        let ordinary = PathBuf::from(String::from_utf8_lossy(&path_for_tex(path)).into_owned());
        #[cfg(windows)]
        let path = ordinary.as_path();
        if let Ok(rest) = path.strip_prefix(&self.top) {
            return Some(rest.to_owned());
        }
        // Windows and macOS ignore case in file names by default, and they
        // have other spellings of the same directory, such as a drive made
        // with subst, or /var for /private/var on macOS. Their canonical
        // forms agree whatever the spelling. On other systems the path must
        // be spelled as git spells the top directory, as before.
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(rest) = strip_canonical_top(path, &self.canonical_top) {
            return Some(rest);
        }
        None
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
    let output = git_output(dir, args)?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(message.trim().to_owned()));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "git printed invalid UTF-8"))
}

/// Runs git in `dir` and returns its exit status and output, whether it
/// succeeded or not. Only a failure to start git is an error.
fn git_output(dir: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    git_command(dir)
        .args(args)
        .output()
        .map_err(|error| git_start_error(dir, error))
}

/// Resolves `name` to an object ID with `git rev-parse --verify --quiet`.
/// If git cannot resolve it, the error has kind `NotFound` and says that
/// `revision`, the name that the user gave, is not a git commit. If git
/// fails in any other way, the error has git's own message.
fn resolve_revision(dir: &Path, name: &str, revision: &str) -> io::Result<String> {
    let output = git_output(
        dir,
        &["rev-parse", "--verify", "--quiet", "--end-of-options", name],
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr.trim();
    // Git exits with status 1 when the name does not resolve to an object
    // of the asked type. It also does so for some damaged objects, such as
    // a commit whose contents do not match its ID. Git's message, if any,
    // says which case it is, so the error keeps it. A broken repository,
    // or any other fatal error, gives status 128 instead.
    if output.status.code() == Some(1) {
        let mut error = format!("{revision} is not a git commit");
        if !message.is_empty() {
            error = format!("{error} (git says: {message})");
        }
        return Err(io::Error::new(io::ErrorKind::NotFound, error));
    }
    if !output.status.success() {
        return Err(io::Error::other(if message.is_empty() {
            format!("git rev-parse failed with {}", output.status)
        } else {
            message.to_owned()
        }));
    }
    let line = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "git printed invalid UTF-8"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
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
    let kind = match dir_error.kind() {
        io::ErrorKind::NotFound => io::ErrorKind::Other,
        kind => kind,
    };
    io::Error::new(
        kind,
        format!(
            "cannot run git in {}: {dir_error}",
            String::from_utf8_lossy(&path_for_tex(dir))
        ),
    )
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

/// Returns the part of the absolute `path` below the directory whose
/// canonical form is `canonical_top`, or `None` if no leading part of
/// `path` names that directory. Only that leading part is made canonical.
/// Below it, names are taken as they are, as git takes them, so a directory
/// that is a symbolic link now still leads to the files that it held in an
/// old commit.
#[cfg(any(windows, target_os = "macos", test))]
fn strip_canonical_top(path: &Path, canonical_top: &Path) -> Option<PathBuf> {
    let components: Vec<Component> = path.components().collect();
    (1..=components.len()).find_map(|end| {
        let head: PathBuf = components[..end].iter().collect();
        // On Windows, `C:` without a root names the current directory on
        // that drive, so only absolute heads count.
        let names_top =
            head.is_absolute() && std::fs::canonicalize(&head).is_ok_and(|c| c == canonical_top);
        names_top.then(|| components[end..].iter().collect())
    })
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

/// Formats `path` for a file that TeX tools read, such as a log or a
/// SyncTeX file, as [`path_for_tex`] does. TeX cannot read a Windows volume
/// GUID path, such as `\\?\Volume{…}\paper\main.tex`, or a device path that
/// starts with `\\.\`. For such a path, the canonical form is used if it
/// has a drive letter. Otherwise the path is given relative to the
/// directory `base`, in the form that TeX writes, such as `./main.tex`. If
/// there is no such form either, the result is an error that says so.
pub(crate) fn tex_name<'a>(path: &'a Path, base: &Path) -> Result<Cow<'a, [u8]>, String> {
    if !tex_cannot_read(path) {
        return Ok(path_for_tex(path));
    }
    if let Ok(canonical) = std::fs::canonicalize(path)
        && !tex_cannot_read(&canonical)
    {
        return Ok(Cow::Owned(path_for_tex(&canonical).into_owned()));
    }
    let base = std::fs::canonicalize(base)
        .or_else(|_| std::path::absolute(base))
        .unwrap_or_else(|_| base.to_owned());
    relative_name(path, &base).map(Cow::Owned).ok_or_else(|| {
        format!(
            "TeX cannot read {}, because it has no drive letter, and no relative name \
             leads to it from {}",
            path.display(),
            String::from_utf8_lossy(&path_for_tex(&base))
        )
    })
}

/// Returns true if `path` is a Windows volume GUID path or a device path,
/// which [`path_for_tex`] keeps as it is, and which TeX cannot read.
fn tex_cannot_read(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;

        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Verbatim(_) | Prefix::DeviceNS(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Returns `path` relative to the directory `base`, with forward slashes,
/// in the form that TeX writes: `./ch/a.tex` below `base`, or
/// `../shared.tex` next to it. Both must be absolute, with the same prefix
/// and root, and without `.` or `..` after them. Returns `None` otherwise.
fn relative_name(path: &Path, base: &Path) -> Option<Vec<u8>> {
    let path: Vec<Component> = path.components().collect();
    let base: Vec<Component> = base.components().collect();
    let anchor = |parts: &[Component]| {
        parts
            .iter()
            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
            .count()
    };
    let anchored = anchor(&path);
    if anchored == 0 || anchor(&base) != anchored || path[..anchored] != base[..anchored] {
        return None;
    }
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let (up, down) = (&base[common..], &path[common..]);
    if down.is_empty()
        || up
            .iter()
            .chain(down)
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let mut parts: Vec<&[u8]> = Vec::with_capacity(up.len() + down.len() + 1);
    if up.is_empty() {
        parts.push(b".");
    } else {
        parts.extend(std::iter::repeat_n(&b".."[..], up.len()));
    }
    parts.extend(down.iter().map(|c| c.as_os_str().as_encoded_bytes()));
    Some(parts.join(&b'/'))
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
///
/// Inlining stops with an error once the text read for it passes 256 MiB,
/// because a document that includes the same files many times over can
/// grow without bound.
pub fn read(files: &dyn Files, main: &Path, inline: bool) -> io::Result<Flattened> {
    read_with_limit(files, main, inline, MAX_TEXT)
}

/// Like [`read`], with `limit` in place of [`MAX_TEXT`]. Tests use a small
/// limit.
fn read_with_limit(
    files: &dyn Files,
    main: &Path,
    inline: bool,
    limit: usize,
) -> io::Result<Flattened> {
    let mut flattener = Flattener {
        files,
        result: Flattened {
            files: vec![main.to_owned()],
            ..Flattened::default()
        },
        stack: vec![tidy(main)],
        include_only: None,
        scanned: HashMap::new(),
        read_bytes: 0,
        limit,
    };
    flattener.check_size(main)?;
    let text = read_tex(files, main)?;
    flattener.count(text.len())?;
    flattener.result.line_starts.push(line_starts(&text));
    let piece = if inline {
        flattener.expand(&text, Path::new(""), 0)?
    } else {
        flattener.scan_skipped_includes(&text, Path::new(""))?;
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

/// The maximum number of files that can be nested when inlining. Files
/// nested more than one level deeper are not protected from being
/// overwritten by the output, which is safe because TeX cannot open that
/// many files at once (TeX Live allows 15), so such a file is never an input.
const MAX_DEPTH: usize = 32;

/// The most text, in bytes, that inlining may read. Each inclusion also
/// counts [`INCLUSION_COST`] bytes, and the files that skipped includes
/// name count as well, because they are read to find more includes. The
/// flattened text is never longer than this count, so the count also bounds
/// the memory that inlining uses.
const MAX_TEXT: usize = 256 << 20;

/// The bytes that each inlined file counts towards [`MAX_TEXT`] on top of
/// its text. This covers the `\clearpage` lines of an `\include` and the
/// space at the end of a file, and it stops a document that includes empty
/// files billions of times.
const INCLUSION_COST: usize = 64;

struct Flattener<'f> {
    files: &'f dyn Files,
    result: Flattened,
    /// The files being expanded or scanned, outermost first, to detect cycles.
    stack: Vec<PathBuf>,
    /// The names in the last `\includeonly` so far, without `.tex`.
    include_only: Option<HashSet<String>>,
    /// The files already scanned for skipped includes, with the directory
    /// that their names are relative to, mapped to the smallest nesting
    /// depth of such a scan. Scanning a file again at the same or a greater
    /// depth finds nothing new, and without this check a file that includes
    /// another one twice, which includes a third one twice and so on, would
    /// be scanned billions of times. A scan does not depend on which files
    /// enclose it, so a scan that is still running counts as well.
    scanned: HashMap<(PathBuf, PathBuf), usize>,
    read_bytes: usize,
    /// See [`MAX_TEXT`].
    limit: usize,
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
    fn expand(&mut self, text: &str, base: &Path, file: usize) -> io::Result<Piece> {
        self.expand_at(text, base, file, 0)
    }

    /// Like [`Flattener::expand`] for part of a file: `text` starts at byte
    /// `offset` of file `file`.
    fn expand_at(
        &mut self,
        text: &str,
        base: &Path,
        file: usize,
        offset: usize,
    ) -> io::Result<Piece> {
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
                    return Ok(out);
                }
                Found::EndInput => out.copy(&text[span.clone()], file, offset + span.start),
                Found::Inclusion { kind, name } => {
                    let rest_of_line = text[span.end..].split('\n').next().unwrap_or("");
                    let line_ends = rest_of_line.trim().is_empty();
                    match self.included(&kind, &name, base, line_ends)? {
                        Some(contents) => out.append(contents),
                        None => out.copy(&text[span.clone()], file, offset + span.start),
                    }
                }
            }
        }
        out.copy(&text[cursor..], file, offset + cursor);
        Ok(out)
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
    ) -> io::Result<Option<Piece>> {
        if let Inclusion::Import(directory) | Inclusion::SubImport(directory) = kind {
            self.skip_include(kind, name, base)?;
            self.warn(format!(
                "\\import and similar commands are not inlined ({})",
                directory.join(name).display()
            ));
            return Ok(None);
        }
        if *kind == Inclusion::Include
            && self
                .include_only
                .as_ref()
                .is_some_and(|only| !only.contains(without_tex(name)))
        {
            self.skip_include(kind, name, base)?;
            // LaTeX starts a new page for a file that \includeonly leaves
            // out. The braces end the command name before a following letter.
            // The page break can be longer than the command that it
            // replaces, so it counts towards the limit.
            let page_break = "\\clearpage{}";
            self.count(page_break.len())?;
            let mut piece = Piece::default();
            piece.raw(page_break);
            return Ok(Some(piece));
        }
        if self.stack.len() >= MAX_DEPTH {
            self.skip_include(kind, name, base)?;
            self.warn(format!("{name} is nested too deeply to be inlined"));
            return Ok(None);
        }

        let Some((path, text)) = self.find_file(kind, name, base)? else {
            return Ok(None);
        };
        // The text counts even if it is not inlined, because a file that
        // includes itself many times is read that many times.
        self.count(text.len().saturating_add(INCLUSION_COST))?;
        // With the subfiles package, names inside a subfile are relative to
        // the subfile's directory.
        let (body, base) = match kind {
            Inclusion::Subfile => (
                document_body(&text),
                path.parent().map_or_else(PathBuf::new, Path::to_owned),
            ),
            _ => (text.as_str(), base.to_owned()),
        };
        if self.stack.contains(&path) {
            self.warn(format!(
                "{} includes itself and is not inlined again",
                path.display()
            ));
            // The names in the file may lead elsewhere from here than where
            // it is inlined, so the files that they name are protected too.
            self.skip_file(path, &base)?;
            return Ok(None);
        }
        let file = match self.result.files.iter().position(|f| *f == path) {
            Some(index) => index,
            None => {
                self.result.files.push(path.clone());
                self.result.line_starts.push(line_starts(&text));
                self.result.files.len() - 1
            }
        };
        let body_offset = body.as_ptr() as usize - text.as_ptr() as usize;
        self.stack.push(path);
        let contents = self.expand_at(body, &base, file, body_offset);
        self.stack.pop();
        let mut contents = contents?;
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
        Ok(Some(match kind {
            Inclusion::Include => {
                let mut piece = Piece::default();
                piece.raw("\\clearpage\n");
                piece.append(contents);
                piece.raw("\\clearpage{}");
                piece
            }
            _ => contents,
        }))
    }

    /// Reads the file that `name` refers to, trying the names that LaTeX
    /// would try.
    fn find_file(
        &mut self,
        kind: &Inclusion,
        name: &str,
        base: &Path,
    ) -> io::Result<Option<(PathBuf, String)>> {
        for path in include_paths(kind, name, base) {
            self.check_size(&path)?;
            match read_tex(self.files, &path) {
                Ok(text) => return Ok(Some((path, text))),
                Err(error) => {
                    self.result.include_candidates.push(path);
                    if error.kind() == io::ErrorKind::Unsupported {
                        self.warn(format!("{error}; {name} is not inlined"));
                        return Ok(None);
                    }
                }
            }
        }
        self.warn(format!("cannot read {name}; it is not inlined"));
        Ok(None)
    }

    fn skip_include(&mut self, kind: &Inclusion, name: &str, base: &Path) -> io::Result<()> {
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
            let base = match kind {
                Inclusion::Subfile => path.parent().unwrap_or(base).to_owned(),
                _ => lookup.clone(),
            };
            self.skip_file(path, &base)?;
        }
        Ok(())
    }

    /// Records `path` as a skipped include, and scans it for the files that
    /// it includes in turn, with names relative to `base`.
    ///
    /// The scan does not skip files that are being inlined or scanned
    /// already. Their names may lead elsewhere from here, and the depth
    /// limit and the `scanned` map end the scan of a file that includes
    /// itself.
    fn skip_file(&mut self, path: PathBuf, base: &Path) -> io::Result<()> {
        self.result.skipped_includes.push(path.clone());
        // Read the file at the inlining limit and record its immediate
        // includes before stopping the scan.
        let depth = self.stack.len();
        if depth > MAX_DEPTH {
            return Ok(());
        }
        let key = (path.clone(), base.to_owned());
        if self.scanned.get(&key).is_some_and(|&seen| seen <= depth) {
            return Ok(());
        }
        self.scanned.insert(key, depth);
        self.check_size(&path)?;
        let Some(text) = self.files.read_skipped(&path) else {
            return Ok(());
        };
        // The scan reads files without bound otherwise, for example through
        // symbolic links that give the same file a new name at each step.
        self.count(text.len().saturating_add(INCLUSION_COST))?;
        self.stack.push(path);
        let scanned = self.scan_skipped_includes(&text, base);
        self.stack.pop();
        scanned
    }

    fn scan_skipped_includes(&mut self, text: &str, base: &Path) -> io::Result<()> {
        for (_, found) in find(text) {
            if let Found::Inclusion { kind, name } = found {
                self.skip_include(&kind, &name, base)?;
            }
        }
        Ok(())
    }

    fn warn(&mut self, message: String) {
        if !self.result.warnings.contains(&message) {
            self.result.warnings.push(message);
        }
    }

    /// Counts `len` more bytes towards the limit on the text that inlining
    /// reads, and returns an error once the total passes the limit.
    fn count(&mut self, len: usize) -> io::Result<()> {
        self.read_bytes = self.read_bytes.saturating_add(len);
        if self.read_bytes <= self.limit {
            return Ok(());
        }
        Err(self.too_large())
    }

    /// Returns the error of [`Flattener::count`] before reading `path` if
    /// the file is known to be longer than what is left of the limit.
    fn check_size(&self, path: &Path) -> io::Result<()> {
        let left = self.limit.saturating_sub(self.read_bytes) as u64;
        match self.files.size(path) {
            Some(size) if size > left => Err(self.too_large()),
            _ => Ok(()),
        }
    }

    fn too_large(&self) -> io::Error {
        let limit = if self.limit.is_multiple_of(1 << 20) {
            format!("{} MiB", self.limit >> 20)
        } else {
            format!("{} bytes", self.limit)
        };
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "the document and the files that it includes add up to more than {limit} of \
                 text, which usually means that some file is included too many times"
            ),
        )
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

    /// Files `0.tex` to `{levels}.tex`, where each file includes the next one
    /// `copies` times and the last one holds `last`.
    fn doubling_files(levels: usize, copies: usize, last: &str) -> MemoryFiles {
        MemoryFiles(
            (0..=levels)
                .map(|level| {
                    let text = if level == levels {
                        last.to_owned()
                    } else {
                        format!("\\input{{{}}}\n", level + 1).repeat(copies)
                    };
                    (PathBuf::from(format!("{level}.tex")), text)
                })
                .collect(),
        )
    }

    #[test]
    fn stops_when_repeated_includes_make_the_text_too_long() {
        // Without a limit, the text would hold 2^20 copies of the last file.
        let files = doubling_files(20, 2, "some text\n");
        let error = read_with_limit(&files, Path::new("0.tex"), true, 100_000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert!(
            error.to_string().contains("more than 100000 bytes"),
            "{error}"
        );
        // Empty files cost something too, so that billions of them stop as
        // well instead of taking forever.
        let empty = doubling_files(30, 2, "");
        let error = read_with_limit(&empty, Path::new("0.tex"), true, 100_000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        // A file that includes itself many times is read that many times.
        let looping = MemoryFiles::from_slice(&[("0.tex", &"\\input{0}\n".repeat(10_000))]);
        let error = read_with_limit(&looping, Path::new("0.tex"), true, 100_000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        // The same documents below the limit are inlined as before.
        let small = doubling_files(3, 2, "x\n");
        let result = read_with_limit(&small, Path::new("0.tex"), true, 100_000).unwrap();
        assert_eq!(result.text.matches('x').count(), 8);
        let error = read_with_limit(&files, Path::new("0.tex"), true, 1 << 20).unwrap_err();
        assert!(error.to_string().contains("more than 1 MiB"), "{error}");
    }

    #[test]
    fn scans_each_skipped_file_once_however_often_it_is_included() {
        // Without inlining, the includes are only scanned. Scanning every
        // path to each file would take 2^33 steps.
        let files = doubling_files(40, 2, "");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ =
                sender.send(read(&files, Path::new("0.tex"), false).map(|r| r.skipped_includes));
        });
        let skipped = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("scanning repeated includes did not finish")
            .unwrap();
        assert!(skipped.contains(&PathBuf::from("33.tex")), "{skipped:?}");
        assert!(skipped.len() < 1000, "{}", skipped.len());
    }

    #[test]
    fn scans_a_skipped_file_again_where_its_names_lead_elsewhere() {
        // Inlined as a subfile, d/p.tex reads d/victim.tex. Through the
        // skipped x.tex, it reads victim.tex in the main directory. The first
        // scan of x.tex starts while d/p.tex is being inlined, and y.tex
        // leads to x.tex again at the same depth.
        let result = flatten(&[
            (
                "main.tex",
                "\\includeonly{}\n\\subfile{d/p}\n\\include{y}\n",
            ),
            ("d/p.tex", "\\include{z}\n\\input{victim}\n"),
            ("d/z.tex", "\\subfile{../x}\n"),
            ("x.tex", "\\input{d/p}\n"),
            ("y.tex", "\\include{w}\n"),
            ("w.tex", "\\subfile{x}\n"),
        ]);
        let skipped = &result.skipped_includes;
        assert!(
            skipped.contains(&PathBuf::from("victim.tex")),
            "{skipped:?}"
        );

        // The same holds for a file that is inlined and then included again
        // from another directory.
        let result = flatten(&[
            ("main.tex", "\\subfile{d/p}\n"),
            ("d/p.tex", "\\subfile{../q}\n\\input{victim}\n"),
            ("q.tex", "\\input{d/p}\n"),
        ]);
        let skipped = &result.skipped_includes;
        assert!(
            skipped.contains(&PathBuf::from("victim.tex")),
            "{skipped:?}"
        );
    }

    /// Files that all hold `text` under any name that ends in `x.tex`, as
    /// if the directories `a` and `b` were symbolic links to the main
    /// directory.
    struct Linked(&'static str);

    impl Files for Linked {
        fn read(&self, path: &Path) -> io::Result<String> {
            if path.ends_with("x.tex") {
                Ok(self.0.to_owned())
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        }

        fn open_binary(&self, _: &Path) -> Result<Box<dyn Read + '_>, FileError> {
            Err(FileError::NotFound)
        }
    }

    #[test]
    fn stops_when_skipped_files_have_too_many_names() {
        // Every scan finds the file under two new names, which would take
        // 2^33 scans.
        let files = Linked("\\subimport{a/}{x}\n\\subimport{b/}{x}\n");
        let error = read_with_limit(&files, Path::new("x.tex"), true, 100_000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn the_text_stays_within_the_limit() {
        // Each skipped \include becomes a page break that is one byte
        // longer than the command. All 12 bytes of the page break count.
        let main = format!("\\includeonly{{}}{}", "\\include{a}".repeat(100));
        let files = MemoryFiles::from_slice(&[("main.tex", &main)]);
        let limit = main.len() + 99;
        let error = read_with_limit(&files, Path::new("main.tex"), true, limit).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        let result =
            read_with_limit(&files, Path::new("main.tex"), true, main.len() + 1200).unwrap();
        assert_eq!(result.text.len(), main.len() + 100);
        let error = read_with_limit(&files, Path::new("main.tex"), false, 10).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    /// Files that say that `huge.tex` is larger than any limit, and fail
    /// the test if it is read anyway.
    struct Huge(MemoryFiles);

    impl Files for Huge {
        fn read(&self, path: &Path) -> io::Result<String> {
            assert!(!path.ends_with("huge.tex"), "read {}", path.display());
            self.0.read(path)
        }

        fn size(&self, path: &Path) -> Option<u64> {
            path.ends_with("huge.tex").then_some(u64::MAX)
        }

        fn open_binary(&self, path: &Path) -> Result<Box<dyn Read + '_>, FileError> {
            self.0.open_binary(path)
        }
    }

    #[test]
    fn stops_before_reading_a_file_that_is_too_large() {
        for (main, inline) in [
            ("\\input{huge}", true),
            ("\\includeonly{}\\include{huge}", true),
            ("\\input{huge}", false),
        ] {
            let files = Huge(MemoryFiles::from_slice(&[
                ("main.tex", main),
                ("huge.tex", ""),
            ]));
            let error = read_with_limit(&files, Path::new("main.tex"), inline, 1000).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::FileTooLarge, "{main}");
        }
        let files = Huge(MemoryFiles::from_slice(&[("huge.tex", "")]));
        let error = read_with_limit(&files, Path::new("huge.tex"), true, 1000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn knows_the_size_of_files_on_the_disk() {
        let dir = std::env::temp_dir().join(format!("difftexr-size-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("main.tex"), "\\input{big}\n").unwrap();
        std::fs::write(dir.join("big.tex"), "x".repeat(2000)).unwrap();
        let disk = Disk::new(&dir);
        assert_eq!(disk.size(Path::new("big.tex")), Some(2000));
        assert_eq!(disk.size(Path::new("sub")), None);
        assert_eq!(disk.size(Path::new("missing.tex")), None);
        let error = read_with_limit(&disk, Path::new("main.tex"), true, 1000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        std::fs::remove_dir_all(&dir).unwrap();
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
        // The file that includes itself is scanned once more for the names
        // in it, which also protects the name `loop` as written.
        assert_eq!(
            result.skipped_includes,
            ["loop.tex", "loop.tex", "loop"].map(PathBuf::from)
        );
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
    fn relative_names_take_the_form_that_tex_writes() {
        let name = |path: &str, base: &str| {
            relative_name(Path::new(path), Path::new(base))
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        assert_eq!(name("/w/main.tex", "/w").as_deref(), Some("./main.tex"));
        assert_eq!(name("/w/ch/a.tex", "/w").as_deref(), Some("./ch/a.tex"));
        assert_eq!(
            name("/w/shared/s.tex", "/w/paper/out").as_deref(),
            Some("../../shared/s.tex")
        );
        // The directory itself, a relative path and a base with `..` have
        // no such name.
        assert_eq!(name("/w", "/w"), None);
        assert_eq!(name("w/main.tex", "/w"), None);
        assert_eq!(name("/w/main.tex", "/w/x/.."), None);
    }

    #[cfg(unix)]
    #[test]
    fn tex_names_are_paths_as_they_are_on_unix() {
        let path = Path::new("/w/ch/a.tex");
        assert_eq!(
            tex_name(path, Path::new("/elsewhere")).unwrap().as_ref(),
            b"/w/ch/a.tex"
        );
    }

    #[cfg(windows)]
    #[test]
    fn tex_names_avoid_volume_guid_and_device_paths() {
        let volume = r"\\?\Volume{00000000-0000-0000-0000-000000000000}";
        let other = r"\\?\Volume{11111111-1111-1111-1111-111111111111}";
        let path = PathBuf::from(format!(r"{volume}\work\ch\a.tex"));
        // TeX cannot read the GUID path, so the name is relative.
        assert_eq!(
            tex_name(&path, Path::new(&format!(r"{volume}\work")))
                .unwrap()
                .as_ref(),
            b"./ch/a.tex"
        );
        assert_eq!(
            tex_name(&path, Path::new(&format!(r"{volume}\work\out")))
                .unwrap()
                .as_ref(),
            b"../ch/a.tex"
        );
        // From another volume no relative name leads there.
        let error = tex_name(&path, Path::new(&format!(r"{other}\work"))).unwrap_err();
        assert!(error.contains("TeX cannot read"), "{error}");
        let error = tex_name(Path::new(r"\\.\COM1"), Path::new(r"C:\work")).unwrap_err();
        assert!(error.contains("TeX cannot read"), "{error}");
        // Drive and share paths are written as path_for_tex writes them.
        assert_eq!(
            tex_name(
                Path::new(r"\\?\C:\work\main.tex"),
                Path::new(&format!(r"{other}\x"))
            )
            .unwrap()
            .as_ref(),
            b"C:/work/main.tex"
        );
    }

    #[cfg(windows)]
    #[test]
    fn tex_names_use_the_drive_letter_of_a_volume_guid_path() {
        let dir =
            std::env::temp_dir().join(format!("difftexr-volume-guid-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = std::fs::canonicalize(&dir).unwrap().join("main.tex");
        std::fs::write(&file, "x").unwrap();
        // The canonical form is \\?\C:\…, and mountvol prints the volume
        // GUID path of C:\. Without mountvol there is nothing to check.
        let text = file.to_str().unwrap().to_owned();
        let (drive, rest) = text.strip_prefix(r"\\?\").unwrap().split_at(3);
        let volume = Command::new("mountvol")
            .args([drive, "/L"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|volume| volume.starts_with(r"\\?\Volume{"));
        if let Some(volume) = volume {
            let path = PathBuf::from(format!("{volume}{rest}"));
            let elsewhere = Path::new(r"\\?\Volume{11111111-1111-1111-1111-111111111111}\work");
            assert_eq!(tex_name(&path, elsewhere).unwrap(), path_for_tex(&file));
        }
        std::fs::remove_dir_all(&dir).unwrap();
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

    /// Makes a repository in a new temporary directory named after `name`,
    /// with `a.tex` and `old.tex` committed and `old.tex` then deleted from
    /// the disk. Returns the temporary directory and the repository in it.
    fn repository_with_a_deleted_file(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("difftexr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.tex"), "a\n").unwrap();
        std::fs::write(repo.join("old.tex"), "old\n").unwrap();
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-qm", "init"]);
        std::fs::remove_file(repo.join("old.tex")).unwrap();
        (dir, repo)
    }

    #[cfg(unix)]
    #[test]
    fn only_the_top_directory_is_made_canonical() {
        let dir = std::env::temp_dir().join(format!(
            "difftexr-canonical-top-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("real")).unwrap();
        std::os::unix::fs::symlink(repo.join("real"), repo.join("chap")).unwrap();
        std::os::unix::fs::symlink(&repo, dir.join("alias")).unwrap();
        let top = std::fs::canonicalize(&repo).unwrap();
        let strip = |path: &Path| strip_canonical_top(path, &top);
        assert_eq!(strip(&top.join("a.tex")), Some(PathBuf::from("a.tex")));
        // A link below the top is not followed, because chap may have been
        // a directory in the commit.
        assert_eq!(
            strip(&dir.join("alias/chap/old.tex")),
            Some(PathBuf::from("chap/old.tex"))
        );
        assert_eq!(
            strip(&dir.join("alias/gone/../x.tex")),
            Some(PathBuf::from("gone/../x.tex"))
        );
        assert_eq!(strip(&dir.join("elsewhere/x.tex")), None);
        assert_eq!(strip(Path::new("/no-such-root-for-difftexr/x")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn other_spellings_of_the_repository_work_only_where_the_system_has_them() {
        let (dir, repo) = repository_with_a_deleted_file("repository-spelling-test");
        let rev = GitRevision::open(&repo, "HEAD").unwrap();
        let canonical = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(rev.read(&canonical.join("a.tex")).unwrap(), "a\n");
        assert_eq!(rev.read(&canonical.join("old.tex")).unwrap(), "old\n");

        std::os::unix::fs::symlink(&canonical, dir.join("alias")).unwrap();
        let through_link = rev.read(&dir.join("alias/a.tex"));
        if cfg!(target_os = "macos") {
            // On macOS a link leads to the same canonical form, as /var does
            // to /private/var, also for a file that only git has.
            assert_eq!(through_link.unwrap(), "a\n");
            assert_eq!(rev.read(&dir.join("alias/old.tex")).unwrap(), "old\n");
            assert_eq!(rev.read(&repo.join("a.tex")).unwrap(), "a\n");
            // The default file system of macOS ignores case.
            let upper = dir.join("REPO");
            if upper.exists() {
                assert_eq!(rev.read(&upper.join("old.tex")).unwrap(), "old\n");
            }
        } else {
            // Elsewhere the spelling must match, as before.
            let error = through_link.unwrap_err();
            assert!(
                error.to_string().contains("outside the repository"),
                "{error}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_repository_may_be_named_in_another_case_on_windows() {
        let (dir, repo) = repository_with_a_deleted_file("repository-case-test");
        let rev = GitRevision::open(&repo, "HEAD").unwrap();
        let canonical = std::fs::canonicalize(&repo).unwrap();
        let ordinary = String::from_utf8_lossy(&path_for_tex(&canonical)).into_owned();
        for spelling in [ordinary.to_uppercase(), ordinary.to_lowercase()] {
            let top = Path::new(&spelling);
            assert_eq!(rev.read(&top.join("a.tex")).unwrap(), "a\n", "{spelling}");
            assert_eq!(
                rev.read(&top.join("old.tex")).unwrap(),
                "old\n",
                "{spelling}"
            );
        }
        // The verbatim form names the same directory.
        assert_eq!(rev.read(&canonical.join("old.tex")).unwrap(), "old\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_revision_that_git_cannot_resolve_is_not_a_commit() {
        let dir = std::env::temp_dir().join(format!(
            "difftexr-git-revision-errors-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let repo = dir.join("repo");
        std::fs::write(repo.join("a.tex"), "a\n").unwrap();
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-qm", "init"]);

        assert!(GitRevision::open(&repo, "HEAD").is_ok());
        // A name that resolves to nothing, and a name of a file instead of
        // a commit, are not commits.
        for revision in ["no-such-branch", "HEAD:a.tex", "--output=x"] {
            let error = GitRevision::open(&repo, revision).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
            let message = error.to_string();
            assert!(
                message.starts_with(&format!("{revision} is not a git commit")),
                "{message}"
            );
        }

        // A damaged commit is not a commit either, and git's message says
        // why. Here the file of an object holds the contents of another one.
        let head = git_line(&repo, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(repo.join("other.txt"), "other\n").unwrap();
        let damaged = git_line(&repo, &["hash-object", "other.txt"]).unwrap();
        let objects = repo.join(".git").join("objects");
        std::fs::create_dir_all(objects.join(&damaged[..2])).unwrap();
        std::fs::copy(
            objects.join(&head[..2]).join(&head[2..]),
            objects.join(&damaged[..2]).join(&damaged[2..]),
        )
        .unwrap();
        let error = GitRevision::open(&repo, &damaged).unwrap_err();
        assert!(error.to_string().contains("hash mismatch"), "{error}");

        // Outside a repository, git fails with a message of its own, which
        // is passed on.
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        if !is_git_work_tree(&outside) {
            let error = resolve_revision(&outside, "HEAD", "HEAD").unwrap_err();
            assert_ne!(error.kind(), io::ErrorKind::NotFound);
            assert!(!error.to_string().contains("not a git commit"), "{error}");
            assert!(error.to_string().contains("git"), "{error}");
        }

        let missing = dir.join("missing");
        let error = resolve_revision(&missing, "HEAD", "HEAD").unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("cannot run git in "), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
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
