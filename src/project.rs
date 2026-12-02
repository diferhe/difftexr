//! Reads the files of one version of a document and inlines the files that
//! it includes.
//!
//! A version comes either from the disk or from a git revision; both are
//! read through [`Files`]. [`flatten`] replaces `\input`, `\include` and
//! `\subfile` with the contents of the files they name, so that a document
//! split over several files can be compared as one.

use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::lex::{self, TokenKind};

/// A source of files for one version of a document. Paths are relative to
/// the directory of the main file, which is also where LaTeX looks for
/// included files.
pub trait Files {
    fn read(&self, path: &Path) -> io::Result<String>;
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
}

/// Files as they were in a git revision.
#[derive(Debug, Clone)]
pub struct GitRevision {
    /// The top directory of the repository.
    top: PathBuf,
    /// The directory of the main file, relative to `top`.
    prefix: PathBuf,
    revision: String,
}

impl GitRevision {
    /// Opens `revision` of the repository that contains the directory `dir`.
    /// Paths given to [`Files::read`] are then relative to `dir`.
    pub fn open(dir: &Path, revision: &str) -> io::Result<Self> {
        let top = git(dir, &["rev-parse", "--show-toplevel"])?;
        let prefix = git(dir, &["rev-parse", "--show-prefix"])?;
        git(
            dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{revision}^{{commit}}"),
            ],
        )
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{revision} is not a git revision"),
            )
        })?;
        Ok(Self {
            top: PathBuf::from(top.trim_end()),
            prefix: PathBuf::from(prefix.trim_end()),
            revision: revision.to_owned(),
        })
    }
}

impl Files for GitRevision {
    fn read(&self, path: &Path) -> io::Result<String> {
        let path = normalise(&self.prefix.join(path)).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is outside the repository", path.display()),
            )
        })?;
        let path = path
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        git(&self.top, &["show", &format!("{}:{path}", self.revision)])
    }
}

/// Runs git in `dir` and returns its output.
fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            message.trim().to_owned(),
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "git printed invalid UTF-8"))
}

/// Resolves `.` and `..` in a relative path. Returns `None` if the path
/// leaves its starting directory.
fn normalise(path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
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

/// A document with its included files inlined.
#[derive(Debug, Clone, Default)]
pub struct Flattened {
    pub text: String,
    /// Every file that was read, the main file first.
    pub files: Vec<PathBuf>,
    /// Problems that did not stop the flattening, such as a missing file.
    /// The command that names such a file is left as it is.
    pub warnings: Vec<String>,
}

/// Reads the main file and, if `inline` is set, replaces `\input`,
/// `\include` and `\subfile` with the contents of the files they name.
pub fn read(files: &dyn Files, main: &Path, inline: bool) -> io::Result<Flattened> {
    let text = files.read(main)?;
    let mut flattener = Flattener {
        files,
        result: Flattened {
            files: vec![main.to_owned()],
            ..Flattened::default()
        },
        stack: vec![main.to_owned()],
        include_only: None,
    };
    if inline {
        flattener.include_only = include_only(&text);
        let text = flattener.expand(&text);
        flattener.result.text = text;
    } else {
        flattener.result.text = text;
    }
    Ok(flattener.result)
}

/// The deepest nesting of included files that is followed.
const MAX_DEPTH: usize = 32;

struct Flattener<'f> {
    files: &'f dyn Files,
    result: Flattened,
    /// The files being expanded, outermost first, to detect cycles.
    stack: Vec<PathBuf>,
    /// The names listed in `\includeonly`, if the document has one.
    include_only: Option<HashSet<String>>,
}

/// A command that includes another file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inclusion {
    Input,
    Include,
    Subfile,
    /// `\import` or `\subimport` from the import package, which is not
    /// supported.
    Import,
}

impl Flattener<'_> {
    /// Returns `text` with its inclusions replaced by the included files.
    fn expand(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (span, inclusion, name) in inclusions(text) {
            out.push_str(&text[cursor..span.start]);
            cursor = span.end;
            let original = &text[span.clone()];
            match self.included(inclusion, &name) {
                Some(contents) => out.push_str(&contents),
                None => out.push_str(original),
            }
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Returns the text that replaces one inclusion, or `None` to keep the
    /// command as it is.
    fn included(&mut self, inclusion: Inclusion, name: &str) -> Option<String> {
        if inclusion == Inclusion::Import {
            self.warn(format!("\\import and \\subimport are not inlined ({name})"));
            return None;
        }
        if inclusion == Inclusion::Include
            && self
                .include_only
                .as_ref()
                .is_some_and(|only| !only.contains(name))
        {
            // LaTeX starts a new page for a file that \includeonly leaves out.
            return Some("\\clearpage".to_owned());
        }
        if self.stack.len() >= MAX_DEPTH {
            self.warn(format!("{name} is nested too deeply; it is not inlined"));
            return None;
        }

        let (path, text) = self.find(inclusion, name)?;
        if self.stack.contains(&path) {
            self.warn(format!(
                "{} includes itself; it is not inlined again",
                path.display()
            ));
            return None;
        }
        if !self.result.files.contains(&path) {
            self.result.files.push(path.clone());
        }
        let text = match inclusion {
            Inclusion::Subfile => document_body(&text),
            _ => &text,
        };
        // TeX goes on with the rest of the including line after the file
        // ends, so the line break at the end of the file does not start a
        // new line. Without this, the inlined text could get a blank line.
        let text = text
            .strip_suffix('\n')
            .map_or(text, |t| t.strip_suffix('\r').unwrap_or(t))
            .to_owned();
        self.stack.push(path);
        let contents = self.expand(&text);
        self.stack.pop();
        Some(match inclusion {
            Inclusion::Include => format!("\\clearpage\n{contents}\n\\clearpage"),
            _ => contents,
        })
    }

    /// Reads the file that `name` refers to, trying the names that LaTeX
    /// would try.
    fn find(&mut self, inclusion: Inclusion, name: &str) -> Option<(PathBuf, String)> {
        let mut candidates = Vec::new();
        if !name.ends_with(".tex") {
            candidates.push(format!("{name}.tex"));
        }
        if inclusion != Inclusion::Include || name.ends_with(".tex") {
            candidates.push(name.to_owned());
        }
        for candidate in &candidates {
            let Some(path) = normalise(Path::new(candidate)) else {
                continue;
            };
            if let Ok(text) = self.files.read(&path) {
                return Some((path, text));
            }
        }
        self.warn(format!("cannot read {name}; it is not inlined"));
        None
    }

    fn warn(&mut self, message: String) {
        if !self.result.warnings.contains(&message) {
            self.result.warnings.push(message);
        }
    }
}

/// Finds the inclusion commands in `text` that TeX would execute: not in
/// comments or verbatim text. Returns the source range of each command with
/// its argument, the kind of inclusion and the file name.
fn inclusions(text: &str) -> Vec<(std::ops::Range<usize>, Inclusion, String)> {
    let tokens = lex::tokenize(text);
    let mut found = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::ControlWord {
            continue;
        }
        let inclusion = match &text[token.span.start + 1..token.span.end] {
            "input" => Inclusion::Input,
            "include" => Inclusion::Include,
            "subfile" => Inclusion::Subfile,
            "import" | "subimport" | "inputfrom" | "includefrom" | "subinputfrom"
            | "subincludefrom" => Inclusion::Import,
            _ => continue,
        };
        let Some((end, name)) = braced_argument(text, &tokens[i + 1..]) else {
            continue;
        };
        // A name with `#` or `\` is part of a macro definition, not a file.
        if name.contains(['#', '\\']) || name.is_empty() {
            continue;
        }
        found.push((token.span.start..end, inclusion, name));
    }
    found
}

/// Reads a `{...}` argument from the start of `tokens`, after optional
/// spaces. Returns the end of the argument and the trimmed text inside it.
fn braced_argument(text: &str, tokens: &[lex::Token]) -> Option<(usize, String)> {
    let mut tokens = tokens.iter().skip_while(|t| t.kind == TokenKind::Space);
    let open = tokens.next().filter(|t| t.kind == TokenKind::BeginGroup)?;
    let close = tokens.find(|t| {
        matches!(
            t.kind,
            TokenKind::EndGroup | TokenKind::BeginGroup | TokenKind::ParBreak
        )
    })?;
    if close.kind != TokenKind::EndGroup {
        return None;
    }
    let name = text[open.span.end..close.span.start].trim().to_owned();
    Some((close.span.end, name))
}

/// Returns the names listed in `\includeonly{...}`, if the text has one.
fn include_only(text: &str) -> Option<HashSet<String>> {
    let tokens = lex::tokenize(text);
    tokens.iter().enumerate().find_map(|(i, token)| {
        let is_command =
            token.kind == TokenKind::ControlWord && &text[token.span.clone()] == "\\includeonly";
        if !is_command {
            return None;
        }
        let (_, list) = braced_argument(text, &tokens[i + 1..])?;
        Some(list.split(',').map(|name| name.trim().to_owned()).collect())
    })
}

/// Returns the text between `\begin{document}` and `\end{document}`, or
/// the whole text if it has no such environment.
fn document_body(text: &str) -> &str {
    let Some(begin) = text.find("\\begin{document}") else {
        return text;
    };
    let body = &text[begin + "\\begin{document}".len()..];
    match body.find("\\end{document}") {
        Some(end) => &body[..end],
        None => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Files held in memory, for tests.
    struct Memory(HashMap<PathBuf, String>);

    impl Memory {
        fn new(files: &[(&str, &str)]) -> Self {
            Self(
                files
                    .iter()
                    .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
                    .collect(),
            )
        }
    }

    impl Files for Memory {
        fn read(&self, path: &Path) -> io::Result<String> {
            self.0
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn flatten(files: &[(&str, &str)]) -> Flattened {
        read(&Memory::new(files), Path::new("main.tex"), true).unwrap()
    }

    #[test]
    fn inlines_input_and_keeps_surrounding_text() {
        let result = flatten(&[
            ("main.tex", "A \\input{part} B \\input{part.tex} C"),
            ("part.tex", "x"),
        ]);
        assert_eq!(result.text, "A x B x C");
        assert_eq!(
            result.files,
            [PathBuf::from("main.tex"), PathBuf::from("part.tex")]
        );
    }

    #[test]
    fn resolves_nested_files_from_the_main_directory() {
        let result = flatten(&[
            ("main.tex", "\\input{ch/one}"),
            ("ch/one.tex", "one \\input{ch/two}"),
            ("ch/two.tex", "two"),
        ]);
        assert_eq!(result.text, "one two");
    }

    #[test]
    fn include_adds_page_breaks_and_respects_includeonly() {
        let result = flatten(&[
            ("main.tex", "\\includeonly{a}\n\\include{a}\\include{b}"),
            ("a.tex", "A\n"),
            ("b.tex", "B\n"),
        ]);
        assert_eq!(
            result.text,
            "\\includeonly{a}\n\\clearpage\nA\n\\clearpage\\clearpage"
        );
    }

    #[test]
    fn subfile_uses_only_the_document_body() {
        let result = flatten(&[
            ("main.tex", "[\\subfile{s}]"),
            (
                "s.tex",
                "\\documentclass[main]{subfiles}\n\\begin{document}body\\end{document}",
            ),
        ]);
        assert_eq!(result.text, "[body]");
    }

    #[test]
    fn ignores_comments_definitions_and_cycles() {
        let result = flatten(&[
            (
                "main.tex",
                "% \\input{gone}\n\\newcommand{\\x}[1]{\\input{#1}}\\input{loop}",
            ),
            ("loop.tex", "L\\input{loop}"),
        ]);
        assert_eq!(
            result.text,
            "% \\input{gone}\n\\newcommand{\\x}[1]{\\input{#1}}L\\input{loop}"
        );
        assert_eq!(result.warnings.len(), 1);
    }

    #[test]
    fn keeps_missing_files_as_commands() {
        let result = flatten(&[("main.tex", "\\input{missing}")]);
        assert_eq!(result.text, "\\input{missing}");
        assert!(result.warnings[0].contains("missing"));
    }

    #[test]
    fn normalises_relative_paths() {
        assert_eq!(
            normalise(Path::new("a/./b/../c")),
            Some(PathBuf::from("a/c"))
        );
        assert_eq!(normalise(Path::new("../x")), None);
    }
}
