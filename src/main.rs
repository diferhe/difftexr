//! Command-line interface for difftex.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};

/// Compare two LaTeX files and write a document that shows the changes.
///
/// The output uses latexdiff's markup, so latexdiff's styles and latexrevise
/// work with it. It is tested with pdflatex.
#[derive(Debug, Parser)]
#[command(version)]
struct Cli {
    /// The earlier version of the document.
    old: PathBuf,
    /// The later version of the document.
    new: PathBuf,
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

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("difftex: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let old = read(&cli.old)?;
    let new = read(&cli.new)?;
    let options = difftex::Options {
        style: cli.style.into(),
        citation_markup: !cli.no_citation_markup,
    };
    let result = difftex::diff(&old, &new, &options);

    if result.is_fragment {
        eprintln!(
            "difftex: warning: {} has no \\begin{{document}}; the document that \
             includes the output must define the \\DIF... commands",
            cli.new.display()
        );
    }

    match &cli.output {
        Some(path) => fs::write(path, &result.text)
            .with_context(|| format!("cannot write {}", path.display())),
        None => io::stdout()
            .lock()
            .write_all(result.text.as_bytes())
            .context("cannot write to standard output"),
    }
}

fn read(path: &PathBuf) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    String::from_utf8(bytes).with_context(|| format!("{} is not valid UTF-8", path.display()))
}
