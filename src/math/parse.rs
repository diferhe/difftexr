//! Tokenizes and parses equations for fine mathematics markup.

use std::ops::Range;

use crate::lex::{self, Token, TokenKind};

// --- Terms ---------------------------------------------------------------------

/// Tokenizes `src[range]` for mathematics. Words are split into single
/// letters and runs of digits, because in mathematics each letter is a
/// symbol of its own.
pub(super) fn math_tokens(src: &str, range: Range<usize>) -> Vec<Token> {
    let mut tokens = Vec::new();
    for token in lex::tokenize(&src[range.clone()]) {
        let span = token.span.start + range.start..token.span.end + range.start;
        if token.kind != TokenKind::Word {
            tokens.push(Token {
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
            tokens.push(Token {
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
pub(super) enum Piece {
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
    pub(super) fn span(&self) -> Range<usize> {
        match self {
            Piece::Space(span) | Piece::Control(span) | Piece::Fence(span) => span.clone(),
            Piece::Term(term) => term.span.clone(),
        }
    }
}

/// A symbol or construct together with its scripts and primes. Wrapping a
/// term in `\DIFaddFL{...}` or `\DIFdelFL{...}` gives valid TeX.
#[derive(Debug, Clone)]
pub(super) struct Term {
    pub(super) span: Range<usize>,
    pub(super) base: Base,
    pub(super) attachments: Vec<Attachment>,
}

#[derive(Debug, Clone)]
pub(super) enum Base {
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
pub(super) struct CommandArg {
    pub(super) span: Range<usize>,
    pub(super) open: Range<usize>,
    pub(super) close: Range<usize>,
    /// The contents, if the argument is mathematics that can be compared
    /// from the inside. Other arguments are compared as a whole.
    pub(super) inner: Option<Vec<Piece>>,
}

/// A script, a prime, or `\limits` after a term.
#[derive(Debug, Clone)]
pub(super) struct Attachment {
    pub(super) span: Range<usize>,
    pub(super) marker: Range<usize>,
    pub(super) operand: Operand,
}

#[derive(Debug, Clone)]
pub(super) enum Operand {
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
pub(super) struct Row {
    pub(super) cells: Vec<Vec<Piece>>,
    /// The `&` between the cells.
    pub(super) tabs: Vec<Range<usize>>,
    /// The `\\` that ends the row, with its `*` and `[...]`, if any.
    pub(super) sep: Option<Range<usize>>,
    /// The row without its `\\`.
    pub(super) content: Range<usize>,
}

/// The input contains something that fine markup does not handle.
#[derive(Debug)]
pub(super) struct Unsupported;

pub(super) type Res<T> = Result<T, Unsupported>;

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
pub(super) fn control(name: &str) -> Option<&'static str> {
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

/// Groups, scripts, commands and environments nested deeper than this are not
/// analysed finely, so that unusual input cannot exhaust the stack.
const MAX_NESTING: usize = 200;

pub(super) struct Parser<'a> {
    src: &'a str,
    toks: &'a [Token],
    /// The end of the body in the source, which is where a token index past
    /// the last token starts.
    limit: usize,
    depth: std::cell::Cell<usize>,
    too_deep: std::cell::Cell<bool>,
}

impl<'a> Parser<'a> {
    pub(super) fn new(src: &'a str, toks: &'a [Token], limit: usize) -> Self {
        Self {
            src,
            toks,
            limit,
            depth: std::cell::Cell::new(0),
            too_deep: std::cell::Cell::new(false),
        }
    }

    pub(super) fn too_deep(&self) -> bool {
        self.too_deep.get()
    }

    fn descend<T>(&self, f: impl FnOnce() -> Res<T>) -> Res<T> {
        let depth = self.depth.get();
        if self.too_deep.get() || depth >= MAX_NESTING {
            self.too_deep.set(true);
            return Err(Unsupported);
        }
        self.depth.set(depth + 1);
        let result = f();
        self.depth.set(depth);
        result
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
    pub(super) fn rows(&self, start: usize, end: usize) -> Res<Vec<Row>> {
        self.descend(|| {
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
        })
    }

    /// Splits tokens `start..end` into pieces.
    fn sequence(&self, start: usize, end: usize) -> Res<Vec<Piece>> {
        self.descend(|| {
            let mut pieces: Vec<Piece> = Vec::new();
            let mut i = start;
            while i < end {
                if self.too_deep.get() {
                    return Err(Unsupported);
                }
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
                            Err(_) if self.too_deep.get() => return Err(Unsupported),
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
        })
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
