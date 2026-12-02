//! Command-line interface for difftex.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use difftex::project::{self, Disk, Files, Flattened, GitRevision};

/// Compare two versions of a LaTeX document and write a document that shows
/// the changes.
///
/// The two versions are either two files (`difftex old.tex new.tex`) or a
/// file and a git revision (`difftex --git HEAD~1 main.tex`). The output
/// uses latexdiff's markup, so latexdiff's styles and latexrevise work with
/// it. It is tested with pdflatex.
#[derive(Debug, Parser)]
#[command(version)]
struct Cli {
    /// The old and the new file, or with --git, only the main file.
    #[arg(required = true, num_args = 1..=2, value_name = "FILES")]
    files: Vec<PathBuf>,
    /// Compare the main file as it was in this git revision with the file
    /// as it is now.
    #[arg(long, value_name = "REVISION")]
    git: Option<String>,
    /// With --git, take the new version from this revision instead of the
    /// working tree.
    #[arg(long, value_name = "REVISION", requires = "git")]
    to: Option<String>,
    /// Inline files included with \input, \include and \subfile before
    /// comparing.
    #[arg(long)]
    flatten: bool,
    /// Write the result to this file instead of standard output.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// How changes look in the typeset document.
    #[arg(long, value_enum, default_value_t = StyleArg::Underline)]
    style: StyleArg,
    /// Do not mark changed citations; leave added ones unmarked and comment
    /// out deleted ones.
    #[arg(long)]
    no_citation_markup: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum StyleArg {
    /// Added text in blue with a wavy underline, deleted text in red and
    /// struck out (needs the ulem package).
    Underline,
    /// Added text in blue sans serif, deleted text in small red letters.
    Cfont,
}

impl From<StyleArg> for difftex::Style {
    fn from(style: StyleArg) -> Self {
        match style {
            StyleArg::Underline => Self::Underline,
            StyleArg::Cfont => Self::Cfont,
        }
    }
}

/// Where one version of the document comes from.
struct Version {
    /// A name for messages, such as `old.tex` or `HEAD~1`.
    label: String,
    files: Box<dyn Files>,
    /// The main file, relative to the directory of `files`.
    main: PathBuf,
}

impl Version {
    fn on_disk(path: &Path) -> Self {
        Self {
            label: path.display().to_string(),
            files: Box::new(Disk::new(directory_of(path))),
            main: file_name(path),
        }
    }

    fn in_git(path: &Path, revision: &str) -> Result<Self> {
        let files = GitRevision::open(&directory_of(path), revision)
            .with_context(|| format!("cannot open git revision {revision}"))?;
        Ok(Self {
            label: revision.to_owned(),
            files: Box::new(files),
            main: file_name(path),
        })
    }

    /// Reads this version and prints any warnings.
    fn load(&self, flatten: bool) -> Result<Flattened> {
        let result = project::read(self.files.as_ref(), &self.main, flatten)
            .with_context(|| format!("cannot read {} ({})", self.main.display(), self.label))?;
        for warning in &result.warnings {
            eprintln!("difftex: warning: {}: {warning}", self.label);
        }
        Ok(result)
    }
}

fn directory_of(path: &Path) -> PathBuf {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_owned(),
        _ => PathBuf::from("."),
    }
}

fn file_name(path: &Path) -> PathBuf {
    path.file_name()
        .map_or_else(|| path.to_owned(), PathBuf::from)
}

fn main() -> ExitCode {
    match run(&Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("difftex: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
    let (old, new) = match (&cli.git, cli.files.as_slice()) {
        (None, [old, new]) => (Version::on_disk(old), Version::on_disk(new)),
        (Some(revision), [main]) => {
            let new = match &cli.to {
                Some(to) => Version::in_git(main, to)?,
                None => Version::on_disk(main),
            };
            (Version::in_git(main, revision)?, new)
        }
        (None, _) => bail!("give two files to compare, or one file and --git REVISION"),
        (Some(_), _) => bail!("with --git, give only the main file"),
    };

    let old_text = old.load(cli.flatten)?.text;
    let new_text = new.load(cli.flatten)?.text;
    let options = difftex::Options {
        style: cli.style.into(),
        citation_markup: !cli.no_citation_markup,
    };
    let result = difftex::diff(&old_text, &new_text, &options);
    if result.is_fragment {
        eprintln!(
            "difftex: warning: {} has no \\begin{{document}}; the document that \
             includes the output must define the \\DIF... commands",
            new.label
        );
    }
    write_output(cli.output.as_deref(), &result.text)
}

fn write_output(path: Option<&Path>, text: &str) -> Result<()> {
    match path {
        Some(path) => {
            fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
        }
        None => io::stdout()
            .lock()
            .write_all(text.as_bytes())
            .context("cannot write to standard output"),
    }
}
