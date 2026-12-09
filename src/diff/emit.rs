//! Writes added and deleted atoms, commands, environments, and display
//! mathematics.

use std::ops::Range;

use crate::commands::{self, EnvClass, Safety};
use crate::markup::Context;
use crate::parse::{Node, NodeKind, text_of};

use super::keys::{has_text_args, holds_text};
use super::{Atom, Differ, Side, atoms, lookup};

impl Differ<'_> {
    // --- Added material ----------------------------------------------------------

    /// Writes new atoms marked as added.
    pub(super) fn added_atoms(&mut self, atoms: &[Atom], cx: Context) {
        if atoms.iter().all(Atom::is_blank) {
            if let (Some(first), Some(last)) = (atoms.first(), atoms.last()) {
                self.raw_new(first.span().start..last.span().end);
            }
            return;
        }
        // Leading whitespace goes inside the markup but outside `\DIFadd`, so
        // that declining the addition removes it too.
        let leading = atoms.iter().take_while(|a| a.is_blank()).count();
        self.out.begin_added(cx);
        if leading > 0 {
            self.raw_new(atoms[0].span().start..atoms[leading - 1].span().end);
        }
        self.added_body(&atoms[leading..], cx);
        self.out.end_added(cx);
    }

    /// Writes new atoms with `\DIFadd` around each run of text, but without
    /// the begin and end markers.
    pub(super) fn added_body(&mut self, atoms: &[Atom], cx: Context) {
        let mut run_start = 0;
        for (i, atom) in atoms.iter().enumerate() {
            // An image with a frame needs its prefix outside `\DIFadd`.
            let framed = self.marks.any_within(atom.node.span.clone());
            if self.wrappable(atom.node) && !framed {
                continue;
            }
            self.wrapped_run(&atoms[run_start..i], Side::New, cx);
            self.added_structure(atom, cx);
            run_start = i + 1;
        }
        self.wrapped_run(&atoms[run_start..], Side::New, cx);
    }

    /// Writes a new atom that cannot go inside `\DIFadd`. Text inside it,
    /// such as a section title, still gets marked.
    fn added_structure(&mut self, atom: &Atom, cx: Context) {
        let node = atom.node;
        if let Some(lead) = atom.lead {
            self.raw_new(lead.span.clone());
        }
        match &node.kind {
            NodeKind::Command(command) if has_text_args(command, &self.text_macros) => {
                let spec =
                    lookup(&self.text_macros, &command.name).expect("checked by has_text_args");
                let mut cursor = node.span.start;
                for arg in &command.args {
                    if holds_text(&spec, self.new, arg) {
                        self.raw_new(cursor..arg.inner.start);
                        self.added_body(&atoms(&arg.body), cx);
                        cursor = arg.inner.end;
                    }
                }
                self.raw_new(cursor..node.span.end);
            }
            NodeKind::Group(group) if group.close.is_some() => {
                self.raw_new(group.open.clone());
                self.added_body(&atoms(&group.body), cx);
                self.raw_new(group.close.clone().expect("checked above"));
            }
            NodeKind::Env(env) if env.end.is_some() => {
                let end = env.end.clone().expect("checked above");
                match commands::environment(&env.name) {
                    class @ (EnvClass::Transparent
                    | EnvClass::Float
                    | EnvClass::List
                    | EnvClass::Tabular) => {
                        let cx = Context {
                            float: cx.float || class == EnvClass::Float,
                        };
                        self.raw_new(env.begin.clone());
                        self.added_body(&atoms(&env.body), cx);
                        self.raw_new(end);
                    }
                    EnvClass::Math => {
                        self.raw_new(env.begin.clone());
                        self.added_math(&env.body, cx);
                        self.raw_new(end);
                    }
                    EnvClass::Verbatim | EnvClass::Opaque => self.raw_new(node.span.clone()),
                }
            }
            NodeKind::DisplayMath(math) if math.close.is_some() => {
                self.raw_new(math.open.clone());
                self.added_math(&math.body, cx);
                self.raw_new(math.close.clone().expect("checked above"));
            }
            _ => self.raw_new(node.span.clone()),
        }
        if let Some(trail) = atom.trail {
            self.raw_new(trail.span.clone());
        }
    }

    /// Writes the body of new display mathematics with the contents of each
    /// cell in `\DIFadd`, as latexdiff does.
    fn added_math(&mut self, body: &[Node], cx: Context) {
        for (cell, separator) in math_cells(body) {
            for piece in math_pieces(cell) {
                match piece {
                    MathPiece::Control(node) => self.raw_new(node.span.clone()),
                    MathPiece::Text(nodes) => {
                        let (before, text, after) = trim_spaces(nodes);
                        self.copy_nodes(before);
                        if !text.is_empty() {
                            self.out
                                .open_added(self.whole_math_context(cx), text_of(self.new, text));
                            self.copy_nodes(text);
                            self.out.close();
                        }
                        self.copy_nodes(after);
                    }
                }
            }
            if let Some(separator) = separator {
                self.raw_new(separator.span.clone());
            }
        }
    }

    /// Writes deleted display mathematics so that it is still shown, but
    /// without an equation number or labels.
    ///
    /// The original opening and closing are commented out. In their place
    /// goes an unnumbered environment on lines that end in `%DIFAUXCMD`,
    /// which `latexrevise` removes. Cell contents go in `\DIFdel`.
    fn deleted_math(&mut self, math: DeletedMath, body: &[Node], cx: Context) {
        let DeletedMath {
            open,
            close,
            unnumbered,
            args,
        } = math;
        // The auxiliary line comes first: latexrevise joins a restored
        // `%DIFDELCMD` line with the line after it, and then removes the
        // whole line if that line ends in `%DIFAUXCMD`.
        let args = &self.old[args];
        self.out
            .auxiliary_line(&format!("\\begin{{{unnumbered}}}{args}"));

        // Source that is commented out takes the whitespace after it along.
        // This keeps blank lines out of the equation, and brings back the
        // original line breaks when the deletion is declined.
        let mut pending = self.old[open].to_owned();
        for (cell, separator) in math_cells(body) {
            for piece in math_pieces(cell) {
                match piece {
                    MathPiece::Control(node) => pending.push_str(node.text(self.old)),
                    MathPiece::Text(nodes) => {
                        let (before, text, after) = trim_spaces(nodes);
                        let (before, text, after) = (
                            text_of(self.old, before),
                            text_of(self.old, text),
                            text_of(self.old, after),
                        );
                        if pending.is_empty() {
                            self.out.raw(before);
                        } else {
                            pending.push_str(before);
                            self.out.comment_out(&pending);
                            pending.clear();
                        }
                        if text.is_empty() || self.may_show_deleted(text) {
                            if !text.is_empty() {
                                self.out.open_deleted(self.whole_math_context(cx), text);
                                self.out.raw(text);
                                self.out.close();
                            }
                            self.out.raw(after);
                        } else {
                            pending.push_str(text);
                            pending.push_str(after);
                        }
                    }
                }
            }
            self.out.comment_out(&pending);
            pending.clear();
            if let Some(separator) = separator {
                self.out.raw(separator.text(self.old));
            }
        }
        self.out.auxiliary_line(&format!("\\end{{{unnumbered}}}"));
        self.out.comment_out(&self.old[close]);
    }

    // --- Deleted material ----------------------------------------------------------

    /// Writes old atoms marked as deleted. If `visible` is false, everything
    /// is commented out and nothing of the old text is typeset.
    pub(super) fn deleted_atoms(&mut self, atoms: &[Atom], cx: Context, visible: bool) {
        if atoms.iter().all(Atom::is_blank) {
            return;
        }
        self.out.begin_deleted(cx);
        if visible {
            // Leading whitespace and comments are commented out. If they
            // were typeset next to the whitespace of the new version, they
            // could form a blank line. Declining the deletion still restores them.
            let leading = atoms.iter().take_while(|a| a.is_blank()).count();
            if leading > 0 {
                let span = atoms[0].span().start..atoms[leading - 1].span().end;
                self.out.comment_out(&self.old[span]);
            }
            self.deleted_body(&atoms[leading..], cx, true);
        } else {
            let span = atoms[0].span().start..atoms[atoms.len() - 1].span().end;
            self.out.comment_out(&self.old[span]);
        }
        self.out.end_deleted(cx);
    }

    pub(super) fn deleted_body(&mut self, atoms: &[Atom], cx: Context, visible: bool) {
        let mut run_start = 0;
        for (i, atom) in atoms.iter().enumerate() {
            let shown = visible
                && self.wrappable(atom.node)
                && self.may_show_deleted(atom.node.text(self.old));
            if shown {
                continue;
            }
            self.wrapped_run(&atoms[run_start..i], Side::Old, cx);
            self.deleted_structure(atom, cx, visible);
            run_start = i + 1;
        }
        self.wrapped_run(&atoms[run_start..], Side::Old, cx);
    }

    /// Comments out `opening` together with the whitespace at the start of
    /// `body`, then writes the rest of `body` as deleted text. Returns the
    /// end of `body` in the old source.
    ///
    /// Taking the whitespace into the comment matters. A line break written
    /// on its own after a comment line would leave a blank line, which TeX
    /// reads as a paragraph break.
    fn deleted_inside(&mut self, opening: Range<usize>, body: &[Node], cx: Context) -> usize {
        let body_atoms = atoms(body);
        let leading = body_atoms
            .iter()
            .take_while(|a| a.node.kind == NodeKind::Space)
            .count();
        let opening_end = body_atoms[..leading]
            .last()
            .map_or(opening.end, |a| a.span().end);
        self.out.comment_out(&self.old[opening.start..opening_end]);
        self.deleted_body(&body_atoms[leading..], cx, true);
        body.last().map_or(opening_end, |n| n.span.end)
    }

    /// Writes an old atom that cannot go inside `\DIFdel`. The command
    /// itself is commented out, but text inside it is shown where that is
    /// safe.
    fn deleted_structure(&mut self, atom: &Atom, cx: Context, visible: bool) {
        let node = atom.node;
        let front_matter = node
            .as_command()
            .and_then(|c| lookup(&self.text_macros, &c.name))
            .is_some_and(|spec| spec.safety == Safety::FrontMatter);
        if !visible || front_matter {
            self.out.comment_out(&self.old[atom.span()]);
            return;
        }
        if let Some(lead) = atom.lead {
            self.out.comment_out(lead.text(self.old));
        }
        match &node.kind {
            NodeKind::Command(command) if has_text_args(command, &self.text_macros) => {
                let spec =
                    lookup(&self.text_macros, &command.name).expect("checked by has_text_args");
                let mut cursor = node.span.start;
                for arg in &command.args {
                    if holds_text(&spec, self.old, arg) {
                        cursor = self.deleted_inside(cursor..arg.inner.start, &arg.body, cx);
                        cursor = cursor.max(arg.inner.end);
                    }
                }
                // The whitespace after the command is kept, so that a restored
                // `\item` does not run into the next word.
                self.out.comment_out(&self.old[cursor..atom.span().end]);
            }
            NodeKind::Group(group) if group.close.is_some() => {
                self.deleted_inside(group.open.clone(), &group.body, cx);
                let close = group.close.clone().expect("checked above");
                self.out
                    .comment_out(&self.old[close.start..atom.span().end]);
            }
            NodeKind::Env(env)
                if env.end.is_some()
                    && matches!(
                        commands::environment(&env.name),
                        EnvClass::Transparent | EnvClass::List
                    ) =>
            {
                let end = env.end.clone().expect("checked above");
                self.deleted_inside(env.begin.clone(), &env.body, cx);
                self.out.comment_out(&self.old[end.start..atom.span().end]);
            }
            NodeKind::Env(env)
                if env.end.is_some()
                    && commands::environment(&env.name) == EnvClass::Math
                    && !(self.preamble.amsmath_removed && needs_amsmath(&env.name)) =>
            {
                let math = DeletedMath {
                    open: env.begin.clone(),
                    close: env.end.clone().expect("checked above").start..atom.span().end,
                    unnumbered: unnumbered_math(&env.name),
                    args: env.args.first().map_or(env.begin.end, |a| a.span.start)..env.begin.end,
                };
                self.deleted_math(math, &env.body, cx);
            }
            NodeKind::DisplayMath(display) if display.close.is_some() => {
                let math = DeletedMath {
                    open: display.open.clone(),
                    close: display.close.clone().expect("checked above").start..atom.span().end,
                    unnumbered: "displaymath".to_owned(),
                    args: display.open.end..display.open.end,
                };
                self.deleted_math(math, &display.body, cx);
            }
            NodeKind::Space => {}
            _ => self
                .out
                .comment_out(&self.old[node.span.start..atom.span().end]),
        }
    }
}

/// The parts of a deleted display equation, for [`Differ::deleted_math`].
struct DeletedMath {
    /// `\begin{name}` with its arguments, or `\[` or `$$`.
    open: Range<usize>,
    /// `\end{name}`, `\]` or `$$`, and the whitespace after it.
    close: Range<usize>,
    /// The environment that shows the old equation without a number.
    unnumbered: String,
    /// The arguments after `\begin{name}`, such as `{2}` for `alignat`.
    args: Range<usize>,
}

/// Returns true for display environments that amsmath defines, as opposed
/// to those that LaTeX itself has.
fn needs_amsmath(name: &str) -> bool {
    !matches!(name, "equation" | "eqnarray" | "eqnarray*" | "displaymath")
}

/// Returns an environment that typesets like `name` but without equation
/// numbers.
fn unnumbered_math(name: &str) -> String {
    match name {
        "equation" | "equation*" | "displaymath" => "displaymath".to_owned(),
        _ if name.ends_with('*') => name.to_owned(),
        _ => format!("{name}*"),
    }
}

/// Splits the body of display mathematics into cells. Each cell comes with
/// the `&` or `\\` that ends it, if any.
fn math_cells(body: &[Node]) -> Vec<(&[Node], Option<&Node>)> {
    let mut cells = Vec::new();
    let mut start = 0;
    for (i, node) in body.iter().enumerate() {
        if node.kind == NodeKind::AlignTab || node.is_command("\\") {
            cells.push((&body[start..i], Some(node)));
            start = i + 1;
        }
    }
    cells.push((&body[start..], None));
    cells
}

/// A part of a cell of display mathematics.
enum MathPiece<'n> {
    /// Mathematics that can be wrapped in `\DIFadd` or `\DIFdel`.
    Text(&'n [Node]),
    /// A comment, or a command that must stay outside markup because it
    /// has to come first in a row or has side effects, such as `\label`.
    Control(&'n Node),
}

fn math_pieces(cell: &[Node]) -> Vec<MathPiece<'_>> {
    let is_control = |node: &Node| {
        node.kind == NodeKind::Comment
            || node.as_command().is_some_and(|c| {
                matches!(
                    c.name.as_str(),
                    "label"
                        | "nonumber"
                        | "notag"
                        | "tag"
                        | "intertext"
                        | "shortintertext"
                        | "hline"
                        | "noalign"
                        | "displaybreak"
                        | "vspace"
                )
            })
    };
    let mut pieces = Vec::new();
    let mut start = 0;
    for (i, node) in cell.iter().enumerate() {
        if is_control(node) {
            if start < i {
                pieces.push(MathPiece::Text(&cell[start..i]));
            }
            pieces.push(MathPiece::Control(node));
            start = i + 1;
        }
    }
    if start < cell.len() {
        pieces.push(MathPiece::Text(&cell[start..]));
    }
    // `\left` and `\right` must stay in the same group. If separating the
    // control commands would split such a pair, the cell stays whole.
    let balanced = pieces.iter().all(|piece| match piece {
        MathPiece::Text(nodes) => {
            let count = |name| nodes.iter().filter(|n| n.is_command(name)).count();
            count("left") == count("right")
        }
        MathPiece::Control(_) => true,
    });
    if balanced {
        pieces
    } else {
        vec![MathPiece::Text(cell)]
    }
}

/// Splits `nodes` into leading whitespace, the rest, and trailing whitespace.
fn trim_spaces(nodes: &[Node]) -> (&[Node], &[Node], &[Node]) {
    let is_space = |n: &Node| n.kind == NodeKind::Space;
    let start = nodes
        .iter()
        .position(|n| !is_space(n))
        .unwrap_or(nodes.len());
    let end = nodes
        .iter()
        .rposition(|n| !is_space(n))
        .map_or(start, |i| i + 1);
    (&nodes[..start], &nodes[start..end], &nodes[end..])
}
