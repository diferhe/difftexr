//! Writes the output document, including the latexdiff markup commands.
//!
//! The markup follows latexdiff so that its styles and `latexrevise` work on
//! difftexr output:
//!
//! * `\DIFaddbegin ... \DIFaddend` and `\DIFdelbegin ... \DIFdelend` surround
//!   every change.
//! * `\DIFadd{...}` and `\DIFdel{...}` wrap text that is shown as added or
//!   deleted.
//! * Deleted commands that cannot be shown are commented out on lines that
//!   start with `%DIFDELCMD < ` and end with `%%%`.
//! * Inside floats, the commands get an `FL` suffix, such as `\DIFaddFL`.

use crate::lex::{self, TokenKind};

/// How changes look in the typeset document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Style {
    /// Added text is blue with a wavy underline, and deleted text is red and
    /// struck out. This is latexdiff's default style. It needs the `ulem`
    /// package.
    #[default]
    Underline,
    /// Added text is blue and sans serif, and deleted text is red and small.
    /// This uses only colour and font changes, so it works in more places.
    Cfont,
}

/// How changes inside mathematics are marked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MathMarkup {
    /// A changed equation is shown whole: the old one deleted and the new
    /// one added. This is what latexdiff's `--math-markup=whole` does.
    #[default]
    Whole,
    /// Changed terms inside an equation are marked one by one. Deleted terms
    /// are red and crossed out with `\cancel`, added terms are blue.
    /// Equations that changed a lot, or that use constructs that cannot be
    /// marked safely, are shown whole.
    Fine,
}

/// Where in the document the markup goes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    /// True inside a figure or table float.
    pub float: bool,
}

impl Context {
    /// The context for markup inside mathematics in fine mode. It uses the
    /// `FL` commands, which colour without `ulem`. `ulem` breaks commands
    /// that look ahead for their arguments, such as `\cos` from the physics
    /// package, and in fine mode `\DIFdelFL` crosses out deleted mathematics.
    pub fn math() -> Self {
        Self { float: true }
    }
}

/// A piece of the output that is a copy of the new version's source. The
/// anchors let a position in the output be traced back to the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    /// Where the piece starts in the output.
    pub output: usize,
    /// Where it starts in the new version.
    pub source: usize,
    pub len: usize,
}

/// Collects the output document.
#[derive(Debug, Default)]
pub struct Writer {
    buf: String,
    anchors: Vec<Anchor>,
    /// How much of `buf` has been checked for comments.
    checked: usize,
    /// Whether the last line of `buf`, up to `checked`, contains a comment.
    comment_on_line: bool,
    /// Whether an added region is open, between `\DIFaddbegin` and
    /// `\DIFaddend`.
    added: bool,
    /// How many `\DIFadd{` and `\DIFdel{` are open.
    wrappers: usize,
}

impl Writer {
    /// Returns the output and the anchors that trace it back to the new
    /// version.
    pub fn finish(self) -> (String, Vec<Anchor>) {
        (self.buf, self.anchors)
    }

    /// Writes text that is not part of the new version: markup, or text
    /// of the old version.
    pub fn raw(&mut self, text: &str) {
        self.buf.push_str(text);
    }

    /// Records that what is written next, until the next copy of the new
    /// version, belongs at byte `source` of the new version. Deleted text
    /// uses this to point at the place where it was removed.
    pub fn point(&mut self, source: usize) {
        self.anchors.push(Anchor {
            output: self.buf.len(),
            source,
            len: 0,
        });
    }

    /// Returns true if the output ends with the line break of a comment line
    /// that difftexr wrote, such as commented-out deleted source. Another
    /// line break right after it would form a blank line.
    pub fn ends_after_comment_line(&self) -> bool {
        self.buf.ends_with("%%%\n") || self.buf.ends_with("%DIFAUXCMD\n")
    }

    /// Returns the end of the last piece of the new version written so far.
    pub fn source_end(&self) -> usize {
        self.anchors.last().map_or(0, |a| a.source + a.len)
    }

    /// Writes text of the new version that starts at byte `source` there.
    pub fn copy(&mut self, text: &str, source: usize) {
        if !text.is_empty() {
            self.anchors.push(Anchor {
                output: self.buf.len(),
                source,
                len: text.len(),
            });
        }
        self.buf.push_str(text);
    }

    pub fn begin_added(&mut self, cx: Context) {
        self.marker("DIFaddbegin", cx);
        self.added = true;
    }

    pub fn end_added(&mut self, cx: Context) {
        self.marker("DIFaddend", cx);
        self.added = false;
    }

    /// Returns true if an added region is open.
    pub fn in_added(&self) -> bool {
        self.added
    }

    /// Returns how many bytes have been written so far.
    pub fn written(&self) -> usize {
        self.buf.len()
    }

    pub fn begin_deleted(&mut self, cx: Context) {
        self.marker("DIFdelbegin", cx);
    }

    pub fn end_deleted(&mut self, cx: Context) {
        self.marker("DIFdelend", cx);
    }

    /// Writes `\DIFadd{`. The caller writes the text and then calls
    /// [`Writer::close`].
    pub fn open_added(&mut self, cx: Context) {
        self.open("DIFadd", cx);
    }

    /// Writes `\DIFdel{`. The caller writes the text and then calls
    /// [`Writer::close`].
    pub fn open_deleted(&mut self, cx: Context) {
        self.open("DIFdel", cx);
    }

    pub fn close(&mut self) {
        self.buf.push('}');
        self.wrappers = self.wrappers.saturating_sub(1);
    }

    /// Returns true if a `\DIFadd{` or `\DIFdel{` is open.
    pub fn in_wrapper(&self) -> bool {
        self.wrappers > 0
    }

    /// Writes `command` on a line of its own that ends in `%DIFAUXCMD`.
    ///
    /// Such commands belong to neither version of the document. They are
    /// added by difftexr to keep the output valid. `latexrevise` removes every line
    /// that ends in `%DIFAUXCMD`.
    pub fn auxiliary_line(&mut self, command: &str) {
        // The command needs a line of its own. A `%` ends the current line
        // without adding a space or a blank line, both in this output and
        // after latexrevise has removed the auxiliary line.
        //
        // latexrevise also joins a restored `%DIFDELCMD` line with the line
        // after it. The `%` line keeps that line from being joined with
        // this one, which latexrevise removes.
        let line = self.buf.rsplit('\n').next().unwrap_or("");
        if !line.trim().is_empty() || self.buf.ends_with("%%%\n") {
            self.buf.push_str("%\n");
        }
        self.buf.push_str(command);
        self.buf.push_str("%DIFAUXCMD\n");
    }

    /// Writes `text` as `%DIFDELCMD < ` comment lines, so that TeX ignores
    /// it but `latexrevise` can restore it.
    pub fn comment_out(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        // Like latexdiff, the first comment line may start in the middle of
        // a line.
        self.leave_comment();
        for line in text.split_inclusive('\n') {
            // latexrevise restores everything between `%DIFDELCMD < ` and
            // the next `%%%` plus line break. Where the original line ends
            // with a line break, that break goes before the `%%%`, on a
            // line of its own, so that it is restored too. A line break
            // matters after a comment and in verbatim text.
            self.buf.push_str("%DIFDELCMD < ");
            self.buf.push_str(line);
            self.buf.push_str("%%%\n");
        }
    }

    fn marker(&mut self, name: &str, cx: Context) {
        // The space ends the command name. TeX skips it, so it does not show.
        self.write_command(name, ' ', cx);
    }

    fn open(&mut self, name: &str, cx: Context) {
        self.write_command(name, '{', cx);
        self.wrappers += 1;
    }

    fn write_command(&mut self, name: &str, suffix: char, cx: Context) {
        self.leave_comment();
        self.buf.push('\\');
        self.buf.push_str(name);
        if cx.float {
            self.buf.push_str("FL");
        }
        self.buf.push(suffix);
    }

    /// Starts a new line if the current line contains a comment, so that the
    /// next command is not commented out.
    fn leave_comment(&mut self) {
        if self.line_has_comment() {
            self.buf.push('\n');
        }
    }

    /// Returns true if the last line of the output contains a comment.
    ///
    /// Only text written since the previous call is examined, so that the
    /// total work stays proportional to the length of the output even when
    /// a line is very long.
    fn line_has_comment(&mut self) -> bool {
        let new_text = &self.buf[self.checked..];
        let start = match new_text.rfind('\n') {
            Some(i) => {
                self.comment_on_line = false;
                self.checked + i + 1
            }
            None => self.checked,
        };
        if !self.comment_on_line {
            self.comment_on_line = has_comment(&self.buf[start..]);
        }
        self.checked = self.buf.len();
        self.comment_on_line
    }
}

/// Returns true if `line` contains a `%` that starts a comment. An escaped
/// `\%` or a `%` inside `\verb` or `\url` does not count.
fn has_comment(line: &str) -> bool {
    lex::tokenize(line)
        .iter()
        .any(|token| token.kind == TokenKind::Comment)
}

/// The first and last lines of the preamble extension. `latexrevise` looks
/// for exactly these lines to remove the extension.
const EXTENSION_BEGIN: &str = "%DIF PREAMBLE EXTENSION ADDED BY LATEXDIFF\n";
pub(crate) const EXTENSION_END: &str = "%DIF END PREAMBLE EXTENSION ADDED BY LATEXDIFF\n";

/// These are the commands that frame a changed image. They are in a TeX file
/// of their own, so that `scripts/check-graphics-protocol.sh` can test them before
/// difftexr writes any markup that uses them.
pub(crate) const GRAPHICS: &str = include_str!("graphics.tex");

/// Returns the definitions of the markup commands for `style` and `math`.
/// With `graphics`, they include the commands that frame changed images
/// (see `graphics.tex`).
///
/// The commands are defined with `\providecommand` and
/// `\ProvideDocumentCommand`, so definitions that the document already has
/// take precedence. `\DIFadd` and `\DIFdel` are robust, so they also work in
/// section titles and captions.
pub fn preamble_extension(
    style: Style,
    math: MathMarkup,
    citation_keys: bool,
    graphics: bool,
) -> String {
    let (packages, add, del) = match style {
        Style::Underline => (
            // Loading ulem again with different options would be an error,
            // so it is only loaded if the document has not done so.
            "\\makeatletter\n\\@ifpackageloaded{ulem}{}{\\RequirePackage[normalem]{ulem}}\n\
             \\makeatother\n\\RequirePackage{xcolor}\n",
            "{\\color{blue}\\uwave{#1}}",
            "{\\color{red}\\sout{#1}}",
        ),
        Style::Cfont => (
            "\\RequirePackage{xcolor}\n",
            "{\\color{blue}\\ifmmode\\else\\sffamily\\fi #1}",
            "{\\color{red}\\ifmmode\\else\\scriptsize\\fi #1}",
        ),
    };
    let mut text = String::from(EXTENSION_BEGIN);
    text.push_str(match style {
        Style::Underline => "%DIF UNDERLINE PREAMBLE (difftexr)\n",
        Style::Cfont => "%DIF CFONT PREAMBLE (difftexr)\n",
    });
    text.push_str(packages);
    if math == MathMarkup::Fine {
        text.push_str("\\RequirePackage{cancel}\n");
    }
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFadd{{+m}}{{{add}}}\n"
    ));
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFdel{{+m}}{{{del}}}\n"
    ));
    for name in [
        "DIFaddbegin",
        "DIFaddend",
        "DIFdelbegin",
        "DIFdelend",
        "DIFmodbegin",
        "DIFmodend",
        "DIFaddbeginFL",
        "DIFaddendFL",
        "DIFdelbeginFL",
        "DIFdelendFL",
    ] {
        text.push_str(&format!("\\providecommand\\{name}{{}}\n"));
    }
    text.push_str(match (style, math) {
        // In floats and around citations, changes are shown by colour only:
        // `ulem` cannot process the contents of floats or citation commands.
        (Style::Underline, MathMarkup::Whole) => concat!(
            "\\ProvideDocumentCommand\\DIFaddFL{+m}{{\\color{blue}#1}}\n",
            "\\ProvideDocumentCommand\\DIFdelFL{+m}{{\\color{red}#1}}\n",
        ),
        (Style::Cfont, MathMarkup::Whole) => concat!(
            "\\ProvideDocumentCommand\\DIFaddFL{+m}{\\DIFadd{#1}}\n",
            "\\ProvideDocumentCommand\\DIFdelFL{+m}{\\DIFdel{#1}}\n",
        ),
        // In fine mode, deleted mathematics is also crossed out. Added
        // mathematics is coloured inside `\begingroup` and `\endgroup`,
        // which unlike braces do not make it one symbol, so that TeX keeps
        // the spacing around an added relation such as `=`.
        (Style::Underline, MathMarkup::Fine) => concat!(
            "\\ProvideDocumentCommand\\DIFaddFL{+m}\
             {\\ifmmode\\begingroup\\color{blue}#1\\endgroup\\else{\\color{blue}#1}\\fi}\n",
            "\\ProvideDocumentCommand\\DIFdelFL{+m}\
             {{\\color{red}\\ifmmode\\cancel{#1}\\else #1\\fi}}\n",
        ),
        (Style::Cfont, MathMarkup::Fine) => concat!(
            "\\ProvideDocumentCommand\\DIFaddFL{+m}\
             {\\ifmmode\\begingroup\\color{blue}#1\\endgroup\\else\\DIFadd{#1}\\fi}\n",
            "\\ProvideDocumentCommand\\DIFdelFL{+m}\
             {\\ifmmode{\\color{red}\\cancel{#1}}\\else\\DIFdel{#1}\\fi}\n",
        ),
    });
    // Per-key citation markup: \DIFcitekeys typesets the citation split by
    // key (its first argument) and drops the real new citation (its second),
    // which is only there for latexrevise. In bookmarks it gives the new
    // citation.
    if citation_keys {
        text.push_str("\\ProvideDocumentCommand\\DIFcitekeys{+m+m}{#1}\n");
    }
    // With hyperref, section titles also go into the PDF bookmarks, which
    // can only hold plain text. There the markup shows the new text only.
    text.push_str(concat!(
        "\\makeatletter\n",
        "\\AtBeginDocument{\\@ifpackageloaded{hyperref}{\\pdfstringdefDisableCommands{%\n",
    ));
    if citation_keys {
        text.push_str("  \\let\\DIFcitekeys\\@secondoftwo\n");
    }
    text.push_str(concat!(
        "  \\let\\DIFadd\\@firstofone\\let\\DIFaddFL\\@firstofone\n",
        "  \\let\\DIFdel\\@gobble\\let\\DIFdelFL\\@gobble\n",
        "  \\let\\DIFaddbegin\\@empty\\let\\DIFaddend\\@empty\n",
        "  \\let\\DIFdelbegin\\@empty\\let\\DIFdelend\\@empty\n",
        "  \\let\\DIFaddbeginFL\\@empty\\let\\DIFaddendFL\\@empty\n",
        "  \\let\\DIFdelbeginFL\\@empty\\let\\DIFdelendFL\\@empty}}{}}\n",
        "\\makeatother\n",
    ));
    if graphics {
        text.push_str(GRAPHICS);
    }
    text.push_str(EXTENSION_END);
    text
}

/// Writes the new preamble with the lines that differ from the old one
/// marked the way latexdiff marks them. A new line gets ` %DIF > ` at its
/// end. An old line is kept as a comment that starts with `%DIF < `.
pub fn mark_preamble(old: &str, new: &str, out: &mut Writer, budget: crate::align::Budget) {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let old_keys: Vec<&str> = old_lines.iter().map(|l| l.trim_end()).collect();
    let new_keys: Vec<&str> = new_lines.iter().map(|l| l.trim_end()).collect();
    // Where each new line starts in `new`.
    let mut new_starts = Vec::with_capacity(new_lines.len());
    let mut offset = 0;
    for line in &new_lines {
        new_starts.push(offset);
        offset += line.len();
    }

    let ops = crate::align::diff_slices(similar::Algorithm::Myers, &old_keys, &new_keys, budget);
    for op in ops {
        if op.tag() != similar::DiffTag::Equal {
            for line in &old_lines[op.old_range()] {
                out.raw("%DIF < ");
                out.raw(line.trim_end_matches(['\r', '\n']));
                out.raw("\n");
            }
        }
        for i in op.new_range() {
            let line = new_lines[i];
            if op.tag() == similar::DiffTag::Equal || line.trim().is_empty() {
                out.copy(line, new_starts[i]);
            } else {
                out.copy(line.trim_end_matches(['\r', '\n']), new_starts[i]);
                out.raw(" %DIF > \n");
            }
        }
    }
    if !new.is_empty() && !new.ends_with('\n') {
        out.raw("\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_out_each_line() {
        let mut writer = Writer::default();
        writer.raw("text");
        writer.comment_out("\\foo{a\nb}");
        assert_eq!(
            writer.finish().0,
            "text%DIFDELCMD < \\foo{a\n%%%\n%DIFDELCMD < b}%%%\n"
        );
    }

    #[test]
    fn markers_do_not_end_up_in_a_comment() {
        let mut writer = Writer::default();
        writer.raw("a % note");
        writer.begin_added(Context::default());
        assert_eq!(writer.finish().0, "a % note\n\\DIFaddbegin ");
    }

    #[test]
    fn escaped_percent_is_not_a_comment() {
        assert!(!has_comment("50\\% of"));
        assert!(has_comment("50\\\\% of"));
    }

    #[test]
    fn marks_changed_preamble_lines() {
        let mut writer = Writer::default();
        mark_preamble(
            "\\usepackage{a}\n\\usepackage{b}\n",
            "\\usepackage{a}\n\\usepackage{c}\n",
            &mut writer,
            crate::align::Budget::new(None),
        );
        let (marked, _) = writer.finish();
        assert_eq!(
            marked,
            "\\usepackage{a}\n%DIF < \\usepackage{b}\n\\usepackage{c} %DIF > \n"
        );
    }

    #[test]
    fn mark_preamble_honours_expired_budget_and_keeps_valid_lines() {
        let middle = (0..100)
            .map(|i| format!("\\newcommand{{\\m{i}}}{{{i}}}\n"))
            .collect::<String>();
        let old = format!("\\usepackage{{old}}\n{middle}\\title{{Old}}\n");
        let new = format!("\\usepackage{{new}}\n{middle}\\title{{New}}\n");

        let mut open = Writer::default();
        mark_preamble(&old, &new, &mut open, crate::align::Budget::new(None));
        let (searched, _) = open.finish();
        assert!(searched.contains("\n\\newcommand{\\m50}{50}\n"));

        let mut expired = Writer::default();
        mark_preamble(&old, &new, &mut expired, crate::align::Budget::expired());
        let (given_up, anchors) = expired.finish();
        assert!(given_up.contains("%DIF < \\newcommand{\\m50}{50}\n"));
        assert!(given_up.contains("\\newcommand{\\m50}{50} %DIF > \n"));

        // Stripping deleted comment lines and added markers recovers `new`.
        let restored: String = given_up
            .lines()
            .filter(|line| !line.starts_with("%DIF < "))
            .map(|line| format!("{}\n", line.strip_suffix(" %DIF > ").unwrap_or(line)))
            .collect();
        assert_eq!(restored, new);
        for anchor in anchors {
            assert_eq!(
                given_up[anchor.output..anchor.output + anchor.len],
                new[anchor.source..anchor.source + anchor.len]
            );
        }
    }

    #[test]
    fn graphics_commands_are_added_only_when_asked_for() {
        for style in [Style::Underline, Style::Cfont] {
            let without = preamble_extension(style, MathMarkup::Whole, false, false);
            let with = preamble_extension(style, MathMarkup::Whole, false, true);
            assert!(!without.contains("DIFgraphics"));
            assert!(with.contains("\\newcommand\\DIFgraphicsnext"));
            // The commands come last, inside the lines that mark the extension.
            assert_eq!(
                with,
                without.replace(EXTENSION_END, &format!("{GRAPHICS}{EXTENSION_END}"))
            );
        }
    }
}
