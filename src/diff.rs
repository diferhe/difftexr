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

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::Range;
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, DiffTag};

use crate::commands::{self, EnvClass, Safety};
use crate::markup::{Context, Writer};
use crate::math;
use crate::parse::{ArgKind, Command, Env, Node, NodeKind, text_of};

/// How long one call of the diff algorithm may run before it returns a
/// result that is correct but not minimal.
const TIME_LIMIT: Duration = Duration::from_millis(500);

/// How long the comparison of a whole document may take. After this, blocks
/// are no longer paired by similarity and each diff returns its first
/// correct result, so the output is still valid but coarser.
const DOCUMENT_TIME_LIMIT: Duration = Duration::from_secs(10);

/// Two blocks are only paired if their similarity is at least this high.
/// Otherwise the old block is shown as deleted and the new one as added.
const PAIR_THRESHOLD: f64 = 0.4;

/// The largest number of block pairs whose similarity is computed in one
/// changed region. Larger regions are shown as deleted and then added.
const MAX_PAIRS: usize = 10_000;

/// Compares old and new documents and writes the result.
pub struct Differ<'a> {
    old: &'a str,
    new: &'a str,
    pub out: Writer,
    /// When the whole comparison should be finished (see
    /// [`DOCUMENT_TIME_LIMIT`]).
    deadline: Instant,
    /// Commands that the old preamble defines and the new one does not.
    /// Deleted text that uses them is commented out instead of shown,
    /// because the output has the new preamble.
    pub removed_macros: HashSet<String>,
    /// Commands such as citations may go inside markup
    /// (see [`Safety::ColourOnly`]).
    pub citation_markup: bool,
    /// The markup style underlines with `ulem`, so colour-only commands need
    /// their own markup.
    pub underline_style: bool,
    /// The old preamble loads amsmath and the new one does not. Deleted
    /// equations that need amsmath are then commented out.
    pub amsmath_removed: bool,
    /// Packages that the new preamble loads.
    pub new_packages: HashSet<String>,
    /// Packages that the old preamble loads and the new one does not.
    /// Deleted commands from those packages are commented out.
    pub removed_packages: HashSet<String>,
    /// In the new version, `\autocite` puts citations in footnotes, so a
    /// deleted one is commented out.
    pub autocite_footnotes: bool,
    /// Changed citations are marked key by key
    /// (see [`crate::CitationMarkup::Keys`]).
    pub citation_keys: bool,
    /// Changes inside equations are marked term by term
    /// (see [`crate::MathMarkup::Fine`]).
    pub fine_math: bool,
    /// The document's own macros with a text argument
    /// (see [`crate::TextCommand`]).
    text_macros: TextMacros,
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

/// Paragraph-sized pieces of a node sequence.
struct Block<'n> {
    nodes: &'n [Node],
    /// The paragraph break after the block, if any.
    sep: Option<&'n Node>,
    key: String,
    /// Blocks are only paired with blocks of the same kind.
    kind: String,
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
        Some(NodeKind::Env(env)) => format!("env:{}", env.name),
        Some(NodeKind::Command(c))
            if commands::command(&c.name)
                .is_some_and(|s| s.text_args.len() == 1 && s.args == "om") =>
        {
            format!("cmd:{}", c.name)
        }
        _ => "text".to_owned(),
    };
    Block {
        nodes,
        sep,
        key: seq_key(src, nodes),
        kind,
    }
}

// --- Comparison keys --------------------------------------------------------

/// Returns a normalised form of `nodes` for comparison. Comments are left
/// out, a paragraph break becomes a line break, and any other run of
/// whitespace becomes one space. So reflowing a paragraph does not count as
/// a change.
fn seq_key(src: &str, nodes: &[Node]) -> String {
    let mut key = String::new();
    push_seq_key(src, nodes, &mut key);
    key
}

fn node_key(src: &str, node: &Node) -> String {
    let mut key = String::new();
    push_node_key(src, node, &mut key);
    key
}

fn push_seq_key(src: &str, nodes: &[Node], key: &mut String) {
    let start = key.len();
    let mut after_comment = false;
    for node in nodes {
        match node.kind {
            NodeKind::Comment => {}
            // A comment also removes the line break after it, so
            // `a%note` followed by `b` on the next line reads as `ab`.
            NodeKind::Space if after_comment => {}
            NodeKind::Space | NodeKind::ParBreak => {
                let separator = if node.kind == NodeKind::Space {
                    ' '
                } else {
                    '\n'
                };
                while key.len() > start && key.ends_with(' ') {
                    key.pop();
                }
                if key.len() > start && !key.ends_with('\n') {
                    key.push(separator);
                }
            }
            _ => push_node_key(src, node, key),
        }
        after_comment = node.kind == NodeKind::Comment;
    }
    while key.len() > start && key.ends_with([' ', '\n']) {
        key.pop();
    }
}

fn push_node_key(src: &str, node: &Node, key: &mut String) {
    match &node.kind {
        NodeKind::Command(command) => {
            key.push_str(&src[command.head.clone()]);
            for arg in &command.args {
                match arg.kind {
                    ArgKind::Verbatim => key.push_str(&src[arg.span.clone()]),
                    ArgKind::Optional | ArgKind::Required => {
                        let (open, close) = if arg.kind == ArgKind::Optional {
                            ('[', ']')
                        } else {
                            ('{', '}')
                        };
                        key.push(open);
                        push_seq_key(src, &arg.body, key);
                        key.push(close);
                    }
                }
            }
        }
        NodeKind::Group(group) | NodeKind::DisplayMath(group) => {
            key.push_str(&src[group.open.clone()]);
            push_seq_key(src, &group.body, key);
            if let Some(close) = &group.close {
                key.push_str(&src[close.clone()]);
            }
        }
        NodeKind::Env(env) => {
            key.push_str("\\begin{");
            key.push_str(&env.name);
            key.push('}');
            for arg in &env.args {
                key.push_str(&src[arg.span.clone()]);
            }
            push_seq_key(src, &env.body, key);
            if env.end.is_some() {
                key.push_str("\\end{");
                key.push_str(&env.name);
                key.push('}');
            }
        }
        NodeKind::InlineMath(_) => {
            for (i, word) in node.text(src).split_whitespace().enumerate() {
                if i > 0 {
                    key.push(' ');
                }
                key.push_str(word);
            }
        }
        NodeKind::Comment | NodeKind::Space | NodeKind::ParBreak => {}
        _ => key.push_str(node.text(src)),
    }
}

/// Returns a label for atoms that can be compared from the inside when they
/// change: commands with text arguments, groups, and environments with text
/// inside. Atoms with the same label are compared recursively.
/// Returns true for the citation commands that are marked key by key in
/// [`crate::CitationMarkup::Keys`]. Others, such as `\citet` or `\autocite`,
/// do not split cleanly by key: they print authors with separators, or make
/// footnotes.
fn is_key_citation(name: &str) -> bool {
    matches!(name, "cite" | "citep" | "parencite")
}

/// The shape of a citation that may be compared key by key.
fn citation_shape(atom: &Atom) -> Option<String> {
    atom.node
        .as_command()
        .filter(|c| is_key_citation(&c.name))
        .map(|c| format!("cite:{}", c.name))
}

/// Returns the keys of a citation that has only its braced key argument,
/// with plain keys and no duplicates. Returns `None` for anything else, such
/// as a citation with a note, natbib's `*key`, or a macro among the keys.
fn citation_keys(src: &str, command: &Command) -> Option<Vec<String>> {
    let [arg] = command.args.as_slice() else {
        return None;
    };
    if arg.kind != ArgKind::Required || arg.inner.end >= arg.span.end {
        return None;
    }
    let keys: Vec<String> = src[arg.inner.clone()]
        .split(',')
        .map(|k| k.trim().to_owned())
        .collect();
    let plain = |k: &String| {
        !k.is_empty()
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || ":-_./+".contains(c))
    };
    let unique: HashSet<&String> = keys.iter().collect();
    (keys.iter().all(plain) && unique.len() == keys.len()).then_some(keys)
}

fn shape(atom: &Atom, fine_math: bool, macros: &TextMacros) -> Option<String> {
    if fine_math {
        // In fine mode, two versions of an equation are compared term by
        // term. Their delimiters and arguments are checked then.
        match &atom.node.kind {
            NodeKind::Env(env)
                if env.end.is_some() && commands::environment(&env.name) == EnvClass::Math =>
            {
                return Some(format!("m:{}", env.name));
            }
            NodeKind::DisplayMath(math) if math.close.is_some() => {
                return Some("m:display".to_owned());
            }
            NodeKind::InlineMath(math) if math.close.is_some() => {
                return Some("m:inline".to_owned());
            }
            _ => {}
        }
    }
    match &atom.node.kind {
        NodeKind::Command(command) => lookup(macros, &command.name)
            .filter(|spec| !spec.text_args.is_empty())
            .map(|_| format!("c:{}", command.name)),
        NodeKind::Group(group) if group.close.is_some() => Some("g".to_owned()),
        NodeKind::Env(env) if env.end.is_some() => match commands::environment(&env.name) {
            EnvClass::Transparent | EnvClass::Float | EnvClass::List | EnvClass::Tabular => {
                Some(format!("e:{}", env.name))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Returns true for a node that only works inside markup that changes
/// nothing but the colour: a command such as a citation (see
/// [`Safety::ColourOnly`]), or inline mathematics. `ulem` processes its
/// argument token by token, which breaks commands that look ahead for their
/// arguments, such as `\cos` from the physics package.
fn is_colour_only(node: &Node) -> bool {
    matches!(node.kind, NodeKind::InlineMath(_))
        || node
            .as_command()
            .and_then(|c| commands::command(&c.name))
            .is_some_and(|spec| spec.safety == Safety::ColourOnly)
}

/// Which version of the document a piece of source comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Old,
    New,
}

// --- Sequence alignment helpers ----------------------------------------------

fn diff_slices<T: Hash + Eq + Ord>(
    algorithm: Algorithm,
    old: &[T],
    new: &[T],
    deadline: Instant,
) -> Vec<DiffOp> {
    let deadline = deadline.min(Instant::now() + TIME_LIMIT);
    similar::capture_diff_slices_deadline(algorithm, old, new, Some(deadline))
}

/// A stretch of the old and new sequences that is either equal or changed.
enum Region {
    Equal {
        old: Range<usize>,
        new: Range<usize>,
    },
    Change {
        old: Range<usize>,
        new: Range<usize>,
    },
}

/// Groups diff operations into alternating equal and changed regions.
fn regions(ops: &[DiffOp]) -> Vec<Region> {
    let mut regions = Vec::new();
    let mut pending: Option<(Range<usize>, Range<usize>)> = None;
    for op in ops {
        if op.tag() == DiffTag::Equal {
            if let Some((old, new)) = pending.take() {
                regions.push(Region::Change { old, new });
            }
            regions.push(Region::Equal {
                old: op.old_range(),
                new: op.new_range(),
            });
        } else {
            let (old, new) = (op.old_range(), op.new_range());
            pending = Some(match pending {
                Some((o, n)) => (o.start..old.end, n.start..new.end),
                None => (old, new),
            });
        }
    }
    if let Some((old, new)) = pending {
        regions.push(Region::Change { old, new });
    }
    regions
}

/// The fraction of the two sequences that the diff found equal, from 0 to 1.
fn similarity(ops: &[DiffOp], old_len: usize, new_len: usize) -> f64 {
    if old_len + new_len == 0 {
        return 1.0;
    }
    let equal: usize = ops
        .iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| op.new_range().len())
        .sum();
    2.0 * equal as f64 / (old_len + new_len) as f64
}

fn key_similarity<T: Hash + Eq + Ord>(old: &[T], new: &[T], deadline: Instant) -> f64 {
    if Instant::now() >= deadline {
        return 0.0;
    }
    let (shorter, longer) = (old.len().min(new.len()), old.len().max(new.len()));
    if longer == 0 {
        return 1.0;
    }
    // Each matched key counts twice in the similarity. If the shorter list
    // cannot reach the threshold even when fully matched, skip the diff.
    let best_possible = 2.0 * shorter as f64 / (shorter + longer) as f64;
    if best_possible < PAIR_THRESHOLD {
        return 0.0;
    }
    let ops = diff_slices(Algorithm::Myers, old, new, deadline);
    similarity(&ops, old.len(), new.len())
}

/// One step of an alignment between old and new items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pair {
    Old(usize),
    New(usize),
    Both(usize, usize),
}

/// Pairs old items with new items, keeping their order and maximising the
/// total similarity. Pairs below [`PAIR_THRESHOLD`] are not formed. Where an
/// old and a new item are both unpaired, the old one comes first.
fn align(old_len: usize, new_len: usize, score: impl Fn(usize, usize) -> f64) -> Vec<Pair> {
    if old_len * new_len > MAX_PAIRS || old_len == 0 || new_len == 0 {
        let olds = (0..old_len).map(Pair::Old);
        return olds.chain((0..new_len).map(Pair::New)).collect();
    }

    // `best[i][j]` is the highest total similarity when aligning the first
    // `i` old items with the first `j` new items. `step[i][j]` records the
    // last step of that alignment.
    let width = new_len + 1;
    let mut best = vec![0.0f64; (old_len + 1) * width];
    let mut step = vec![Pair::Old(0); (old_len + 1) * width];
    for i in 0..=old_len {
        for j in 0..=new_len {
            let here = i * width + j;
            if i == 0 && j == 0 {
                continue;
            }
            // Prefer taking a new item on the way back, so that unpaired
            // old items come first in the result.
            let mut choice = if j > 0 {
                (best[here - 1], Pair::New(j - 1))
            } else {
                (f64::NEG_INFINITY, Pair::New(0))
            };
            if i > 0 && best[here - width] > choice.0 {
                choice = (best[here - width], Pair::Old(i - 1));
            }
            if i > 0 && j > 0 {
                let s = score(i - 1, j - 1);
                if s >= PAIR_THRESHOLD && best[here - width - 1] + s > choice.0 {
                    choice = (best[here - width - 1] + s, Pair::Both(i - 1, j - 1));
                }
            }
            (best[here], step[here]) = choice;
        }
    }

    let mut pairs = Vec::with_capacity(old_len + new_len);
    let (mut i, mut j) = (old_len, new_len);
    while i > 0 || j > 0 {
        let pair = step[i * width + j];
        match pair {
            Pair::Old(_) => i -= 1,
            Pair::New(_) => j -= 1,
            Pair::Both(..) => {
                i -= 1;
                j -= 1;
            }
        }
        pairs.push(pair);
    }
    pairs.reverse();
    pairs
}

fn atom_keys(src: &str, atoms: &[Atom]) -> Vec<String> {
    atoms.iter().map(|atom| node_key(src, atom.node)).collect()
}

/// Returns the smallest pieces of `nodes`: words, punctuation, command
/// names and so on, including those inside arguments and environments.
/// Similarity is measured on these, so that two paragraphs that each hold
/// one large environment can still be recognised as versions of each other.
/// In fine math mode, inline mathematics is split too, so that a paragraph
/// whose only change is inside a formula is compared with its old version.
fn leaves<'s>(src: &'s str, nodes: &[Node], fine_math: bool) -> Vec<&'s str> {
    let mut leaves = Vec::new();
    push_leaves(src, nodes, fine_math, &mut leaves);
    leaves
}

fn push_leaves<'s>(src: &'s str, nodes: &[Node], fine_math: bool, leaves: &mut Vec<&'s str>) {
    for node in nodes {
        match &node.kind {
            NodeKind::Space | NodeKind::ParBreak | NodeKind::Comment => {}
            NodeKind::Command(command) => {
                leaves.push(&src[command.head.clone()]);
                for arg in &command.args {
                    match arg.kind {
                        ArgKind::Verbatim => leaves.push(&src[arg.span.clone()]),
                        _ => push_leaves(src, &arg.body, fine_math, leaves),
                    }
                }
            }
            NodeKind::Group(group) | NodeKind::DisplayMath(group) => {
                push_leaves(src, &group.body, fine_math, leaves);
            }
            NodeKind::Env(env) => {
                leaves.push(&src[env.begin.clone()]);
                push_leaves(src, &env.body, fine_math, leaves);
            }
            NodeKind::InlineMath(math) if fine_math => {
                leaves.push(&src[math.open.clone()]);
                push_leaves(src, &math.body, fine_math, leaves);
            }
            _ => leaves.push(node.text(src)),
        }
    }
}

// --- The differ ----------------------------------------------------------------

impl<'a> Differ<'a> {
    pub fn new(old: &'a str, new: &'a str) -> Self {
        Self {
            old,
            new,
            out: Writer::default(),
            deadline: Instant::now() + DOCUMENT_TIME_LIMIT,
            removed_macros: HashSet::new(),
            citation_markup: true,
            underline_style: true,
            amsmath_removed: false,
            new_packages: HashSet::new(),
            removed_packages: HashSet::new(),
            autocite_footnotes: false,
            fine_math: false,
            citation_keys: false,
            text_macros: TextMacros::default(),
        }
    }

    /// Treats the arguments of these macros as text. A macro that difftexr
    /// knows already, or with more than nine arguments, is left alone.
    /// Records the commands that the new preamble defines. Those are not
    /// taken for front matter commands of the same name.
    pub fn set_defined_commands(&mut self, names: HashSet<String>) {
        self.text_macros.defined = names;
    }

    pub fn add_text_commands(&mut self, macros: &[crate::TextCommand]) {
        for m in macros {
            if let Some(spec) = commands::text_macro(m.args, m.text_arg) {
                self.text_macros.text.entry(m.name.clone()).or_insert(spec);
            }
        }
    }

    /// Writes source of the new version.
    fn raw_new(&mut self, range: Range<usize>) {
        let start = range.start;
        self.out.copy(&self.new[range], start);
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
            NodeKind::Word
            | NodeKind::Other
            | NodeKind::Space
            | NodeKind::Symbol
            | NodeKind::InlineMath(_) => true,
            NodeKind::Command(command) => {
                let closed = command
                    .args
                    .iter()
                    .all(|arg| arg.kind != ArgKind::Verbatim && arg.inner.end < arg.span.end);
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
                    // The arguments of a citation or a quantity are keys,
                    // numbers or units, which go to the package as they are.
                    Safety::ColourOnly => {
                        closed && self.citation_markup && (top || !self.underline_style)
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
        let underline = self.underline_style;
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
                match side {
                    Side::Old => self.out.open_deleted(cx),
                    Side::New => self.out.open_added(cx),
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
            if token.kind != crate::lex::TokenKind::ControlWord {
                return true;
            }
            let name = &text[token.span.start + 1..token.span.end];
            let packages = commands::defining_packages(name);
            let package_removed = packages.iter().any(|p| self.removed_packages.contains(*p))
                && !packages.iter().any(|p| self.new_packages.contains(*p));
            let makes_footnote = self.autocite_footnotes
                && matches!(name, "autocite" | "Autocite" | "smartcite" | "Smartcite");
            !commands::has_side_effects(name)
                && !self.removed_macros.contains(name)
                && !package_removed
                && !makes_footnote
        })
    }

    /// Writes `\begin{name}` and its arguments. If the arguments changed,
    /// the old opening is marked as deleted and the new one as added.
    fn environment_begin(&mut self, old: &Env, new: &Env, cx: Context) {
        let old_args: Vec<String> = old.args.iter().map(|a| arg_key(self.old, a)).collect();
        let new_args: Vec<String> = new.args.iter().map(|a| arg_key(self.new, a)).collect();
        if old_args == new_args {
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
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.deadline);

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
                    let old_leaves: Vec<Vec<&str>> = old_blocks
                        .iter()
                        .map(|b| leaves(self.old, b.nodes, self.fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_blocks
                        .iter()
                        .map(|b| leaves(self.new, b.nodes, self.fine_math))
                        .collect();
                    let deadline = self.deadline;
                    let pairs = align(old_blocks.len(), new_blocks.len(), |i, j| {
                        if old_blocks[i].kind == new_blocks[j].kind {
                            key_similarity(&old_leaves[i], &new_leaves[j], deadline)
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
        let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, self.deadline);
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
                self.out.open_added(cx);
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
        let fine = self.fine_math;
        let keys = self.citation_keys;
        let macros = &self.text_macros;
        let old_shapes: Vec<String> = old
            .iter()
            .enumerate()
            .map(|(i, a)| {
                shape(a, fine, macros)
                    .or_else(|| keys.then(|| citation_shape(a)).flatten())
                    .unwrap_or_else(|| format!("\0old{i}"))
            })
            .collect();
        let new_shapes: Vec<String> = new
            .iter()
            .enumerate()
            .map(|(i, a)| {
                shape(a, fine, macros)
                    .or_else(|| keys.then(|| citation_shape(a)).flatten())
                    .unwrap_or_else(|| format!("\0new{i}"))
            })
            .collect();
        let ops = diff_slices(Algorithm::Myers, &old_shapes, &new_shapes, self.deadline);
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
        if self.citation_keys && !has_lead && self.modified_citation(old, new, cx) {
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
                    if self.fine_math =>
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
                let closed = o.inner.end < o.span.end && n.inner.end < n.span.end;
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
                let old_args: Vec<String> = old.args.iter().map(|a| arg_key(self.old, a)).collect();
                let new_args: Vec<String> = new.args.iter().map(|a| arg_key(self.new, a)).collect();
                if old_args != new_args {
                    // A changed column layout: keep the new table whole.
                    return false;
                }
                self.raw_new(new.begin.clone());
                self.diff_table(&old.body, &new.body, cx);
                self.raw_new(end.clone());
                true
            }
            EnvClass::Math if self.fine_math => {
                let old_args: Vec<String> = old.args.iter().map(|a| arg_key(self.old, a)).collect();
                let new_args: Vec<String> = new.args.iter().map(|a| arg_key(self.new, a)).collect();
                let old_end = old.end.as_ref().expect("checked above");
                old_args == new_args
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
    fn modified_citation(&mut self, old: &Atom, new: &Atom, cx: Context) -> bool {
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
        let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, self.deadline);
        for op in &ops {
            let (old_range, new_range) = (op.old_range(), op.new_range());
            if op.tag() == DiffTag::Equal {
                display.push_str(&cite(&new_keys[new_range]));
                continue;
            }
            if !old_range.is_empty() {
                display.push_str(&format!("\\DIFdelFL{{{}}}", cite(&old_keys[old_range])));
            }
            if !new_range.is_empty() {
                display.push_str(&format!("\\DIFaddFL{{{}}}", cite(&new_keys[new_range])));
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
        self.out.open_added(wrapper);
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
    fn fine_math_body(
        &mut self,
        old_body: Range<usize>,
        new_body: Range<usize>,
        env: Option<&str>,
        open: Range<usize>,
        close: Range<usize>,
    ) -> bool {
        let Some(analysis) = math::analyse(self.old, old_body, self.new, new_body, env) else {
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
                                self.out.open_deleted(cx);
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
                            self.out.open_added(cx);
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
    fn whole_math_context(&self, cx: Context) -> Context {
        if self.fine_math { Context::math() } else { cx }
    }

    // --- Lists -----------------------------------------------------------------

    /// Compares the bodies of two lists item by item. A deleted item before
    /// the first remaining item is commented out entirely, because text
    /// before the first `\item` is an error in LaTeX.
    fn diff_list(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let (old_head, old_items) = split_items(old);
        let (new_head, new_items) = split_items(new);
        self.diff_blocks(old_head, new_head, cx);

        let old_keys: Vec<String> = old_items.iter().map(|i| seq_key(self.old, i)).collect();
        let new_keys: Vec<String> = new_items.iter().map(|i| seq_key(self.new, i)).collect();
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.deadline);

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
                    let old_leaves: Vec<Vec<&str>> = old_items
                        .iter()
                        .map(|i| leaves(self.old, i, self.fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_items
                        .iter()
                        .map(|i| leaves(self.new, i, self.fine_math))
                        .collect();
                    let deadline = self.deadline;
                    let pairs = align(old_items.len(), new_items.len(), |i, j| {
                        key_similarity(&old_leaves[i], &new_leaves[j], deadline)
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
    fn diff_table(&mut self, old: &[Node], new: &[Node], cx: Context) {
        let old_rows = split_rows(old);
        let new_rows = split_rows(new);
        let old_keys: Vec<String> = old_rows.iter().map(|r| row_key(self.old, r)).collect();
        let new_keys: Vec<String> = new_rows.iter().map(|r| row_key(self.new, r)).collect();
        let ops = diff_slices(Algorithm::Patience, &old_keys, &new_keys, self.deadline);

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
                    let old_leaves: Vec<Vec<&str>> = old_rows
                        .iter()
                        .map(|r| leaves(self.old, r, self.fine_math))
                        .collect();
                    let new_leaves: Vec<Vec<&str>> = new_rows
                        .iter()
                        .map(|r| leaves(self.new, r, self.fine_math))
                        .collect();
                    let deadline = self.deadline;
                    let pairs = align(old_rows.len(), new_rows.len(), |i, j| {
                        if cell_count(old_rows[i]) == cell_count(new_rows[j]) {
                            key_similarity(&old_leaves[i], &new_leaves[j], deadline)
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

    // --- Added material ----------------------------------------------------------

    /// Writes new atoms marked as added.
    fn added_atoms(&mut self, atoms: &[Atom], cx: Context) {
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
    fn added_body(&mut self, atoms: &[Atom], cx: Context) {
        let mut run_start = 0;
        for (i, atom) in atoms.iter().enumerate() {
            if self.wrappable(atom.node) {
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
                            self.out.open_added(self.whole_math_context(cx));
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
                                self.out.open_deleted(self.whole_math_context(cx));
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
    fn deleted_atoms(&mut self, atoms: &[Atom], cx: Context, visible: bool) {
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

    fn deleted_body(&mut self, atoms: &[Atom], cx: Context, visible: bool) {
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
                    && !(self.amsmath_removed && needs_amsmath(&env.name)) =>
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

fn has_text_args(command: &Command, macros: &TextMacros) -> bool {
    lookup(macros, &command.name).is_some_and(|spec| {
        !spec.text_args.is_empty()
            && command.args.iter().all(|a| a.slot < spec.args.len())
            && command
                .args
                .iter()
                .all(|a| a.kind == ArgKind::Verbatim || a.inner.end < a.span.end)
    })
}

/// Returns true if `arg` is one of the text arguments of `spec`. An argument
/// of front matter that holds `key=value` pairs, such as elsarticle's
/// `\affiliation{organization=...}`, is not text, even where the same
/// command takes text in other classes.
fn holds_text(spec: &commands::Spec, src: &str, arg: &crate::parse::Arg) -> bool {
    let key_value = spec.safety == Safety::FrontMatter
        && arg
            .body
            .iter()
            .any(|n| n.kind == NodeKind::Other && n.text(src) == "=");
    spec.text_args.contains(&arg.slot) && !key_value
}

fn arg_key(src: &str, arg: &crate::parse::Arg) -> String {
    match arg.kind {
        ArgKind::Verbatim => src[arg.span.clone()].to_owned(),
        _ => seq_key(src, &arg.body),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_similar_items_and_keeps_order() {
        let scores = [[0.9, 0.0], [0.0, 0.0]];
        let pairs = align(2, 2, |i, j| scores[i][j]);
        assert_eq!(pairs, vec![Pair::Both(0, 0), Pair::Old(1), Pair::New(1)]);
    }

    #[test]
    fn unpaired_old_items_come_first() {
        let pairs = align(1, 1, |_, _| 0.0);
        assert_eq!(pairs, vec![Pair::Old(0), Pair::New(0)]);
    }

    #[test]
    fn marks_changes_inside_an_abstract_command() {
        // Classes such as sn-jnl take the abstract as a command argument.
        let old = "\\abstract{Old words stay.}\n";
        let new = "\\abstract{New words stay.}\n";
        let result = crate::diff(old, new, &crate::Options::default());
        assert!(result.text.starts_with("\\abstract{"), "{}", result.text);
        assert!(result.text.contains("\\DIFdel{Old }"), "{}", result.text);
        assert!(result.text.contains("\\DIFadd{New }"), "{}", result.text);
    }

    fn keys(old: &str, new: &str) -> String {
        let options = crate::Options {
            citation_markup: crate::CitationMarkup::Keys,
            ..crate::Options::default()
        };
        crate::diff(old, new, &options).text
    }

    #[test]
    fn marks_citations_key_by_key() {
        let out = keys("See \\cite{a,b} and.\n", "See \\cite{a,c} and.\n");
        assert!(
            out.contains(
                "\\DIFcitekeys{\\cite{a}\\DIFdelFL{\\cite{b}}\\DIFaddFL{\\cite{c}} }{%DIFAUXCMD\n"
            ),
            "{out}"
        );
        assert!(out.contains("%DIFDELCMD < \\cite{a,b} %%%"), "{out}");
        assert!(
            out.contains("\\DIFaddFL{\\cite{a,c} }\\DIFaddend %\n}%DIFAUXCMD"),
            "{out}"
        );
        // Only added, only deleted, reordered.
        let out = keys("\\citep{a}.\n", "\\citep{a,b}.\n");
        assert!(out.contains("{\\citep{a}\\DIFaddFL{\\citep{b}}}"), "{out}");
        let out = keys("\\parencite{a,b}.\n", "\\parencite{b}.\n");
        assert!(
            out.contains("{\\DIFdelFL{\\parencite{a}}\\parencite{b}}"),
            "{out}"
        );
        let out = keys("\\cite{a,b}.\n", "\\cite{b,a}.\n");
        assert!(out.contains("\\DIFcitekeys{"), "{out}");
        // Inside a section title and a footnote, and before `~` or punctuation.
        let out = keys("\\section{On \\cite{a}}\n", "\\section{On \\cite{b}}\n");
        assert!(out.contains("\\section{On \\DIFdelbegin"), "{out}");
        let out = keys(
            "x\\footnote{See \\cite{a}.}\n",
            "x\\footnote{See \\cite{b}.}\n",
        );
        assert!(out.contains("\\DIFcitekeys{"), "{out}");
        let out = keys("\\cite{a}~x\n", "\\cite{b}~x\n");
        assert!(out.contains("}%DIFAUXCMD\n~x"), "{out}");
    }

    #[test]
    fn citations_that_do_not_split_are_marked_whole() {
        let whole = |old: &str, new: &str| {
            let out = keys(old, new);
            assert!(!out.contains("\\DIFcitekeys"), "{out}");
        };
        whole("\\citep[p.~3]{a}\n", "\\citep[p.~3]{a,b}\n");
        whole("\\cite{a}\n", "\\citep{a}\n");
        whole("\\citet{a}\n", "\\citet{a,b}\n");
        whole("\\citep{*a,b}\n", "\\citep{*a,c}\n");
        whole("\\cite{\\key,b}\n", "\\cite{\\key,c}\n");
        whole("\\cite{a,a}\n", "\\cite{a,b}\n");
        // Whole mode is unchanged.
        let out = crate::diff("\\cite{a,b}\n", "\\cite{a,c}\n", &crate::Options::default()).text;
        assert!(out.contains("\\DIFdelFL{\\cite{a,b}\n}"), "{out}");
        // An unrelated addition nearby keeps its own markup.
        let out = keys("\\cite{a} x\n", "\\cite{b} x y\n");
        assert!(out.contains("\\DIFadd{y"), "{out}");
    }

    #[test]
    fn marks_changes_in_front_matter() {
        let diff = |old: &str, new: &str| crate::diff(old, new, &crate::Options::default()).text;
        // Only the changed part of a name or an affiliation is marked.
        let out = diff(
            "\\author[1]{\\fnm{Mark} \\sur{Bason}}\n",
            "\\author[1]{\\fnm{Marc} \\sur{Bason}}\n",
        );
        assert!(out.starts_with("\\author[1]{\\fnm{"), "{out}");
        assert!(
            out.contains("\\DIFdel{Mark}") && out.contains("\\DIFadd{Marc}"),
            "{out}"
        );
        let out = diff(
            "\\affiliation{Old Department, University}\n",
            "\\affiliation{New Department, University}\n",
        );
        assert!(out.contains("\\affiliation{\\DIFdelbegin"), "{out}");
        // An added author keeps the command, with its text marked.
        let out = diff("\\author{A}\n", "\\author{A}\n\\author{B}\n");
        assert!(out.contains("\\author{\\DIFadd{B}}"), "{out}");
        // A deleted author is commented out, not shown.
        let out = diff("\\author{A}\n\\author{B}\n", "\\author{A}\n");
        assert!(out.contains("%DIFDELCMD < \\author{"), "{out}");
        assert!(!out.contains("\\DIFdel{B}"), "{out}");
        // A changed optional argument shows the command as deleted and added.
        let out = diff("\\author[1]{A}\n", "\\author[2]{A}\n");
        assert!(out.contains("%DIFDELCMD < \\author[1]"), "{out}");
        assert!(out.contains("\\author[2]{\\DIFadd{A}}"), "{out}");
        // A key-value argument is not text.
        let out = diff(
            "\\affiliation{organization={Old}, city={X}}\n",
            "\\affiliation{organization={New}, city={X}}\n",
        );
        assert!(!out.contains("organization={\\DIF"), "{out}");
    }

    #[test]
    fn front_matter_names_do_not_break_other_commands() {
        let body = |preamble: &str, body: &str| {
            format!(
                "\\documentclass{{article}}\n{preamble}\\begin{{document}}\n{body}\n\\end{{document}}\n"
            )
        };
        // A document's own \state with two arguments stays whole.
        let preamble = "\\newcommand{\\state}[2]{\\rule{#1}{#2}}\n";
        let out = crate::diff(
            &body(preamble, "\\state{1pt}{2pt}"),
            &body(preamble, "\\state{3pt}{4pt}"),
            &crate::Options::default(),
        )
        .text;
        assert!(!out.contains("\\state{\\DIFadd"), "{out}");
        // Even without a definition, extra groups stay with the command.
        let out = crate::diff(
            "\\city{a}{b}\n",
            "\\city{c}{d}\n",
            &crate::Options::default(),
        )
        .text;
        assert!(!out.contains("\\city{\\DIF"), "{out}");
        // Optional arguments, as in beamer and elsarticle, stay attached.
        let out = crate::diff(
            "\\date{Long}\n",
            "\\date[Short]{Long}\n",
            &crate::Options::default(),
        )
        .text;
        assert!(out.contains("\\date[Short]{"), "{out}");
        let out = crate::diff(
            "x\n",
            "x\n\\affiliation[lab]{organization={Lab},city={X}}\n",
            &crate::Options::default(),
        )
        .text;
        assert!(
            out.contains("\\affiliation[lab]{organization={Lab},city={X}}"),
            "{out}"
        );
        // `=` in an ordinary footnote is text.
        let out = crate::diff(
            "Text\\footnote{Cost = cheap}.\n",
            "Text\\footnote{Cost = dear}.\n",
            &crate::Options::default(),
        )
        .text;
        assert!(out.contains("\\DIFadd{dear}"), "{out}");
    }

    #[test]
    fn marks_text_inside_the_documents_own_macros() {
        let preamble = "\\documentclass{article}\n\\usepackage{xcolor}\n\
                        \\newcommand{\\red}[1]{\\textcolor{red}{#1}}\n\\begin{document}\n";
        let old = format!("{preamble}One. Three.\n\\end{{document}}\n");
        let new = format!("{preamble}One. \\red{{Two.}} Three.\n\\end{{document}}\n");
        let result = crate::diff(&old, &new, &crate::Options::default());
        assert!(
            result.text.contains("\\red{\\DIFadd{Two.}}"),
            "{}",
            result.text
        );

        // Without a definition, a macro can be named in the options.
        let options = crate::Options {
            text_commands: vec![crate::TextCommand::new("hl")],
            ..crate::Options::default()
        };
        let result = crate::diff("A old b.", "A \\hl{new} b.", &options);
        assert!(
            result.text.contains("\\hl{\\DIFadd{new}}"),
            "{}",
            result.text
        );
        let result = crate::diff("A old b.", "A \\hl{new} b.", &crate::Options::default());
        assert!(!result.text.contains("\\hl{\\DIFadd"), "{}", result.text);
    }

    #[test]
    fn keys_ignore_comments_and_line_breaks() {
        let a = crate::parse::parse("Some  text % note\nhere.");
        let b = crate::parse::parse("Some text\nhere.");
        assert_eq!(
            seq_key("Some  text % note\nhere.", &a),
            seq_key("Some text\nhere.", &b)
        );
    }
}
