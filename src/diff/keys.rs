//! Comparison keys, atom shapes, and helpers for text arguments.

use std::collections::HashSet;

use crate::commands::{self, EnvClass, Safety};
use crate::parse::{ArgKind, Command, Node, NodeKind};

use super::{Atom, TextMacros, lookup};

// --- Comparison keys --------------------------------------------------------

/// Returns a normalised form of `nodes` for comparison. Comments are left
/// out, a paragraph break becomes a line break, and any other run of
/// whitespace becomes one space. So reflowing a paragraph does not count as
/// a change.
pub(super) fn seq_key(src: &str, nodes: &[Node]) -> String {
    let mut key = String::new();
    push_seq_key(src, nodes, &mut key);
    key
}

pub(super) fn node_key(src: &str, node: &Node) -> String {
    let mut key = String::new();
    push_node_key(src, node, &mut key);
    key
}

fn push_seq_key(src: &str, nodes: &[Node], key: &mut String) {
    let start = key.len();
    let mut after_comment = false;
    // This is true if the key ends with a control word such as `\w`, which
    // a following letter would otherwise seem to continue.
    let mut after_control_word = false;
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
                after_control_word = false;
            }
            _ => {
                // After a comment, a word can follow a control word with
                // nothing between them, as in `\w%` followed by `cm` on the
                // next line. TeX reads these as two tokens, so the key keeps
                // them apart with a space, as in `\w cm`.
                let before = key.len();
                push_node_key(src, node, key);
                if after_control_word
                    && key[before..].starts_with(|c: char| c.is_ascii_alphabetic())
                {
                    key.insert(before, ' ');
                }
                after_control_word = matches!(&node.kind, NodeKind::Command(command)
                    if command.args.is_empty()
                        && src[command.head.clone()].ends_with(|c: char| c.is_ascii_alphabetic()));
            }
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

/// Returns true for the citation commands that are marked key by key in
/// [`crate::CitationMarkup::Keys`]. Others, such as `\citet` or `\autocite`,
/// do not split cleanly by key: they print authors with separators, or make
/// footnotes.
pub(super) fn is_key_citation(name: &str) -> bool {
    matches!(name, "cite" | "citep" | "parencite")
}

/// Returns the keys of a citation that has only its braced key argument,
/// with plain keys and no duplicates. Returns `None` for anything else, such
/// as a citation with a note, natbib's `*key`, or a macro among the keys.
pub(super) fn citation_keys(src: &str, command: &Command) -> Option<Vec<String>> {
    let [arg] = command.args.as_slice() else {
        return None;
    };
    if arg.kind != ArgKind::Required || !arg.is_closed() {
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

/// Shape of an atom that can be compared from the inside when it changes:
/// commands with text arguments, groups, environments with text inside,
/// equations in fine math mode, and citations in key mode. Atoms with the
/// same shape are compared recursively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Shape<'n> {
    Math(&'n str),
    DisplayMath,
    InlineMath,
    Command(&'n str),
    Group,
    Env(&'n str),
    Cite(&'n str),
}

pub(super) fn shape<'n>(
    atom: &Atom<'n>,
    fine_math: bool,
    citation_keys: bool,
    macros: &TextMacros,
) -> Option<Shape<'n>> {
    let node = atom.node;
    if fine_math {
        // In fine mode, two versions of an equation are compared term by
        // term. Their delimiters and arguments are checked then.
        match &node.kind {
            NodeKind::Env(env)
                if env.end.is_some() && commands::environment(&env.name) == EnvClass::Math =>
            {
                return Some(Shape::Math(&env.name));
            }
            NodeKind::DisplayMath(math) if math.close.is_some() => {
                return Some(Shape::DisplayMath);
            }
            NodeKind::InlineMath(math) if math.close.is_some() => {
                return Some(Shape::InlineMath);
            }
            _ => {}
        }
    }
    match &node.kind {
        NodeKind::Command(command) => lookup(macros, &command.name)
            .filter(commands::Spec::has_text_args)
            .map(|_| Shape::Command(command.name.as_str()))
            .or_else(|| {
                (citation_keys && is_key_citation(&command.name))
                    .then_some(Shape::Cite(command.name.as_str()))
            }),
        NodeKind::Group(group) if group.close.is_some() => Some(Shape::Group),
        NodeKind::Env(env) if env.end.is_some() => match commands::environment(&env.name) {
            EnvClass::Transparent | EnvClass::Float | EnvClass::List | EnvClass::Tabular => {
                Some(Shape::Env(&env.name))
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
pub(super) fn is_colour_only(node: &Node) -> bool {
    matches!(node.kind, NodeKind::InlineMath(_))
        || node
            .as_command()
            .and_then(|c| commands::command(&c.name))
            .is_some_and(|spec| matches!(spec.safety, Safety::ColourOnly | Safety::Citation))
}

pub(super) fn atom_keys(src: &str, atoms: &[Atom]) -> Vec<String> {
    atoms.iter().map(|atom| node_key(src, atom.node)).collect()
}

/// Returns the smallest pieces of `nodes`: words, punctuation, command
/// names and so on, including those inside arguments and environments.
/// Similarity is measured on these, so that two paragraphs that each hold
/// one large environment can still be recognised as versions of each other.
/// In fine math mode, inline mathematics is split too, so that a paragraph
/// whose only change is inside a formula is compared with its old version.
pub(super) fn leaves<'s>(src: &'s str, nodes: &[Node], fine_math: bool) -> Vec<&'s str> {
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

pub(super) fn has_text_args(command: &Command, macros: &TextMacros) -> bool {
    lookup(macros, &command.name).is_some_and(|spec| {
        spec.has_text_args()
            && command.args.iter().all(|a| a.slot < spec.args.len())
            && command
                .args
                .iter()
                .all(|a| a.kind == ArgKind::Verbatim || a.is_closed())
    })
}

/// Returns true if `arg` is one of the text arguments of `spec`. An argument
/// of front matter that holds `key=value` pairs, such as elsarticle's
/// `\affiliation{organization=...}`, is not text, even where the same
/// command takes text in other classes.
pub(super) fn holds_text(spec: &commands::Spec, src: &str, arg: &crate::parse::Arg) -> bool {
    let key_value = spec.safety == Safety::FrontMatter
        && arg
            .body
            .iter()
            .any(|n| n.kind == NodeKind::Other && n.text(src) == "=");
    spec.is_text_arg(arg.slot) && !key_value
}

pub(crate) fn arg_key(src: &str, arg: &crate::parse::Arg) -> String {
    match arg.kind {
        ArgKind::Verbatim => src[arg.span.clone()].to_owned(),
        _ => seq_key(src, &arg.body),
    }
}
