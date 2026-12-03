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

mod commands;
mod diff;
mod lex;
mod markup;
mod math;
mod parse;
pub mod project;
pub mod proxy;
pub mod synctex;

pub use markup::{Anchor, MathMarkup, Style};

use markup::Context;
use parse::{Env, Node, NodeKind};

/// Settings for [`diff`].
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub style: Style,
    /// How changed citations and similar commands are marked.
    pub citation_markup: CitationMarkup,
    /// Whether changes inside equations are marked term by term.
    pub math_markup: MathMarkup,
    /// The document's own macros with a text argument, such as `\red{...}`.
    /// Text inside them is marked like text inside `\emph`. Macros that the
    /// new preamble defines in a simple way are found without this (see
    /// [`text_commands`]).
    pub text_commands: Vec<TextCommand>,
}

/// How changed citations are marked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CitationMarkup {
    /// A changed citation is shown whole: the old one deleted and the new
    /// one added.
    #[default]
    Whole,
    /// Only the added and deleted keys are marked, for `\cite`, `\citep` and
    /// `\parencite` without notes. The citation is then shown split by key,
    /// such as [1][2][3] in place of [1,2] and [1,3], and that split copy
    /// decides citation order and counts. Other citations are shown whole.
    Keys,
    /// Citations are not marked. An added one is kept as it is and a deleted
    /// one is commented out.
    Off,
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

    /// Returns, for each line of [`Diff::text`], the byte position in the new
    /// version that the first visible character of the line comes from.
    /// Leading spaces are skipped because they may belong to markup.
    pub(crate) fn line_source_positions(&self) -> Vec<usize> {
        let text = &self.text;
        let mut positions = Vec::new();
        let mut start = 0;
        while start < text.len() || positions.is_empty() {
            let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
            let line = &text[start..end];
            let first = start + (line.len() - line.trim_start().len());
            positions.push(self.source_position(first));
            start = end + 1;
        }
        positions
    }
}

/// Returns the definitions of the markup commands for the style and math
/// markup in `options`, as they are added to the preamble of a full document.
pub fn preamble_extension(options: &Options) -> String {
    markup::preamble_extension(
        options.style,
        options.math_markup,
        options.citation_markup == CitationMarkup::Keys,
    )
}

/// Compares `old` with `new` and returns `new` with the changes marked up.
pub fn diff(old: &str, new: &str, options: &Options) -> Diff {
    let old_nodes = parse::parse(old);
    let new_nodes = parse::parse(new);
    let mut differ = diff::Differ::new(old, new);
    differ.citation_markup = options.citation_markup != CitationMarkup::Off;
    differ.citation_keys = options.citation_markup == CitationMarkup::Keys;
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
    // The repeated commands go on lines of their own that latexrevise
    // removes together with the line break after them. That gives back the
    // original only if the body starts with a line break.
    if new[new_env.begin.end..].starts_with('\n') {
        for line in front_matter_repeats(old_preamble, &new[..new_start], options) {
            differ.out.raw("\n");
            differ.out.raw(&line);
            differ.out.raw("%DIFAUXCMD");
        }
    }
    differ.add_text_commands(&text_commands(&new[..new_start]));
    let new_macros = commands::defined_commands(&new[..new_start]);
    differ.set_defined_commands(new_macros.clone());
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

/// Returns marked-up copies of the front matter commands, such as `\title`,
/// that changed in the preamble, to be repeated after `\begin{document}`.
///
/// The preamble is marked line by line, which `latexrevise` needs, so its
/// `\title` shows no markup in the title block. Repeating the marked-up
/// command after `\begin{document}` shows it, but only where that is known to
/// be safe:
///
/// - the class replaces the value when the command is given again (see
///   [`commands::overwrites`]), and no package such as authblk changes that,
/// - the command appears exactly once in each preamble, so the repeated value
///   is the one that counts,
/// - the marked-up command needs no comment, so it fits on one line, which
///   `latexrevise` removes as a whole.
fn front_matter_repeats(old: &str, new: &str, options: &Options) -> Vec<String> {
    let new_packages = commands::loaded_packages(new);
    let class_of = |packages: &std::collections::HashSet<String>| {
        packages
            .iter()
            .find_map(|p| p.strip_prefix("class:"))
            .map(str::to_owned)
    };
    let Some(class) = class_of(&new_packages) else {
        return Vec::new();
    };
    if class_of(&commands::loaded_packages(old)).as_deref() != Some(class.as_str())
        || commands::FRONT_MATTER_PACKAGES
            .iter()
            .any(|p| new_packages.contains(*p))
    {
        return Vec::new();
    }
    let old_nodes = parse::parse(old);
    let new_nodes = parse::parse(new);
    // The name must appear once in the whole preamble, not only at the top
    // level: `{\title{..}}` or `\AtBeginDocument{\title{..}}` may set the
    // value that counts.
    let only = |src: &str, nodes: &[Node], name: &str| -> Option<std::ops::Range<usize>> {
        let uses = lex::tokenize(src)
            .iter()
            .filter(|t| src[t.span.clone()].strip_prefix('\\') == Some(name))
            .count();
        let node = nodes.iter().find(|n| n.is_command(name))?;
        (uses == 1).then(|| node.span.clone())
    };
    let options = Options {
        text_commands: text_commands(new),
        ..options.clone()
    };
    let mut repeats = Vec::new();
    for name in ["title", "subtitle", "author", "date"] {
        if !commands::overwrites(&class, name) {
            continue;
        }
        let (Some(o), Some(n)) = (only(old, &old_nodes, name), only(new, &new_nodes, name)) else {
            continue;
        };
        if old[o.clone()] == new[n.clone()] {
            continue;
        }
        let marked = diff(&old[o], &new[n], &options).text;
        if marked.contains('%') || marked.contains("\n\n") {
            continue;
        }
        // Only line breaks and the ASCII spaces around them are joined.
        // Other spaces, such as a non-breaking space, are part of the text.
        let line = marked
            .lines()
            .map(|l| l.trim_matches([' ', '\t']))
            .collect::<Vec<_>>()
            .join(" ");
        repeats.push(line);
    }
    repeats
}

/// Finds the top-level `document` environment. Returns where it starts in
/// the source, which is also where the preamble ends.
fn find_document(nodes: &[Node]) -> Option<(usize, &Env)> {
    nodes.iter().find_map(|node| match &node.kind {
        NodeKind::Env(env) if env.name == "document" => Some((node.span.start, env)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(preamble: &str) -> String {
        format!("{preamble}\\begin{{document}}\n\\maketitle\nText.\n\\end{{document}}\n")
    }

    #[test]
    fn repeats_a_changed_preamble_title_where_that_is_safe() {
        let old = document("\\documentclass{article}\n\\title{Old title}\n\\author{A}\n");
        let new = document("\\documentclass{article}\n\\title{New title}\n\\author{A}\n");
        let text = diff(&old, &new, &Options::default()).text;
        assert!(
            text.contains("\\begin{document}\n\\title{\\DIFdelbegin \\DIFdel{Old }\\DIFdelend \\DIFaddbegin \\DIFadd{New }\\DIFaddend title}%DIFAUXCMD\n\\maketitle"),
            "{text}"
        );
        // The unchanged author is not repeated.
        assert!(!text.contains("\\author{A}%DIFAUXCMD"), "{text}");
    }

    #[test]
    fn does_not_repeat_where_it_could_change_the_title_block() {
        let cases = [
            // A class that collects authors.
            (
                "\\documentclass{amsart}\n\\title{Old}\n",
                "\\documentclass{amsart}\n\\title{New}\n",
            ),
            // A package that changes \author.
            (
                "\\documentclass{article}\n\\usepackage{authblk}\n\\title{Old}\n",
                "\\documentclass{article}\n\\usepackage{authblk}\n\\title{New}\n",
            ),
            // A title set again inside a group or a hook.
            (
                "\\documentclass{article}\n\\title{Old}\n{\\title{Actual}}\n",
                "\\documentclass{article}\n\\title{New}\n{\\title{Actual}}\n",
            ),
            (
                "\\documentclass{article}\n\\title{Old}\n\\AtBeginDocument{\\title{Actual}}\n",
                "\\documentclass{article}\n\\title{New}\n\\AtBeginDocument{\\title{Actual}}\n",
            ),
            // A title given twice: the repeated one might not be the one that
            // counts.
            (
                "\\documentclass{article}\n\\title{Draft}\n\\title{Final}\n",
                "\\documentclass{article}\n\\title{Draft two}\n\\title{Final}\n",
            ),
        ];
        for (old, new) in cases {
            let text = diff(&document(old), &document(new), &Options::default()).text;
            assert!(!text.contains("%DIFAUXCMD"), "{text}");
        }
    }

    #[test]
    fn keeps_non_ascii_spaces_when_joining_a_repeated_command() {
        let old = document("\\documentclass{article}\n\\title{Old\u{a0}Title}\n");
        let new = document("\\documentclass{article}\n\\title{New\u{a0}Title}\n");
        let text = diff(&old, &new, &Options::default()).text;
        let line = text.lines().find(|l| l.ends_with("%DIFAUXCMD")).unwrap();
        assert!(line.contains("\u{a0}Title"), "{line}");
    }
}
