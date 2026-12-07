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

mod parse;
#[cfg(test)]
mod tests;

use std::ops::Range;

use similar::Algorithm;

use crate::align::{Budget, Keyed, Region, diff_slices, regions};
use crate::lex::{self, TokenKind};

use self::parse::{
    Base, Operand, Parser, Piece, Res, Row, Term, Unsupported, control, math_tokens,
};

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
    budget: Budget,
) -> Option<Analysis> {
    let (numbered, row_edits) = env.map_or((false, false), display_rows);
    let old_tokens = math_tokens(old, old_body.clone());
    let new_tokens = math_tokens(new, new_body.clone());
    let old_parser = Parser::new(old, &old_tokens, old_body.end);
    let old_rows = old_parser.rows(0, old_tokens.len()).ok()?;
    if old_parser.too_deep() {
        return None;
    }
    let new_parser = Parser::new(new, &new_tokens, new_body.end);
    let new_rows = new_parser.rows(0, new_tokens.len()).ok()?;
    if new_parser.too_deep() {
        return None;
    }

    let mut analyser = Analyser {
        old,
        new,
        budget,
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
    budget: Budget,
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
        let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, self.budget);
        for region in regions(&ops) {
            match region {
                Region::Equal { new: new_range, .. } => {
                    for piece in &new[new_range] {
                        self.copy_to(piece.span().end);
                    }
                }
                Region::Change {
                    old: old_range,
                    new: new_range,
                } => {
                    self.changed_pieces(&old[old_range], &new[new_range])?;
                }
            }
        }
        Ok(())
    }

    /// Pairs changed pieces with the same structure and compares them from
    /// the inside. The rest are deleted and added.
    fn changed_pieces(&mut self, old: &[&Piece], new: &[&Piece]) -> Res<()> {
        let old_heads: Vec<Keyed<String>> = old
            .iter()
            .enumerate()
            .map(|(i, p)| Keyed::old(i, head(self.old, p)))
            .collect();
        let new_heads: Vec<Keyed<String>> = new
            .iter()
            .enumerate()
            .map(|(i, p)| Keyed::new(i, head(self.new, p)))
            .collect();
        let ops = diff_slices(Algorithm::Myers, &old_heads, &new_heads, self.budget);
        for region in regions(&ops) {
            match region {
                Region::Equal {
                    old: old_range,
                    new: new_range,
                } => {
                    for (o, n) in old[old_range].iter().zip(&new[new_range]) {
                        let (Piece::Term(o), Piece::Term(n)) = (o, n) else {
                            return Err(Unsupported);
                        };
                        self.compare_terms(o, n)?;
                    }
                }
                Region::Change {
                    old: old_range,
                    new: new_range,
                } => {
                    self.delete_pieces(&old[old_range])?;
                    self.add_pieces(&new[new_range])?;
                }
            }
        }
        Ok(())
    }

    fn diff_delimited(
        &mut self,
        open: &Range<usize>,
        old: &[Piece],
        new: &[Piece],
        close: &Range<usize>,
    ) -> Res<()> {
        self.copy_to(open.end);
        self.diff_sequence(old, new)?;
        self.copy_to(close.end);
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
            ) => self.diff_delimited(open, o, n, close)?,
            (Base::Command { args: o, .. }, Base::Command { args: n, end, .. }) => {
                for (o, n) in o.iter().zip(n) {
                    match (&o.inner, &n.inner) {
                        (Some(o_inner), Some(n_inner)) => {
                            self.diff_delimited(&n.open, o_inner, n_inner, &n.close)?;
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
            ) => self.diff_delimited(left, o, n, right)?,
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
                ) => self.diff_delimited(open, o_inner, n_inner, close)?,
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
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.budget);
        for region in regions(&ops) {
            match region {
                Region::Equal {
                    old: old_range,
                    new: new_range,
                } => {
                    for (o, n) in old[old_range].iter().zip(&new[new_range]) {
                        self.copy_to(n.content.end);
                        self.separator(o.sep.clone(), n.sep.clone())?;
                    }
                }
                Region::Change {
                    old: old_range,
                    new: new_range,
                } => {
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
