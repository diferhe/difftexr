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
    /// struck out, unless other colours are chosen. This is latexdiff's
    /// default style. It needs the `ulem` package.
    #[default]
    Underline,
    /// Added text is blue and sans serif, and deleted text is red and small,
    /// unless other colours are chosen. This uses only colour and font
    /// changes, so it works in more places.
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
    /// are crossed out with `\cancel`, and changed terms are coloured like
    /// other changes. Equations that changed a lot, or that use constructs that
    /// cannot be marked safely, are shown whole.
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
    /// The commands that the document defines, which may make links (see
    /// [`Writer::open_added`]).
    document_commands: std::collections::HashSet<String>,
    /// True if `\DIFlinksnext` goes right before the markup command, on
    /// the same line. This is for output that latexrevise removes as a
    /// whole line anyway, such as a repeated title.
    links_inline: bool,
}

impl Writer {
    /// Returns the output and the anchors that trace it back to the new
    /// version.
    pub fn finish(self) -> (String, Vec<Anchor>) {
        (self.buf, self.anchors)
    }

    /// Adds commands that the document defines in either version.
    pub fn add_document_commands(&mut self, names: impl IntoIterator<Item = String>) {
        self.document_commands.extend(names);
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

    /// Writes `\DIFadd{` for the added text `text`. The caller writes the
    /// text and then calls [`Writer::close`].
    pub fn open_added(&mut self, cx: Context, text: &str) {
        self.links_next(text);
        self.open("DIFadd", cx);
    }

    /// Writes `\DIFdel{` for the deleted text `text`. The caller writes the
    /// text and then calls [`Writer::close`].
    pub fn open_deleted(&mut self, cx: Context, text: &str) {
        self.links_next(text);
        self.open("DIFdel", cx);
    }

    /// Writes `\DIFlinksnext` on an auxiliary line if `text` may have links.
    /// The markup command after it then gives the links the colour of the
    /// markup. Markup commands without it skip that step, which takes time.
    fn links_next(&mut self, text: &str) {
        if crate::commands::may_have_links(text, &self.document_commands) {
            if self.links_inline {
                self.buf.push_str(LINKS_NEXT);
            } else {
                self.auxiliary_line(LINKS_NEXT);
            }
        }
    }

    /// Writes `\DIFlinksnext` on the line of the markup command from now on
    /// (see [`Writer::links_next`]).
    pub fn links_inline(&mut self) {
        self.links_inline = true;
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
///
/// Like all TeX code that difftexr writes into its output, these commands
/// are covered by the exception in `LICENSE-EXCEPTION`, so the GPL places no
/// conditions on the documents that contain them.
pub(crate) const GRAPHICS: &str = include_str!("graphics.tex");

/// The comment that tells a reader of the output where the terms of the code
/// in the preamble extension are given.
const LICENCE_NOTE: &str = "% This code comes from difftexr and may be used under any terms. See\n\
% LICENSE-EXCEPTION in https://github.com/diferhe/difftexr for details.\n";

/// The command that comes before a markup command whose text may have links
/// (see [`Writer::open_added`]).
pub(crate) const LINKS_NEXT: &str = "\\DIFlinksnext";

/// A colour of the markup.
///
/// A colour is either an xcolor colour expression, such as `blue` or
/// `red!70!black`, or an HTML colour, given as `HTML:1f77b4`. Only values
/// that cannot change the meaning of the TeX code around them are accepted.
/// The preamble extension defines each colour once, under a name, and the
/// markup uses only that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Colour(ColourValue);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ColourValue {
    /// A colour expression that xcolor understands.
    Expression(String),
    /// Six hexadecimal digits.
    Html(String),
}

/// The error for a value that [`Colour::parse`] does not accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColourError;

impl std::fmt::Display for ColourError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "expected a colour name such as blue, possibly mixed with other colours \
             by percentages as in red!70!black, or an HTML colour such as HTML:1f77b4",
        )
    }
}

impl std::error::Error for ColourError {}

impl Colour {
    /// Returns blue, the default colour of added text.
    pub fn blue() -> Self {
        Self(ColourValue::Expression("blue".to_owned()))
    }

    /// Returns red, the default colour of deleted text.
    pub fn red() -> Self {
        Self(ColourValue::Expression("red".to_owned()))
    }

    /// Reads a colour such as `blue`, `red!70!black` or `HTML:1f77b4`.
    pub fn parse(text: &str) -> Result<Self, ColourError> {
        if let Some(hex) = text.strip_prefix("HTML:") {
            if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(Self(ColourValue::Html(hex.to_owned())));
            }
            return Err(ColourError);
        }
        if is_colour_expression(text) {
            Ok(Self(ColourValue::Expression(text.to_owned())))
        } else {
            Err(ColourError)
        }
    }

    /// Returns the line that defines the colour `name` as this colour, such
    /// as `\colorlet{DIF@addcolor}{blue}` or
    /// `\definecolor{DIF@addcolor}{HTML}{1f77b4}`.
    ///
    /// xcolor reads the expression once, in the preamble. A `.` in it
    /// therefore stands for the colour that is current there, usually black,
    /// and not for the colour of the text around each change.
    fn definition(&self, name: &str) -> String {
        match &self.0 {
            ColourValue::Expression(expression) => {
                format!("\\colorlet{{{name}}}{{{expression}}}\n")
            }
            ColourValue::Html(hex) => format!("\\definecolor{{{name}}}{{HTML}}{{{hex}}}\n"),
        }
    }
}

/// Returns true if `text` is a colour name, possibly mixed with other colours
/// by percentages, as in `red`, `blue!30` or `red!70!black`.
///
/// This is a part of xcolor's syntax. A name is made of ASCII letters and
/// digits, `.` and `-`, and does not start with `-`, which xcolor would read
/// as the complement. A percentage is made of ASCII digits, possibly with a
/// decimal point that has digits on both sides, and is at most 100.
fn is_colour_expression(text: &str) -> bool {
    let is_name = |part: &str| {
        part.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    };
    let is_percentage = |part: &str| {
        let (whole, fraction) = part.split_once('.').unwrap_or((part, "0"));
        !whole.is_empty()
            && !fraction.is_empty()
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
            && match whole.trim_start_matches('0') {
                "100" => fraction.bytes().all(|b| b == b'0'),
                whole => whole.len() < 3,
            }
    };
    // The parts alternate between names and percentages, and start with a
    // name. A percentage at the end mixes the colour with white.
    text.split('!').enumerate().all(|(i, part)| {
        if i % 2 == 0 {
            is_name(part)
        } else {
            is_percentage(part)
        }
    })
}

impl std::str::FromStr for Colour {
    type Err = ColourError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

/// Returns the definitions of the markup commands for `style` and `math`,
/// with added text in the colour `add` and deleted text in the colour `del`.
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
    add: &Colour,
    del: &Colour,
    graphics: bool,
) -> String {
    let colours = add.definition("DIF@addcolor") + &del.definition("DIF@delcolor");
    // `\color` ends with `\ignorespaces`, which would drop a space at the
    // start of the marked text, as in `\DIFaddFL{ with}`. The `\relax` stops
    // it and does nothing else, also in mathematics.
    let (add, del) = (
        "\\DIFlinkcolor{DIF@addcolor}\\color{DIF@addcolor}\\relax ",
        "\\DIFlinkcolor{DIF@delcolor}\\color{DIF@delcolor}\\relax ",
    );
    let packages = match style {
        // Loading ulem again with different options would be an error, so
        // it is only loaded if the document has not done so.
        Style::Underline => {
            "\\makeatletter\n\\@ifpackageloaded{ulem}{}{\\RequirePackage[normalem]{ulem}}\n\
             \\makeatother\n\\RequirePackage{xcolor}\n"
        }
        Style::Cfont => "\\RequirePackage{xcolor}\n",
    };
    let (add_text, del_text) = match style {
        Style::Underline => (
            format!("{{{add}\\uwave{{#1}}}}"),
            format!("{{{del}\\sout{{#1}}}}"),
        ),
        Style::Cfont => (
            format!("{{{add}\\ifmmode\\else\\sffamily\\fi #1}}"),
            format!("{{{del}\\ifmmode\\else\\scriptsize\\fi #1}}"),
        ),
    };
    let mut text = String::from(EXTENSION_BEGIN);
    text.push_str(match style {
        Style::Underline => "%DIF UNDERLINE PREAMBLE (difftexr)\n",
        Style::Cfont => "%DIF CFONT PREAMBLE (difftexr)\n",
    });
    text.push_str(LICENCE_NOTE);
    text.push_str(packages);
    text.push_str(&colours);
    if math == MathMarkup::Fine {
        text.push_str("\\RequirePackage{cancel}\n");
    }
    // With `\usepackage[colorlinks]{hyperref}`, a link sets its own colour,
    // so a changed `\ref` or `\cite` would be shown in the link colour and
    // not in the colour of the markup. Each markup command therefore sets
    // all link colours to its own colour. The colour keys of hyperref set
    // local values, so the setting ends with the group of the markup
    // command. Without hyperref, `\hypersetup` is undefined and
    // `\DIFlinkcolor` does nothing. TeX reads one `allcolors` key about twice
    // as fast as a separate key for each kind of link.
    //
    // The generic driver of hyperref, which `\DocumentMetadata` selects,
    // leaves `citecolor` out of `allcolors`. There, citations have the
    // colour of other links unless the document sets `citecolor`, which
    // defines the colour `hyp/color/cite`. Only then is `citecolor` set here
    // as well: the first use of the key also changes how all later citations
    // are coloured, and that change would last beyond the group.
    //
    // Setting the link colours takes time at every change, so it is skipped
    // where hyperref does not colour links: if it is not loaded, or loaded
    // without `colorlinks` or `ocgcolorlinks`. Classic hyperref decides this
    // for the whole document, so it is checked once, at `\begin{document}`.
    // hyperref's own code for `\begin{document}` runs before this, because
    // code from the preamble runs last. The generic driver keeps a flag for
    // each kind of link, which `\hypersetup` can change anywhere in the
    // document, so these flags are read at every change. Reading them takes
    // far less time than setting the colours. The flags are read inside the
    // arguments of `\@ifundefined`. Without hyperref, `\ifHy@colorlinks` is
    // undefined, and TeX would not count it as a conditional while it skips
    // the false branch of another one, so its `\fi` would end the wrong one.
    //
    // Most changes have no links. difftexr writes `\DIFlinksnext` before a
    // markup command whose text may have links (see `Writer::open_added`),
    // and only then does `\DIFlinkcolor` in that command set the colours.
    // `\DIFlinksnext` sets a flag that `\DIFlinkcolor` clears. The flag is
    // global, because `\DIFlinksnext` stands outside the group of the
    // markup command.
    text.push_str(concat!(
        "\\makeatletter\n",
        "\\@ifundefined{ifDIF@linksnext}{\\newif\\ifDIF@linksnext}{}\n",
        "\\ProvideDocumentCommand\\DIFlinksnext{}{\\global\\DIF@linksnexttrue}\n",
        "\\providecommand\\DIFlinkcolor[1]{\\ifDIF@linksnext\\global\\DIF@linksnextfalse\\DIF@linkcolor{#1}\\fi}\n",
        "\\let\\DIF@linkcolor\\@gobble\n",
        "\\def\\DIF@linkcolor@set#1{\\hypersetup{allcolors=#1}\\ifcsname color_if_exist:nT\\endcsname\n",
        "  \\csname color_if_exist:nT\\endcsname{hyp/color/cite}{\\hypersetup{citecolor=#1}}\\fi}\n",
        "\\def\\DIF@linkcolor@flag#1{\\@ifundefined{#1}{}{\\csname #1\\endcsname\\@tempswatrue\\fi}}\n",
        "\\def\\DIF@linkcolor@bool#1{\\@ifundefined{#1}{}{\\ifnum\\csname #1\\endcsname=1 \\@tempswatrue\\fi}}\n",
        "\\def\\DIF@linkcolor@generic#1{\\@tempswafalse\n",
        "  \\@for\\DIF@type:=url,link,file,menu,run\\do{%\n",
        "    \\DIF@linkcolor@bool{l_hyp_annot_color\\DIF@type _bool}%\n",
        "    \\DIF@linkcolor@bool{l_hyp_annot_ocgcolor\\DIF@type _bool}}%\n",
        "  \\if@tempswa\\DIF@linkcolor@set{#1}\\fi}\n",
        "\\AtBeginDocument{\\ifdefined\\hypersetup\n",
        "  \\@ifundefined{l_hyp_annot_colorlink_bool}{\\@tempswafalse\n",
        "    \\DIF@linkcolor@flag{ifHy@colorlinks}\\DIF@linkcolor@flag{ifHy@ocgcolorlinks}%\n",
        "    \\if@tempswa\\let\\DIF@linkcolor\\DIF@linkcolor@set\\fi}{%\n",
        "    \\let\\DIF@linkcolor\\DIF@linkcolor@generic}\\fi}\n",
        "\\makeatother\n",
    ));
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFadd{{+m}}{{{add_text}}}\n"
    ));
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFdel{{+m}}{{{del_text}}}\n"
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
    let (add_float, del_float) = match (style, math) {
        // In floats and around citations, changes are shown by colour only:
        // `ulem` cannot process the contents of floats or citation commands.
        (Style::Underline, MathMarkup::Whole) => (format!("{{{add}#1}}"), format!("{{{del}#1}}")),
        (Style::Cfont, MathMarkup::Whole) => ("\\DIFadd{#1}".to_owned(), "\\DIFdel{#1}".to_owned()),
        // In fine mode, deleted mathematics is also crossed out. Added
        // mathematics is coloured inside `\begingroup` and `\endgroup`,
        // which unlike braces do not make it one symbol, so that TeX keeps
        // the spacing around an added relation such as `=`.
        (Style::Underline, MathMarkup::Fine) => (
            format!("\\ifmmode\\begingroup{add}#1\\endgroup\\else{{{add}#1}}\\fi"),
            format!("{{{del}\\ifmmode\\cancel{{#1}}\\else #1\\fi}}"),
        ),
        (Style::Cfont, MathMarkup::Fine) => (
            format!("\\ifmmode\\begingroup{add}#1\\endgroup\\else\\DIFadd{{#1}}\\fi"),
            format!("\\ifmmode{{{del}\\cancel{{#1}}}}\\else\\DIFdel{{#1}}\\fi"),
        ),
    };
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFaddFL{{+m}}{{{add_float}}}\n"
    ));
    text.push_str(&format!(
        "\\ProvideDocumentCommand\\DIFdelFL{{+m}}{{{del_float}}}\n"
    ));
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
        "  \\let\\DIFlinksnext\\@empty\n",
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
    fn marks_only_markup_that_may_have_links() {
        let mut writer = Writer::default();
        writer.raw("see ");
        writer.open_added(Context::default(), "new words");
        writer.raw("new words");
        writer.close();
        writer.raw(" and ");
        writer.open_deleted(Context::default(), "\\ref{a}");
        writer.raw("\\ref{a}");
        writer.close();
        assert_eq!(
            writer.finish().0,
            "see \\DIFadd{new words} and %\n\\DIFlinksnext%DIFAUXCMD\n\\DIFdel{\\ref{a}}"
        );
    }

    #[test]
    fn escaped_percent_is_not_a_comment() {
        assert!(!has_comment("50\\% of"));
        assert!(has_comment("50\\\\% of"));
    }

    #[test]
    fn accepts_only_well_formed_colours() {
        for good in [
            "blue",
            "red!70!black",
            "blue!30",
            "my-blue!12.5!.",
            "red!100.0!black!007",
            "HTML:1f77b4",
            "HTML:ABCDEF",
        ] {
            assert!(Colour::parse(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "red}",
            "red{",
            "red,blue",
            "red=1",
            "a b",
            "\\red",
            "#1f77b4",
            "red%",
            "HTML:1f77b",
            "HTML:1f77b4a",
            "HTML:1f77bg",
            "HTML:",
            "html:1f77b4",
            "-red!50",
            "-",
            "!!",
            "!red",
            "red!",
            "red!oops!black",
            "red!101",
            "red!70!",
            "red!7.!black",
            "red!100.000000000000001",
            "red!.5",
            "red!+5",
            "red!1e2",
            "red!!black",
        ] {
            assert_eq!(Colour::parse(bad), Err(ColourError), "{bad}");
        }
    }

    #[test]
    fn uses_the_colours_for_text_and_links() {
        let add = Colour::parse("HTML:1f77b4").unwrap();
        let del = Colour::parse("red!70!black").unwrap();
        for style in [Style::Underline, Style::Cfont] {
            for math in [MathMarkup::Whole, MathMarkup::Fine] {
                let text = preamble_extension(style, math, false, &add, &del, false);
                assert!(
                    !text.contains("{blue}") && !text.contains("{red}"),
                    "{text}"
                );
                assert!(
                    text.contains("\\definecolor{DIF@addcolor}{HTML}{1f77b4}\n")
                        && text.contains("\\colorlet{DIF@delcolor}{red!70!black}\n"),
                    "{text}"
                );
                assert!(
                    text.contains("\\DIFlinkcolor{DIF@addcolor}\\color{DIF@addcolor}")
                        && text.contains("\\DIFlinkcolor{DIF@delcolor}\\color{DIF@delcolor}"),
                    "{text}"
                );
            }
        }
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
            let without = preamble_extension(
                style,
                MathMarkup::Whole,
                false,
                &Colour::blue(),
                &Colour::red(),
                false,
            );
            let with = preamble_extension(
                style,
                MathMarkup::Whole,
                false,
                &Colour::blue(),
                &Colour::red(),
                true,
            );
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
