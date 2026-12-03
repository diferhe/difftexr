//! Compares two versions of a LaTeX document and writes a third document
//! that shows the changes, in the same markup that latexdiff uses.
//!
//! ```
//! let old = "\\documentclass{article}\n\\begin{document}\nOld text.\n\\end{document}\n";
//! let new = "\\documentclass{article}\n\\begin{document}\nNew text.\n\\end{document}\n";
//! let result = difftexr::diff(old, new, &difftexr::Options::default());
//! assert!(result.text.contains("\\DIFdel{Old }"));
//! assert!(result.text.contains("\\DIFadd{New }"));
//! ```

pub mod commands;
mod diff;
pub mod lex;
mod markup;
mod math;
pub mod parse;
pub mod project;
pub mod proxy;
pub mod synctex;

pub use markup::{Anchor, MathMarkup, Style};

use markup::Context;
use parse::{Env, Node, NodeKind};

/// Settings for [`diff`].
#[derive(Debug, Clone)]
pub struct Options {
    pub style: Style,
    /// Mark changed citations and similar commands as a whole. If false,
    /// they stay outside markup: an added citation is not highlighted and a
    /// deleted one is commented out.
    pub citation_markup: bool,
    /// Whether changes inside equations are marked term by term.
    pub math_markup: MathMarkup,
    /// The document's own macros with a text argument, such as `\red{...}`.
    /// Text inside them is marked like text inside `\emph`. Macros that the
    /// new preamble defines in a simple way are found without this (see
    /// [`text_commands`]).
    pub text_commands: Vec<TextCommand>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            style: Style::default(),
            citation_markup: true,
            math_markup: MathMarkup::default(),
            text_commands: Vec::new(),
        }
    }
}

/// A macro of the document whose argument holds text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextCommand {
    /// The name without the backslash.
    pub name: String,
    /// How many required arguments it takes.
    pub args: usize,
    /// Which argument holds text, counted from 0.
    pub text_arg: usize,
}

impl TextCommand {
    /// A macro with one argument, which holds text.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.trim_start_matches('\\').to_owned(),
            args: 1,
            text_arg: 0,
        }
    }
}

/// Returns the macros that `preamble` defines in a way that shows that an
/// argument holds text, such as `\newcommand{\red}[1]{\textcolor{red}{#1}}`.
pub fn text_commands(preamble: &str) -> Vec<TextCommand> {
    commands::text_macros(preamble)
        .into_iter()
        .map(|(name, args, text_arg)| TextCommand {
            name,
            args,
            text_arg,
        })
        .collect()
}

/// Returns the part of `text` before `\begin{document}`, or `None` if it
/// has none.
pub fn preamble_of(text: &str) -> Option<&str> {
    let nodes = parse::parse(text);
    find_document(&nodes).map(|(start, _)| &text[..start])
}

/// The result of [`diff`].
#[derive(Debug, Clone)]
pub struct Diff {
    /// The new document with the changes marked up.
    pub text: String,
    /// True if the new document has no `\begin{document}`. The markup
    /// commands are then not defined in the output, and the document that
    /// includes it must define them (see [`preamble_extension`]).
    pub is_fragment: bool,
    /// The pieces of `text` that were copied from the new version, in order.
    pub anchors: Vec<Anchor>,
}

impl Diff {
    /// Returns the position in the new version that the byte at `output`
    /// in [`Diff::text`] comes from. Deleted text maps to the place where it
    /// was removed: the start of the new text that replaced it, or of the
    /// text that follows. Other markup maps to the end of the last piece of
    /// the new version before it.
    pub fn source_position(&self, output: usize) -> usize {
        let index = self.anchors.partition_point(|a| a.output <= output);
        match index.checked_sub(1).map(|i| self.anchors[i]) {
            Some(anchor) => anchor.source + (output - anchor.output).min(anchor.len),
            None => 0,
        }
    }
}

/// Returns the definitions of the markup commands for the style and math
/// markup in `options`, as they are added to the preamble of a full document.
pub fn preamble_extension(options: &Options) -> String {
    markup::preamble_extension(options.style, options.math_markup)
}

/// Compares `old` with `new` and returns `new` with the changes marked up.
pub fn diff(old: &str, new: &str, options: &Options) -> Diff {
    let old_nodes = parse::parse(old);
    let new_nodes = parse::parse(new);
    let mut differ = diff::Differ::new(old, new);
    differ.citation_markup = options.citation_markup;
    differ.underline_style = options.style == Style::Underline;
    differ.fine_math = options.math_markup == MathMarkup::Fine;
    differ.add_text_commands(&options.text_commands);
    let cx = Context::default();

    let Some((new_start, new_env)) = find_document(&new_nodes) else {
        differ.diff_blocks(&old_nodes, &new_nodes, cx);
        let (text, anchors) = differ.out.finish();
        return Diff {
            text,
            is_fragment: true,
            anchors,
        };
    };
    // If the old version is a fragment, compare its whole text with the new
    // document body.
    let (old_preamble, old_body) = match find_document(&old_nodes) {
        Some((old_start, old_env)) => (&old[..old_start], old_env.body.as_slice()),
        None => ("", old_nodes.as_slice()),
    };

    markup::mark_preamble(old_preamble, &new[..new_start], &mut differ.out);
    differ.out.raw(&preamble_extension(options));
    differ
        .out
        .copy(&new[new_env.begin.clone()], new_env.begin.start);
    differ.add_text_commands(&text_commands(&new[..new_start]));
    let new_macros = commands::defined_commands(&new[..new_start]);
    differ.removed_macros = commands::defined_commands(old_preamble)
        .into_iter()
        .filter(|name| !new_macros.contains(name))
        .collect();
    let old_packages = commands::loaded_packages(old_preamble);
    let new_packages = commands::loaded_packages(&new[..new_start]);
    differ.amsmath_removed =
        commands::has_amsmath(&old_packages) && !commands::has_amsmath(&new_packages);
    differ.removed_packages = old_packages.difference(&new_packages).cloned().collect();
    differ.new_packages = new_packages;
    differ.autocite_footnotes = commands::autocite_makes_footnotes(&new[..new_start]);
    differ.diff_blocks(old_body, &new_env.body, cx);
    // Copy `\end{document}` and anything after it, which TeX ignores.
    let body_end = new_env.end.as_ref().map_or(new.len(), |end| end.start);
    differ.out.copy(&new[body_end..], body_end);

    let (text, anchors) = differ.out.finish();
    Diff {
        text,
        is_fragment: false,
        anchors,
    }
}

/// Finds the top-level `document` environment. Returns where it starts in
/// the source, which is also where the preamble ends.
fn find_document(nodes: &[Node]) -> Option<(usize, &Env)> {
    nodes.iter().find_map(|node| match &node.kind {
        NodeKind::Env(env) if env.name == "document" => Some((node.span.start, env)),
        _ => None,
    })
}
