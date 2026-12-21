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
//!
//! The library is used by the `difftexr` program and by the web demo. Its API
//! is not stable yet: any 0.x release may change it, including the public
//! modules `graphics`, `log`, `project`, `proxy` and `synctex`, which exist
//! mainly for the program. Pin an exact version if you depend on it.

mod align;
mod commands;
mod diff;
pub mod graphics;
mod lex;
pub mod log;
mod markup;
mod math;
mod parse;
pub mod project;
pub mod proxy;
pub mod synctex;

pub use markup::{Anchor, Colour, ColourError, MathMarkup, Style};

use std::time::Duration;

use markup::Context;

/// Default [`Options::time_limit`] for [`diff`]: ten seconds.
pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(10);

/// Settings for [`diff`].
#[derive(Debug, Clone)]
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
    /// Maximum time to spend searching for minimal changes, or `None` for no
    /// limit.
    ///
    /// This budget bounds alignment searches only. Lexing, parsing, building
    /// keys, and writing the output always finish, so [`diff`] still returns
    /// valid LaTeX with coarser markup when the budget runs out. `None`
    /// removes all time limits on those searches, which can be slow on large
    /// rewrites. [`Options::default`] sets this to
    /// `Some(DEFAULT_TIME_LIMIT)`.
    pub time_limit: Option<Duration>,
    /// How images whose file changed are marked. Only
    /// [`diff_with_graphics`] marks them, because it needs to know the files.
    pub graphics_markup: GraphicsMarkup,
    /// The colour of added text, blue by default.
    pub add_colour: Colour,
    /// The colour of deleted text, red by default.
    pub del_colour: Colour,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            style: Style::default(),
            citation_markup: CitationMarkup::default(),
            math_markup: MathMarkup::default(),
            text_commands: Vec::new(),
            time_limit: Some(DEFAULT_TIME_LIMIT),
            graphics_markup: GraphicsMarkup::default(),
            add_colour: Colour::blue(),
            del_colour: Colour::red(),
        }
    }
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
    /// such as `[1][2][3]` in place of `[1,2]` and `[1,3]`, and that split copy
    /// decides citation order and counts. Other citations are shown whole.
    Keys,
    /// Citations are not marked. An added one is kept as it is and a deleted
    /// one is commented out.
    Off,
}

/// How images are marked. The names follow latexdiff's `--graphics-markup`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GraphicsMarkup {
    /// A new image, or one whose file changed, gets a blue frame. An image
    /// whose file was only renamed gets none.
    #[default]
    NewOnly,
    /// This works like `NewOnly`, and also shows a copy of the old image,
    /// crossed out, next to an image whose file changed or that takes the
    /// place of an old image under another name (see
    /// [`graphics::Graphics::old_images_dir`] and the README).
    /// Without a directory for the copies, this behaves like `NewOnly`.
    Both,
    /// Images are not marked, as before figure markup existed.
    None,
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
    to_text_commands(&commands::text_macros(preamble))
}

fn to_text_commands(macros: &[(String, usize, usize)]) -> Vec<TextCommand> {
    macros
        .iter()
        .map(|(name, args, text_arg)| TextCommand {
            name: name.clone(),
            args: *args,
            text_arg: *text_arg,
        })
        .collect()
}

/// Returns the part of `text` before `\begin{document}`, or `None` if it
/// has none.
pub fn preamble_of(text: &str) -> Option<&str> {
    let nodes = parse::parse(text);
    parse::find_document(&nodes).map(|(_, node, _)| &text[..node.span.start])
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
    /// True if `text` uses the commands that frame an image. A fragment
    /// then needs them in the preamble of the document that includes it
    /// (see [`preamble_extension`]).
    pub uses_graphics: bool,
    /// These are the copies of old images that `text` shows, which the caller
    /// must write before the output is compiled.
    pub old_images: Vec<graphics::OldImage>,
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

/// Returns the definitions of the markup commands for the style, math
/// markup and colours in `options`, as they are added to the preamble of a
/// full document. With `graphics`, they include the commands that frame an
/// image (see [`Diff::uses_graphics`]).
pub fn preamble_extension(options: &Options, graphics: bool) -> String {
    markup::preamble_extension(
        options.style,
        options.math_markup,
        options.citation_markup == CitationMarkup::Keys,
        &options.add_colour,
        &options.del_colour,
        graphics,
    )
}

/// Compares `old` with `new` and returns `new` with the changes marked up.
/// Images are compared as text only (see [`diff_with_graphics`]).
pub fn diff(old: &str, new: &str, options: &Options) -> Diff {
    diff_with_budget(
        old,
        new,
        options,
        None,
        align::Budget::new(options.time_limit),
    )
}

/// Like [`diff`], and also marks images whose file changed, with
/// [`Options::graphics_markup`]. `graphics` says which file each image of
/// `old` and `new` loads (see [`graphics::resolve`]).
pub fn diff_with_graphics(
    old: &str,
    new: &str,
    options: &Options,
    graphics: &graphics::Graphics,
) -> Diff {
    let budget = align::Budget::new(options.time_limit);
    diff_with_budget(old, new, options, Some(graphics), budget)
}

pub(crate) fn diff_with_budget(
    old: &str,
    new: &str,
    options: &Options,
    graphics: Option<&graphics::Graphics>,
    budget: align::Budget,
) -> Diff {
    let old_nodes = parse::parse(old);
    let new_nodes = parse::parse(new);
    let mut differ = diff::Differ::new(old, new, options, budget);
    if let Some(graphics) = graphics
        && options.graphics_markup != GraphicsMarkup::None
    {
        let old_images_dir = graphics
            .old_images_dir
            .as_deref()
            .and_then(graphics::usable_directory)
            .filter(|_| options.graphics_markup == GraphicsMarkup::Both);
        differ.set_marks(
            graphics::pairing::Marks::new(
                old,
                new,
                graphics,
                old_images_dir.as_ref().map(|_| budget),
            ),
            old_images_dir,
        );
    }
    let cx = Context::default();

    let Some((new_doc_index, new_doc, new_env)) = parse::find_document(&new_nodes) else {
        differ.diff_blocks(&old_nodes, &new_nodes, cx);
        let uses_graphics = differ.uses_graphics;
        let old_images = std::mem::take(&mut differ.old_images);
        let (text, anchors) = differ.out.finish();
        return Diff {
            text,
            is_fragment: true,
            anchors,
            uses_graphics,
            old_images,
        };
    };
    let new_preamble = &new[..new_doc.span.start];
    let new_preamble_nodes = &new_nodes[..new_doc_index];
    // If the old version is a fragment, compare its whole text with the new
    // document body.
    let (old_preamble, old_preamble_nodes, old_body) = match parse::find_document(&old_nodes) {
        Some((old_doc_index, old_doc, old_env)) => (
            &old[..old_doc.span.start],
            &old_nodes[..old_doc_index],
            old_env.body.as_slice(),
        ),
        None => ("", &[][..], old_nodes.as_slice()),
    };

    let old_info = commands::PreambleInfo::new(old_preamble, old_preamble_nodes);
    let new_info = commands::PreambleInfo::new(new_preamble, new_preamble_nodes);

    markup::mark_preamble(
        old_preamble,
        new_preamble,
        &mut differ.out,
        budget.for_preamble(),
    );
    differ.out.raw(&preamble_extension(options, false));
    // Whether the output frames an image is known only once the body is
    // written. The commands for it then go in before the extension's last
    // line.
    let graphics_at = differ.out.written() - markup::EXTENSION_END.len();
    differ
        .out
        .copy(&new[new_env.begin.clone()], new_env.begin.start);
    // The repeated commands go on lines of their own that latexrevise
    // removes together with the line break after them. That gives back the
    // original only if the body starts with `\n` (with `\r\n`, the line would
    // end in `%DIFAUXCMD\r` and latexrevise would not remove it).
    if new[new_env.begin.end..].starts_with('\n') {
        for line in front_matter_repeats(&old_info, &new_info, options, budget) {
            differ.out.raw("\n");
            differ.out.raw(&line);
            differ.out.raw("%DIFAUXCMD");
        }
    }
    differ.set_preamble(&old_info, &new_info);
    differ.diff_blocks(old_body, &new_env.body, cx);
    // Copy `\end{document}` and anything after it, which TeX ignores.
    let body_end = new_env.end.as_ref().map_or(new.len(), |end| end.start);
    differ.out.copy(&new[body_end..], body_end);

    let uses_graphics = differ.uses_graphics;
    let old_images = std::mem::take(&mut differ.old_images);
    let (mut text, mut anchors) = differ.out.finish();
    if uses_graphics {
        text.insert_str(graphics_at, markup::GRAPHICS);
        for anchor in &mut anchors {
            if anchor.output >= graphics_at {
                anchor.output += markup::GRAPHICS.len();
            }
        }
    }
    Diff {
        text,
        is_fragment: false,
        anchors,
        uses_graphics,
        old_images,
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
fn front_matter_repeats(
    old: &commands::PreambleInfo,
    new: &commands::PreambleInfo,
    options: &Options,
    budget: align::Budget,
) -> Vec<String> {
    let Some(class) = new.class_name() else {
        return Vec::new();
    };
    if old.class_name() != Some(class)
        || commands::FRONT_MATTER_PACKAGES
            .iter()
            .any(|p| new.packages.contains(*p))
    {
        return Vec::new();
    }
    // The name must appear once in the whole preamble, not only at the top
    // level: `{\title{..}}` or `\AtBeginDocument{\title{..}}` may set the
    // value that counts.
    let only = |info: &commands::PreambleInfo, name: &str| -> Option<std::ops::Range<usize>> {
        let uses = info
            .tokens
            .iter()
            .filter(|t| info.src[t.span.clone()].strip_prefix('\\') == Some(name))
            .count();
        let node = info.nodes.iter().find(|n| n.is_command(name))?;
        (uses == 1).then(|| node.span.clone())
    };
    let mut repeats = Vec::new();
    for name in ["title", "subtitle", "author", "date"] {
        if !commands::overwrites(class, name) {
            continue;
        }
        let (Some(o), Some(n)) = (only(old, name), only(new, name)) else {
            continue;
        };
        if old.src[o.clone()] == new.src[n.clone()] {
            continue;
        }
        let old_src = &old.src[o];
        let new_src = &new.src[n];
        let old_nodes = parse::parse(old_src);
        let new_nodes = parse::parse(new_src);
        let mut differ = diff::Differ::new(old_src, new_src, options, budget);
        differ.set_preamble(old, new);
        // The repeat is one line that latexrevise removes as a whole.
        differ.out.links_inline();
        differ.diff_blocks(&old_nodes, &new_nodes, Context::default());
        let (marked, _) = differ.out.finish();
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

    #[test]
    fn default_options_set_ten_second_time_limit_and_none_is_accepted() {
        assert_eq!(Options::default().time_limit, Some(DEFAULT_TIME_LIMIT));
        let old = document("\\documentclass{article}\n\\title{Old title}\n");
        let new = document("\\documentclass{article}\n\\title{New title}\n");
        let unlimited = Options {
            time_limit: None,
            ..Options::default()
        };
        let result = diff(&old, &new, &unlimited);
        assert!(
            result
                .text
                .contains("\\DIFadd{New }\\DIFaddend title}%DIFAUXCMD\n"),
            "{}",
            result.text
        );
        for anchor in &result.anchors {
            assert_eq!(
                result.text[anchor.output..anchor.output + anchor.len],
                new[anchor.source..anchor.source + anchor.len]
            );
        }
    }

    #[test]
    fn front_matter_repeats_share_the_document_budget() {
        let middle = (0..100)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let old = document(&format!(
            "\\documentclass{{article}}\n\\title{{a {middle} b}}\n"
        ));
        let new = document(&format!(
            "\\documentclass{{article}}\n\\title{{c {middle} d}}\n"
        ));
        let open = diff_with_budget(
            &old,
            &new,
            &Options::default(),
            None,
            align::Budget::new(None),
        );
        let open_repeat = open
            .text
            .lines()
            .find(|l| l.ends_with("%DIFAUXCMD"))
            .unwrap();
        assert!(open_repeat.contains(" w50 "), "{open_repeat}");

        // Even though Options::default() has a 10-second time_limit, passing an
        // expired budget into diff_with_budget stops similarity pairing for
        // \title, so the old \title is commented out with %DIFDELCMD and
        // front_matter_repeats omits the repeat instead of emitting a broken
        // multi-line %DIFAUXCMD block.
        let expired = diff_with_budget(
            &old,
            &new,
            &Options::default(),
            None,
            align::Budget::expired(),
        );
        assert!(
            !expired.text.contains("%DIFAUXCMD"),
            "front_matter_repeats ignored the document budget: {}",
            expired.text
        );
    }

    #[test]
    fn front_matter_repeats_keep_user_text_commands() {
        let old = document("\\documentclass{article}\n\\title{\\tag{Old} name}\n");
        let new = document("\\documentclass{article}\n\\title{\\tag{New} name}\n");
        let options = Options {
            text_commands: vec![TextCommand::new("tag")],
            ..Options::default()
        };
        let result = diff(&old, &new, &options);
        let repeat = result
            .text
            .lines()
            .find(|l| l.ends_with("%DIFAUXCMD"))
            .expect("title should be repeated");
        assert!(
            repeat.contains("\\tag{\\DIFdelbegin \\DIFdel{Old}\\DIFdelend \\DIFaddbegin \\DIFadd{New}\\DIFaddend }"),
            "{repeat}"
        );
    }

    #[test]
    fn front_matter_repeats_do_not_emit_removed_preamble_macros() {
        let old = document(
            "\\documentclass{article}\n\\newcommand{\\oldtag}{Alpha}\n\\title{\\oldtag\\ Paper}\n",
        );
        let new = document("\\documentclass{article}\n\\title{Beta Paper}\n");
        let result = diff(&old, &new, &Options::default());
        let body = result
            .text
            .split_once("\\begin{document}")
            .map(|(_, b)| b)
            .expect("full document");
        assert!(
            !body.contains("\\oldtag"),
            "removed macro leaked into document body: {body}"
        );
    }
}
