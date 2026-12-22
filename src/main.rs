//! Command-line interface for difftexr.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, ValueEnum};
use difftexr::project::{self, Disk, Files, Flattened, GitRevision, directory_of};
use difftexr::synctex::{self, LineMap};
use difftexr::{graphics, log, proxy};
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use notify_debouncer_full::new_debouncer;
use notify_debouncer_full::notify::event::{AccessKind, AccessMode, ModifyKind};
use notify_debouncer_full::notify::{EventKind, RecursiveMode};

/// Compare two versions of a LaTeX document and write a document that shows
/// the changes.
///
/// The two versions are either two files (`difftexr old.tex new.tex`) or a
/// file and a git revision (`difftexr --git HEAD~1 main.tex`). The output
/// uses latexdiff's markup, so latexdiff's styles and latexrevise work with
/// it.
#[derive(Debug, Parser)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Tool>,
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
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Keep running, and write the result again each time one of the files
    /// on the disk changes. Needs --output.
    #[arg(long, requires = "output")]
    watch: bool,
    /// The same as `--citation-markup off`.
    #[arg(long, hide = true)]
    no_citation_markup: bool,
    #[command(flatten)]
    markup: MarkupArgs,
    /// Maximum seconds to spend searching for minimal changes, or 0 for no
    /// limit.
    ///
    /// When the limit is reached, difftexr still writes a valid diff, with
    /// coarser markup in the remaining changes. Passing 0 removes all time
    /// limits, which can be slow on large rewrites.
    ///
    /// Default: DIFFTEXR_TIME_LIMIT if set, otherwise 10.
    #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
    time_limit: Option<Duration>,
}

#[derive(Debug, Clone, clap::Args)]
struct MarkupArgs {
    /// How changes look in the typeset document.
    #[arg(
        long,
        value_enum,
        env = "DIFFTEXR_STYLE",
        default_value_t = StyleArg::Underline
    )]
    style: StyleArg,
    /// How changed citations are marked.
    #[arg(
        long,
        value_enum,
        env = "DIFFTEXR_CITATION_MARKUP",
        default_value_t = CitationArg::Whole
    )]
    citation_markup: CitationArg,
    /// How changes inside equations are marked.
    #[arg(
        long,
        value_enum,
        env = "DIFFTEXR_MATH_MARKUP",
        default_value_t = MathArg::Whole
    )]
    math_markup: MathArg,
    /// How images are marked, from the contents of their files. The default is
    /// new-only, and none for texpresso, which does not watch image files yet.
    #[arg(long, value_enum, env = "DIFFTEXR_GRAPHICS_MARKUP")]
    graphics_markup: Option<GraphicsArg>,
    /// A macro of the document whose argument is text, such as `red` for
    /// `\red{...}`, so that changes inside it are marked. Repeat it, or
    /// separate names with commas. Simple macros such as
    /// `\newcommand{\red}[1]{\textcolor{red}{#1}}` are found without it.
    #[arg(
        long = "text-command",
        value_name = "NAME",
        env = "DIFFTEXR_TEXT_COMMANDS",
        value_delimiter = ','
    )]
    text_commands: Vec<String>,
    /// The colour of added text: an xcolor colour such as `blue` or
    /// `red!70!black`, or an HTML colour such as `HTML:1f77b4`.
    #[arg(
        long = "add-color",
        value_name = "COLOR",
        env = "DIFFTEXR_ADD_COLOR",
        default_value = "blue",
        value_parser = difftexr::Colour::parse
    )]
    add_colour: difftexr::Colour,
    /// The colour of deleted text, in the same form as --add-color.
    #[arg(
        long = "del-color",
        value_name = "COLOR",
        env = "DIFFTEXR_DEL_COLOR",
        default_value = "red",
        value_parser = difftexr::Colour::parse
    )]
    del_colour: difftexr::Colour,
}

impl MarkupArgs {
    /// Returns the options. `graphics` is the image markup when none is given.
    fn to_options(
        &self,
        no_citation_markup: bool,
        time_limit: Duration,
        graphics: difftexr::GraphicsMarkup,
    ) -> difftexr::Options {
        difftexr::Options {
            style: self.style.into(),
            citation_markup: if no_citation_markup {
                difftexr::CitationMarkup::Off
            } else {
                self.citation_markup.into()
            },
            math_markup: self.math_markup.into(),
            text_commands: self
                .text_commands
                .iter()
                .map(|n| difftexr::TextCommand::new(n))
                .collect(),
            time_limit: (!time_limit.is_zero()).then_some(time_limit),
            graphics_markup: self.graphics_markup.map_or(graphics, Into::into),
            add_colour: self.add_colour.clone(),
            del_colour: self.del_colour.clone(),
        }
    }
}

#[derive(Debug, clap::Subcommand)]
enum Tool {
    /// Make the SyncTeX file of a compiled result point at the files you
    /// edit, so that a PDF viewer jumps between them and the marked-up PDF.
    ///
    /// Run it after each compilation of the output of `difftexr -o`.
    Synctex {
        /// The SyncTeX file, such as diff.synctex.gz.
        file: PathBuf,
        /// The line map that `difftexr -o` wrote next to its output. By
        /// default it is next to the SyncTeX file, with the same name and the
        /// extension .difftexr-map.
        #[arg(long)]
        map: Option<PathBuf>,
    },
    /// Make the TeX log of a compiled result point at the files you edit,
    /// so that an editor jumps from errors and warnings to those files.
    ///
    /// Run it after each compilation of the output of `difftexr -o`.
    Log {
        /// The TeX log file, such as diff.log.
        file: PathBuf,
        /// The line map that `difftexr -o` wrote next to its output. By
        /// default it is next to the log file, with the same name and the
        /// extension .difftexr-map.
        #[arg(long)]
        map: Option<PathBuf>,
    },
    /// Run texpresso so that it shows the changes against a git revision
    /// while you edit.
    ///
    /// Use it in place of texpresso: the editor talks to difftexr, which
    /// starts texpresso with the arguments after `--`. When started under the
    /// name `difftexr-texpresso`, difftexr takes texpresso's arguments
    /// directly, so that an editor can use it as its texpresso program.
    Texpresso {
        /// The git revision to compare with.
        #[arg(
            long,
            value_name = "REVISION",
            env = "DIFFTEXR_GIT",
            default_value = "HEAD"
        )]
        git: String,
        #[command(flatten)]
        markup: MarkupArgs,
        /// Maximum seconds to spend searching for minimal changes in one
        /// update, or 0 for no limit.
        ///
        /// When the limit is reached, difftexr still sends valid diffs, with
        /// coarser markup in the remaining changes. Passing 0 removes all time
        /// limits, which can be slow on large rewrites.
        ///
        /// Default: DIFFTEXR_TIME_LIMIT if set, otherwise 2.
        #[arg(long, value_name = "SECONDS", value_parser = parse_seconds)]
        time_limit: Option<Duration>,
        /// The texpresso program to run.
        #[arg(long, env = "DIFFTEXR_TEXPRESSO", default_value = "texpresso")]
        texpresso: String,
        /// Compare the root document with this file instead of its version in
        /// the git revision. Other files are still compared with the git
        /// revision.
        #[arg(long, value_name = "FILE", env = "DIFFTEXR_OLD")]
        old: Option<PathBuf>,
        /// texpresso's arguments, ending with the root document.
        #[arg(last = true, required = true)]
        args: Vec<String>,
    },
}

macro_rules! cli_enum {
    (
        $name:ident => $target:ty {
            $(
                $(#[$meta:meta])*
                $variant:ident,
            )+
        }
    ) => {
        #[derive(Debug, Clone, Copy, ValueEnum)]
        enum $name {
            $(
                $(#[$meta])*
                $variant,
            )+
        }

        impl From<$name> for $target {
            fn from(value: $name) -> Self {
                match value {
                    $($name::$variant => Self::$variant,)+
                }
            }
        }
    };
}

cli_enum!(StyleArg => difftexr::Style {
    /// Added text with a wavy underline, deleted text struck out (needs the
    /// ulem package). Added text is blue and deleted text red by default.
    Underline,
    /// Added text in sans serif, deleted text in small letters. Added text is
    /// blue and deleted text red by default.
    Cfont,
});

cli_enum!(CitationArg => difftexr::CitationMarkup {
    /// Show a changed citation whole: the old one deleted, the new one
    /// added.
    Whole,
    /// Mark only the added and deleted keys of \cite, \citep and \parencite
    /// without notes. The citation is shown split by key, such as [1][2][3].
    Keys,
    /// Do not mark citations: keep added ones as they are and comment out
    /// deleted ones.
    Off,
});

cli_enum!(GraphicsArg => difftexr::GraphicsMarkup {
    /// Frame a new image, or one whose file changed, in the colour of added
    /// text. An image whose file was only renamed gets no frame.
    NewOnly,
    /// Also show the old image, crossed out, next to a new one whose file
    /// changed, or next to a new image that takes its place with another
    /// name. This needs --output, because the old images are copied next to
    /// the output.
    Both,
    /// Do not look at image files. Images are compared as text.
    None,
});

cli_enum!(MathArg => difftexr::MathMarkup {
    /// Show a changed equation whole: the old one deleted, the new one added.
    Whole,
    /// Mark the changed terms inside an equation. Deleted terms are crossed
    /// out (needs the cancel package). Added and deleted terms have the
    /// colours of added and deleted text. Equations that changed a lot are
    /// shown whole.
    Fine,
});

/// The time limit of a plain comparison, without --time-limit or
/// DIFFTEXR_TIME_LIMIT.
const CLI_TIME_LIMIT: Duration = Duration::from_secs(10);

/// The time limit of one update of the texpresso preview, which has to keep
/// up with typing.
const TEXPRESSO_TIME_LIMIT: Duration = Duration::from_secs(2);

/// Returns the time limit for the command that runs: `flag` if given, else
/// DIFFTEXR_TIME_LIMIT if set, else `default`. The variable is read here and
/// not by clap, so that an invalid value only stops a command that compares
/// documents, and a flag on the command line always wins over it.
fn resolve_time_limit(flag: Option<Duration>, default: Duration) -> Result<Duration> {
    if let Some(limit) = flag {
        return Ok(limit);
    }
    match std::env::var("DIFFTEXR_TIME_LIMIT") {
        Ok(value) => parse_seconds(&value)
            .map_err(|error| anyhow!("invalid DIFFTEXR_TIME_LIMIT {value:?}: {error}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => bail!("DIFFTEXR_TIME_LIMIT is not valid text"),
    }
}

const MAX_TIME_LIMIT_SECS: u64 = 1_000_000_000;

/// Parses a non-negative decimal number of seconds without going through
/// floating point, so tiny values in scientific notation cannot underflow to
/// zero.
fn parse_seconds(text: &str) -> std::result::Result<Duration, String> {
    let trimmed = text.trim();
    if trimmed.starts_with('-') {
        return Err("time limit cannot be negative (use 0 for no limit)".to_owned());
    }
    let (whole, frac) = match trimmed.split_once('.') {
        Some((w, f)) => (w, f),
        None => (trimmed, ""),
    };
    let has_digits = !whole.is_empty() || !frac.is_empty();
    if !has_digits
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("expected a non-negative number of seconds, such as 10, 0.5, or 0".to_owned());
    }
    let secs: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| {
            format!("time limit exceeds {MAX_TIME_LIMIT_SECS} seconds (use 0 for no limit)")
        })?
    };
    if secs > MAX_TIME_LIMIT_SECS
        || (secs == MAX_TIME_LIMIT_SECS && frac.bytes().any(|b| b != b'0'))
    {
        return Err(format!(
            "time limit exceeds {MAX_TIME_LIMIT_SECS} seconds (use 0 for no limit)"
        ));
    }
    let mut nanos: u32 = 0;
    let mut scale: u32 = 100_000_000;
    for &digit in frac.as_bytes().iter().take(9) {
        nanos += u32::from(digit - b'0') * scale;
        scale /= 10;
    }
    // Keep positive sub-nanosecond values such as 0.0000000001 positive,
    // because Duration::ZERO means no time limit on the command line.
    if secs == 0 && nanos == 0 && frac.bytes().any(|b| b != b'0') {
        nanos = 1;
    }
    Ok(Duration::new(secs, nanos))
}

/// The old version of a document whose root document comes from a file of
/// its own, such as `old.tex`, and whose other files come from `rest`.
struct OldRoot {
    /// The root document's name, relative to the document directory.
    root: PathBuf,
    /// The old version of the root document. It is read once at the start,
    /// so that a missing or unreadable file is reported rather than taken
    /// as an empty document.
    text: String,
    rest: Box<dyn Files>,
}

impl Files for OldRoot {
    fn read(&self, path: &Path) -> io::Result<String> {
        if path == self.root {
            Ok(self.text.clone())
        } else {
            self.rest.read(path)
        }
    }

    fn read_skipped(&self, path: &Path) -> Option<String> {
        if path == self.root {
            Some(self.text.clone())
        } else {
            self.rest.read_skipped(path)
        }
    }

    fn size(&self, path: &Path) -> Option<u64> {
        if path == self.root {
            Some(self.text.len() as u64)
        } else {
            self.rest.size(path)
        }
    }

    fn open_binary(&self, path: &Path) -> Result<Box<dyn io::Read + '_>, project::FileError> {
        if path == self.root {
            Ok(Box::new(io::Cursor::new(self.text.as_bytes())))
        } else {
            self.rest.open_binary(path)
        }
    }

    fn digests(&self, paths: &[&Path]) -> Vec<Result<[u8; 32], String>> {
        let rest: Vec<&Path> = paths.iter().copied().filter(|p| *p != self.root).collect();
        let mut found = self.rest.digests(&rest).into_iter();
        paths
            .iter()
            .map(|path| {
                if *path == self.root {
                    project::hash_reader(&mut self.text.as_bytes()).map_err(|e| e.to_string())
                } else {
                    found.next().unwrap_or_else(|| Err("no file".to_owned()))
                }
            })
            .collect()
    }

    fn probe(&self, paths: &[&Path]) -> Vec<project::Probe> {
        let rest: Vec<&Path> = paths.iter().copied().filter(|p| *p != self.root).collect();
        let mut found = self.rest.probe(&rest).into_iter();
        paths
            .iter()
            .map(|path| {
                if *path == self.root {
                    project::Probe::File
                } else {
                    found.next().unwrap_or(project::Probe::Missing)
                }
            })
            .collect()
    }
}

/// Where one version of the document comes from.
struct Version {
    /// A name for messages, such as `old.tex` or `HEAD~1`.
    label: String,
    files: Box<dyn Files>,
    /// The main file, relative to the directory of `files`.
    main: PathBuf,
    /// The directory of the working-tree main file, even for a git version.
    work_tree: PathBuf,
    from_git: bool,
}

impl Version {
    fn on_disk(path: &Path) -> Self {
        let root = directory_of(path);
        Self {
            label: path.display().to_string(),
            files: Box::new(Disk::new(&root)),
            main: file_name(path),
            work_tree: root,
            from_git: false,
        }
    }

    fn in_git(path: &Path, revision: &str) -> Result<Self> {
        let work_tree = directory_of(path);
        let files = GitRevision::open(&work_tree, revision)
            .with_context(|| format!("cannot open git revision {revision}"))?;
        Ok(Self {
            label: revision.to_owned(),
            files: Box::new(files),
            main: file_name(path),
            work_tree,
            from_git: true,
        })
    }

    /// Reads this version and prints any warnings.
    fn load(&self, flatten: bool) -> Result<Flattened> {
        let result = project::read(self.files.as_ref(), &self.main, flatten)
            .with_context(|| format!("cannot read {} ({})", self.main.display(), self.label))?;
        for warning in &result.warnings {
            eprintln!("difftexr: warning: {}: {warning}", self.label);
        }
        Ok(result)
    }

    fn working_path(&self, file: &Path) -> PathBuf {
        self.work_tree.join(file)
    }
}

fn file_name(path: &Path) -> PathBuf {
    path.file_name()
        .map_or_else(|| path.to_owned(), PathBuf::from)
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    // Under the name `difftexr-texpresso`, all arguments are texpresso's.
    let called_as_texpresso = args
        .first()
        .is_some_and(|program| is_texpresso_alias(Path::new(program)));
    if called_as_texpresso {
        let rest = args.split_off(1);
        args.extend(["texpresso".into(), "--".into()]);
        args.extend(rest);
    }
    match run(&Cli::parse_from(args)) {
        Ok(code) => code,
        Err(error) => {
            // This print can block if standard error is a full pipe that
            // nobody reads, for example after the texpresso proxy gave up on
            // its own output to standard error. That case is accepted.
            eprintln!("difftexr: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn is_texpresso_alias(program: &Path) -> bool {
    let alias = "difftexr-texpresso";
    let name = program.file_name().unwrap_or_default();
    #[cfg(windows)]
    {
        name.eq_ignore_ascii_case(alias) || name.eq_ignore_ascii_case("difftexr-texpresso.exe")
    }
    #[cfg(not(windows))]
    {
        name == alias
    }
}

fn run(cli: &Cli) -> Result<ExitCode> {
    match &cli.command {
        Some(Tool::Synctex { file, map }) => {
            rewrite_synctex(file, map.as_deref())?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Tool::Log { file, map }) => {
            rewrite_log(file, map.as_deref())?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Tool::Texpresso {
            git,
            markup,
            time_limit,
            texpresso,
            old: old_root,
            args,
        }) => {
            // Without a document, as in `texpresso -capabilities`, which the
            // VS Code extension runs to learn what texpresso supports, there is
            // nothing to compare, and texpresso runs unchanged.
            let Some(root) = proxy::root_argument(args) else {
                let status = std::process::Command::new(texpresso)
                    .args(args)
                    .status()
                    .with_context(|| format!("cannot start {texpresso}"))?;
                return Ok(ExitCode::from(
                    u8::try_from(status.code().unwrap_or(1)).unwrap_or(1),
                ));
            };
            // Like texpresso, resolve symbolic links in the whole root path, so
            // that the old version comes from the file that texpresso compiles.
            let root = fs::canonicalize(root).unwrap_or_else(|_| PathBuf::from(root));
            let root_dir = directory_of(&root);
            let git_files = GitRevision::open(&root_dir, git)
                .with_context(|| format!("cannot open git revision {git}"));
            let old: Box<dyn Files> = match old_root {
                Some(path) => {
                    let file = absolute(path);
                    let text = fs::read_to_string(&file)
                        .with_context(|| format!("cannot read {}", file.display()))?;
                    // Outside a git work tree, the other files count as
                    // unchanged. Inside one, a revision that cannot be
                    // read is an error.
                    let rest: Box<dyn Files> = if project::is_git_work_tree(&root_dir) {
                        Box::new(git_files?)
                    } else {
                        Box::new(Disk::new(root_dir))
                    };
                    Box::new(OldRoot {
                        root: file_name(&root),
                        text,
                        rest,
                    })
                }
                None => Box::new(git_files?),
            };
            if markup
                .graphics_markup
                .is_some_and(|g| !matches!(g, GraphicsArg::None))
            {
                eprintln!(
                    "difftexr: note: texpresso compares images as text, because it does not \
                     watch image files yet"
                );
            }
            let options = markup.to_options(
                false,
                resolve_time_limit(*time_limit, TEXPRESSO_TIME_LIMIT)?,
                difftexr::GraphicsMarkup::None,
            );
            let code = proxy::run(texpresso, args, old, options)?;
            return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
        }
        None => {}
    }
    // The options, the time limit among them, are settled once, before the
    // first comparison. An invalid DIFFTEXR_TIME_LIMIT then stops difftexr
    // at the start, also with --watch, instead of failing every comparison.
    let mut options = cli.markup.to_options(
        cli.no_citation_markup,
        resolve_time_limit(cli.time_limit, CLI_TIME_LIMIT)?,
        difftexr::GraphicsMarkup::NewOnly,
    );
    if options.graphics_markup == difftexr::GraphicsMarkup::Both && cli.output.is_none() {
        // The copies of old images need a directory next to the output.
        eprintln!(
            "difftexr: warning: --graphics-markup both needs --output, so images \
             are marked as with new-only"
        );
        options.graphics_markup = difftexr::GraphicsMarkup::NewOnly;
    }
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

    if let Some(output) = &cli.output {
        check_output_directory(output)?;
    }
    if cli.watch {
        let output = cli
            .output
            .as_deref()
            .expect("clap requires --output with --watch");
        watch(cli, &options, &old, &new, output)?;
        return Ok(ExitCode::SUCCESS);
    }
    let comparison = compare(cli, &options, &old, &new)?;
    match &cli.output {
        Some(path) => {
            comparison.prepare_output(path, old.files.as_ref())?;
            write_result(path, &comparison, &mut None)?;
        }
        None => io::stdout()
            .lock()
            .write_all(comparison.text.as_bytes())
            .context("cannot write to standard output")?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The result of comparing the two versions once.
struct Comparison {
    text: String,
    /// Paths on disk that can affect the comparison, including missing files.
    sources: Vec<PathBuf>,
    /// Working-tree paths from git versions and includes that were skipped.
    other_inputs: Vec<PathBuf>,
    /// Where each line of `text` comes from, if the new version is on the
    /// disk and there is an output file.
    line_map: Option<LineMap>,
    old_images: Vec<graphics::OldImage>,
}

impl Comparison {
    fn prepare_output(&self, output: &Path, old: &dyn Files) -> Result<()> {
        check_output_directory(output)?;
        check_output(output, self.sources.iter().chain(&self.other_inputs))?;
        match fs::symlink_metadata(output) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SymlinkOutput(output.to_owned()).into());
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("cannot inspect {}", output.display()));
            }
            _ => {}
        }
        // The copies of old images are written before the output that shows them.
        let dir = directory_of(output).join(OLD_IMAGES_DIR);
        for image in &self.old_images {
            write_old_image(old, image, &dir)?;
        }
        Ok(())
    }
}

fn compare(
    cli: &Cli,
    options: &difftexr::Options,
    old: &Version,
    new: &Version,
) -> Result<Comparison> {
    if let Some(output) = &cli.output {
        let main_files = [old.working_path(&old.main), new.working_path(&new.main)];
        check_output(output, &main_files)?;
    }
    let old_document = old.load(cli.flatten)?;
    let new_document = new.load(cli.flatten)?;
    let mut sources = Vec::new();
    let mut other_inputs = Vec::new();
    for (version, document) in [(old, &old_document), (new, &new_document)] {
        let dependencies = if version.from_git {
            &mut other_inputs
        } else {
            &mut sources
        };
        dependencies.extend(
            document
                .files
                .iter()
                .chain(&document.include_candidates)
                .map(|path| version.working_path(path)),
        );
        other_inputs.extend(
            document
                .skipped_includes
                .iter()
                .map(|path| version.working_path(path)),
        );
    }
    // Images are compared by the contents of their files. The files of each
    // version come from where that version comes from, the disk or git.
    // On-disk image paths are sources for --watch, including paths where no
    // image was found.
    let result = if options.graphics_markup == difftexr::GraphicsMarkup::None {
        difftexr::diff(&old_document.text, &new_document.text, options)
    } else {
        let mut old_files = graphics::resolve_text(&old_document.text, old.files.as_ref(), None);
        let mut new_files = graphics::resolve_text(&new_document.text, new.files.as_ref(), None);
        // The images of a subfile in another directory are looked up from
        // there, which the search from the main file's directory does not do.
        for (files, document) in [
            (&mut old_files, &old_document),
            (&mut new_files, &new_document),
        ] {
            for (start, resolution) in &mut files.resolutions {
                if document.is_relocated(*start) {
                    *resolution = graphics::Resolution::Unknown;
                }
            }
        }
        for (version, files) in [(old, &old_files), (new, &new_files)] {
            let dependencies = if version.from_git {
                &mut other_inputs
            } else {
                &mut sources
            };
            dependencies.extend(
                files
                    .dependencies
                    .iter()
                    .map(|path| version.working_path(path)),
            );
        }
        let graphics = graphics::Graphics {
            old: old_files.resolutions,
            new: new_files.resolutions,
            old_images_dir: (options.graphics_markup == difftexr::GraphicsMarkup::Both)
                .then(|| OLD_IMAGES_DIR.to_owned()),
        };
        difftexr::diff_with_graphics(&old_document.text, &new_document.text, options, &graphics)
    };
    if result.is_fragment {
        eprintln!(
            "difftexr: warning: {} has no \\begin{{document}}; the document that \
             includes the output must define the \\DIF... commands",
            new.label
        );
    }
    let line_map = match (&cli.output, new.from_git) {
        (Some(output), false) => Some(LineMap::new(
            &result,
            &new_document,
            absolute(output),
            new_document
                .files
                .iter()
                .map(|file| absolute(&new.working_path(file)))
                .collect(),
        )),
        _ => None,
    };
    if cli.output.is_some() && line_map.is_none() {
        eprintln!(
            "difftexr: note: no line map is written, because the new version comes \
             from git and not from files you can edit. Without it, `difftexr synctex` \
             and `difftexr log` cannot translate line numbers"
        );
    }
    Ok(Comparison {
        text: result.text,
        sources,
        other_inputs,
        line_map,
        old_images: result.old_images,
    })
}

#[derive(Debug)]
struct OutputConflict {
    output: PathBuf,
    is_map: bool,
    source: PathBuf,
}

impl std::fmt::Display for OutputConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_map {
            write!(
                f,
                "line map {} (derived from -o {})",
                map_path(&self.output).display(),
                self.output.display()
            )?;
        } else {
            write!(f, "output {}", self.output.display())?;
        }
        write!(
            f,
            " would be read as an input (difftexr looks for {})",
            self.source.display()
        )
    }
}

impl std::error::Error for OutputConflict {}

#[derive(Debug)]
struct SymlinkOutput(PathBuf);

impl std::fmt::Display for SymlinkOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "output {} is a symbolic link. Choose a regular output path",
            self.0.display()
        )
    }
}

impl std::error::Error for SymlinkOutput {}

fn check_output_directory(output: &Path) -> Result<()> {
    let directory = directory_of(output);
    if !directory.is_dir() {
        bail!(
            "output directory {} must be an existing directory",
            directory.display()
        );
    }
    output
        .file_name()
        .context("the output path has no file name")?;
    Ok(())
}

fn check_output<'a>(output: &Path, sources: impl IntoIterator<Item = &'a PathBuf>) -> Result<()> {
    let map_file = map_path(output);
    let paths_for = |path: &Path| -> io::Result<_> {
        let mut normalized = PathBuf::new();
        for component in std::path::absolute(path)?.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                _ => normalized.push(component),
            }
        }
        // A parent component after a symbolic link can refer to a different directory.
        Ok([canonical(&normalized), canonical(path)])
    };
    let destinations = [paths_for(output)?, paths_for(&map_file)?];
    let mut checked = HashSet::new();
    for source in sources.into_iter().filter(|path| checked.insert(*path)) {
        let input = canonical(source);
        if let Some(index) = destinations.iter().position(|paths| paths.contains(&input)) {
            return Err(OutputConflict {
                output: output.to_owned(),
                is_map: index == 1,
                source: source.clone(),
            }
            .into());
        }
    }
    Ok(())
}

/// Writes the result and, next to it, the line map for `difftexr synctex`
/// and `difftexr log`.
///
/// The output and its map are written as a pair. When neither changed, both
/// files are left untouched so that their modification times stay as they are.
/// When either changed, for example when an included file was renamed without
/// changing the flattened text, both are written so that `output` gets a new
/// modification time and watchers recompile it.
fn write_result(
    output: &Path,
    comparison: &Comparison,
    last_map_warning: &mut Option<&'static str>,
) -> Result<()> {
    let text_bytes = comparison.text.as_bytes();
    let map_file = map_path(output);
    let map_text = comparison.line_map.as_ref().map(LineMap::to_text);
    let writing_map = map_text.is_some();
    let destination = inspect_map_path(&map_file, writing_map, last_map_warning)?;
    let map_unchanged = match (&map_text, destination) {
        (Some(text), MapPath::Map(_)) => file_has_bytes(&map_file, text.as_bytes()),
        (None, MapPath::Missing | MapPath::Blocked(_)) => true,
        _ => false,
    };
    if map_unchanged && file_has_bytes(output, text_bytes) {
        return Ok(());
    }

    write_atomically(output, text_bytes)?;
    if writing_map || !map_unchanged {
        // The map path can change while the output is being written.
        match inspect_map_path(&map_file, writing_map, last_map_warning)? {
            MapPath::Link(file_type) => remove_map_file(&map_file, file_type)?,
            MapPath::Map(file_type) if !writing_map => {
                // A map from an earlier run would point at the wrong lines.
                remove_map_file(&map_file, file_type)?;
            }
            _ => {}
        }
        if let Some(text) = map_text {
            write_atomically(&map_file, text.as_bytes())?;
        }
    }
    Ok(())
}

/// Only recognized maps and symbolic links may be removed during cleanup.
enum MapPath {
    Missing,
    Map(fs::FileType),
    Link(fs::FileType),
    Blocked(&'static str),
}

/// Stops a map write at a blocked path and lets cleanup warn and continue.
/// Watch mode repeats the warning only after the reason changes or the path clears.
fn inspect_map_path(
    path: &Path,
    writing_map: bool,
    last_warning: &mut Option<&'static str>,
) -> Result<MapPath> {
    let inspect = || -> io::Result<MapPath> {
        let file_type = fs::symlink_metadata(path)?.file_type();
        if file_type.is_symlink() {
            Ok(MapPath::Link(file_type))
        } else if !file_type.is_file() {
            Ok(MapPath::Blocked("it is not a regular file"))
        } else {
            match fs::File::open(path).and_then(LineMap::has_header) {
                Ok(true) => Ok(MapPath::Map(file_type)),
                Ok(false) => Ok(MapPath::Blocked(
                    "its difftexr line map header could not be verified",
                )),
                Err(error) if !writing_map && error.kind() != io::ErrorKind::NotFound => Ok(
                    MapPath::Blocked("its difftexr line map header could not be read"),
                ),
                Err(error) => Err(error),
            }
        }
    };
    let destination = match inspect() {
        Ok(destination) => destination,
        Err(error) if error.kind() == io::ErrorKind::NotFound => MapPath::Missing,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
        }
    };
    if let MapPath::Blocked(reason) = destination {
        if writing_map {
            bail!(
                "cannot replace {} because {reason}. Remove or rename it and try again",
                path.display()
            );
        }
        if *last_warning != Some(reason) {
            eprintln!(
                "difftexr: warning: leaving {} in place because {reason}",
                path.display()
            );
            *last_warning = Some(reason);
        }
    } else {
        *last_warning = None;
    }
    Ok(destination)
}

fn remove_map_file(path: &Path, _file_type: fs::FileType) -> Result<()> {
    #[cfg(windows)]
    let result = {
        use std::os::windows::fs::FileTypeExt;
        if _file_type.is_symlink_dir() {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    };
    #[cfg(not(windows))]
    let result = fs::remove_file(path);
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("cannot remove {}", path.display())),
    }
}

fn file_has_bytes(path: &Path, expected: &[u8]) -> bool {
    fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .is_some_and(|m| m.len() == expected.len() as u64)
        && fs::read(path).is_ok_and(|existing| existing == expected)
}

/// Returns where the line map for `file` goes: the same directory and name,
/// with `.tex`, `.log`, `.synctex` or `.synctex.gz` (in any case) replaced by
/// `.difftexr-map`. So `paper.v2.tex`, `paper.v2.log` and
/// `paper.v2.synctex.gz` share `paper.v2.difftexr-map`.
fn map_path(file: &Path) -> PathBuf {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lowercase = name.to_ascii_lowercase();
    let stem = [".synctex.gz", ".synctex", ".tex", ".log"]
        .iter()
        .find_map(|suffix| {
            lowercase
                .strip_suffix(suffix)
                .map(|stem| &name[..stem.len()])
        })
        .unwrap_or(&name);
    file.with_file_name(format!("{stem}.difftexr-map"))
}

/// Returns the canonical absolute form of `path`, also when the file does not
/// exist yet. The nearest directory that exists is made canonical, so the
/// result is the same before and after the file is created. Otherwise the
/// line map of a first run would name the output differently from a later
/// run, for example through a symbolic link or a short Windows name.
fn absolute(path: &Path) -> PathBuf {
    canonical(&std::path::absolute(path).unwrap_or_else(|_| path.to_owned()))
}

/// The most text, in bytes, that a compressed SyncTeX file may unpack to.
/// A small gzip file can unpack to more than a thousand times its size, and
/// the whole text and its rewritten copy are held in memory. The copy may
/// be at most [`synctex::MAX_REWRITTEN`] long, twice this limit, so the two
/// together stay below 2 GiB. The SyncTeX file of a long book is a few
/// hundred MiB at most.
const MAX_SYNCTEX_TEXT: u64 = 512 << 20;

/// Unpacks a gzip-compressed SyncTeX file, and stops with an error if the
/// text would be longer than `limit` bytes.
fn unpack_synctex(compressed: &[u8], limit: u64) -> Result<String> {
    // A gzip file may consist of several parts, and all of them are read.
    let mut decoder = MultiGzDecoder::new(compressed).take(limit.saturating_add(1));
    let most = usize::try_from(limit.saturating_add(1)).unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 << 10];
    loop {
        let read = match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        // The buffer grows by a quarter at a time, and never past the
        // limit, instead of doubling as `read_to_end` does.
        if bytes.capacity() - bytes.len() < read {
            bytes.reserve_exact((bytes.len() / 4).max(read).min(most - bytes.len()));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    if bytes.len() as u64 > limit {
        let size = if limit.is_multiple_of(1 << 30) {
            format!("{} GiB", limit >> 30)
        } else if limit.is_multiple_of(1 << 20) {
            format!("{} MiB", limit >> 20)
        } else {
            format!("{limit} bytes")
        };
        bail!("it unpacks to more than {size}, which is more than difftexr reads");
    }
    Ok(String::from_utf8(bytes)?)
}

fn read_fresh_line_map(file: &Path, map: Option<&Path>) -> Result<LineMap> {
    let map_file = map.map_or_else(|| map_path(file), Path::to_owned);
    let map_text = fs::read_to_string(&map_file)
        .with_context(|| format!("cannot read the line map {}", map_file.display()))?;
    let map = LineMap::parse(&map_text).map_err(|e| anyhow!("{}: {e}", map_file.display()))?;
    log::check_freshness(file, &map_file, &map).map_err(|e| anyhow!("{}: {e}", file.display()))?;
    Ok(map)
}

/// Rewrites a SyncTeX file, compressed or not, so that it points at the
/// files of the new version.
fn rewrite_synctex(file: &Path, map: Option<&Path>) -> Result<()> {
    let map = read_fresh_line_map(file, map)?;
    let bytes = fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    let compressed = bytes.starts_with(&[0x1f, 0x8b]);
    let text = if compressed {
        unpack_synctex(&bytes, MAX_SYNCTEX_TEXT)
            .with_context(|| format!("cannot decompress {}", file.display()))?
    } else {
        String::from_utf8(bytes).with_context(|| format!("{} is not text", file.display()))?
    };

    let rewritten = synctex::rewrite(&text, &map, &directory_of(file))
        .map_err(|e| anyhow!("{}: {e}", file.display()))?;
    let bytes = if compressed {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(rewritten.as_bytes())?;
        encoder.finish()?
    } else {
        rewritten.into_bytes()
    };
    write_atomically(file, &bytes)
}

/// Rewrites a TeX log file in place so that errors and warnings in the
/// generated document point at the files of the new version.
fn rewrite_log(file: &Path, map: Option<&Path>) -> Result<()> {
    let map = read_fresh_line_map(file, map)?;
    let bytes = fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    let rewritten = log::rewrite(&bytes, &map, &directory_of(file))
        .map_err(|e| anyhow!("{}: {e}", file.display()))?;
    if rewritten == bytes {
        return Ok(());
    }
    write_atomically(file, &rewritten)
}

/// Writes `text` to a temporary file next to `path` and then renames it, so
/// that a program reading `path` never sees a half-written file. When `path`
/// already exists as a file, its permissions are kept.
fn write_atomically(path: &Path, text: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .context("the output path has no file name")?;
    let existing_permissions = fs::metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .map(|m| m.permissions());
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = path.with_file_name(format!(
        ".{}.{}.{}.difftexr-tmp",
        name.to_string_lossy(),
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(permissions) = &existing_permissions {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(permissions.mode());
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("cannot write {}", path.display()))?;
    let finish = (|| -> io::Result<()> {
        file.write_all(text)?;
        if let Some(permissions) = &existing_permissions {
            file.set_permissions(permissions.clone())?;
        }
        drop(file);
        rename_with_retry(&temporary, path)
    })();
    finish
        .inspect_err(|_| {
            #[cfg(windows)]
            if let Some(mut permissions) = existing_permissions
                && permissions.readonly()
            {
                // Windows requires a writable file for removal.
                permissions.set_readonly(false);
                let _ = fs::set_permissions(&temporary, permissions);
            }
            let _ = fs::remove_file(&temporary);
        })
        .with_context(|| format!("cannot write {}", path.display()))
}

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    for _ in 0..10 {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        match fs::rename(from, to) {
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    fs::rename(from, to)
}

/// Compares the two versions, writes the result to `output`, and does so
/// again each time one of the files read from the disk changes. Runs until
/// it is interrupted.
fn watch(
    cli: &Cli,
    options: &difftexr::Options,
    old: &Version,
    new: &Version,
    output: &Path,
) -> Result<()> {
    if old.from_git && new.from_git {
        bail!("--watch needs at least one version on the disk, not only git revisions");
    }
    let (sender, receiver) = mpsc::channel();
    let mut debouncer =
        new_debouncer(Duration::from_millis(100), None, sender).context("cannot watch files")?;
    let mut watched_directories = HashSet::new();
    let mut reported_watch_errors = HashSet::new();
    // The main files are always watched, so that a failed first comparison
    // is retried once they change.
    let main_files: Vec<PathBuf> = [old, new]
        .into_iter()
        .filter(|version| !version.from_git)
        .map(|version| version.working_path(&version.main))
        .collect();
    let mut sources: HashSet<PathBuf> = main_files.iter().flat_map(|p| watched_forms(p)).collect();
    let mut last_written: Option<(String, Option<LineMap>)> = None;
    let mut last_error = None;
    let mut last_write_error = None;
    let mut last_map_warning = None;
    let mut first = true;

    loop {
        let started = Instant::now();
        let comparison = compare(cli, options, old, new).and_then(|comparison| {
            // A change in a newly read source can resolve an output conflict.
            sources = comparison
                .sources
                .iter()
                .chain(&main_files)
                .flat_map(|p| watched_forms(p))
                .collect();
            comparison.prepare_output(output, old.files.as_ref())?;
            Ok(comparison)
        });
        let comparison = match comparison {
            Ok(comparison) => {
                last_error = None;
                Some(comparison)
            }
            Err(error)
                if first && (error.is::<OutputConflict>() || error.is::<SymlinkOutput>()) =>
            {
                return Err(error);
            }
            Err(error) => {
                report_watch_error(&mut last_error, format!("{error:#}"));
                None
            }
        };
        first = false;
        // Register watches before writing the output, so changes made as soon
        // as the output appears cannot be missed.
        let mut has_unwatched = false;
        let mut newly_watched = false;
        // A directory that is gone has lost its watch.
        watched_directories.retain(|d: &PathBuf| d.is_dir());
        // A file in a directory that does not exist yet, such as an image
        // that the search looked for, is watched through the nearest
        // directory that exists, where the missing one will appear. The
        // symbolic links on the way to a file are sources too, so the
        // directories that hold them are watched as well.
        let directories: HashSet<PathBuf> = sources
            .iter()
            .filter_map(|file| file.parent())
            .map(existing_ancestor)
            .collect();
        for directory in directories {
            if !watched_directories.contains(&directory) {
                match debouncer.watch(&directory, RecursiveMode::NonRecursive) {
                    Ok(()) => {
                        newly_watched = true;
                        reported_watch_errors.remove(&directory);
                        watched_directories.insert(directory);
                    }
                    Err(error) => {
                        has_unwatched = true;
                        if reported_watch_errors.insert(directory.clone()) {
                            report_watch_error(
                                &mut last_error,
                                format!("cannot watch {}: {error}", directory.display()),
                            );
                        }
                    }
                }
            }
        }
        if let Some(comparison) = comparison {
            // The map can change while the text stays the same, for
            // example when an included file is renamed.
            let unchanged = last_written
                .as_ref()
                .is_some_and(|(text, map)| *text == comparison.text && *map == comparison.line_map);
            if !unchanged {
                match write_result(output, &comparison, &mut last_map_warning) {
                    Ok(()) => {
                        last_write_error = None;
                        eprintln!(
                            "difftexr: wrote {} in {} ms",
                            output.display(),
                            started.elapsed().as_millis()
                        );
                        last_written = Some((comparison.text, comparison.line_map));
                    }
                    Err(error) => {
                        report_watch_error(&mut last_write_error, format!("{error:#}"));
                        last_written = None;
                    }
                }
            }
        }

        // A directory that is watched only now may have changed between the
        // comparison and its watch, for example when it was created with a
        // file in it. Comparing once more closes that gap.
        if newly_watched {
            continue;
        }

        // Wait until one of the files that the comparison read changes. When a
        // source directory could not be watched yet (for example because it
        // does not exist yet), retry periodically so recreating it is noticed.
        let retry_at = has_unwatched.then(|| Instant::now() + Duration::from_millis(500));
        loop {
            let received = match retry_at {
                Some(deadline) => {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    match receiver.recv_timeout(remaining) {
                        Ok(result) => result,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                }
                None => match receiver.recv() {
                    Ok(result) => result,
                    Err(_) => return Ok(()),
                },
            };
            let events = match received {
                Ok(events) => events,
                Err(errors) => {
                    for error in errors {
                        report_watch_error(&mut last_error, format!("watching: {error}"));
                    }
                    continue;
                }
            };
            // A watched directory that was removed or renamed loses its watch.
            // It is registered again if it comes back.
            for event in &events {
                if matches!(
                    event.kind,
                    EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                ) {
                    let gone: Vec<PathBuf> = event.paths.iter().map(|p| canonical(p)).collect();
                    // Directories inside a removed one lose their watch too.
                    let lost: Vec<PathBuf> = watched_directories
                        .iter()
                        .filter(|d| {
                            let d = canonical(d);
                            gone.iter().any(|g| d.starts_with(g))
                        })
                        .cloned()
                        .collect();
                    for directory in lost {
                        let _ = debouncer.unwatch(&directory);
                        watched_directories.remove(&directory);
                    }
                }
            }
            // Reading a file is not a change. The comparison reads every
            // source itself, so counting reads would start it again and again.
            // Closing a file after writing it is a change. It may be the only
            // event for a file that a program changes through a memory map.
            let relevant = events
                .iter()
                .filter(|event| match event.kind {
                    EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
                    EventKind::Access(_) => false,
                    _ => true,
                })
                .flat_map(|event| &event.paths)
                .flat_map(|path| both_forms(path))
                .any(|path| {
                    // A new directory on the way to a source counts too.
                    sources.contains(&path) || sources.iter().any(|s| s.starts_with(&path))
                });
            if relevant {
                break;
            }
        }
    }
}

fn report_watch_error(last_error: &mut Option<String>, message: String) {
    if last_error.as_ref() != Some(&message) {
        eprintln!("difftexr: {message}");
        *last_error = Some(message);
    }
}

/// Returns the paths that are watched for `path`: the forms of
/// [`both_forms`], and each symbolic link on the way to the file, so that a
/// link that points to another link is noticed when either changes.
fn watched_forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = both_forms(path).to_vec();
    forms.extend(links_on_the_way(path));
    forms
}

/// Returns the symbolic links that are followed to reach `path`, in order,
/// each in its canonical directory. A link may lead to another one, and a
/// link to a directory may lead to a path with further links in it. At most
/// 40 links are followed, as the system does. The path that the last link
/// leads to comes last.
fn links_on_the_way(path: &Path) -> Vec<PathBuf> {
    let is_link = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let mut links = Vec::new();
    let mut current = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    'hops: for _ in 0..40 {
        let components: Vec<_> = current.components().collect();
        let mut prefix = PathBuf::new();
        for (i, component) in components.iter().enumerate() {
            prefix.push(component);
            if !is_link(&prefix) {
                continue;
            }
            let (Ok(target), Some(parent), Some(name)) =
                (fs::read_link(&prefix), prefix.parent(), prefix.file_name())
            else {
                break 'hops;
            };
            links.push(canonical(parent).join(name));
            let mut next = parent.join(target);
            next.extend(&components[i + 1..]);
            current = next;
            continue 'hops;
        }
        break;
    }
    // The file that the last link leads to may not exist yet. It is kept,
    // so that its directory is watched and its creation is noticed.
    if !links.is_empty() {
        links.push(canonical(&current));
    }
    links
}

/// Returns `path` in two forms: canonical, with symbolic links followed,
/// and absolute but with symbolic links kept. A change to the file that a
/// link points to shows in the first form. A link that is pointed
/// elsewhere, removed or replaced shows in the second, since events name the
/// link itself.
fn both_forms(path: &Path) -> [PathBuf; 2] {
    let lexical = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    [canonical(path), lexical]
}

/// Returns the canonical form of `path`, resolving its nearest existing
/// ancestor if the file is absent.
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        // A file that is being replaced may be missing for a moment, and an
        // image that the search looked for may not exist at all. The nearest
        // directory that exists is made canonical, and the rest is kept.
        let mut existing = path.to_owned();
        let mut rest = Vec::new();
        while fs::canonicalize(&existing).is_err() {
            let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                return path.to_owned();
            };
            rest.push(name.to_owned());
            // The parent of a relative name such as `new` is the current
            // directory.
            existing = if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_owned()
            };
        }
        let mut result = fs::canonicalize(&existing).unwrap_or(existing);
        result.extend(rest.iter().rev());
        result
    })
}

/// Returns `directory`, or its nearest ancestor that exists.
fn existing_ancestor(directory: &Path) -> PathBuf {
    let mut current = directory.to_owned();
    while !current.is_dir() {
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent.to_owned(),
            _ => return PathBuf::from("."),
        }
    }
    current
}

/// The directory next to the output that copies of old images go to, with
/// `--graphics-markup both`.
const OLD_IMAGES_DIR: &str = "difftexr-graphics";

/// Writes the copy of an old image into `dir`, unless a copy with the right
/// contents is there already. The copy is named by its contents. The bytes
/// are hashed while they are copied, and a copy whose hash differs from the
/// one that the comparison saw is not kept, so the output never shows a
/// file other than the one that was compared.
fn write_old_image(files: &dyn Files, image: &graphics::OldImage, dir: &Path) -> Result<()> {
    let digest = image.digest.to_string();
    if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!(
            "{} is a symbolic link, so no images are written into it",
            dir.display()
        );
    }
    let target = dir.join(&image.name);
    // A copy is reused only if it is a regular file with the right contents.
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        if metadata.is_file()
            && fs::File::open(&target)
                .ok()
                .and_then(|mut f| project::hash_reader(&mut f).ok())
                .is_some_and(|hash| hex(&hash) == digest)
        {
            return Ok(());
        }
        if !metadata.is_file() {
            bail!("{} is not a regular file", target.display());
        }
    }
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", dir.display()));
        }
    }
    // The name is unique to this call, and only a file that this call
    // created is removed after a failure.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = dir.join(format!(
        ".{}.{}.{}.difftexr-tmp",
        image.name,
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .with_context(|| format!("cannot create {}", temporary.display()))?;
    let copy = |file: &mut fs::File| -> Result<()> {
        let mut reader = files
            .open_binary(&image.source)
            .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", image.source.display()))?;
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
        }
        file.sync_all()?;
        if hasher.finalize().to_hex().as_str() != digest {
            bail!(
                "{} changed while it was copied; try again",
                image.source.display()
            );
        }
        rename_with_retry(&temporary, &target)?;
        Ok(())
    };
    copy(&mut file)
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
        .with_context(|| format!("cannot write {}", target.display()))
}

/// Returns `bytes` as lower-case hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gzip(text: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(text).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn unpacks_synctex_files_up_to_a_limit() {
        // Ten thousand bytes pack into a few dozen, so the packed size says
        // little about the unpacked size.
        let text = "x".repeat(10_000);
        let packed = gzip(text.as_bytes());
        assert!(packed.len() < 1000);
        assert_eq!(unpack_synctex(&packed, 10_000).unwrap(), text);
        assert!(unpack_synctex(&packed, 10_000).unwrap().capacity() <= 10_001);
        let error = unpack_synctex(&packed, 9_999).unwrap_err().to_string();
        assert!(error.contains("more than 9999 bytes"), "{error}");
        let error = unpack_synctex(&packed, 0).unwrap_err().to_string();
        assert!(error.contains("more than"), "{error}");
        // All parts of a gzip file count towards the limit.
        let mut two = gzip(b"Input:1:a\n");
        two.extend(gzip(b"Input:2:b\n"));
        assert_eq!(unpack_synctex(&two, 20).unwrap(), "Input:1:a\nInput:2:b\n");
        assert!(unpack_synctex(&two, 19).is_err());
        assert_eq!(MAX_SYNCTEX_TEXT, 512 << 20);
        assert_eq!(synctex::MAX_REWRITTEN as u64, 2 * MAX_SYNCTEX_TEXT);
        assert!(unpack_synctex(&gzip(&[0xff]), MAX_SYNCTEX_TEXT).is_err());
    }

    #[test]
    fn parses_plain_decimal_seconds_and_rejects_invalid_values() {
        assert_eq!(parse_seconds("0"), Ok(Duration::ZERO));
        assert_eq!(parse_seconds("0.0"), Ok(Duration::ZERO));
        assert_eq!(parse_seconds("00.000"), Ok(Duration::ZERO));
        assert_eq!(parse_seconds("0.5"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_seconds(".5"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_seconds("5."), Ok(Duration::from_secs(5)));
        assert_eq!(parse_seconds("10"), Ok(Duration::from_secs(10)));
        assert_eq!(parse_seconds(" 2.25 "), Ok(Duration::from_millis(2250)));
        assert_eq!(parse_seconds("0.000000001"), Ok(Duration::from_nanos(1)));
        assert_eq!(parse_seconds("0.0000000001"), Ok(Duration::from_nanos(1)));
        assert_eq!(
            parse_seconds("1000000000"),
            Ok(Duration::from_secs(1_000_000_000))
        );
        assert_eq!(
            parse_seconds("1000000000.0"),
            Ok(Duration::from_secs(1_000_000_000))
        );

        for invalid in [
            "",
            "   ",
            ".",
            "1.2.3",
            "-1",
            "-0",
            "+1",
            "1e5",
            "1e-999",
            "-1e-999",
            "nan",
            "inf",
            "1000000000.1",
            "9999999999",
            "abc",
        ] {
            assert!(
                parse_seconds(invalid).is_err(),
                "{invalid:?} was unexpectedly accepted"
            );
        }
    }

    #[test]
    fn cli_and_texpresso_use_their_own_time_limit_defaults() {
        // Without a flag, the limit is left to resolve_time_limit, which
        // picks the command's own default.
        let cli = Cli::try_parse_from(["difftexr", "old.tex", "new.tex"]).unwrap();
        assert_eq!(cli.time_limit, None);
        let sub = Cli::try_parse_from(["difftexr", "texpresso", "--", "main.tex"]).unwrap();
        let Some(Tool::Texpresso { time_limit, .. }) = sub.command else {
            panic!("expected Texpresso subcommand");
        };
        assert_eq!(time_limit, None);

        // Without a flag or DIFFTEXR_TIME_LIMIT, each command gets its own
        // default. The variable is left alone if the environment sets it.
        if std::env::var_os("DIFFTEXR_TIME_LIMIT").is_none() {
            assert_eq!(
                resolve_time_limit(None, CLI_TIME_LIMIT).unwrap(),
                CLI_TIME_LIMIT
            );
            assert_eq!(
                resolve_time_limit(None, TEXPRESSO_TIME_LIMIT).unwrap(),
                TEXPRESSO_TIME_LIMIT
            );
        }

        // A flag wins over the default, and 0 means no limit.
        let flag = Some(Duration::from_millis(500));
        assert_eq!(
            resolve_time_limit(flag, CLI_TIME_LIMIT).unwrap(),
            Duration::from_millis(500)
        );
        let unlimited =
            Cli::try_parse_from(["difftexr", "--time-limit", "0", "old.tex", "new.tex"]).unwrap();
        let limit = resolve_time_limit(unlimited.time_limit, CLI_TIME_LIMIT).unwrap();
        assert_eq!(
            unlimited
                .markup
                .to_options(false, limit, difftexr::GraphicsMarkup::NewOnly)
                .time_limit,
            None
        );
        assert_eq!(CLI_TIME_LIMIT, Duration::from_secs(10));
        assert_eq!(TEXPRESSO_TIME_LIMIT, Duration::from_secs(2));
    }

    #[test]
    fn recognizes_the_platforms_texpresso_aliases() {
        assert!(is_texpresso_alias(Path::new("bin/difftexr-texpresso")));
        assert_eq!(
            is_texpresso_alias(Path::new("bin/DIFFTEXR-Texpresso")),
            cfg!(windows)
        );
        assert_eq!(
            is_texpresso_alias(Path::new("bin/DIFFTEXR-Texpresso.EXE")),
            cfg!(windows)
        );
        assert!(!is_texpresso_alias(Path::new("bin/difftexr-texpresso.sh")));
    }

    #[test]
    fn map_path_matches_extensions_without_changing_the_stem() {
        for extension in ["TeX", "LOG", "syncTeX", "SyncTeX.GZ"] {
            assert_eq!(
                map_path(Path::new(&format!("Paper.v2.{extension}"))),
                Path::new("Paper.v2.difftexr-map")
            );
        }
    }

    #[test]
    fn write_atomically_cleans_up_temporary_file_on_rename_failure() {
        let dir = std::env::temp_dir().join(format!("difftexr-atomic-test-{}", std::process::id()));
        let target = dir.join("is-a-dir");
        fs::create_dir_all(&target).unwrap();

        let err = write_atomically(&target, b"hello");
        assert!(err.is_err());

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains("difftexr-tmp"))
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomically_keeps_existing_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("difftexr-perms-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("secret.log");
        fs::write(&target, b"before").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();

        write_atomically(&target, b"after").unwrap();
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn write_result_updates_output_and_map_as_a_pair() {
        let dir = std::env::temp_dir().join(format!("difftexr-pair-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let output = dir.join("diff.tex");
        let map_file = map_path(&output);
        let older = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let set_mtime = |path: &Path, time: std::time::SystemTime| {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };

        let first = Comparison {
            text: "\\documentclass{article}\n\\begin{document}\nWords.\n\\end{document}\n"
                .to_owned(),
            sources: Vec::new(),
            other_inputs: Vec::new(),
            old_images: Vec::new(),
            line_map: Some(LineMap {
                output: output.clone(),
                files: vec![dir.join("main.tex"), dir.join("ch/intro.tex")],
                lines: vec![(0, 1), (0, 2), (1, 1), (0, 4)],
            }),
        };
        write_result(&output, &first, &mut None).unwrap();
        set_mtime(&output, older);
        set_mtime(&map_file, older);
        #[cfg(unix)]
        let (out_ino, map_ino) = {
            use std::os::unix::fs::MetadataExt;
            (
                fs::metadata(&output).unwrap().ino(),
                fs::metadata(&map_file).unwrap().ino(),
            )
        };

        // When neither the output nor the map changed, both stay untouched.
        write_result(&output, &first, &mut None).unwrap();
        assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), older);
        assert_eq!(fs::metadata(&map_file).unwrap().modified().unwrap(), older);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&output).unwrap().ino(), out_ino);
            assert_eq!(fs::metadata(&map_file).unwrap().ino(), map_ino);
        }

        // When only the map changed, such as after renaming an included file
        // with `--flatten`, both files are rewritten so `output` gets a new
        // modification time.
        let renamed = Comparison {
            text: first.text.clone(),
            sources: Vec::new(),
            other_inputs: Vec::new(),
            old_images: Vec::new(),
            line_map: Some(LineMap {
                output: output.clone(),
                files: vec![dir.join("main.tex"), dir.join("ch/renamed.tex")],
                lines: vec![(0, 1), (0, 2), (1, 1), (0, 4)],
            }),
        };
        write_result(&output, &renamed, &mut None).unwrap();
        assert!(fs::metadata(&output).unwrap().modified().unwrap() > older);
        assert!(fs::metadata(&map_file).unwrap().modified().unwrap() > older);
        assert!(
            fs::read_to_string(&map_file)
                .unwrap()
                .contains("ch/renamed.tex")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(fs::metadata(&output).unwrap().ino(), out_ino);
            assert_ne!(fs::metadata(&map_file).unwrap().ino(), map_ino);
        }

        // Dropping the map while keeping the same text also rewrites `output`
        // and removes the stale map, and a repeat without changes leaves
        // `output` untouched.
        set_mtime(&output, older);
        let without_map = Comparison {
            text: first.text,
            sources: Vec::new(),
            other_inputs: Vec::new(),
            old_images: Vec::new(),
            line_map: None,
        };
        write_result(&output, &without_map, &mut None).unwrap();
        assert!(!map_file.exists());
        assert!(fs::metadata(&output).unwrap().modified().unwrap() > older);

        set_mtime(&output, older);
        write_result(&output, &without_map, &mut None).unwrap();
        assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), older);

        let _ = fs::remove_dir_all(&dir);
    }
}
