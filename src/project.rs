//! Reads the files of one version of a document and inlines the files that
//! it includes.
//!
//! A version comes either from the disk or from a git revision; both are
//! read through [`Files`]. [`read`] can replace `\input`, `\include` and
//! `\subfile` with the contents of the files they name, so that a document
//! split over several files can be compared as one.

use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::lex::{self, TokenKind};
use crate::parse::{self, Arg, ArgKind, Node, NodeKind};

/// A source of files for one version of a document. Relative paths are
/// relative to the directory of the main file, which is also where LaTeX
/// looks for included files.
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
            existing = match existing.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
                _ => PathBuf::from("."),
            };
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
        })
    }

    /// Returns the path inside the repository that `path` refers to.
    fn repository_path(&self, path: &Path) -> io::Result<String> {
        let joined = if path.is_absolute() {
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
}

impl Files for GitRevision {
    fn read(&self, path: &Path) -> io::Result<String> {
        let path = self.repository_path(path)?;
        git(&self.top, &["show", &format!("{}:{path}", self.commit)]).map_err(|error| {
            match self.submodule_of(&path) {
                Some(submodule) => io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "{path} is inside the submodule {submodule}, which difftex cannot read from git"
                    ),
                ),
                None => error,
            }
        })
    }
}

/// Runs git in `dir` and returns its output.
fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::new(io::ErrorKind::NotFound, "cannot run git; is it installed?")
            } else {
                error
            }
        })?;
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

/// Runs git and returns its output without the final line break. Other
/// whitespace is kept, because a path may end in a space.
fn git_line(dir: &Path, args: &[&str]) -> io::Result<String> {
    let output = git(dir, args)?;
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

/// Resolves `.` and `..` where possible and keeps a leading `..`, so that
/// two names for the same file compare equal.
fn tidy(path: &Path) -> PathBuf {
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
        stack: vec![tidy(main)],
        include_only: None,
    };
    flattener.result.text = if inline {
        flattener.expand(&text, Path::new(""))
    } else {
        text
    };
    Ok(flattener.result)
}

/// The deepest nesting of included files that is followed.
const MAX_DEPTH: usize = 32;

struct Flattener<'f> {
    files: &'f dyn Files,
    result: Flattened,
    /// The files being expanded, outermost first, to detect cycles.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inclusion {
    Input,
    Include,
    Subfile,
    /// `\import` and similar commands from the import package, which are
    /// not supported.
    Import,
}

impl Flattener<'_> {
    /// Returns `text` with its inclusions replaced by the included files.
    /// `base` is the directory that names in `text` are relative to.
    fn expand(&mut self, text: &str, base: &Path) -> String {
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (span, found) in find(text) {
            out.push_str(&text[cursor..span.start]);
            cursor = span.end;
            match found {
                Found::IncludeOnly(names) => {
                    let names = names.iter().map(|n| without_tex(n).to_owned()).collect();
                    self.include_only = Some(names);
                    out.push_str(&text[span]);
                }
                Found::EndInput if self.stack.len() > 1 => {
                    // TeX still reads the rest of the line, then stops
                    // reading the file.
                    let line_end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
                    out.push_str(&text[cursor..line_end]);
                    return out;
                }
                Found::EndInput => out.push_str(&text[span]),
                Found::Inclusion { kind, name } => {
                    let rest_of_line = text[span.end..].split('\n').next().unwrap_or("");
                    let line_ends = rest_of_line.trim().is_empty();
                    match self.included(kind, &name, base, line_ends) {
                        Some(contents) => out.push_str(&contents),
                        None => out.push_str(&text[span]),
                    }
                }
            }
        }
        out.push_str(&text[cursor..]);
        out
    }

    /// Returns the text that replaces one inclusion, or `None` to keep the
    /// command as it is. `line_ends` is true if nothing but whitespace
    /// follows the command on its line.
    fn included(
        &mut self,
        kind: Inclusion,
        name: &str,
        base: &Path,
        line_ends: bool,
    ) -> Option<String> {
        if kind == Inclusion::Import {
            self.warn(format!(
                "\\import and similar commands are not inlined ({name})"
            ));
            return None;
        }
        if kind == Inclusion::Include
            && self
                .include_only
                .as_ref()
                .is_some_and(|only| !only.contains(without_tex(name)))
        {
            // LaTeX starts a new page for a file that \includeonly leaves
            // out. The braces end the command name before a following letter.
            return Some("\\clearpage{}".to_owned());
        }
        if self.stack.len() >= MAX_DEPTH {
            self.warn(format!("{name} is nested too deeply; it is not inlined"));
            return None;
        }

        let (path, text) = self.find_file(kind, name, base)?;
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
        // With the subfiles package, names inside a subfile are relative to
        // the subfile's directory.
        let (text, base) = match kind {
            Inclusion::Subfile => (
                document_body(&text),
                path.parent().map_or_else(PathBuf::new, Path::to_owned),
            ),
            _ => (text.as_str(), base.to_owned()),
        };
        self.stack.push(path);
        let contents = self.expand(text, &base);
        self.stack.pop();
        let contents = end_of_file(&contents, line_ends);
        Some(match kind {
            Inclusion::Include => format!("\\clearpage\n{contents}\\clearpage{{}}"),
            _ => contents,
        })
    }

    /// Reads the file that `name` refers to, trying the names that LaTeX
    /// would try.
    fn find_file(&mut self, kind: Inclusion, name: &str, base: &Path) -> Option<(PathBuf, String)> {
        let mut candidates = Vec::new();
        if !name.ends_with(".tex") {
            candidates.push(format!("{name}.tex"));
        }
        if kind != Inclusion::Include || name.ends_with(".tex") {
            candidates.push(name.to_owned());
        }
        for candidate in &candidates {
            let path = tidy(&base.join(candidate));
            match self.files.read(&path) {
                Ok(text) => return Some((path, text)),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    self.warn(format!("{error}; {name} is not inlined"));
                    return None;
                }
                Err(_) => {}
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

/// Returns the inclusion, `\includeonly` or `\endinput` that `node` is, if
/// any, with the source range that it covers.
fn special_command(text: &str, node: &Node) -> Option<(Range<usize>, Found)> {
    let command = node.as_command()?;
    let kind = match command.name.as_str() {
        "input" => Inclusion::Input,
        "include" => Inclusion::Include,
        "subfile" => Inclusion::Subfile,
        "import" | "subimport" | "inputfrom" | "includefrom" | "subinputfrom"
        | "subincludefrom" => Inclusion::Import,
        "includeonly" => {
            let names = argument_text(text, command.args.first()?)?;
            let names = names.split(',').map(|n| n.trim().to_owned()).collect();
            return Some((node.span.clone(), Found::IncludeOnly(names)));
        }
        "endinput" => return Some((node.span.clone(), Found::EndInput)),
        _ => return None,
    };
    let required = command.args.iter().find(|a| a.kind == ArgKind::Required);
    let (span, name) = match required {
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
    parse::parse(text)
        .iter()
        .find_map(|node| match &node.kind {
            NodeKind::Env(env) if env.name == "document" => {
                let end = env.end.as_ref().map_or(node.span.end, |e| e.start);
                Some(&text[env.begin.end..end])
            }
            _ => None,
        })
        .unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Files held in memory, for tests.
    struct Memory(HashMap<PathBuf, String>);

    impl Files for Memory {
        fn read(&self, path: &Path) -> io::Result<String> {
            self.0
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn flatten(files: &[(&str, &str)]) -> Flattened {
        let memory = Memory(
            files
                .iter()
                .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
                .collect(),
        );
        read(&memory, Path::new("main.tex"), true).unwrap()
    }

    fn text(files: &[(&str, &str)]) -> String {
        flatten(files).text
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
    fn allows_paths_outside_the_main_directory() {
        let result = flatten(&[("main.tex", "\\input{../shared}"), ("../shared.tex", "S")]);
        assert_eq!(result.text, "S ");
    }

    #[test]
    fn include_adds_page_breaks_and_respects_the_last_includeonly() {
        assert_eq!(
            text(&[
                (
                    "main.tex",
                    "\\includeonly{b}\\includeonly{a}\n\\include{a.tex}\\include{b}Text"
                ),
                ("a.tex", "A\n"),
                ("b.tex", "B\n"),
            ]),
            "\\includeonly{b}\\includeonly{a}\n\\clearpage\nA \\clearpage{}\\clearpage{}Text"
        );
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
}
