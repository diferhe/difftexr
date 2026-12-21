//! Reads files as bytes, for images, from the disk or from git.
//!
//! An image is hashed while it is read, so it is streamed and never held in
//! memory whole. A failed read must never look like a missing file or like
//! a short file, because either would change what difftexr marks.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};

/// This says why a file could not be opened as bytes.
#[derive(Debug)]
pub enum FileError {
    /// The file does not exist in this version.
    NotFound,
    /// The file cannot be read as an image file, for example a symbolic
    /// link or a submodule in git, or a path that leaves the repository.
    Unsupported(String),
    /// Reading failed, for example because git could not run.
    Read(io::Error),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileError::NotFound => write!(f, "the file does not exist"),
            FileError::Unsupported(reason) => write!(f, "{reason}"),
            FileError::Read(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FileError {}

/// This says whether a file is at a path, and if not, why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    File,
    Missing,
    /// Something is there that cannot be read as an image file. The text
    /// says why.
    Unsupported(String),
    /// Looking failed. The text says why.
    Error(String),
}

impl<T> From<Result<T, FileError>> for Probe {
    fn from(result: Result<T, FileError>) -> Self {
        match result {
            Ok(_) => Probe::File,
            Err(FileError::NotFound) => Probe::Missing,
            Err(FileError::Unsupported(reason)) => Probe::Unsupported(reason),
            Err(FileError::Read(error)) => Probe::Error(error.to_string()),
        }
    }
}

/// This is what `git cat-file --batch-check` says about one object name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Missing,
    /// The name is a submodule, whose commit is not in this repository.
    Submodule,
    Object {
        /// This is the tree entry mode, such as `100644`, `120000` for a
        /// symbolic link or `160000` for a submodule. It is empty for an
        /// object named without a path, such as a commit.
        mode: String,
        /// This is the object type: `blob`, `tree`, `commit` or `tag`.
        kind: String,
        id: String,
    },
}

/// Asks git about each of `names` (such as `<commit>:<path>`) in one run.
/// A name must not hold a line break, since the names are sent one per line.
pub(super) fn batch_check(top: &Path, names: &[String]) -> Result<Vec<Entry>, FileError> {
    if names.iter().any(|name| name.contains(['\n', '\r'])) {
        return Err(FileError::Unsupported(
            "a path with a line break cannot be read from git".to_owned(),
        ));
    }
    let mut child = Command::new("git")
        .current_dir(top)
        .args([
            "cat-file",
            "--batch-check=%(objectmode) %(objecttype) %(objectname)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(FileError::Read)?;
    let mut input = String::new();
    for name in names {
        input.push_str(name);
        input.push('\n');
    }
    // The names are written from a thread of their own while the answers
    // are read here. Writing them all first could fill both pipes, and then
    // git and difftexr would wait for each other. wait_with_output always
    // waits for git, also when writing failed.
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let (written, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input.as_bytes()));
        let output = child.wait_with_output();
        (writer.join(), output)
    });
    let output = output.map_err(FileError::Read)?;
    match written {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(FileError::Read(error)),
        Err(_) => return Err(FileError::Read(io::Error::other("writing to git failed"))),
    }
    if !output.status.success() {
        return Err(FileError::Read(io::Error::other(format!(
            "git cat-file failed with {}",
            output.status
        ))));
    }
    let text = String::from_utf8(output.stdout).map_err(|_| unexpected())?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() != names.len() {
        return Err(unexpected());
    }
    names
        .iter()
        .zip(lines)
        .map(|(name, line)| parse_entry(name, line))
        .collect()
}

/// Reads one answer of `git cat-file --batch-check` for `name`.
fn parse_entry(name: &str, line: &str) -> Result<Entry, FileError> {
    if line.strip_prefix(name) == Some(" missing") {
        return Ok(Entry::Missing);
    }
    if let Some(id) = line.strip_suffix(" submodule")
        && id.len() >= 40
        && id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(Entry::Submodule);
    }
    let mut fields = line.split(' ');
    let (Some(mode), Some(kind), Some(id), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(unexpected());
    };
    // An object named without a path, such as the commit itself, has no
    // mode.
    let mode_ok =
        mode.is_empty() || (mode.len() == 6 && mode.bytes().all(|b| (b'0'..=b'7').contains(&b)));
    let kind_ok = matches!(kind, "blob" | "tree" | "commit" | "tag");
    let id_ok = id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit());
    if !(mode_ok && kind_ok && id_ok) {
        return Err(unexpected());
    }
    Ok(Entry::Object {
        mode: mode.to_owned(),
        kind: kind.to_owned(),
        id: id.to_owned(),
    })
}

fn unexpected() -> FileError {
    FileError::Read(io::Error::new(
        io::ErrorKind::InvalidData,
        "git cat-file printed something unexpected",
    ))
}

/// Hashes the contents of `reader` with BLAKE3, streaming them.
pub fn hash_reader(reader: &mut dyn Read) -> io::Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    io::copy(reader, &mut hasher)?;
    Ok(*hasher.finalize().as_bytes())
}

/// Hashes the blobs `ids` with one run of `git cat-file --batch`, which
/// prints each blob after a header line with its size.
pub(super) fn hash_blobs(top: &Path, ids: &[String]) -> Result<Vec<[u8; 32]>, FileError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = Command::new("git")
        .current_dir(top)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(FileError::Read)?;
    let mut input = String::new();
    for id in ids {
        input.push_str(id);
        input.push('\n');
    }
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    // As in batch_check, the ids are written from a thread of their own while
    // the blobs are read here, and git is always waited for.
    let (written, digests, status) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input.as_bytes()));
        let mut reader = io::BufReader::new(stdout);
        let digests = ids
            .iter()
            .map(|id| read_blob(&mut reader, id))
            .collect::<io::Result<Vec<_>>>();
        // Whatever is left is read, so that git can finish.
        let _ = io::copy(&mut reader, &mut io::sink());
        let status = child.wait();
        (writer.join(), digests, status)
    });
    let status = status.map_err(FileError::Read)?;
    if !status.success() {
        return Err(FileError::Read(io::Error::other(format!(
            "git cat-file failed with {status}"
        ))));
    }
    match written {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(FileError::Read(error)),
        Err(_) => return Err(FileError::Read(io::Error::other("writing to git failed"))),
    }
    digests.map_err(FileError::Read)
}

/// Reads one blob of `git cat-file --batch` output, `<id> blob <size>`, the
/// bytes and a line break, and hashes the bytes.
fn read_blob(reader: &mut impl io::BufRead, id: &str) -> io::Result<[u8; 32]> {
    let mut header = String::new();
    reader.read_line(&mut header)?;
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "git cat-file printed something unexpected",
        )
    };
    let mut fields = header.trim_end_matches('\n').split(' ');
    let (Some(name), Some("blob"), Some(size), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(invalid());
    };
    let size: u64 = size.parse().map_err(|_| invalid())?;
    if name != id {
        return Err(invalid());
    }
    let mut blob = reader.by_ref().take(size);
    let digest = hash_reader(&mut blob)?;
    if blob.limit() != 0 {
        return Err(invalid());
    }
    let mut newline = [0u8; 1];
    reader.read_exact(&mut newline)?;
    if newline != *b"\n" {
        return Err(invalid());
    }
    Ok(digest)
}

/// Starts git to print the blob `id`, and returns a reader for its bytes.
pub(super) fn open_blob(top: &Path, id: &str) -> Result<ChildReader, FileError> {
    let child = Command::new("git")
        .current_dir(top)
        .args(["cat-file", "blob", id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(FileError::Read)?;
    Ok(ChildReader::new(child))
}

/// This reads the output of a child process. At the end of the output, it
/// waits for the process and gives an error if the process failed, so that
/// output cut short by a failure is never taken for the whole file.
pub struct ChildReader {
    child: Child,
    stdout: ChildStdout,
    finished: bool,
}

impl ChildReader {
    /// Takes over `child`, whose standard output must be piped.
    pub(super) fn new(mut child: Child) -> Self {
        let stdout = child.stdout.take().expect("stdout is piped");
        Self {
            child,
            stdout,
            finished: false,
        }
    }
}

impl Read for ChildReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        let n = self.stdout.read(buf)?;
        if n == 0 && !buf.is_empty() {
            self.finished = true;
            let status = self.child.wait()?;
            if !status.success() {
                return Err(io::Error::other(format!("git failed with {status}")));
            }
        }
        Ok(n)
    }
}

impl Drop for ChildReader {
    fn drop(&mut self) {
        // A reader that is dropped early leaves no running process behind.
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn shell(script: &str) -> ChildReader {
        let child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        ChildReader::new(child)
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_succeeds_gives_its_whole_output() {
        let mut bytes = Vec::new();
        shell("printf 'a\\000b'").read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"a\0b");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_fails_after_some_output_gives_an_error() {
        let mut bytes = Vec::new();
        let result = shell("printf abc; exit 3").read_to_end(&mut bytes);
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_reader_dropped_early_stops_its_child() {
        let mut reader = shell("printf a; sleep 30");
        let mut first = [0u8; 1];
        reader.read_exact(&mut first).unwrap();
        let started = std::time::Instant::now();
        drop(reader);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn reads_answers_of_batch_check() {
        let id = "e25f1814e51579d5f55c0f1fe0135ddb28a47f4a";
        assert_eq!(
            parse_entry("C:a.png", &format!("100644 blob {id}")).unwrap(),
            Entry::Object {
                mode: "100644".into(),
                kind: "blob".into(),
                id: id.into()
            }
        );
        assert_eq!(
            parse_entry("C:a b.png", "C:a b.png missing").unwrap(),
            Entry::Missing
        );
        assert_eq!(
            parse_entry(
                "C:sub",
                "7c4e5755f4e821f83f680ff3d2ab94f59b9decf7 submodule"
            )
            .unwrap(),
            Entry::Submodule
        );
        for bad in [
            "",
            "C:other.png missing",
            "100644 blob",
            "100644 blob xyz",
            "10064 blob e25f1814e51579d5f55c0f1fe0135ddb28a47f4a",
            "100644 thing e25f1814e51579d5f55c0f1fe0135ddb28a47f4a",
            "C:a.png ambiguous",
        ] {
            assert!(parse_entry("C:a.png", bad).is_err(), "{bad:?}");
        }
    }
}
