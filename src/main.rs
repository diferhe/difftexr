//! Command-line interface for difftex.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use difftex::project::{self, Disk, Files, Flattened, GitRevision};
use notify_debouncer_full::new_debouncer;
use notify_debouncer_full::notify::RecursiveMode;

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
    /// Keep running, and write the result again each time one of the files
    /// on the disk changes. Needs --output.
    #[arg(long, requires = "output")]
    watch: bool,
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
    /// The directory of `files` if they are on the disk, where `--watch`
    /// looks for changes.
    disk_root: Option<PathBuf>,
}

impl Version {
    fn on_disk(path: &Path) -> Self {
        let root = directory_of(path);
        Self {
            label: path.display().to_string(),
            files: Box::new(Disk::new(&root)),
            main: file_name(path),
            disk_root: Some(root),
        }
    }

    fn in_git(path: &Path, revision: &str) -> Result<Self> {
        let files = GitRevision::open(&directory_of(path), revision)
            .with_context(|| format!("cannot open git revision {revision}"))?;
        Ok(Self {
            label: revision.to_owned(),
            files: Box::new(files),
            main: file_name(path),
            disk_root: None,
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

    /// Returns where the given files of this version are on the disk, or
    /// nothing if they come from git.
    fn disk_paths<'p>(&self, files: impl IntoIterator<Item = &'p PathBuf>) -> Vec<PathBuf> {
        match &self.disk_root {
            Some(root) => files.into_iter().map(|file| root.join(file)).collect(),
            None => Vec::new(),
        }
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

    if cli.watch {
        let output = cli
            .output
            .as_deref()
            .expect("clap requires --output with --watch");
        return watch(cli, &old, &new, output);
    }
    let comparison = compare(cli, &old, &new)?;
    match &cli.output {
        Some(path) => write_atomically(path, &comparison.text),
        None => io::stdout()
            .lock()
            .write_all(comparison.text.as_bytes())
            .context("cannot write to standard output"),
    }
}

/// The result of comparing the two versions once.
struct Comparison {
    text: String,
    /// The files on the disk that the comparison read.
    sources: Vec<PathBuf>,
}

fn compare(cli: &Cli, old: &Version, new: &Version) -> Result<Comparison> {
    let old_document = old.load(cli.flatten)?;
    let new_document = new.load(cli.flatten)?;
    let options = difftex::Options {
        style: cli.style.into(),
        citation_markup: !cli.no_citation_markup,
    };
    let result = difftex::diff(&old_document.text, &new_document.text, &options);
    if result.is_fragment {
        eprintln!(
            "difftex: warning: {} has no \\begin{{document}}; the document that \
             includes the output must define the \\DIF... commands",
            new.label
        );
    }
    let mut sources = old.disk_paths(&old_document.files);
    sources.extend(new.disk_paths(&new_document.files));
    Ok(Comparison {
        text: result.text,
        sources,
    })
}

/// Writes `text` to a temporary file next to `path` and then renames it, so
/// that a program reading `path` never sees a half-written file.
fn write_atomically(path: &Path, text: &str) -> Result<()> {
    let name = path
        .file_name()
        .context("the output path has no file name")?;
    let temporary = path.with_file_name(format!(".{}.difftex-tmp", name.to_string_lossy()));
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, path))
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Compares the two versions, writes the result to `output`, and does so
/// again each time one of the files read from the disk changes. Runs until
/// it is interrupted.
fn watch(cli: &Cli, old: &Version, new: &Version, output: &Path) -> Result<()> {
    if old.disk_root.is_none() && new.disk_root.is_none() {
        bail!("--watch needs at least one version on the disk, not only git revisions");
    }
    let (sender, receiver) = mpsc::channel();
    let mut debouncer =
        new_debouncer(Duration::from_millis(100), None, sender).context("cannot watch files")?;
    let mut watched_directories = HashSet::new();
    // The main files are always watched, so that a failed first comparison
    // is retried once they change.
    let main_files: Vec<PathBuf> = [old, new]
        .iter()
        .flat_map(|v| v.disk_paths([&v.main]))
        .collect();
    let mut sources: HashSet<PathBuf> = main_files.iter().map(|p| canonical(p)).collect();
    let mut last_written: Option<String> = None;

    loop {
        let started = Instant::now();
        match compare(cli, old, new) {
            Ok(comparison) => {
                sources = comparison
                    .sources
                    .iter()
                    .chain(&main_files)
                    .map(|p| canonical(p))
                    .collect();
                if last_written.as_deref() != Some(comparison.text.as_str()) {
                    write_atomically(output, &comparison.text)?;
                    eprintln!(
                        "difftex: wrote {} in {} ms",
                        output.display(),
                        started.elapsed().as_millis()
                    );
                    last_written = Some(comparison.text);
                }
            }
            Err(error) => eprintln!("difftex: {error:#}"),
        }
        for file in &sources {
            let directory = file
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_owned);
            if watched_directories.insert(directory.clone()) {
                debouncer
                    .watch(&directory, RecursiveMode::NonRecursive)
                    .with_context(|| format!("cannot watch {}", directory.display()))?;
            }
        }

        // Wait until one of the files that the comparison read changes.
        loop {
            let events = match receiver.recv() {
                Ok(Ok(events)) => events,
                Ok(Err(errors)) => {
                    for error in errors {
                        eprintln!("difftex: watching: {error}");
                    }
                    continue;
                }
                Err(_) => return Ok(()),
            };
            let relevant = events
                .iter()
                .flat_map(|event| &event.paths)
                .any(|path| sources.contains(&canonical(path)));
            if relevant {
                break;
            }
        }
    }
}

/// Returns the canonical form of `path`, or `path` itself if it does not
/// exist (for example while an editor replaces the file).
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        // A file that is being replaced may be missing for a moment; its
        // directory still exists.
        match (
            path.parent().and_then(|d| fs::canonicalize(d).ok()),
            path.file_name(),
        ) {
            (Some(directory), Some(name)) => directory.join(name),
            _ => path.to_owned(),
        }
    })
}
