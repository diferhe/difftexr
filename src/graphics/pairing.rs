//! Decides, before the text is compared, which new images get a frame.
//!
//! The old and new images are paired by their signatures, in order, as the
//! longest common sequence. Between two such pairs, a new image whose
//! command, star and options equal those of an old image there, and whose
//! file has the same contents, is that image renamed. Each new image gets a
//! decision from the contents of the files:
//!
//! | Pair | Contents | Decision |
//! |---|---|---|
//! | same signature | same, or a file is not known | unchanged |
//! | same signature | different, or the old file is missing | changed |
//! | only the name differs | same | renamed, without a frame |
//! | other differences | | added, with a frame |
//! | no partner | | added, with a frame |
//!
//! Images in mathematics are never marked.

use std::collections::BTreeMap;
use std::ops::Range;

use similar::Algorithm;

use crate::align::{self, Budget, Region};

use super::{Graphics, Occurrence, Resolution, occurrences};

/// This says how to mark one new image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mark {
    /// This covers the command and the spaces after it in the new version.
    pub span: Range<usize>,
    /// This covers the command alone.
    pub command: Range<usize>,
    pub in_float: bool,
    /// This covers the old command and the spaces after it, for an image
    /// whose line stayed the same while its file changed. The old command
    /// is then shown as deleted in front of the framed new one. It is `None`
    /// for an added image, which is framed only where the text comparison
    /// shows it as added.
    pub old_span: Option<Range<usize>>,
}

/// This holds the marks of the new images, by the byte where each command
/// starts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Marks {
    marks: BTreeMap<usize, Mark>,
}

impl Marks {
    /// Pairs the images of `old` and `new` and decides which new images get
    /// a frame. `graphics` holds the files that each one loads.
    pub(crate) fn new(old: &str, new: &str, graphics: &Graphics, budget: Budget) -> Self {
        let old_list = occurrences(old).list;
        let new_list = occurrences(new).list;
        let key = |o: &Occurrence| {
            let s = &o.signature;
            format!(
                "{}\u{0}{}\u{0}{}\u{0}{}",
                s.command,
                s.starred,
                s.options.join("\u{1}"),
                s.name
            )
        };
        let old_keys: Vec<String> = old_list.iter().map(key).collect();
        let new_keys: Vec<String> = new_list.iter().map(key).collect();
        let ops = align::diff_slices(Algorithm::Myers, &old_keys, &new_keys, budget);

        let old_file = |o: &Occurrence| graphics.old.get(&o.command_span.start);
        let new_file = |o: &Occurrence| graphics.new.get(&o.command_span.start);
        let mut marks = BTreeMap::new();
        let mut add = |n: &Occurrence, old_span: Option<Range<usize>>| {
            if !n.in_math {
                marks.insert(
                    n.command_span.start,
                    Mark {
                        span: n.span.clone(),
                        command: n.command_span.clone(),
                        in_float: n.in_float,
                        old_span,
                    },
                );
            }
        };
        for region in align::regions(&ops) {
            match region {
                Region::Equal { old, new } => {
                    for (o, n) in old_list[old].iter().zip(&new_list[new]) {
                        if contents_changed(old_file(o), new_file(n)) {
                            add(n, Some(o.span.clone()));
                        }
                    }
                }
                Region::Change { old, new } => {
                    // A new image is a rename of an old one in the same stretch
                    // if their files have the same contents. Each old image
                    // counts once. Every other new image gets a frame.
                    let olds = &old_list[old];
                    let mut used = vec![false; olds.len()];
                    for n in &new_list[new] {
                        let partner = (0..olds.len()).find(|&k| {
                            !used[k] && is_rename(&olds[k], n, old_file(&olds[k]), new_file(n))
                        });
                        match partner {
                            Some(k) => used[k] = true,
                            None => add(n, None),
                        }
                    }
                }
            }
        }
        Self { marks }
    }

    /// Returns the marks of the images whose command lies inside `range`, in
    /// order.
    pub(crate) fn within(&self, range: Range<usize>) -> impl Iterator<Item = &Mark> {
        self.marks
            .range(range.start..range.end)
            .map(|(_, mark)| mark)
            .filter(move |mark| mark.command.end <= range.end)
    }

    /// Returns true if an image with a mark starts inside `range`.
    pub(crate) fn any_within(&self, range: Range<usize>) -> bool {
        self.marks.range(range).next().is_some()
    }
}

/// Returns true if the file of an image whose line stayed the same changed:
/// both files are known and differ, or the old one is missing.
fn contents_changed(old: Option<&Resolution>, new: Option<&Resolution>) -> bool {
    match (old, new) {
        (
            Some(Resolution::Resolved { digest: old, .. }),
            Some(Resolution::Resolved { digest: new, .. }),
        ) => old != new,
        (Some(Resolution::Missing), Some(Resolution::Resolved { .. })) => true,
        _ => false,
    }
}

/// Returns true if `new` only renames the file of `old`: the same command,
/// star and options, and a file with the same contents.
fn is_rename(
    old: &Occurrence,
    new: &Occurrence,
    old_file: Option<&Resolution>,
    new_file: Option<&Resolution>,
) -> bool {
    let (o, n) = (&old.signature, &new.signature);
    let same_command = o.command == n.command && o.starred == n.starred && o.options == n.options;
    let same_contents = matches!(
        (old_file, new_file),
        (
            Some(Resolution::Resolved { digest: old, .. }),
            Some(Resolution::Resolved { digest: new, .. }),
        ) if old == new
    );
    same_command && same_contents
}
