//! Compares two parsed documents and writes the marked-up result.
//!
//! The comparison works top-down:
//!
//! 1. A sequence of nodes is split into blocks at paragraph breaks. Blocks
//!    are matched with the Patience algorithm, which finds unchanged
//!    paragraphs quickly even in long documents.
//! 2. Blocks that changed are paired with the most similar block of the same
//!    kind. Unpaired blocks are shown as wholly added or deleted.
//! 3. Inside a pair of blocks, the atoms (words, commands, groups, and so on)
//!    are compared with the Myers algorithm.
//! 4. Where a command, group or environment changed but kept its shape, the
//!    comparison continues inside it. Lists, tables and floats each have
//!    their own rules so that the output stays valid LaTeX.
//!
//! Unchanged parts of the new document are always copied byte for byte.

mod containers;
mod emit;
pub(crate) mod keys;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use similar::{Algorithm, DiffTag};

use crate::align::{
    Budget, Keyed, Pair, Region, align, diff_slices, key_similarity, regions, similarity,
};
use crate::commands::{self, EnvClass, Safety};
use crate::graphics::OldImage;
use crate::graphics::pairing::{Mark, Marks};
use crate::markup::{Context, Writer};
use crate::parse::{ArgKind, Command, Env, Node, NodeKind};

use self::keys::{Shape, arg_key, atom_keys, holds_text, is_colour_only, leaves, seq_key, shape};

/// Differences between the old and new preambles that decide which deleted
/// commands and environments may still be typeset in the output.
#[derive(Debug, Default)]
struct PreambleDiff {
    /// Commands that the old preamble defines and the new one does not.
    /// Deleted text that uses them is commented out instead of shown,
    /// because the output has the new preamble.
    removed_macros: HashSet<String>,
    /// The old preamble loads amsmath and the new one does not. Deleted
    /// equations that need amsmath are then commented out.
    amsmath_removed: bool,
    /// Packages that the new preamble loads.
    new_packages: HashSet<String>,
    /// Packages that the old preamble loads and the new one does not.
    /// Deleted commands from those packages are commented out.
    removed_packages: HashSet<String>,
    /// In the new version, `\autocite` puts citations in footnotes, so a
    /// deleted one is commented out.
    autocite_footnotes: bool,
}

impl PreambleDiff {
    fn new(old: &commands::PreambleInfo, new: &commands::PreambleInfo) -> Self {
        let removed_macros = old
            .defined_commands
            .difference(&new.defined_commands)
            .cloned()
            .collect();
        let amsmath_removed =
            commands::has_amsmath(&old.packages) && !commands::has_amsmath(&new.packages);
        let removed_packages = old.packages.difference(&new.packages).cloned().collect();
        Self {
            removed_macros,
            amsmath_removed,
            new_packages: new.packages.clone(),
            removed_packages,
            autocite_footnotes: new.autocite_footnotes,
        }
    }
}

/// Compares old and new documents and writes the result.
pub struct Differ<'a> {
    old: &'a str,
    new: &'a str,
    options: &'a crate::Options,
    pub out: Writer,
    /// Time budget for alignment searches across this comparison.
    budget: Budget,
    preamble: PreambleDiff,
    /// The document's own macros with a text argument
    /// (see [`crate::TextCommand`]).
    text_macros: TextMacros,
    /// These are the new images that get a frame.
    marks: Marks,
    /// This becomes true once the output uses the commands that frame an
    /// image, so that the preamble extension must define them.
    pub uses_graphics: bool,
    /// This is the directory for copies of old images, when the old image is
    /// shown next to the new one.
    old_images_dir: Option<String>,
    /// These are the copies of old images that the output shows.
    pub old_images: Vec<OldImage>,
}

/// What the document itself says about its commands.
#[derive(Debug, Default)]
struct TextMacros {
    /// Its own macros with a text argument, by name.
    text: HashMap<String, commands::Spec>,
    /// The commands that its new preamble defines.
    defined: HashSet<String>,
}

/// Looks up `\name` among the commands that difftexr knows, and then among
/// the document's own macros with a text argument. Front matter commands
/// have common names, such as `\state`, so one that the document defines
/// itself is not taken for front matter.
fn lookup(macros: &TextMacros, name: &str) -> Option<commands::Spec> {
    commands::command(name)
        .filter(|spec| !(spec.safety == Safety::FrontMatter && macros.defined.contains(name)))
        .or_else(|| macros.text.get(name).copied())
}

/// A node together with the whitespace that follows it.
///
/// Attaching whitespace to the preceding word means that the space after a
/// changed word goes inside `\DIFadd{...}`, where TeX cannot drop it.
#[derive(Debug, Clone, Copy)]
struct Atom<'n> {
    /// Whitespace before the node. It is only set where one version has a
    /// space before a change and the other does not. The space then belongs
    /// to the change.
    lead: Option<&'n Node>,
    node: &'n Node,
    trail: Option<&'n Node>,
}

impl Atom<'_> {
    fn span(&self) -> Range<usize> {
        let start = self.lead.map_or(self.node.span.start, |l| l.span.start);
        start..self.trail.map_or(self.node.span.end, |t| t.span.end)
    }

    fn is_blank(&self) -> bool {
        matches!(
            self.node.kind,
            NodeKind::Space | NodeKind::ParBreak | NodeKind::Comment
        )
    }
}

fn atoms(nodes: &[Node]) -> Vec<Atom<'_>> {
    let mut atoms: Vec<Atom> = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.kind == NodeKind::Space
            && let Some(last) = atoms.last_mut()
            && last.trail.is_none()
        {
            last.trail = Some(node);
            continue;
        }
        atoms.push(Atom {
            lead: None,
            node,
            trail: None,
        });
    }
    atoms
}

/// Returns where a run of nodes starts in its source.
fn start_of(nodes: &[Node]) -> Option<usize> {
    nodes.first().map(|n| n.span.start)
}

/// Rough kind of a paragraph-sized block. Blocks are only paired with
/// blocks of the same kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind<'n> {
    Env(&'n str),
    Command(&'n str),
    Text,
}

/// Paragraph-sized pieces of a node sequence.
struct Block<'n> {
    nodes: &'n [Node],
    /// The paragraph break after the block, if any.
    sep: Option<&'n Node>,
    key: String,
    kind: BlockKind<'n>,
}

impl Block<'_> {
    /// Where the block, or else its paragraph break, starts in its source.
    fn start(&self) -> Option<usize> {
        start_of(self.nodes).or(self.sep.map(|s| s.span.start))
    }
}

/// The paragraph breaks after the last paragraph written so far, which are
/// written only once it is known what follows them.
#[derive(Debug, Default)]
struct Breaks {
    /// The old version has a break here.
    old: bool,
    /// The new version has a break here, and the range is its source.
    new: Option<Range<usize>>,
}

impl Breaks {
    /// Records the breaks after a paragraph that both versions have.
    fn after_both(&mut self, old: &Block, new: &Block) {
        self.old = old.sep.is_some();
        self.new = new.sep.map(|s| s.span.clone());
    }
}

fn blocks<'n>(src: &str, nodes: &'n [Node]) -> Vec<Block<'n>> {
    let mut blocks = Vec::new();
    let mut start = 0;
    for (i, node) in nodes.iter().enumerate() {
        if node.kind == NodeKind::ParBreak {
            blocks.push(make_block(src, &nodes[start..i], Some(node)));
            start = i + 1;
        }
    }
    if start < nodes.len() {
        blocks.push(make_block(src, &nodes[start..], None));
    }
    blocks
}

fn make_block<'n>(src: &str, nodes: &'n [Node], sep: Option<&'n Node>) -> Block<'n> {
    let first = nodes
        .iter()
        .find(|n| !matches!(n.kind, NodeKind::Space | NodeKind::Comment));
    let kind = match first.map(|n| &n.kind) {
        Some(NodeKind::Env(env)) => BlockKind::Env(&env.name),
        Some(NodeKind::Command(c))
            if commands::command(&c.name).is_some_and(|s| s.args == "oM") =>
        {
            BlockKind::Command(&c.name)
        }
        _ => BlockKind::Text,
    };
    Block {
        nodes,
        sep,
        key: seq_key(src, nodes),
        kind,
    }
}

/// Which version of the document a piece of source comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Old,
    New,
}

// --- The differ ----------------------------------------------------------------

impl<'a> Differ<'a> {
    pub fn new(old: &'a str, new: &'a str, options: &'a crate::Options, budget: Budget) -> Self {
        let mut differ = Self {
            old,
            new,
            options,
            out: Writer::default(),
            budget,
            preamble: PreambleDiff::default(),
            text_macros: TextMacros::default(),
            marks: Marks::default(),
            uses_graphics: false,
            old_images_dir: None,
            old_images: Vec::new(),
        };
        for m in &options.text_commands {
            differ.insert_text_macro(&m.name, m.args, m.text_arg);
        }
        // Commands that either version defines, in its preamble or its body,
        // may make links.
        differ
            .out
            .add_document_commands(commands::document_commands(old));
        differ
            .out
            .add_document_commands(commands::document_commands(new));
        differ
    }

    /// Frames the new images in `marks`. With `old_images_dir`, an image whose
    /// file changed is shown next to a copy of the old one in that directory.
    pub fn set_marks(&mut self, marks: Marks, old_images_dir: Option<String>) {
        self.marks = marks;
        self.old_images_dir = old_images_dir;
    }

    pub fn set_preamble(&mut self, old: &commands::PreambleInfo, new: &commands::PreambleInfo) {
        for (name, count, text_arg) in &new.text_macros {
            self.insert_text_macro(name, *count, *text_arg);
        }
        self.text_macros.defined = new.defined_commands.clone();
        // Front matter is compared on its own, without the preamble, so the
        // commands that the preambles define are added here as well.
        self.out
            .add_document_commands(old.defined_commands.iter().cloned());
        self.out
            .add_document_commands(new.defined_commands.iter().cloned());
        self.preamble = PreambleDiff::new(old, new);
    }

    /// Treats the argument of a macro as text. A macro that difftexr knows
    /// already, or one with more than nine arguments, is left alone.
    fn insert_text_macro(&mut self, name: &str, args: usize, text_arg: usize) {
        if let Some(spec) = commands::text_macro(args, text_arg) {
            self.text_macros.text.entry(name.to_owned()).or_insert(spec);
        }
    }

    fn fine_math(&self) -> bool {
        self.options.math_markup == crate::MathMarkup::Fine
    }

    fn citation_keys(&self) -> bool {
        self.options.citation_markup == crate::CitationMarkup::Keys
    }

    fn underline_style(&self) -> bool {
        self.options.style == crate::Style::Underline
    }

    /// Writes source of the new version. An image inside it that gets a
    /// frame (see [`crate::graphics::pairing`]) is written with its markup.
    fn raw_new(&mut self, range: Range<usize>) {
        // Inside `\DIFadd{...}` the prefix line cannot stand, so the image
        // is copied without a frame there.
        let marks: Vec<Mark> = if self.out.in_wrapper() {
            Vec::new()
        } else {
            self.marks.within(range.clone()).cloned().collect()
        };
        let mut cursor = range.start;
        for mark in marks {
            let in_added = self.out.in_added();
            // An image inside the options of another one was written with it.
            let nested = mark.command.start < cursor;
            let wanted = if in_added {
                mark.when_added
            } else {
                mark.when_shared
            };
            if nested || !wanted {
                continue;
            }
            self.out.copy(&self.new[cursor..mark.command.start], cursor);
            let space = mark.command.end..mark.span.end.min(range.end);
            if in_added {
                self.prefixed_image(&mark, space.clone());
            } else {
                self.changed_image(&mark, space.clone());
            }
            cursor = space.end;
        }
        self.out.copy(&self.new[cursor..range.end], cursor);
    }

    /// Writes an image inside an added region, with a frame:
    ///
    /// ```tex
    /// %
    /// \DIFgraphicsnext%DIFAUXCMD
    /// \DIFaddFL{\includegraphics{fig}}
    /// ```
    fn prefixed_image(&mut self, mark: &Mark, space: Range<usize>) {
        self.uses_graphics = true;
        self.out.auxiliary_line("\\DIFgraphicsnext");
        // An image command makes no link, so no `\DIFlinksnext` comes
        // between `\DIFgraphicsnext` and the `\DIFaddFL` that ends it.
        self.out.open_added(Context { float: true }, "");
        self.out
            .copy(&self.new[mark.command.clone()], mark.command.start);
        self.out.close();
        self.out.copy(&self.new[space.clone()], space.start);
    }

    /// Writes an image whose line stayed the same while its file changed.
    /// The old command is shown as deleted, and the new one as added with a
    /// frame:
    ///
    /// ```tex
    /// \DIFdelbegin %DIFDELCMD < \includegraphics{fig} %%%
    /// \DIFdelend \DIFaddbegin %
    /// \DIFgraphicsnext%DIFAUXCMD
    /// \DIFaddFL{\includegraphics{fig}}\DIFaddFL{ }\DIFaddend
    /// ```
    ///
    /// The space after the image goes with each version but outside the
    /// frame, because a space inside the frame's box could neither break a
    /// line nor stretch.
    fn changed_image(&mut self, mark: &Mark, space: Range<usize>) {
        self.uses_graphics = true;
        let cx = Context {
            float: mark.in_float,
        };
        let wrapper = Context { float: true };
        self.out.point(mark.command.start);
        // The text is the same in both versions here, so the deleted copy is
        // the text that is written as added, with the same spaces.
        self.out.begin_deleted(cx);
        self.out
            .comment_out(&self.new[mark.command.start..space.end]);
        self.out.end_deleted(cx);
        // The prefix line stands inside the added region, which declining the
        // change removes as a whole. Between the deleted and the added region
        // it would make latexrevise join the restored command with what
        // follows.
        self.out.begin_added(cx);
        let both = self.old_images_dir.clone().zip(mark.old_file.clone());
        match both {
            Some((dir, old)) => {
                let name = format!("{}{}", old.digest, old.extension);
                let options = old_options(&mark.options, mark.starred);
                let options = if options.is_empty() {
                    String::new()
                } else {
                    format!("[{options}]")
                };
                self.out.auxiliary_line(&format!(
                    "\\DIFgraphicsboth{{\\DIFgraphicsold{options}{{{dir}/{name}}}}}"
                ));
                if !self.old_images.iter().any(|image| image.name == name) {
                    self.old_images.push(OldImage {
                        source: old.path,
                        digest: old.digest,
                        name,
                    });
                }
            }
            None => self.out.auxiliary_line("\\DIFgraphicsnext"),
        }
        // As in `prefixed_image`, the image makes no link.
        self.out.open_added(wrapper, "");
        self.out
            .copy(&self.new[mark.command.clone()], mark.command.start);
        self.out.close();
        if !space.is_empty() {
            self.out.open_added(wrapper, "");
            self.out.copy(&self.new[space.clone()], space.start);
            self.out.close();
        }
        self.out.end_added(cx);
    }

    /// Returns, for each new item of a changed region and for the end of the
    /// region, the place in the new version where deleted items before it
    /// belong. `starts` gives where each new item starts, and `following`
    /// where the item after the region starts.
    fn deletion_places(
        &self,
        starts: impl Iterator<Item = Option<usize>>,
        following: Option<usize>,
    ) -> Vec<usize> {
        let mut places: Vec<Option<usize>> = starts.collect();
        places.push(following);
        // An item without a known start takes the start of the item after it.
        let mut next = self.out.source_end();
        let mut resolved = vec![0; places.len()];
        for (i, place) in places.iter().enumerate().rev() {
            if let Some(place) = place {
                next = *place;
            }
            resolved[i] = next;
        }
        resolved
    }

    /// Writes the source of a run of nodes of the new version.
    fn copy_nodes(&mut self, nodes: &[Node]) {
        if let (Some(first), Some(last)) = (nodes.first(), nodes.last()) {
            self.raw_new(first.span.start..last.span.end);
        }
    }

    /// Writes source of either version.
    fn write_source(&mut self, side: Side, range: Range<usize>) {
        match side {
            Side::New => self.raw_new(range),
            Side::Old => self.out.raw(&self.old[range]),
        }
    }

    fn source(&self, side: Side) -> &'a str {
        match side {
            Side::Old => self.old,
            Side::New => self.new,
        }
    }

    /// Returns true if the node can go inside `\DIFadd{...}` or
    /// `\DIFdel{...}`.
    fn wrappable(&self, node: &Node) -> bool {
        self.wrappable_at(node, true)
    }

    /// Like [`Differ::wrappable`]. `top` is false for nodes inside an
    /// argument or group, where a colour-only command cannot get its own
    /// markup.
    fn wrappable_at(&self, node: &Node, top: bool) -> bool {
        match &node.kind {
            NodeKind::Word | NodeKind::Other | NodeKind::Space | NodeKind::Symbol => true,
            NodeKind::InlineMath(math) => math.close.is_some(),
            NodeKind::Command(command) => {
                let closed = command
                    .args
                    .iter()
                    .all(|arg| arg.kind != ArgKind::Verbatim && arg.is_closed());
                let Some(spec) = lookup(&self.text_macros, &command.name) else {
                    return false;
                };
                match spec.safety {
                    Safety::Safe => {
                        closed
                            && command
                                .args
                                .iter()
                                .all(|arg| arg.body.iter().all(|n| self.wrappable_at(n, false)))
                    }
                    // The arguments of a reference or a quantity are keys,
                    // numbers or units, which go to the package as they are.
                    Safety::ColourOnly => closed && (top || !self.underline_style()),
                    Safety::Citation => {
                        closed
                            && self.options.citation_markup != crate::CitationMarkup::Off
                            && (top || !self.underline_style())
                    }
                    Safety::Unsafe | Safety::FrontMatter => false,
                }
            }
            NodeKind::Group(group) => {
                group.close.is_some() && group.body.iter().all(|n| self.wrappable_at(n, false))
            }
            _ => false,
        }
    }

    /// Writes a run of wrappable atoms inside `\DIFadd` (new side) or
    /// `\DIFdel` (old side).
    ///
    /// The underline style draws its lines with `ulem`, which cannot process
    /// commands such as citations. Those commands get `\DIFaddFL` or
    /// `\DIFdelFL` instead, which that style defines with colour only.
    /// `latexrevise` knows these commands, so the result can still be
    /// accepted or declined.
    fn wrapped_run(&mut self, atoms: &[Atom], side: Side, cx: Context) {
        let src = self.source(side);
        let (Some(first), Some(last)) = (atoms.first(), atoms.last()) else {
            return;
        };
        let (start, end) = (first.span().start, last.span().end);
        if src[start..end].trim().is_empty() {
            // Added whitespace is kept, and deleted whitespace is dropped.
            if side == Side::New {
                self.raw_new(start..end);
            }
            return;
        }
        let underline = self.underline_style();
        let colour_only = move |atom: &Atom| underline && !cx.float && is_colour_only(atom.node);
        let mut i = 0;
        while i < atoms.len() {
            let only = colour_only(&atoms[i]);
            let len = atoms[i..]
                .iter()
                .take_while(|a| colour_only(a) == only)
                .count();
            let part = &atoms[i..i + len];
            let range = part[0].span().start..part[len - 1].span().end;
            if src[range.clone()].trim().is_empty() {
                if side == Side::New {
                    self.raw_new(range);
                }
            } else {
                let cx = Context {
                    float: cx.float || only,
                };
                let text = &src[range.clone()];
                match side {
                    Side::Old => self.out.open_deleted(cx, text),
                    Side::New => self.out.open_added(cx, text),
                }
                self.write_source(side, range);
                self.out.close();
            }
            i += len;
        }
    }

    /// Returns true if deleted source can be typeset inside `\DIFdel`. This
    /// is not the case if it changes the state of the document, or uses a
    /// command that only the old preamble defines or loads a package for.
    fn may_show_deleted(&self, text: &str) -> bool {
        crate::lex::tokenize(text).iter().all(|token| {
            let name = &text[token.span.clone()];
            // A control symbol, such as `\?`, can be a macro of the document
            // too.
            if token.kind == crate::lex::TokenKind::ControlSymbol {
                return !self.preamble.removed_macros.contains(&name[1..]);
            }
            if token.kind == crate::lex::TokenKind::Other {
                return !self
                    .preamble
                    .removed_macros
                    .contains(&commands::active_name(name));
            }
            if token.kind != crate::lex::TokenKind::ControlWord {
                return true;
            }
            let name = &name[1..];
            let packages = commands::defining_packages(name);
            let package_removed = packages
                .iter()
                .any(|p| self.preamble.removed_packages.contains(*p))
                && !packages
                    .iter()
                    .any(|p| self.preamble.new_packages.contains(*p));
            let makes_footnote = self.preamble.autocite_footnotes
                && matches!(name, "autocite" | "Autocite" | "smartcite" | "Smartcite");
            !commands::has_side_effects(name)
                && !self.preamble.removed_macros.contains(name)
                && !package_removed
                && !makes_footnote
        })
    }

    fn same_env_args(&self, old: &Env, new: &Env) -> bool {
        old.args.len() == new.args.len()
            && old
                .args
                .iter()
                .zip(&new.args)
                .all(|(o, n)| arg_key(self.old, o) == arg_key(self.new, n))
    }

    /// Writes `\begin{name}` and its arguments. If the arguments changed,
    /// the old opening is marked as deleted and the new one as added.
    fn environment_begin(&mut self, old: &Env, new: &Env, cx: Context) {
        if self.same_env_args(old, new) {
            self.raw_new(new.begin.clone());
            return;
        }
        self.out.begin_deleted(cx);
        self.out.comment_out(&self.old[old.begin.clone()]);
        self.out.end_deleted(cx);
        self.out.begin_added(cx);
        self.raw_new(new.begin.clone());
        self.out.end_added(cx);
    }

    /// Compares two sequences that may contain several paragraphs.
    ///
    /// Paragraph breaks are compared on their own. A break that only one
    /// version has is marked as added or deleted, so that accepting or
    /// declining all changes with latexrevise gives back the paragraphs of
    /// that version.
    pub fn diff_blocks(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let old_blocks = blocks(self.old, old);
        let new_blocks = blocks(self.new, new);
        let old_keys: Vec<&str> = old_blocks.iter().map(|b| b.key.as_str()).collect();
        let new_keys: Vec<&str> = new_blocks.iter().map(|b| b.key.as_str()).collect();
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.budget);

        let mut breaks = Breaks::default();
        for region in regions(&ops) {
            match region {
                Region::Equal { old, new } => {
                    for (o, n) in old_blocks[old].iter().zip(&new_blocks[new]) {
                        self.paragraph_break(&mut breaks, cx);
                        self.copy_nodes(n.nodes);
                        breaks.after_both(o, n);
                    }
                }
                Region::Change { old, new } => {
                    let all_new_blocks = &new_blocks;
                    let old_blocks = &old_blocks[old];
                    let new_blocks = &new_blocks[new.clone()];
                    let fine_math = self.fine_math();
                    let old_leaves: Vec<Vec<&str>> = old_blocks
                        .iter()
                        .map(|b| leaves(self.old, b.nodes, fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_blocks
                        .iter()
                        .map(|b| leaves(self.new, b.nodes, fine_math))
                        .collect();
                    let budget = self.budget;
                    let pairs = align(old_blocks.len(), new_blocks.len(), |i, j| {
                        if old_blocks[i].kind == new_blocks[j].kind {
                            key_similarity(&old_leaves[i], &new_leaves[j], budget)
                        } else {
                            0.0
                        }
                    });
                    let following = all_new_blocks.get(new.end).and_then(Block::start);
                    let places =
                        self.deletion_places(new_blocks.iter().map(Block::start), following);
                    let mut next_new = 0;
                    for pair in pairs {
                        match pair {
                            Pair::Both(i, j) => {
                                self.paragraph_break(&mut breaks, cx);
                                self.diff_inline(old_blocks[i].nodes, new_blocks[j].nodes, cx);
                                breaks.after_both(&old_blocks[i], &new_blocks[j]);
                                next_new = j + 1;
                            }
                            Pair::New(j) => {
                                self.added_block(&new_blocks[j], &mut breaks, cx);
                                next_new = j + 1;
                            }
                            Pair::Old(i) => {
                                self.out.point(places[next_new]);
                                self.deleted_block(&old_blocks[i], &mut breaks, cx);
                            }
                        }
                    }
                }
            }
        }
        // The breaks after the last paragraph.
        self.paragraph_break(&mut breaks, cx);
    }

    /// Writes the pending paragraph breaks before a paragraph that both
    /// versions have. A break in both versions is copied. A break in only
    /// one version is marked as added or deleted.
    fn paragraph_break(&mut self, breaks: &mut Breaks, cx: Context) {
        match (std::mem::take(&mut breaks.old), breaks.new.take()) {
            (true, Some(new)) => self.raw_new(new),
            (false, Some(new)) => {
                self.out.begin_added(cx);
                self.raw_new(new);
                self.out.end_added(cx);
            }
            (true, None) => {
                self.out.begin_deleted(cx);
                self.out.raw("\n\n");
                self.out.end_deleted(cx);
            }
            (false, None) => {}
        }
    }

    /// Writes a new paragraph marked as added. The paragraph break before it
    /// in the new version goes inside the markup.
    fn added_block(&mut self, block: &Block, breaks: &mut Breaks, cx: Context) {
        let before = breaks.new.take();
        breaks.new = block.sep.map(|s| s.span.clone());
        let atoms = atoms(block.nodes);
        if atoms.iter().all(Atom::is_blank) {
            // Nothing visible was added, so only the break is marked.
            if let Some(before) = before {
                self.out.begin_added(cx);
                self.raw_new(before);
                self.out.end_added(cx);
            }
            self.copy_nodes(block.nodes);
            return;
        }
        self.out.begin_added(cx);
        if let Some(before) = before {
            self.raw_new(before);
        }
        self.added_body(&atoms, cx);
        self.out.end_added(cx);
    }

    /// Writes an old paragraph marked as deleted. The paragraph break before
    /// it in the old version goes inside the markup.
    fn deleted_block(&mut self, block: &Block, breaks: &mut Breaks, cx: Context) {
        let before = std::mem::take(&mut breaks.old);
        breaks.old = block.sep.is_some();
        let atoms = atoms(block.nodes);
        let leading = atoms.iter().take_while(|a| a.is_blank()).count();
        let atoms = &atoms[leading..];
        if atoms.is_empty() && !before {
            return;
        }
        self.out.begin_deleted(cx);
        if before {
            self.out.raw("\n\n");
        }
        self.deleted_body(atoms, cx, true);
        self.out.end_deleted(cx);
    }
    /// Compares two sequences atom by atom.
    fn diff_inline(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let old_atoms = atoms(old);
        let new_atoms = atoms(new);
        let old_keys = atom_keys(self.old, &old_atoms);
        let new_keys = atom_keys(self.new, &new_atoms);
        let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, self.budget);
        let regions = regions(&ops);

        // When little is left in common, many small changes are harder to
        // read than one deleted and one added passage.
        let changes = regions
            .iter()
            .filter(|r| matches!(r, Region::Change { .. }))
            .count();
        if changes >= 3 && similarity(&ops, old_keys.len(), new_keys.len()) < 0.3 {
            self.deleted_atoms(&old_atoms, cx, true);
            self.added_atoms(&new_atoms, cx);
            return;
        }

        // Whitespace after the last equal atom, held back because only one
        // version has it. It goes with the change that follows.
        let mut old_lead: Option<&Node> = None;
        let mut new_lead: Option<&Node> = None;
        for (i, region) in regions.iter().enumerate() {
            match region {
                Region::Equal { old, new } => {
                    let pairs: Vec<(&Atom, &Atom)> = old_atoms[old.clone()]
                        .iter()
                        .zip(&new_atoms[new.clone()])
                        .collect();
                    let (Some(first), Some(last)) = (pairs.first(), pairs.last()) else {
                        continue;
                    };
                    let change_follows = i + 1 < regions.len();
                    // Unchanged source is copied in one piece, up to each
                    // place where only one version has whitespace.
                    let mut start = first.1.span().start;
                    for (k, (o, n)) in pairs.iter().enumerate() {
                        // The line break after a comment ends the comment. It is
                        // not a space that one version has and the other lacks.
                        let comment = o.node.kind == NodeKind::Comment;
                        if comment || o.trail.is_some() == n.trail.is_some() {
                            continue;
                        }
                        self.raw_new(start..n.node.span.end);
                        start = n.span().end;
                        if k + 1 == pairs.len() && change_follows {
                            old_lead = o.trail;
                            new_lead = n.trail;
                        } else {
                            self.whitespace_change(o.trail, n.trail, cx);
                        }
                    }
                    self.raw_new(start..last.1.span().end.max(start));
                }
                Region::Change { old, new } => {
                    let mut old_part = old_atoms[old.clone()].to_vec();
                    let mut new_part = new_atoms[new.clone()].to_vec();
                    // A held-back space goes with the first atom of the
                    // change on its side. If that side has no atoms, the
                    // space alone is marked as added or deleted.
                    match (new_lead.take(), new_part.first_mut()) {
                        (Some(lead), Some(first)) => first.lead = Some(lead),
                        (Some(lead), None) => self.whitespace_change(None, Some(lead), cx),
                        (None, _) => {}
                    }
                    match (old_lead.take(), old_part.first_mut()) {
                        (Some(lead), Some(first)) => first.lead = Some(lead),
                        (Some(lead), None) => self.whitespace_change(Some(lead), None, cx),
                        (None, _) => {}
                    }
                    // Deleted text belongs where the new text of this change
                    // starts, or where the next unchanged text starts.
                    let place = new_atoms[new.start..]
                        .first()
                        .map(|a| a.node.span.start)
                        .unwrap_or_else(|| self.out.source_end());
                    self.out.point(place);
                    self.changed_atoms(&old_part, &new_part, cx);
                }
            }
        }
    }

    /// Marks whitespace between two unchanged atoms that only one version
    /// has. An added space is typeset. A deleted one is commented out, so
    /// that the new text does not get a space that it does not have.
    fn whitespace_change(&mut self, old: Option<&Node>, new: Option<&Node>, cx: Context) {
        match (old, new) {
            (None, Some(space)) => {
                self.out.begin_added(cx);
                self.out.open_added(cx, space.text(self.new));
                self.raw_new(space.span.clone());
                self.out.close();
                self.out.end_added(cx);
            }
            (Some(space), None) => {
                self.out.begin_deleted(cx);
                self.out.comment_out(space.text(self.old));
                self.out.end_deleted(cx);
            }
            _ => {}
        }
    }

    /// Handles a run of old atoms that was replaced by a run of new atoms.
    /// Atoms with the same shape are compared from the inside, and the rest
    /// are shown as deleted and added.
    fn changed_atoms(&mut self, old: &[Atom], new: &[Atom], cx: Context) {
        let fine = self.fine_math();
        let keys = self.citation_keys();
        let macros = &self.text_macros;
        let old_shapes: Vec<Keyed<Shape>> = old
            .iter()
            .enumerate()
            .map(|(i, a)| Keyed::old(i, shape(a, fine, keys, macros)))
            .collect();
        let new_shapes: Vec<Keyed<Shape>> = new
            .iter()
            .enumerate()
            .map(|(i, a)| Keyed::new(i, shape(a, fine, keys, macros)))
            .collect();
        let ops = diff_slices(Algorithm::Myers, &old_shapes, &new_shapes, self.budget);
        for op in ops {
            let (old_range, new_range) = (op.old_range(), op.new_range());
            if op.tag() == DiffTag::Equal {
                for (o, n) in old[old_range].iter().zip(&new[new_range]) {
                    self.modified_atom(o, n, cx);
                }
            } else {
                self.deleted_atoms(&old[old_range], cx, true);
                self.added_atoms(&new[new_range], cx);
            }
        }
    }

    /// Compares two atoms of the same shape from the inside. Falls back to
    /// showing them as deleted and added if their structure differs.
    fn modified_atom(&mut self, old: &Atom, new: &Atom, cx: Context) {
        // A space that only one version has is shown as deleted or added,
        // which needs the atoms to be shown that way too.
        let has_lead = old.lead.is_some() || new.lead.is_some();
        if self.citation_keys() && !has_lead && self.modified_citation(old, new, cx) {
            return;
        }
        let done = !has_lead
            && match (&old.node.kind, &new.node.kind) {
                (NodeKind::Command(o), NodeKind::Command(n)) => {
                    self.modified_command(o, new.node, n, cx)
                }
                (NodeKind::Group(o), NodeKind::Group(n)) => match (&o.close, &n.close) {
                    (Some(_), Some(close)) => {
                        self.raw_new(n.open.clone());
                        self.diff_inline(&o.body, &n.body, cx);
                        self.raw_new(close.clone());
                        true
                    }
                    _ => false,
                },
                (NodeKind::Env(o), NodeKind::Env(n)) => self.modified_env(o, n, cx),
                (NodeKind::DisplayMath(o), NodeKind::DisplayMath(n))
                | (NodeKind::InlineMath(o), NodeKind::InlineMath(n))
                    if self.fine_math() =>
                {
                    // A change from `$$` to `\[` could not be declined, so
                    // the equation is then shown whole.
                    let same_delimiters = self.old[o.open.clone()] == self.new[n.open.clone()];
                    match (&o.close, &n.close) {
                        (Some(o_close), Some(n_close)) if same_delimiters => self.fine_math_body(
                            o.open.end..o_close.start,
                            n.open.end..n_close.start,
                            None,
                            n.open.clone(),
                            n_close.clone(),
                        ),
                        _ => false,
                    }
                }
                _ => false,
            };
        if done {
            match (old.trail, new.trail) {
                (Some(_), Some(trail)) => self.raw_new(trail.span.clone()),
                (old_trail, new_trail) => self.whitespace_change(old_trail, new_trail, cx),
            }
        } else {
            self.deleted_atoms(std::slice::from_ref(old), cx, true);
            self.added_atoms(std::slice::from_ref(new), cx);
        }
    }

    /// Compares the text arguments of two calls of the same command. Returns
    /// false, without writing anything, if anything else about them differs.
    fn modified_command(
        &mut self,
        old: &Command,
        new_node: &Node,
        new: &Command,
        cx: Context,
    ) -> bool {
        let Some(spec) = lookup(&self.text_macros, &new.name) else {
            return false;
        };
        let extra = |c: &Command| c.args.iter().any(|a| a.slot >= spec.args.len());
        if extra(old) || extra(new) {
            return false;
        }
        let same_structure = old.name == new.name
            && old.is_starred(self.old) == new.is_starred(self.new)
            && old.args.len() == new.args.len()
            && old.args.iter().zip(&new.args).all(|(o, n)| {
                let closed = o.is_closed() && n.is_closed();
                o.slot == n.slot
                    && o.kind == n.kind
                    && closed
                    && ((holds_text(&spec, self.old, o) && holds_text(&spec, self.new, n))
                        || arg_key(self.old, o) == arg_key(self.new, n))
            });
        if !same_structure {
            return false;
        }

        let mut cursor = new_node.span.start;
        for (o, n) in old.args.iter().zip(&new.args) {
            if holds_text(&spec, self.new, n) && holds_text(&spec, self.old, o) {
                self.raw_new(cursor..n.inner.start);
                self.diff_inline(&o.body, &n.body, cx);
                cursor = n.inner.end;
            }
        }
        self.raw_new(cursor..new_node.span.end);
        true
    }

    /// Compares two environments with the same name. Returns false, without
    /// writing anything, if they cannot be compared from the inside.
    fn modified_env(&mut self, old: &Env, new: &Env, cx: Context) -> bool {
        let (Some(_), Some(end)) = (&old.end, &new.end) else {
            return false;
        };
        if old.name != new.name {
            return false;
        }
        match commands::environment(&new.name) {
            EnvClass::Transparent | EnvClass::Float => {
                // The opening of a float is outside the float, so it gets the
                // markup of the surrounding text.
                let outer = cx;
                let cx = Context {
                    float: cx.float || commands::environment(&new.name) == EnvClass::Float,
                };
                self.environment_begin(old, new, outer);
                self.diff_blocks(&old.body, &new.body, cx);
                self.raw_new(end.clone());
                true
            }
            EnvClass::List => {
                self.environment_begin(old, new, cx);
                self.diff_list(&old.body, &new.body, cx);
                self.raw_new(end.clone());
                true
            }
            EnvClass::Tabular => {
                if !self.same_env_args(old, new) {
                    // A changed column layout: keep the new table whole.
                    return false;
                }
                self.raw_new(new.begin.clone());
                self.diff_table(&old.body, &new.body, cx);
                self.raw_new(end.clone());
                true
            }
            EnvClass::Math if self.fine_math() => {
                let old_end = old.end.as_ref().expect("checked above");
                self.same_env_args(old, new)
                    && self.fine_math_body(
                        old.begin.end..old_end.start,
                        new.begin.end..end.start,
                        Some(&new.name),
                        new.begin.clone(),
                        end.clone(),
                    )
            }
            EnvClass::Math | EnvClass::Verbatim | EnvClass::Opaque => false,
        }
    }
}

/// Returns the options of an image that also apply to its old version
/// shown next to it: `page`, `trim`, `viewport`, `clip` and `angle`, with
/// plain values. Sizes are left out, because the old image is set at the
/// height of the new one. An entry whose value uses a macro is left out
/// too, because it may not work in the new preamble, and the other entries
/// are kept. A value in braces, such as `trim={1 2 3 4}`, is kept. The
/// options come in the normal form of [`crate::graphics::Signature`], without
/// comments. `starred` stands for `\includegraphics*`, which starts with
/// clipping on, so `clip` goes first and a later `clip=false` still counts.
fn old_options(options: &[String], starred: bool) -> String {
    let mut kept = Vec::new();
    if starred {
        kept.push("clip".to_owned());
    }
    let Some(text) = options.first() else {
        return kept.join(",");
    };
    for entry in crate::graphics::split_top_level(text, ',')
        .into_iter()
        .map(str::trim)
    {
        let key = entry.split('=').next().unwrap_or("").trim();
        let plain = !entry.contains(['\\', '%', '#', '[', ']']) && crate::graphics::balanced(entry);
        if plain && matches!(key, "page" | "trim" | "viewport" | "clip" | "angle") {
            kept.push(entry.to_owned());
        }
    }
    kept.join(",")
}

#[cfg(test)]
mod old_options_tests {
    use super::old_options;

    #[test]
    fn keeps_plain_page_and_crop_options_only() {
        let options = |text: &str, starred| old_options(&[text.to_owned()], starred);
        assert_eq!(
            options("width=\\linewidth,page=2,trim=1 2 3 4,clip", false),
            "page=2,trim=1 2 3 4,clip"
        );
        assert_eq!(options("angle=-90,height=2cm", false), "angle=-90");
        assert_eq!(
            options("viewport={0 0 10 10},page=\\p", false),
            "viewport={0 0 10 10}"
        );
        assert_eq!(
            options("trim={1 2 3 4},clip,trim={1 2", false),
            "trim={1 2 3 4},clip"
        );
        // The comma after `\}` is inside the value of `alt`.
        assert_eq!(options("alt={\\},trim={x},y},clip", false), "clip");
        assert_eq!(
            options("trim=1 2 3 4,clip=false", true),
            "clip,trim=1 2 3 4,clip=false"
        );
        assert_eq!(old_options(&[], true), "clip");
    }
}
