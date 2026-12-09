//! Comparison rules for citations, fine mathematics, lists, and tables.

use std::ops::Range;

use similar::{Algorithm, DiffTag};

use crate::align::{Pair, Region, align, diff_slices, key_similarity, regions};
use crate::markup::{Context, LINKS_NEXT};
use crate::math;
use crate::parse::{Node, NodeKind};

use super::keys::{arg_key, citation_keys, is_key_citation, leaves, node_key, seq_key};
use super::{Atom, Differ, atoms, start_of};

impl Differ<'_> {
    /// Returns true if two table rows can be compared cell by cell. That is
    /// not the case if a `\multicolumn` was added, removed or changed,
    /// because `\multicolumn` must come first in its cell.
    fn same_cell_layout(&self, old: &[Node], new: &[Node]) -> bool {
        let layout = |src: &str, row: &[Node]| -> Vec<Option<String>> {
            row.split(|n| n.kind == NodeKind::AlignTab)
                .map(|cell| {
                    // Rules such as `\hline` may come before the first cell.
                    let first = cell.iter().find(|n| {
                        !matches!(n.kind, NodeKind::Space | NodeKind::Comment) && !is_rule(n)
                    })?;
                    let command = first.as_command().filter(|c| c.name == "multicolumn")?;
                    let format: Vec<String> = command
                        .args
                        .iter()
                        .take(2)
                        .map(|a| arg_key(src, a))
                        .collect();
                    Some(format.join("|"))
                })
                .collect()
        };
        layout(self.old, old) == layout(self.new, new)
    }

    // --- Citations key by key ---------------------------------------------------

    /// Writes a changed citation key by key (see
    /// [`crate::CitationMarkup::Keys`]). Returns false, without writing
    /// anything, if the pair cannot be marked that way. It is then shown
    /// whole.
    ///
    /// For `\cite{a,b} ` → `\cite{a,c} ` the output is:
    ///
    /// ```tex
    /// \DIFdelbegin %DIFDELCMD < \cite{a,b} %%%
    /// \DIFdelend %
    /// \DIFcitekeys{\cite{a}\DIFdelFL{\cite{b}}\DIFaddFL{\cite{c}} }{%DIFAUXCMD
    /// \DIFaddbegin \DIFaddFL{\cite{a,c} }\DIFaddend %
    /// }%DIFAUXCMD
    /// ```
    ///
    /// The old citation is commented out in the deleted region and the new
    /// one is live in the added region, so latexrevise gives back each
    /// version. `\DIFcitekeys` typesets its first argument, the citation
    /// split by key, and drops the second. The lines that only hold the
    /// wrapper end in `%DIFAUXCMD`, so latexrevise removes them in both
    /// modes. The space after the citation goes with each version.
    pub(super) fn modified_citation(&mut self, old: &Atom, new: &Atom, cx: Context) -> bool {
        let (Some(o), Some(n)) = (old.node.as_command(), new.node.as_command()) else {
            return false;
        };
        if !is_key_citation(&n.name)
            || o.name != n.name
            || o.is_starred(self.old) != n.is_starred(self.new)
            || !self.may_show_deleted(old.node.text(self.old))
        {
            return false;
        }
        let (Some(old_keys), Some(new_keys)) =
            (citation_keys(self.old, o), citation_keys(self.new, n))
        else {
            return false;
        };

        let head = &self.new[n.head.clone()];
        let cite = |keys: &[String]| format!("{head}{{{}}}", keys.join(","));
        let mut display = String::new();
        let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, self.budget);
        for op in &ops {
            let (old_range, new_range) = (op.old_range(), op.new_range());
            if op.tag() == DiffTag::Equal {
                display.push_str(&cite(&new_keys[new_range]));
                continue;
            }
            // Citations are links, so their colour is always set (see
            // `Writer::open_added`). The display copy is on a line that
            // latexrevise removes, so `\DIFlinksnext` can go on that line.
            if !old_range.is_empty() {
                let keys = cite(&old_keys[old_range]);
                display.push_str(&format!("{LINKS_NEXT}\\DIFdelFL{{{keys}}}"));
            }
            if !new_range.is_empty() {
                let keys = cite(&new_keys[new_range]);
                display.push_str(&format!("{LINKS_NEXT}\\DIFaddFL{{{keys}}}"));
            }
        }
        // The display copy sits on one line, so a line break after the
        // citation becomes a space there.
        if new.trail.is_some() {
            display.push(' ');
        }

        let wrapper = Context { float: true };
        self.out.begin_deleted(cx);
        self.out.comment_out(&self.old[old.span()]);
        self.out.end_deleted(cx);
        self.out
            .auxiliary_line(&format!("\\DIFcitekeys{{{display}}}{{"));
        self.out.begin_added(cx);
        // This copy of the citation is never typeset, so its links need no
        // colour.
        self.out.open_added(wrapper, "");
        self.raw_new(new.span());
        self.out.close();
        self.out.end_added(cx);
        self.out.auxiliary_line("}");
        true
    }

    // --- Fine markup inside mathematics -------------------------------------------

    /// Compares two versions of the body of an equation term by term (see
    /// [`crate::math`]) and writes the new equation with `open` and `close`
    /// around it. Returns false, without writing anything, if the equation
    /// cannot be marked term by term or changed too much.
    pub(super) fn fine_math_body(
        &mut self,
        old_body: Range<usize>,
        new_body: Range<usize>,
        env: Option<&str>,
        open: Range<usize>,
        close: Range<usize>,
    ) -> bool {
        let Some(analysis) =
            math::analyse(self.old, old_body, self.new, new_body, env, self.budget)
        else {
            return false;
        };
        if analysis.similarity < math::THRESHOLD {
            return false;
        }
        self.raw_new(open);
        self.write_math(&analysis.ops);
        self.copy_math(close);
        true
    }

    /// Writes the steps of a term-by-term comparison. Neighbouring deletions
    /// form one deleted region and neighbouring additions one added region.
    fn write_math(&mut self, ops: &[math::Op]) {
        let cx = Context::math();
        let mut i = 0;
        while i < ops.len() {
            if let math::Op::Copy(range) = &ops[i] {
                self.copy_math(range.clone());
                i += 1;
                continue;
            }
            let deletion = ops[i].is_deletion();
            let len = ops[i..]
                .iter()
                .take_while(|op| !matches!(op, math::Op::Copy(_)) && op.is_deletion() == deletion)
                .count();
            let region = &ops[i..i + len];
            i += len;
            if deletion {
                let place = ops[i..]
                    .iter()
                    .find_map(math::Op::new_start)
                    .unwrap_or_else(|| self.out.source_end());
                self.out.point(place);
                self.out.begin_deleted(cx);
                for op in region {
                    match op {
                        math::Op::Delete(range) => {
                            let text = &self.old[range.clone()];
                            if self.may_show_deleted(text) {
                                self.out.open_deleted(cx, text);
                                self.out.raw(text);
                                self.out.close();
                            } else {
                                self.out.comment_out(text);
                            }
                        }
                        math::Op::DeleteHidden(range) => {
                            self.out.comment_out(&self.old[range.clone()]);
                        }
                        // The auxiliary line comes first: latexrevise joins
                        // a restored `%DIFDELCMD` line with the line after
                        // it, and then removes that line if it ends in
                        // `%DIFAUXCMD`.
                        math::Op::DeleteSeparator { old, live } => {
                            self.out.auxiliary_line(live);
                            self.out.comment_out(&self.old[old.clone()]);
                        }
                        math::Op::DeleteAux(command) => self.out.auxiliary_line(command),
                        _ => unreachable!("the region holds deletions only"),
                    }
                }
                self.out.end_deleted(cx);
            } else {
                self.out.begin_added(cx);
                for op in region {
                    match op {
                        math::Op::Add(range) => {
                            self.out.open_added(cx, &self.new[range.clone()]);
                            self.raw_new(range.clone());
                            self.out.close();
                        }
                        math::Op::AddRaw(range) => self.raw_new(range.clone()),
                        _ => unreachable!("the region holds additions only"),
                    }
                }
                self.out.end_added(cx);
            }
        }
    }

    /// Copies source of the new version inside an equation. Right after a
    /// commented-out line, a line break at the start of `range` is left
    /// out, because together with the line break of the comment it would
    /// form a blank line, which is an error inside mathematics.
    fn copy_math(&mut self, range: Range<usize>) {
        let mut start = range.start;
        if self.out.ends_after_comment_line() {
            let text = &self.new[range.clone()];
            let space = text.len() - text.trim_start_matches([' ', '\t']).len();
            if text[space..].starts_with('\n') {
                start += space + 1;
            } else if text[space..].starts_with("\r\n") {
                start += space + 2;
            }
        }
        if start < range.end {
            self.raw_new(start..range.end);
        }
    }

    /// The context for the markup inside an equation that is shown whole.
    /// In fine mode it is [`Context::math`], so that deleted equations are
    /// crossed out like deleted terms.
    pub(super) fn whole_math_context(&self, cx: Context) -> Context {
        if self.fine_math() {
            Context::math()
        } else {
            cx
        }
    }

    // --- Lists -----------------------------------------------------------------

    /// Compares the bodies of two lists item by item. A deleted item before
    /// the first remaining item is commented out entirely, because text
    /// before the first `\item` is an error in LaTeX.
    pub(super) fn diff_list(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let (old_head, old_items) = split_items(old);
        let (new_head, new_items) = split_items(new);
        self.diff_blocks(old_head, new_head, cx);

        let old_keys: Vec<String> = old_items.iter().map(|i| seq_key(self.old, i)).collect();
        let new_keys: Vec<String> = new_items.iter().map(|i| seq_key(self.new, i)).collect();
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.budget);

        let mut item_written = false;
        for region in regions(&ops) {
            match region {
                Region::Equal { new, .. } => {
                    for item in &new_items[new] {
                        self.copy_nodes(item);
                        item_written = true;
                    }
                }
                Region::Change { old, new } => {
                    let all_new_items = &new_items;
                    let old_items = &old_items[old];
                    let new_items = &new_items[new.clone()];
                    let fine_math = self.fine_math();
                    let old_leaves: Vec<Vec<&str>> = old_items
                        .iter()
                        .map(|i| leaves(self.old, i, fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_items
                        .iter()
                        .map(|i| leaves(self.new, i, fine_math))
                        .collect();
                    let budget = self.budget;
                    let pairs = align(old_items.len(), new_items.len(), |i, j| {
                        key_similarity(&old_leaves[i], &new_leaves[j], budget)
                    });
                    let following = all_new_items.get(new.end).and_then(|i| start_of(i));
                    let places =
                        self.deletion_places(new_items.iter().map(|i| start_of(i)), following);
                    let mut next_new = 0;
                    for pair in pairs {
                        match pair {
                            Pair::Both(i, j) => {
                                self.modified_item(old_items[i], new_items[j], cx);
                                item_written = true;
                                next_new = j + 1;
                            }
                            Pair::New(j) => {
                                self.added_atoms(&atoms(new_items[j]), cx);
                                item_written = true;
                                next_new = j + 1;
                            }
                            Pair::Old(i) => {
                                self.out.point(places[next_new]);
                                self.deleted_atoms(&atoms(old_items[i]), cx, item_written);
                            }
                        }
                    }
                }
            }
        }
    }

    fn modified_item(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let (old_item, new_item) = (&old[0], &new[0]);
        let compared = match (&old_item.kind, &new_item.kind) {
            (NodeKind::Command(o), NodeKind::Command(n))
                if node_key(self.old, old_item) != node_key(self.new, new_item) =>
            {
                self.modified_command(o, new_item, n, cx)
            }
            _ => false,
        };
        if !compared {
            self.raw_new(new_item.span.clone());
        }
        self.diff_blocks(&old[1..], &new[1..], cx);
    }

    // --- Tables ----------------------------------------------------------------

    /// Compares the bodies of two tables row by row. Markup never crosses a
    /// cell boundary. Deleted rows are commented out, because showing them
    /// would add rows to the new table.
    pub(super) fn diff_table(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let old_rows = split_rows(old);
        let new_rows = split_rows(new);
        let old_keys: Vec<String> = old_rows.iter().map(|r| row_key(self.old, r)).collect();
        let new_keys: Vec<String> = new_rows.iter().map(|r| row_key(self.new, r)).collect();
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.budget);

        for region in regions(&ops) {
            match region {
                Region::Equal { new, .. } => {
                    for row in &new_rows[new] {
                        self.copy_nodes(row);
                    }
                }
                Region::Change { old, new } => {
                    let all_new_rows = &new_rows;
                    let old_rows = &old_rows[old];
                    let new_rows = &new_rows[new.clone()];
                    let fine_math = self.fine_math();
                    let old_leaves: Vec<Vec<&str>> = old_rows
                        .iter()
                        .map(|r| leaves(self.old, r, fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_rows
                        .iter()
                        .map(|r| leaves(self.new, r, fine_math))
                        .collect();
                    let budget = self.budget;
                    let pairs = align(old_rows.len(), new_rows.len(), |i, j| {
                        if cell_count(old_rows[i]) == cell_count(new_rows[j]) {
                            key_similarity(&old_leaves[i], &new_leaves[j], budget)
                        } else {
                            0.0
                        }
                    });
                    let following = all_new_rows.get(new.end).and_then(|r| start_of(r));
                    let places =
                        self.deletion_places(new_rows.iter().map(|r| start_of(r)), following);
                    let mut next_new = 0;
                    for pair in pairs {
                        match pair {
                            Pair::Both(i, j) if self.same_cell_layout(old_rows[i], new_rows[j]) => {
                                self.modified_row(old_rows[i], new_rows[j], cx);
                                next_new = j + 1;
                            }
                            Pair::Both(i, j) => {
                                self.out.point(places[j]);
                                self.deleted_atoms(&atoms(old_rows[i]), cx, false);
                                self.added_atoms(&atoms(new_rows[j]), cx);
                                next_new = j + 1;
                            }
                            Pair::New(j) => {
                                self.added_atoms(&atoms(new_rows[j]), cx);
                                next_new = j + 1;
                            }
                            Pair::Old(i) => {
                                self.out.point(places[next_new]);
                                self.deleted_atoms(&atoms(old_rows[i]), cx, false);
                            }
                        }
                    }
                }
            }
        }
    }

    fn modified_row(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let old_cells: Vec<&[Node]> = old.split(|n| n.kind == NodeKind::AlignTab).collect();
        let new_cells: Vec<&[Node]> = new.split(|n| n.kind == NodeKind::AlignTab).collect();
        let tabs = new.iter().filter(|n| n.kind == NodeKind::AlignTab);
        let mut tabs = tabs.map(|n| n.span.clone());
        for (k, (o, n)) in old_cells.iter().zip(&new_cells).enumerate() {
            if k > 0 {
                let tab = tabs.next().expect("one tab between each pair of cells");
                self.raw_new(tab);
            }
            self.diff_inline(o, n, cx);
        }
    }
}

/// Returns true for a horizontal rule in a table, which comes before the
/// cells of a row.
fn is_rule(node: &Node) -> bool {
    node.as_command().is_some_and(|c| {
        matches!(
            c.name.as_str(),
            "hline" | "cline" | "toprule" | "midrule" | "bottomrule" | "cmidrule" | "addlinespace"
        )
    })
}

/// Splits a list body into the part before the first `\item` and the items.
fn split_items(body: &[Node]) -> (&[Node], Vec<&[Node]>) {
    let starts: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, n)| n.is_command("item"))
        .map(|(i, _)| i)
        .collect();
    let Some(&first) = starts.first() else {
        return (body, Vec::new());
    };
    let items = starts
        .iter()
        .zip(starts.iter().skip(1).copied().chain([body.len()]))
        .map(|(&start, end)| &body[start..end])
        .collect();
    (&body[..first], items)
}

/// Splits a table body into rows. Each row ends with its `\\`, and whitespace
/// after the `\\` belongs to the next row.
fn split_rows(body: &[Node]) -> Vec<&[Node]> {
    let mut rows = Vec::new();
    let mut start = 0;
    for (i, node) in body.iter().enumerate() {
        if node.is_command("\\") || node.is_command("tabularnewline") {
            rows.push(&body[start..=i]);
            start = i + 1;
        }
    }
    if start < body.len() {
        rows.push(&body[start..]);
    }
    rows
}

/// Compares rows without their final `\\`, so that adding a row after the
/// last one does not make the old last row look changed.
fn row_key(src: &str, row: &[Node]) -> String {
    let content = match row.last() {
        Some(last) if last.is_command("\\") || last.is_command("tabularnewline") => {
            &row[..row.len() - 1]
        }
        _ => row,
    };
    seq_key(src, content)
}

fn cell_count(row: &[Node]) -> usize {
    1 + row.iter().filter(|n| n.kind == NodeKind::AlignTab).count()
}
