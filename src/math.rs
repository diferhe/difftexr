//! Fine markup inside mathematics (see [`crate::MathMarkup::Fine`]).
//!
//! [`analyse`] compares two versions of the body of an equation and returns
//! the steps that write the new body with the changed terms marked. It works
//! on the lexer's tokens, not on the parser's nodes, because mathematics
//! needs its own rules: a word such as `mc` is two symbols, a script such as
//! `^2` belongs to the symbol before it, and `\left[` is a delimiter, not an
//! optional argument.
//!
//! The rules are deliberately conservative. A term is only ever wrapped in
//! markup if the result is valid TeX and `latexrevise` gives back the
//! original term. Wherever that cannot be guaranteed, [`analyse`] returns
//! `None`, and the caller shows the equation whole, as difftexr does without
//! fine markup.

use std::ops::Range;

use similar::{Algorithm, DiffTag};

use crate::lex::{self, TokenKind};

/// Equations whose similarity is below this are shown whole. Term-by-term
/// markup of an equation that changed this much is harder to read than the
/// old and the new equation one after the other.
pub const THRESHOLD: f64 = 0.5;

/// One step of writing the marked-up body of an equation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Source of the new version that both versions have.
    Copy(Range<usize>),
    /// Old source, shown as deleted.
    Delete(Range<usize>),
    /// Old source that is commented out instead of shown, such as a
    /// deleted `\label`.
    DeleteHidden(Range<usize>),
    /// An old `&` or `\\`. The original is commented out, and `live` is
    /// typeset on an auxiliary line in its place, so that a deleted row
    /// still has its cells and its line break.
    DeleteSeparator { old: Range<usize>, live: String },
    /// A command on an auxiliary line inside a deleted row, such as
    /// `\nonumber`, which keeps the row from taking an equation number.
    DeleteAux(&'static str),
    /// New source, shown as added.
    Add(Range<usize>),
    /// New source in an added region but outside `\DIFadd`, such as an
    /// added `\label` or `&`.
    AddRaw(Range<usize>),
}

impl Op {
    pub fn is_deletion(&self) -> bool {
        matches!(
            self,
            Op::Delete(_) | Op::DeleteHidden(_) | Op::DeleteSeparator { .. } | Op::DeleteAux(_)
        )
    }

    /// Where the source of the new version that this step writes starts.
    pub fn new_start(&self) -> Option<usize> {
        match self {
            Op::Copy(range) | Op::Add(range) | Op::AddRaw(range) => Some(range.start),
            _ => None,
        }
    }
}

/// The result of [`analyse`].
#[derive(Debug, Clone)]
pub struct Analysis {
    pub ops: Vec<Op>,
    /// How much of the two versions is unchanged, from 0 to 1, measured on
    /// their symbols.
    pub similarity: f64,
}

/// Compares the old body `old[old_body]` with the new body `new[new_body]`.
/// `env` is the display environment that holds the equation, such as
/// `align*`, or `None` for `$...$`, `\(...\)`, `\[...\]` and `$$...$$`.
///
/// Returns `None` if the equation contains something that cannot be marked
/// safely, or if rows were added or deleted in an environment where that is
/// not supported.
pub fn analyse(
    old: &str,
    old_body: Range<usize>,
    new: &str,
    new_body: Range<usize>,
    env: Option<&str>,
) -> Option<Analysis> {
    let (numbered, row_edits) = env.map_or((false, false), display_rows);
    let old_tokens = math_tokens(old, old_body.clone());
    let new_tokens = math_tokens(new, new_body.clone());
    let old_rows = Parser::new(old, &old_tokens, old_body.end)
        .rows(0, old_tokens.len())
        .ok()?;
    let new_rows = Parser::new(new, &new_tokens, new_body.end)
        .rows(0, new_tokens.len())
        .ok()?;

    let mut analyser = Analyser {
        old,
        new,
        ops: Vec::new(),
        pending: Vec::new(),
        cursor: new_body.start,
        changed: 0,
    };
    analyser
        .diff_rows(&old_rows, &new_rows, numbered, row_edits)
        .ok()?;
    analyser.flush();
    analyser.copy_to(new_body.end);
    absorb_line_breaks(&mut analyser.ops, new);

    let total = weight(&old[old_body]) + weight(&new[new_body]);
    let similarity = if total == 0 {
        1.0
    } else {
        1.0 - analyser.changed as f64 / total as f64
    };
    Some(Analysis {
        ops: analyser.ops,
        similarity,
    })
}

/// Moves a line break before an added region into the region, if another
/// line break follows the region. Declining the addition then removes one of
/// the two line breaks. Left together, they would form a blank line, which
/// is an error inside mathematics.
fn absorb_line_breaks(ops: &mut [Op], new: &str) {
    let is_addition = |op: &Op| matches!(op, Op::Add(_) | Op::AddRaw(_));
    for i in 0..ops.len() {
        let Op::Copy(before) = &ops[i] else {
            continue;
        };
        let text = &new[before.clone()];
        if !text.trim().is_empty() || !text.contains('\n') {
            continue;
        }
        if !ops.get(i + 1).is_some_and(is_addition) {
            continue;
        }
        let end = (i + 1..ops.len())
            .find(|&k| !is_addition(&ops[k]))
            .unwrap_or(ops.len());
        let break_after = match ops.get(end) {
            Some(Op::Copy(after)) => {
                let text = &new[after.clone()];
                text[..text.len() - text.trim_start().len()].contains('\n')
            }
            _ => false,
        };
        if break_after {
            ops[i] = Op::AddRaw(before.clone());
        }
    }
}

/// Returns, for a display environment, whether its rows are numbered and
/// whether rows may be added or deleted. Rows may only be added or deleted
/// where each row is a line of its own with its own number, or none.
fn display_rows(name: &str) -> (bool, bool) {
    let base = name.strip_suffix('*').unwrap_or(name);
    let rows_of_their_own = matches!(
        base,
        "align" | "gather" | "alignat" | "flalign" | "xalignat" | "eqnarray"
    );
    let numbered = !name.ends_with('*') && (rows_of_their_own || base == "equation");
    (numbered, rows_of_their_own)
}

// --- Terms ---------------------------------------------------------------------

/// A token of mathematics. Words are split into single letters and runs of
/// digits, because in mathematics each letter is a symbol of its own.
#[derive(Debug, Clone)]
struct Tok {
    kind: TokenKind,
    span: Range<usize>,
}

fn math_tokens(src: &str, range: Range<usize>) -> Vec<Tok> {
    let mut tokens = Vec::new();
    for token in lex::tokenize(&src[range.clone()]) {
        let span = token.span.start + range.start..token.span.end + range.start;
        if token.kind != TokenKind::Word {
            tokens.push(Tok {
                kind: token.kind,
                span,
            });
            continue;
        }
        let word = &src[span.clone()];
        let mut start = 0;
        let mut chars = word.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let digits =
                c.is_ascii_digit() && chars.peek().is_some_and(|(_, next)| next.is_ascii_digit());
            if digits {
                continue;
            }
            let end = i + c.len_utf8();
            tokens.push(Tok {
                kind: TokenKind::Word,
                span: span.start + start..span.start + end,
            });
            start = end;
        }
    }
    tokens
}

/// A piece of a sequence of mathematics.
#[derive(Debug, Clone)]
enum Piece {
    Space(Range<usize>),
    /// A comment, or a command such as `\label` that never goes inside
    /// markup.
    Control(Range<usize>),
    /// A structural command such as `\middle|` or `\hline`. It is never
    /// marked, so a change to it cannot be shown.
    Fence(Range<usize>),
    Term(Term),
}

impl Piece {
    fn span(&self) -> Range<usize> {
        match self {
            Piece::Space(span) | Piece::Control(span) | Piece::Fence(span) => span.clone(),
            Piece::Term(term) => term.span.clone(),
        }
    }
}

/// A symbol or construct together with its scripts and primes. Wrapping a
/// term in `\DIFaddFL{...}` or `\DIFdelFL{...}` gives valid TeX.
#[derive(Debug, Clone)]
struct Term {
    span: Range<usize>,
    base: Base,
    attachments: Vec<Attachment>,
}

#[derive(Debug, Clone)]
enum Base {
    /// Compared as a whole.
    Atomic(Range<usize>),
    /// `{...}`
    Group {
        open: Range<usize>,
        inner: Vec<Piece>,
        close: Range<usize>,
    },
    /// A command such as `\frac` whose arguments are known.
    Command {
        head: Range<usize>,
        args: Vec<CommandArg>,
        end: usize,
    },
    /// `\left( ... \right)`
    LeftRight {
        left: Range<usize>,
        inner: Vec<Piece>,
        right: Range<usize>,
    },
    /// An environment inside the equation, such as `cases`.
    Env {
        begin: Range<usize>,
        rows: Vec<Row>,
        row_edits: bool,
        end: Range<usize>,
    },
}

#[derive(Debug, Clone)]
struct CommandArg {
    span: Range<usize>,
    open: Range<usize>,
    close: Range<usize>,
    /// The contents, if the argument is mathematics that can be compared
    /// from the inside. Other arguments are compared as a whole.
    inner: Option<Vec<Piece>>,
}

/// A script, a prime, or `\limits` after a term.
#[derive(Debug, Clone)]
struct Attachment {
    span: Range<usize>,
    marker: Range<usize>,
    operand: Operand,
}

#[derive(Debug, Clone)]
enum Operand {
    None,
    Braced {
        open: Range<usize>,
        inner: Vec<Piece>,
        close: Range<usize>,
    },
    Plain(Range<usize>),
}

/// A row of an alignment, or the whole body of a one-line equation.
#[derive(Debug, Clone)]
struct Row {
    cells: Vec<Vec<Piece>>,
    /// The `&` between the cells.
    tabs: Vec<Range<usize>>,
    /// The `\\` that ends the row, with its `*` and `[...]`, if any.
    sep: Option<Range<usize>>,
    /// The row without its `\\`.
    content: Range<usize>,
}

/// The input contains something that fine markup does not handle.
#[derive(Debug)]
struct Unsupported;

type Res<T> = Result<T, Unsupported>;

/// Commands whose arguments are mathematics (`m`, optional `o`), or are
/// compared as a whole (`k`, optional `O`). `*` takes an optional star.
fn math_command(name: &str) -> Option<&'static str> {
    Some(match name {
        "frac" | "dfrac" | "tfrac" | "binom" | "dbinom" | "tbinom" | "overset" | "underset"
        | "stackrel" => "mm",
        "cfrac" => "Omm",
        "sqrt" | "xrightarrow" | "xleftarrow" => "om",
        "hat" | "widehat" | "tilde" | "widetilde" | "bar" | "overline" | "underline" | "vec"
        | "dot" | "ddot" | "dddot" | "check" | "breve" | "acute" | "grave" | "mathring"
        | "overrightarrow" | "overleftarrow" | "overbrace" | "underbrace" | "boxed" | "mathbf"
        | "mathrm" | "mathit" | "mathsf" | "mathtt" | "mathcal" | "mathbb" | "mathfrak"
        | "mathscr" | "mathnormal" | "boldsymbol" | "bm" | "pmb" | "cancel" | "bcancel"
        | "xcancel" | "phantom" | "hphantom" | "vphantom" | "mathop" | "mathbin" | "mathrel"
        | "mathord" | "mathopen" | "mathclose" | "mathpunct" | "mathinner" => "m",
        "text" | "textrm" | "textit" | "textbf" | "textsf" | "texttt" | "textnormal" | "textup"
        | "mbox" | "operatorname" => "*k",
        "textcolor" => "km",
        _ => return None,
    })
}

/// Commands that never go inside markup, with their arguments.
fn control(name: &str) -> Option<&'static str> {
    Some(match name {
        "label" | "intertext" | "shortintertext" => "k",
        "tag" => "*k",
        "nonumber" | "notag" => "",
        "displaybreak" => "O",
        _ => return None,
    })
}

/// Commands that must keep their place: rules in an alignment, and
/// declarations such as `\color` or `\displaystyle`, which act on the rest
/// of their group. Inside markup they would act on the markup's group only.
fn fence(name: &str) -> Option<&'static str> {
    Some(match name {
        "hline" | "hdashline" | "displaystyle" | "textstyle" | "scriptstyle"
        | "scriptscriptstyle" | "normalcolor" | "boldmath" | "unboldmath" | "rm" | "bf" | "it"
        | "sf" | "tt" | "cal" | "mit" | "tiny" | "scriptsize" | "footnotesize" | "small"
        | "normalsize" | "large" | "Large" | "LARGE" | "huge" | "Huge" => "",
        "cline" | "noalign" | "mathversion" => "k",
        "color" => "Ok",
        _ => return None,
    })
}

/// Commands that act on the whole sequence around them, so that no part of
/// that sequence can be wrapped on its own, and other commands that fine
/// markup does not handle.
fn is_unsupported(name: &str) -> bool {
    matches!(
        name,
        "over"
            | "choose"
            | "atop"
            | "above"
            | "brace"
            | "brack"
            | "overwithdelims"
            | "atopwithdelims"
            | "abovewithdelims"
            | "cr"
            | "crcr"
            | "newline"
            | "tabularnewline"
            | "end"
            | "right"
            | "item"
            | "par"
    )
}

fn is_big(name: &str) -> bool {
    let base = name
        .strip_suffix(['l', 'r', 'm'])
        .filter(|b| matches!(*b, "big" | "Big" | "bigg" | "Bigg"))
        .unwrap_or(name);
    matches!(base, "big" | "Big" | "bigg" | "Bigg")
}

/// Environments inside an equation that are compared row by row, with the
/// arguments after `\begin{name}` and whether rows may be added or deleted.
fn nested_env(name: &str) -> Option<(&'static str, bool)> {
    Some(match name {
        "cases" | "dcases" | "rcases" | "matrix" | "pmatrix" | "bmatrix" | "Bmatrix"
        | "vmatrix" | "Vmatrix" | "smallmatrix" => ("", true),
        "aligned" | "gathered" => ("O", true),
        "alignedat" => ("k", true),
        "array" => ("Ok", true),
        "split" => ("", false),
        _ => return None,
    })
}

struct Parser<'a> {
    src: &'a str,
    toks: &'a [Tok],
    /// The end of the body in the source, which is where a token index past
    /// the last token starts.
    limit: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, toks: &'a [Tok], limit: usize) -> Self {
        Self { src, toks, limit }
    }

    fn text(&self, i: usize) -> &'a str {
        &self.src[self.toks[i].span.clone()]
    }

    fn is(&self, i: usize, end: usize, text: &str) -> bool {
        i < end && self.text(i) == text
    }

    /// Where token `i` starts in the source.
    fn pos(&self, i: usize) -> usize {
        self.toks.get(i).map_or(self.limit, |t| t.span.start)
    }

    fn span(&self, from: usize, to: usize) -> Range<usize> {
        self.toks[from].span.start..self.toks[to].span.end
    }

    fn skip_spaces(&self, mut i: usize, end: usize) -> usize {
        while i < end && self.toks[i].kind == TokenKind::Space {
            i += 1;
        }
        i
    }

    /// Like [`Parser::skip_spaces`], but skips comments too.
    fn skip_blanks(&self, mut i: usize, end: usize) -> usize {
        while i < end && matches!(self.toks[i].kind, TokenKind::Space | TokenKind::Comment) {
            i += 1;
        }
        i
    }

    /// Returns the index of the `}` that closes the `{` at `i`.
    fn group_end(&self, i: usize, end: usize) -> Res<usize> {
        let mut depth = 0usize;
        for k in i..end {
            match self.toks[k].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(k);
                    }
                }
                _ => {}
            }
        }
        Err(Unsupported)
    }

    /// Returns the index of the `close` that ends the `open` at `i`, outside
    /// braces.
    fn delimited_end(&self, i: usize, end: usize, open: &str, close: &str) -> Res<usize> {
        let mut depth = 0usize;
        let mut k = i;
        while k < end {
            match self.toks[k].kind {
                TokenKind::BeginGroup => k = self.group_end(k, end)?,
                _ if self.text(k) == open => depth += 1,
                _ if self.text(k) == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(k);
                    }
                }
                _ => {}
            }
            k += 1;
        }
        Err(Unsupported)
    }

    /// Reads `{name}` after `\begin` or `\end` at `i`. Returns the name and
    /// the index after the closing brace.
    fn env_name(&self, i: usize, end: usize) -> Option<(&'a str, usize)> {
        let open = self.skip_spaces(i + 1, end);
        if open >= end || self.toks[open].kind != TokenKind::BeginGroup {
            return None;
        }
        let close = self.group_end(open, end).ok()?;
        let name = &self.src[self.toks[open].span.end..self.toks[close].span.start];
        Some((name, close + 1))
    }

    /// Returns the index of the `\end{name}` that closes the environment
    /// whose body starts at `i`.
    fn env_end(&self, mut i: usize, end: usize, name: &str) -> Res<usize> {
        let mut depth = 1usize;
        while i < end {
            if self.toks[i].kind == TokenKind::ControlWord {
                let word = self.text(i);
                if (word == "\\begin" || word == "\\end")
                    && let Some((found, _)) = self.env_name(i, end)
                    && found == name
                {
                    if word == "\\begin" {
                        depth += 1;
                    } else {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(i);
                        }
                    }
                }
            }
            i += 1;
        }
        Err(Unsupported)
    }

    /// Splits tokens `start..end` into rows at `\\` and into cells at `&`,
    /// outside braces and nested environments.
    fn rows(&self, start: usize, end: usize) -> Res<Vec<Row>> {
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        let mut tabs = Vec::new();
        let mut row_start = start;
        let mut cell_start = start;
        let mut k = start;
        while k < end {
            match self.toks[k].kind {
                TokenKind::BeginGroup => k = self.group_end(k, end)?,
                TokenKind::ControlWord if self.text(k) == "\\begin" => {
                    let (name, body) = self.env_name(k, end).ok_or(Unsupported)?;
                    let close = self.env_end(body, end, name)?;
                    k = self.env_name(close, end).ok_or(Unsupported)?.1 - 1;
                }
                TokenKind::AlignTab => {
                    cells.push(self.sequence(cell_start, k)?);
                    tabs.push(self.toks[k].span.clone());
                    cell_start = k + 1;
                }
                TokenKind::ControlSymbol if self.text(k) == "\\\\" => {
                    cells.push(self.sequence(cell_start, k)?);
                    let mut after = k + 1;
                    if self.is(after, end, "*") {
                        after += 1;
                    }
                    if self.is(after, end, "[") {
                        after = self.delimited_end(after, end, "[", "]")? + 1;
                    }
                    rows.push(Row {
                        cells: std::mem::take(&mut cells),
                        tabs: std::mem::take(&mut tabs),
                        sep: Some(self.span(k, after - 1)),
                        content: self.pos(row_start)..self.pos(k),
                    });
                    k = after - 1;
                    row_start = after;
                    cell_start = after;
                }
                _ => {}
            }
            k += 1;
        }
        cells.push(self.sequence(cell_start, end)?);
        rows.push(Row {
            cells,
            tabs,
            sep: None,
            content: self.pos(row_start)..self.pos(end),
        });
        Ok(rows)
    }

    /// Splits tokens `start..end` into pieces.
    fn sequence(&self, start: usize, end: usize) -> Res<Vec<Piece>> {
        let mut pieces: Vec<Piece> = Vec::new();
        let mut i = start;
        while i < end {
            let tok = &self.toks[i];
            let text = self.text(i);
            let attachment = match tok.kind {
                TokenKind::Other => matches!(text, "^" | "_" | "'"),
                TokenKind::ControlWord => {
                    matches!(text, "\\limits" | "\\nolimits" | "\\displaylimits")
                }
                _ => false,
            };
            if attachment {
                let (attachment, next) = self.attachment(i, end)?;
                attach(&mut pieces, attachment);
                i = next;
                continue;
            }
            let (piece, next) = match tok.kind {
                TokenKind::Space => (Piece::Space(tok.span.clone()), i + 1),
                TokenKind::Comment => (Piece::Control(tok.span.clone()), i + 1),
                TokenKind::BeginGroup => {
                    let close = self.group_end(i, end)?;
                    let base = match self.sequence(i + 1, close) {
                        Ok(inner) => Base::Group {
                            open: tok.span.clone(),
                            inner,
                            close: self.toks[close].span.clone(),
                        },
                        Err(_) => Base::Atomic(self.span(i, close)),
                    };
                    (term(base, self.span(i, close)), close + 1)
                }
                TokenKind::Word | TokenKind::Other => (
                    term(Base::Atomic(tok.span.clone()), tok.span.clone()),
                    i + 1,
                ),
                TokenKind::ControlSymbol => match text {
                    "\\\\" | "\\(" | "\\)" | "\\[" | "\\]" => return Err(Unsupported),
                    _ => (
                        term(Base::Atomic(tok.span.clone()), tok.span.clone()),
                        i + 1,
                    ),
                },
                TokenKind::ControlWord => self.command(i, end)?,
                _ => return Err(Unsupported),
            };
            pieces.push(piece);
            i = next;
        }
        Ok(pieces)
    }

    /// Reads a script, prime or `\limits` at `i`.
    fn attachment(&self, i: usize, end: usize) -> Res<(Attachment, usize)> {
        let marker = self.toks[i].span.clone();
        if !matches!(self.text(i), "^" | "_") {
            let attachment = Attachment {
                span: marker.clone(),
                marker,
                operand: Operand::None,
            };
            return Ok((attachment, i + 1));
        }
        let k = self.skip_spaces(i + 1, end);
        if k >= end {
            return Err(Unsupported);
        }
        let (operand, last) = match self.toks[k].kind {
            TokenKind::BeginGroup => {
                let close = self.group_end(k, end)?;
                let operand = match self.sequence(k + 1, close) {
                    Ok(inner) => Operand::Braced {
                        open: self.toks[k].span.clone(),
                        inner,
                        close: self.toks[close].span.clone(),
                    },
                    Err(_) => Operand::Plain(self.span(k, close)),
                };
                (operand, close)
            }
            TokenKind::Word | TokenKind::Other | TokenKind::ControlSymbol => {
                (Operand::Plain(self.toks[k].span.clone()), k)
            }
            // A command as a script must not need arguments, which cannot
            // be checked here. A command without arguments is a symbol.
            TokenKind::ControlWord => {
                let name = &self.text(k)[1..];
                if math_command(name).is_some()
                    || control(name).is_some()
                    || fence(name).is_some()
                    || is_unsupported(name)
                    || matches!(name, "left" | "middle" | "begin")
                    || is_big(name)
                {
                    return Err(Unsupported);
                }
                // An unknown command followed by a group may take the group
                // as its argument, which would then be outside the script.
                let after = self.skip_blanks(k + 1, end);
                if after < end && self.toks[after].kind == TokenKind::BeginGroup {
                    return Err(Unsupported);
                }
                (Operand::Plain(self.toks[k].span.clone()), k)
            }
            _ => return Err(Unsupported),
        };
        let attachment = Attachment {
            span: marker.start..self.toks[last].span.end,
            marker,
            operand,
        };
        Ok((attachment, last + 1))
    }

    /// Reads the command at `i`.
    fn command(&self, i: usize, end: usize) -> Res<(Piece, usize)> {
        let name = &self.text(i)[1..];
        if is_unsupported(name) {
            return Err(Unsupported);
        }
        if name == "begin" {
            return self.environment(i, end);
        }
        if name == "left" {
            return self.left_right(i, end);
        }
        if name == "middle" {
            let next = self.delimiter(i + 1, end)?;
            return Ok((Piece::Fence(self.span(i, next - 1)), next));
        }
        if is_big(name) {
            let next = self.delimiter(i + 1, end)?;
            let span = self.span(i, next - 1);
            return Ok((term(Base::Atomic(span.clone()), span), next));
        }
        if let Some(signature) = control(name) {
            let (_, next) = self.args(i + 1, end, signature)?;
            return Ok((Piece::Control(self.span(i, next - 1)), next));
        }
        if let Some(signature) = fence(name) {
            let (_, next) = self.args(i + 1, end, signature)?;
            return Ok((Piece::Fence(self.span(i, next - 1)), next));
        }
        if let Some(signature) = math_command(name) {
            let (args, next) = self.args(i + 1, end, signature)?;
            let span = self.span(i, next - 1);
            let mut head = self.toks[i].span.clone();
            if signature.starts_with('*') && self.is(i + 1, end, "*") {
                head.end = self.toks[i + 1].span.end;
            }
            let base = Base::Command {
                head,
                args,
                end: span.end,
            };
            return Ok((term(base, span.clone()), next));
        }
        // Another command keeps the groups, brackets and parentheses that
        // follow it, such as `\qty(x)` or `\cos(x)` from the physics
        // package. TeX finds a macro's arguments after spaces and comments
        // too, so those are skipped. The whole is compared as one unit.
        let mut next = i + 1;
        if self.is(next, end, "*") {
            next += 1;
        }
        loop {
            let k = self.skip_blanks(next, end);
            let close = if k < end && self.toks[k].kind == TokenKind::BeginGroup {
                self.group_end(k, end).ok()
            } else if self.is(k, end, "[") {
                self.delimited_end(k, end, "[", "]").ok()
            } else if self.is(k, end, "(") {
                self.delimited_end(k, end, "(", ")").ok()
            } else {
                None
            };
            match close {
                Some(close) => next = close + 1,
                None => break,
            }
        }
        let span = self.span(i, next - 1);
        Ok((term(Base::Atomic(span.clone()), span), next))
    }

    /// Reads the arguments that follow `signature` (see [`math_command`])
    /// from token `i`. Returns them and the index after the last one. A
    /// required argument without braces cannot be marked safely.
    fn args(&self, mut i: usize, end: usize, signature: &str) -> Res<(Vec<CommandArg>, usize)> {
        let mut args = Vec::new();
        for letter in signature.chars() {
            if letter == '*' {
                if self.is(i, end, "*") {
                    i += 1;
                }
                continue;
            }
            let k = self.skip_spaces(i, end);
            let close = match letter {
                'o' | 'O' if self.is(k, end, "[") => self.delimited_end(k, end, "[", "]")?,
                'o' | 'O' => continue,
                _ if k < end && self.toks[k].kind == TokenKind::BeginGroup => {
                    self.group_end(k, end)?
                }
                _ => return Err(Unsupported),
            };
            let inner = if matches!(letter, 'm' | 'o') {
                self.sequence(k + 1, close).ok()
            } else {
                None
            };
            args.push(CommandArg {
                span: self.span(k, close),
                open: self.toks[k].span.clone(),
                close: self.toks[close].span.clone(),
                inner,
            });
            i = close + 1;
        }
        Ok((args, i))
    }

    /// Reads the delimiter after `\left`, `\right`, `\middle` or `\big`,
    /// starting at token `i`. Returns the index after it.
    fn delimiter(&self, i: usize, end: usize) -> Res<usize> {
        let k = self.skip_spaces(i, end);
        if k >= end {
            return Err(Unsupported);
        }
        match self.toks[k].kind {
            TokenKind::Other | TokenKind::ControlSymbol | TokenKind::ControlWord => Ok(k + 1),
            TokenKind::Word if self.text(k).chars().count() == 1 => Ok(k + 1),
            _ => Err(Unsupported),
        }
    }

    /// Reads `\left X ... \right Y` starting at the `\left` at `i`.
    fn left_right(&self, i: usize, end: usize) -> Res<(Piece, usize)> {
        let body = self.delimiter(i + 1, end)?;
        let mut depth = 1usize;
        let mut k = body;
        let right = loop {
            if k >= end {
                return Err(Unsupported);
            }
            match self.toks[k].kind {
                TokenKind::BeginGroup => k = self.group_end(k, end)?,
                TokenKind::ControlWord if self.text(k) == "\\left" => depth += 1,
                TokenKind::ControlWord if self.text(k) == "\\right" => {
                    depth -= 1;
                    if depth == 0 {
                        break k;
                    }
                }
                _ => {}
            }
            k += 1;
        };
        let next = self.delimiter(right + 1, end)?;
        let span = self.span(i, next - 1);
        let base = match self.sequence(body, right) {
            Ok(inner) => Base::LeftRight {
                left: self.span(i, body - 1),
                inner,
                right: self.span(right, next - 1),
            },
            Err(_) => Base::Atomic(span.clone()),
        };
        Ok((term(base, span), next))
    }

    /// Reads the environment whose `\begin` is at `i`.
    fn environment(&self, i: usize, end: usize) -> Res<(Piece, usize)> {
        let (name, after_name) = self.env_name(i, end).ok_or(Unsupported)?;
        let close = self.env_end(after_name, end, name)?;
        let (_, next) = self.env_name(close, end).ok_or(Unsupported)?;
        let span = self.span(i, next - 1);
        let atomic = || Ok((term(Base::Atomic(span.clone()), span.clone()), next));
        let Some((signature, row_edits)) = nested_env(name) else {
            return atomic();
        };
        let Ok((_, body)) = self.args(after_name, close, signature) else {
            return atomic();
        };
        let Ok(rows) = self.rows(body, close) else {
            return atomic();
        };
        let base = Base::Env {
            begin: self.toks[i].span.start..self.pos(body),
            rows,
            row_edits,
            end: self.span(close, next - 1),
        };
        Ok((term(base, span.clone()), next))
    }
}

fn term(base: Base, span: Range<usize>) -> Piece {
    Piece::Term(Term {
        span,
        base,
        attachments: Vec::new(),
    })
}

/// Attaches a script, prime or `\limits` to the last term, together with
/// the spaces between them. A script at the start of a sequence, as in
/// `{}^2` without the braces, forms a term of its own.
fn attach(pieces: &mut Vec<Piece>, attachment: Attachment) {
    let spaces = pieces
        .iter()
        .rev()
        .take_while(|p| matches!(p, Piece::Space(_)))
        .count();
    let index = pieces.len() - spaces;
    let follows_term = index
        .checked_sub(1)
        .is_some_and(|i| matches!(pieces[i], Piece::Term(_)));
    if follows_term {
        pieces.truncate(index);
        if let Some(Piece::Term(term)) = pieces.last_mut() {
            term.span.end = attachment.span.end;
            term.attachments.push(attachment);
        }
        return;
    }
    let span = attachment.span.clone();
    pieces.push(Piece::Term(Term {
        span: span.clone(),
        base: Base::Atomic(span.start..span.start),
        attachments: vec![attachment],
    }));
}

// --- Keys and weights ----------------------------------------------------------

/// Returns `text` without comments and with each run of whitespace as one
/// space, so that versions that differ only in layout compare equal. A
/// comment takes the line break after it and the indentation of the next
/// line along, as in TeX, so `a%` followed by `b` on the next line is `ab`.
fn key(text: &str) -> String {
    let mut key = String::new();
    let mut after_comment = false;
    for token in lex::tokenize(text) {
        match token.kind {
            TokenKind::Comment => {}
            TokenKind::Space if after_comment => {}
            TokenKind::Space | TokenKind::ParBreak => {
                if !key.is_empty() && !key.ends_with(' ') {
                    key.push(' ');
                }
            }
            _ => key.push_str(&text[token.span.clone()]),
        }
        after_comment = token.kind == TokenKind::Comment;
    }
    key.truncate(key.trim_end().len());
    key
}

/// Counts the symbols in `text`: each letter, digit or other character, and
/// each command. Whitespace, comments, and commands that are never marked,
/// such as `\label`, with their arguments, do not count.
fn weight(text: &str) -> usize {
    let tokens = lex::tokenize(text);
    let mut weight = 0;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        let word = &text[token.span.clone()];
        i += 1;
        match token.kind {
            TokenKind::Space | TokenKind::ParBreak | TokenKind::Comment => {}
            TokenKind::Word => weight += word.chars().count(),
            TokenKind::ControlWord if control(&word[1..]).is_some() => {
                i = skip_arguments(text, &tokens, i);
            }
            _ => weight += 1,
        }
    }
    weight
}

/// Returns the index after the `*`, `[...]` and `{...}` arguments that
/// follow token `i`.
fn skip_arguments(text: &str, tokens: &[lex::Token], mut i: usize) -> usize {
    loop {
        let mut k = i;
        while k < tokens.len() && tokens[k].kind == TokenKind::Space {
            k += 1;
        }
        let Some(token) = tokens.get(k) else {
            return i;
        };
        let (open, close) = match (token.kind, &text[token.span.clone()]) {
            (TokenKind::Other, "*") => {
                i = k + 1;
                continue;
            }
            (TokenKind::BeginGroup, _) => (TokenKind::BeginGroup, TokenKind::EndGroup),
            (TokenKind::Other, "[") => (TokenKind::Other, TokenKind::Other),
            _ => return i,
        };
        let mut depth = 0usize;
        let mut j = k;
        while j < tokens.len() {
            let t = &tokens[j];
            let s = &text[t.span.clone()];
            let opens = t.kind == open && (open == TokenKind::BeginGroup || s == "[");
            let closes = t.kind == close && (close == TokenKind::EndGroup || s == "]");
            if opens {
                depth += 1;
            } else if closes {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        i = j + 1;
    }
}

fn piece_key(src: &str, piece: &Piece) -> String {
    key(&src[piece.span()])
}

/// Describes the structure of a term. Two changed terms with the same head
/// are compared from the inside.
fn head(src: &str, piece: &Piece) -> Option<String> {
    let Piece::Term(term) = piece else {
        return None;
    };
    let mut head = match &term.base {
        Base::Atomic(span) => format!("a:{}", key(&src[span.clone()])),
        Base::Group { .. } => "g".to_owned(),
        Base::Command { head, args, .. } => {
            let mut text = format!("c:{}", key(&src[head.clone()]));
            for arg in args {
                text.push('|');
                match &arg.inner {
                    Some(_) => text.push_str(&key(&src[arg.open.clone()])),
                    None => text.push_str(&key(&src[arg.span.clone()])),
                }
            }
            text
        }
        Base::LeftRight { left, right, .. } => format!(
            "lr:{}:{}",
            key(&src[left.clone()]),
            key(&src[right.clone()])
        ),
        Base::Env { begin, .. } => format!("e:{}", key(&src[begin.clone()])),
    };
    for attachment in &term.attachments {
        head.push_str(&src[attachment.marker.clone()]);
        match &attachment.operand {
            Operand::None => {}
            Operand::Braced { .. } => head.push_str("{}"),
            Operand::Plain(span) => head.push_str(&key(&src[span.clone()])),
        }
    }
    Some(head)
}

// --- Comparison ----------------------------------------------------------------

struct Analyser<'a> {
    old: &'a str,
    new: &'a str,
    ops: Vec<Op>,
    /// Deletions that wait for the next piece of new source that is not
    /// whitespace. Placing them there keeps a commented-out deletion from
    /// standing between two line breaks, which would form a blank line.
    pending: Vec<Op>,
    /// The end of the new source written so far.
    cursor: usize,
    /// The weight of the deleted and added source.
    changed: usize,
}

impl Analyser<'_> {
    /// Writes the new source up to `end`. Pending deletions go after the
    /// whitespace at its start.
    fn copy_to(&mut self, end: usize) {
        if end <= self.cursor {
            return;
        }
        let text = &self.new[self.cursor..end];
        let space = text.len() - text.trim_start().len();
        if space > 0 {
            self.ops.push(Op::Copy(self.cursor..self.cursor + space));
        }
        if space < text.len() {
            self.flush();
            self.ops.push(Op::Copy(self.cursor + space..end));
        }
        self.cursor = end;
    }

    fn flush(&mut self) {
        self.ops.append(&mut self.pending);
    }

    fn add(&mut self, op: Op, span: Range<usize>) {
        // Whitespace between two additions belongs to them, so that
        // declining the additions removes it too. Left behind, a line break
        // there could form a blank line.
        let after_addition = matches!(self.ops.last(), Some(Op::Add(_) | Op::AddRaw(_)));
        if after_addition
            && self.pending.is_empty()
            && span.start > self.cursor
            && self.new[self.cursor..span.start].trim().is_empty()
        {
            self.ops.push(Op::AddRaw(self.cursor..span.start));
            self.cursor = span.start;
        }
        self.copy_to(span.start);
        self.flush();
        self.ops.push(op);
        self.cursor = span.end;
    }

    /// Marks old pieces as deleted. Each deleted part takes the whitespace
    /// before it, back to the previous deleted piece, so that declining the
    /// deletion brings back the original spacing.
    fn delete_pieces(&mut self, pieces: &[&Piece]) -> Res<()> {
        self.delete_pieces_after(pieces, None).map(|_| ())
    }

    /// Like [`Analyser::delete_pieces`], where `previous_end` is the end of
    /// deleted source just before the pieces. Returns the end of the last
    /// deleted piece.
    fn delete_pieces_after(
        &mut self,
        pieces: &[&Piece],
        mut previous_end: Option<usize>,
    ) -> Res<Option<usize>> {
        let mut run: Option<Range<usize>> = None;
        for piece in pieces {
            match piece {
                Piece::Space(_) => continue,
                Piece::Term(term) => {
                    let start = previous_end.unwrap_or(term.span.start);
                    run = Some(run.map_or(start..term.span.end, |r| r.start..term.span.end));
                }
                Piece::Control(span) => {
                    self.end_deleted_run(&mut run);
                    if self.old[span.clone()].starts_with('%') {
                        return Err(Unsupported);
                    }
                    let start = previous_end.unwrap_or(span.start);
                    self.pending.push(Op::DeleteHidden(start..span.end));
                }
                Piece::Fence(_) => return Err(Unsupported),
            }
            previous_end = Some(piece.span().end);
        }
        self.end_deleted_run(&mut run);
        Ok(previous_end)
    }

    fn end_deleted_run(&mut self, run: &mut Option<Range<usize>>) {
        if let Some(span) = run.take() {
            self.changed += weight(&self.old[span.clone()]);
            self.pending.push(Op::Delete(span));
        }
    }

    fn add_pieces(&mut self, pieces: &[&Piece]) -> Res<()> {
        let mut run: Option<Range<usize>> = None;
        for piece in pieces {
            match piece {
                Piece::Space(_) => {}
                Piece::Term(term) => {
                    run = Some(run.map_or(term.span.clone(), |r| r.start..term.span.end));
                }
                Piece::Control(span) => {
                    self.end_added_run(&mut run);
                    if self.new[span.clone()].starts_with('%') {
                        return Err(Unsupported);
                    }
                    self.add(Op::AddRaw(span.clone()), span.clone());
                }
                Piece::Fence(_) => return Err(Unsupported),
            }
        }
        self.end_added_run(&mut run);
        Ok(())
    }

    fn end_added_run(&mut self, run: &mut Option<Range<usize>>) {
        if let Some(span) = run.take() {
            self.changed += weight(&self.new[span.clone()]);
            self.add(Op::Add(span.clone()), span);
        }
    }

    fn add_raw(&mut self, span: Range<usize>) {
        self.add(Op::AddRaw(span.clone()), span);
    }

    /// Compares two sequences of pieces.
    fn diff_sequence(&mut self, old: &[Piece], new: &[Piece]) -> Res<()> {
        let old: Vec<&Piece> = old
            .iter()
            .filter(|p| !matches!(p, Piece::Space(_)))
            .collect();
        let new: Vec<&Piece> = new
            .iter()
            .filter(|p| !matches!(p, Piece::Space(_)))
            .collect();
        let old_keys: Vec<String> = old.iter().map(|p| piece_key(self.old, p)).collect();
        let new_keys: Vec<String> = new.iter().map(|p| piece_key(self.new, p)).collect();
        let ops = similar::capture_diff_slices(Algorithm::Myers, &old_keys, &new_keys);
        for group in changes(&ops) {
            match group {
                Change::Equal(new_range) => {
                    for piece in &new[new_range] {
                        self.copy_to(piece.span().end);
                    }
                }
                Change::Replace(old_range, new_range) => {
                    self.changed_pieces(&old[old_range], &new[new_range])?;
                }
            }
        }
        Ok(())
    }

    /// Pairs changed pieces with the same structure and compares them from
    /// the inside. The rest are deleted and added.
    fn changed_pieces(&mut self, old: &[&Piece], new: &[&Piece]) -> Res<()> {
        let old_heads: Vec<String> = old
            .iter()
            .enumerate()
            .map(|(i, p)| head(self.old, p).unwrap_or_else(|| format!("\0old{i}")))
            .collect();
        let new_heads: Vec<String> = new
            .iter()
            .enumerate()
            .map(|(i, p)| head(self.new, p).unwrap_or_else(|| format!("\0new{i}")))
            .collect();
        let ops = similar::capture_diff_slices(Algorithm::Myers, &old_heads, &new_heads);
        for group in changes(&ops) {
            match group {
                Change::Equal(new_range) => {
                    let start = new_range.start;
                    let old_start = ops_old_start(&ops, start);
                    for (k, n) in new[new_range].iter().enumerate() {
                        let (Piece::Term(o), Piece::Term(n)) = (old[old_start + k], n) else {
                            return Err(Unsupported);
                        };
                        self.compare_terms(o, n)?;
                    }
                }
                Change::Replace(old_range, new_range) => {
                    self.delete_pieces(&old[old_range])?;
                    self.add_pieces(&new[new_range])?;
                }
            }
        }
        Ok(())
    }

    /// Compares two terms with the same head from the inside.
    fn compare_terms(&mut self, old: &Term, new: &Term) -> Res<()> {
        match (&old.base, &new.base) {
            (Base::Atomic(_), Base::Atomic(span)) => self.copy_to(span.end),
            (
                Base::Group { inner: o, .. },
                Base::Group {
                    open,
                    inner: n,
                    close,
                },
            ) => {
                self.copy_to(open.end);
                self.diff_sequence(o, n)?;
                self.copy_to(close.end);
            }
            (Base::Command { args: o, .. }, Base::Command { args: n, end, .. }) => {
                for (o, n) in o.iter().zip(n) {
                    match (&o.inner, &n.inner) {
                        (Some(o_inner), Some(n_inner)) => {
                            self.copy_to(n.open.end);
                            self.diff_sequence(o_inner, n_inner)?;
                            self.copy_to(n.close.end);
                        }
                        _ => self.copy_to(n.span.end),
                    }
                }
                self.copy_to(*end);
            }
            (
                Base::LeftRight { inner: o, .. },
                Base::LeftRight {
                    left,
                    inner: n,
                    right,
                },
            ) => {
                self.copy_to(left.end);
                self.diff_sequence(o, n)?;
                self.copy_to(right.end);
            }
            (
                Base::Env { rows: o, .. },
                Base::Env {
                    begin,
                    rows: n,
                    row_edits,
                    end,
                },
            ) => {
                self.copy_to(begin.end);
                self.diff_rows(o, n, false, *row_edits)?;
                self.flush();
                self.copy_to(end.end);
            }
            _ => return Err(Unsupported),
        }
        for (o, n) in old.attachments.iter().zip(&new.attachments) {
            match (&o.operand, &n.operand) {
                (
                    Operand::Braced { inner: o_inner, .. },
                    Operand::Braced {
                        open,
                        inner: n_inner,
                        close,
                    },
                ) => {
                    self.copy_to(open.end);
                    self.diff_sequence(o_inner, n_inner)?;
                    self.copy_to(close.end);
                }
                _ => self.copy_to(n.span.end),
            }
        }
        self.copy_to(new.span.end);
        Ok(())
    }

    /// Compares two lists of rows. `numbered` says whether a row takes an
    /// equation number, and `row_edits` whether rows may be added or
    /// deleted.
    fn diff_rows(&mut self, old: &[Row], new: &[Row], numbered: bool, row_edits: bool) -> Res<()> {
        let old_keys: Vec<String> = old
            .iter()
            .map(|r| key(&self.old[r.content.clone()]))
            .collect();
        let new_keys: Vec<String> = new
            .iter()
            .map(|r| key(&self.new[r.content.clone()]))
            .collect();
        let ops = similar::capture_diff_slices(Algorithm::Patience, &old_keys, &new_keys);
        for group in changes(&ops) {
            match group {
                Change::Equal(new_range) => {
                    let old_start = ops_old_start(&ops, new_range.start);
                    for (k, n) in new[new_range].iter().enumerate() {
                        self.copy_to(n.content.end);
                        self.separator(old[old_start + k].sep.clone(), n.sep.clone())?;
                    }
                }
                Change::Replace(old_range, new_range) => {
                    let (o, n) = (&old[old_range], &new[new_range]);
                    if o.len() != n.len() && !row_edits {
                        return Err(Unsupported);
                    }
                    let paired = o.len().min(n.len());
                    for (o_row, n_row) in o[..paired].iter().zip(&n[..paired]) {
                        self.row_pair(o_row, n_row)?;
                        self.separator(o_row.sep.clone(), n_row.sep.clone())?;
                    }
                    for row in &o[paired..] {
                        self.delete_row(row, numbered)?;
                    }
                    for row in &n[paired..] {
                        self.add_row(row)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn row_pair(&mut self, old: &Row, new: &Row) -> Res<()> {
        if old.cells.len() != new.cells.len() {
            return Err(Unsupported);
        }
        for (k, (o, n)) in old.cells.iter().zip(&new.cells).enumerate() {
            if k > 0 {
                self.copy_to(new.tabs[k - 1].end);
            }
            self.diff_sequence(o, n)?;
        }
        self.copy_to(new.content.end);
        Ok(())
    }

    /// Handles the `\\` after two rows that are compared with each other.
    fn separator(&mut self, old: Option<Range<usize>>, new: Option<Range<usize>>) -> Res<()> {
        match (old, new) {
            // A changed `\\[2pt]` or `\\*` could not be declined, so the
            // equation is then shown whole.
            (Some(old), Some(new)) => {
                if key(&self.old[old]) != key(&self.new[new.clone()]) {
                    return Err(Unsupported);
                }
                self.copy_to(new.end);
            }
            (None, Some(new)) => self.add_raw(new),
            (Some(old), None) => {
                let live = self.old[old.clone()].trim().to_owned();
                self.pending.push(Op::DeleteSeparator { old, live });
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// Marks a whole row as deleted. The whitespace before its `&` and `\\`
    /// goes into their commented-out copies, so that declining the deletion
    /// keeps the spacing inside the row.
    fn delete_row(&mut self, row: &Row, numbered: bool) -> Res<()> {
        let mut previous_end = None;
        for (k, cell) in row.cells.iter().enumerate() {
            if k > 0 {
                let tab = row.tabs[k - 1].clone();
                let start = previous_end.unwrap_or(tab.start);
                self.pending.push(Op::DeleteSeparator {
                    old: start..tab.end,
                    live: "&".to_owned(),
                });
                previous_end = Some(tab.end);
            }
            let pieces: Vec<&Piece> = cell.iter().collect();
            previous_end = self.delete_pieces_after(&pieces, previous_end)?;
        }
        if numbered && !self.old[row.content.clone()].trim().is_empty() {
            self.pending.push(Op::DeleteAux("\\nonumber"));
        }
        if let Some(sep) = row.sep.clone() {
            let start = previous_end.unwrap_or(sep.start);
            self.separator(Some(start..sep.end), None)?;
        }
        Ok(())
    }

    fn add_row(&mut self, row: &Row) -> Res<()> {
        for (k, cell) in row.cells.iter().enumerate() {
            if k > 0 {
                self.add_raw(row.tabs[k - 1].clone());
            }
            let pieces: Vec<&Piece> = cell.iter().collect();
            self.add_pieces(&pieces)?;
        }
        if let Some(sep) = row.sep.clone() {
            self.add_raw(sep);
        }
        Ok(())
    }
}

/// An equal or a changed stretch of two sequences.
enum Change {
    /// The new items of an equal stretch.
    Equal(Range<usize>),
    Replace(Range<usize>, Range<usize>),
}

/// Groups diff operations into equal and changed stretches.
fn changes(ops: &[similar::DiffOp]) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut pending: Option<(Range<usize>, Range<usize>)> = None;
    for op in ops {
        if op.tag() == DiffTag::Equal {
            if let Some((old, new)) = pending.take() {
                changes.push(Change::Replace(old, new));
            }
            changes.push(Change::Equal(op.new_range()));
        } else {
            let (old, new) = (op.old_range(), op.new_range());
            pending = Some(match pending {
                Some((o, n)) => (o.start..old.end, n.start..new.end),
                None => (old, new),
            });
        }
    }
    if let Some((old, new)) = pending {
        changes.push(Change::Replace(old, new));
    }
    changes
}

/// Returns the old index that is paired with new index `new` in an equal
/// operation.
fn ops_old_start(ops: &[similar::DiffOp], new: usize) -> usize {
    ops.iter()
        .find(|op| op.tag() == DiffTag::Equal && op.new_range().contains(&new))
        .map(|op| op.old_range().start + (new - op.new_range().start))
        .expect("an equal stretch comes from an equal operation")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applies the steps to give the marked-up body, in a simple notation:
    /// `[-x-]` for deleted, `{+x+}` for added, `(-x-)` for hidden,
    /// `<&>` for a separator and `<\nonumber>` for an auxiliary command.
    fn render(old: &str, new: &str, ops: &[Op]) -> String {
        let mut out = String::new();
        for op in ops {
            match op {
                Op::Copy(r) => out.push_str(&new[r.clone()]),
                Op::Delete(r) => out.push_str(&format!("[-{}-]", &old[r.clone()])),
                Op::DeleteHidden(r) => out.push_str(&format!("(-{}-)", &old[r.clone()])),
                Op::DeleteSeparator { live, .. } => out.push_str(&format!("<{live}>")),
                Op::DeleteAux(command) => out.push_str(&format!("<{command}>")),
                Op::Add(r) => out.push_str(&format!("{{+{}+}}", &new[r.clone()])),
                Op::AddRaw(r) => out.push_str(&format!("{{={}=}}", &new[r.clone()])),
            }
        }
        out
    }

    fn fine(old: &str, new: &str, env: Option<&str>) -> Option<String> {
        let analysis = analyse(old, 0..old.len(), new, 0..new.len(), env)?;
        Some(render(old, new, &analysis.ops))
    }

    #[test]
    fn marks_a_changed_script_with_its_base() {
        assert_eq!(
            fine("E = mc^2", "E = mc^3", None).unwrap(),
            "E = m[-c^2-]{+c^3+}"
        );
    }

    #[test]
    fn compares_braced_scripts_and_fractions_from_the_inside() {
        assert_eq!(fine("x^{2n}", "x^{2m}", None).unwrap(), "x^{2[-n-]{+m+}}");
        assert_eq!(
            fine("\\frac{a+b}{c}", "\\frac{a+d}{c}", None).unwrap(),
            "\\frac{a+[-b-]{+d+}}{c}"
        );
        assert_eq!(
            fine("\\left( a + b \\right)", "\\left( a + c \\right)", None).unwrap(),
            "\\left( a + [-b-]{+c+} \\right)"
        );
    }

    #[test]
    fn keeps_commands_with_their_lookahead_arguments() {
        // physics' \cos(x) and an unknown macro with a group stay whole.
        assert_eq!(
            fine("a + \\cos(x)", "a + \\cos(y)", None).unwrap(),
            "a + [-\\cos(x)-]{+\\cos(y)+}"
        );
        assert_eq!(
            fine("\\bigl( a", "\\bigl[ a", None).unwrap(),
            "[-\\bigl(-]{+\\bigl[+} a"
        );
    }

    #[test]
    fn refuses_what_cannot_be_marked_safely() {
        assert!(fine("\\frac12 + a", "\\frac13 + a", None).is_none());
        assert!(fine("a \\over b + c", "a \\over d + c", None).is_none());
        // Inside braces, an infix command makes the group one unit.
        assert_eq!(
            fine("{a \\over b} + c", "{a \\over d} + c", None).unwrap(),
            "[-{a \\over b}-]{+{a \\over d}+} + c"
        );
        assert!(fine("\\sqrt x + a", "\\sqrt y + a", None).is_none());
        // A change to \middle cannot be shown.
        assert!(
            fine(
                "\\left( a \\middle| b \\right)",
                "\\left( a \\middle/ b \\right)",
                None
            )
            .is_none()
        );
    }

    #[test]
    fn hides_deleted_labels_and_adds_new_ones_outside_markup() {
        assert_eq!(
            fine("a = b \\label{x}", "a = c \\label{y}", Some("equation")).unwrap(),
            "a = [-b-](- \\label{x}-){+c+}{= =}{=\\label{y}=}"
        );
    }

    #[test]
    fn deletes_and_adds_rows_of_alignments() {
        let old = "x &= 1 \\\\\n  y &= 2\n";
        let new = "x &= 1\n";
        assert_eq!(
            fine(old, new, Some("align")).unwrap(),
            "x &= 1\n<\\\\>[-y-]<&>[-= 2-]<\\nonumber>"
        );
        let old = "x &= 1\n";
        let new = "x &= 1 \\\\\n  w &= 7\n";
        assert_eq!(
            fine(old, new, Some("align")).unwrap(),
            "x &= 1 {=\\\\=}{=\n  =}{+w+}{= =}{=&=}{+= 7+}\n"
        );
        // Rows of a multline cannot be added or deleted.
        assert!(fine("a \\\\ b", "a", Some("multline")).is_none());
    }

    #[test]
    fn measures_how_much_changed() {
        let small = analyse("a+b+c+d", 0..7, "a+b+c+e", 0..7, None).unwrap();
        assert!(small.similarity > THRESHOLD, "{}", small.similarity);
        let large = analyse("a+b", 0..3, "x-y", 0..3, None).unwrap();
        assert!(large.similarity < THRESHOLD, "{}", large.similarity);
        // A changed script is a small change, not a change of the whole term.
        let script = analyse("x^{2}+y", 0..7, "x^{3}+y", 0..7, None).unwrap();
        assert!(script.similarity > THRESHOLD, "{}", script.similarity);
    }

    #[test]
    fn fixes_found_in_review() {
        // A macro takes its argument after a space, so they stay together.
        assert_eq!(
            fine("\\foo {a}+b", "\\baz {a}+b", None).unwrap(),
            "[-\\foo {a}-]{+\\baz {a}+}+b"
        );
        assert!(fine("x^\\foo {a}+b", "x^\\baz {a}+b", None).is_none());
        // A comment swallows the line break after it, so `a%` and `b` on
        // the next line are `ab`, not `a b`.
        assert_eq!(key("\\text{a% c\n  b}"), "\\text{ab}");
        assert!(
            fine("\\text{a% c\nb}+c", "\\text{a b}+c", None)
                .unwrap()
                .contains("[-")
        );
        // A changed line break cannot be declined.
        assert!(fine("a&=b\\\\[2pt]c&=d", "a&=b\\\\[4pt]c&=e", Some("align")).is_none());
        // An unchanged label does not make a changed equation look similar.
        let old = "a+b\\label{abcdefghijklmnopqrstuvwxyz}";
        let new = "x-y\\label{abcdefghijklmnopqrstuvwxyz}";
        let analysis = analyse(old, 0..old.len(), new, 0..new.len(), Some("equation")).unwrap();
        assert!(analysis.similarity < THRESHOLD, "{}", analysis.similarity);
    }

    #[test]
    fn keeps_primes_and_limits_with_their_base() {
        assert_eq!(fine("f'(x)", "f''(x)", None).unwrap(), "[-f'-]{+f''+}(x)");
        assert_eq!(
            fine("\\sum\\limits_{k=1} a", "\\sum\\limits_{k=0} a", None).unwrap(),
            "\\sum\\limits_{k=[-1-]{+0+}} a"
        );
        // Digits stay together, and a script takes only what TeX gives it.
        assert_eq!(fine("x^23", "x^24", None).unwrap(), "[-x^23-]{+x^24+}");
    }

    #[test]
    fn compares_only_what_is_mathematics() {
        // Text arguments are compared as a whole.
        assert_eq!(
            fine("a \\text{if } b", "a \\text{when } b", None).unwrap(),
            "a [-\\text{if }-]{+\\text{when }+} b"
        );
        // A declaration acts on the rest of its group, so a changed one
        // cannot go inside markup. An unchanged one stays where it is.
        assert!(fine("\\color{red} x + y", "\\color{blue} x + y", None).is_none());
        assert_eq!(
            fine("\\displaystyle x + y", "\\displaystyle x + z", None).unwrap(),
            "\\displaystyle x + [-y-]{+z+}"
        );
        // An unchanged \middle stays where it is.
        assert_eq!(
            fine(
                "\\left( a \\middle| b \\right)",
                "\\left( a \\middle| c \\right)",
                None
            )
            .unwrap(),
            "\\left( a \\middle| [-b-]{+c+} \\right)"
        );
    }

    #[test]
    fn handles_comments_and_nested_environments() {
        // A comment that contains a brace does not confuse the grouping, and
        // an unchanged comment is kept.
        assert_eq!(
            fine("a % {note\n+ b", "a % {note\n+ c", None).unwrap(),
            "a % {note\n+ [-b-]{+c+}"
        );
        // A comment does not count as a change, so a changed one is taken
        // from the new version.
        assert_eq!(
            fine("a % one\n+ b", "a % two\n+ b", None).unwrap(),
            "a % two\n+ b"
        );
        assert_eq!(
            fine(
                "\\begin{cases} 0 & x < 0 \\\\ 1 & x \\geq 0 \\end{cases}",
                "\\begin{cases} 0 & x < 0 \\\\ 1 & x > 0 \\end{cases}",
                None
            )
            .unwrap(),
            "\\begin{cases} 0 & x < 0 \\\\ 1 & x [-\\geq-]{+>+} 0 \\end{cases}"
        );
    }
}
