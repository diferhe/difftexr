//! Decides, before the text is compared, how each new image is marked if
//! the text comparison writes it.
//!
//! The text comparison decides where an image stands: in text that both
//! versions share, or in text that was added. Each new image therefore gets
//! two answers, one for each case:
//!
//! - **Shared text.** The image is framed, and its command shown as deleted
//!   in front, if its file changed: an old image with the same signature
//!   loads a file with other contents, or none was found for it. Images with
//!   the same signature load the same file, so any of them will do.
//! - **Added text.** The image is framed, unless it only renames an old
//!   image: its own name is new, and the old image has the same command,
//!   star and options, a file with the same contents, and a name that no
//!   longer occurs in the new version. Each old image is taken for one
//!   rename at most. The image is not framed either if the old version has
//!   as many images with the same signature and contents as the new one.
//!   Then only the text around it changed, as when its paragraph was
//!   rewritten.
//!
//! For [`crate::GraphicsMarkup::Both`], a framed image also gets the old
//! image that it replaces, if there is one, to show next to it:
//!
//! - **Shared text.** The old image is the one with the same signature.
//! - **Added text.** The images of both versions are lined up in the order
//!   in which they stand, and images with the same signature line up with
//!   each other. Between two images that line up, the old images with a
//!   signature that the new version lacks are paired in order with the new
//!   images with a signature that the old version lacks. A framed new image
//!   then shows the old image that it is paired with. So a figure whose file
//!   was replaced by one with another name and other contents is shown next
//!   to the old figure, whether or not its caption changed too. An old and a
//!   new image look the same if they have the same contents and the same
//!   options for showing an old image (see [`old_options`]). Such pairs are
//!   left out of the pairing, and so are renames and images inside the
//!   options of another image.
//!
//! An image gets no mark if markup cannot be written around it (see
//! [`Occurrence::markable`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use similar::Algorithm;

use super::{Digest, Graphics, Occurrence, Resolution, Signature, occurrences};
use crate::align::{Budget, Region, diff_slices, regions};

/// This says how to mark one new image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mark {
    /// This covers the command and the spaces after it in the new version.
    pub span: Range<usize>,
    /// This covers the command alone.
    pub command: Range<usize>,
    pub in_float: bool,
    /// This is true if the image gets a frame where the text comparison
    /// writes it as added.
    pub when_added: bool,
    /// This is true if the image gets a frame, with its command shown as
    /// deleted, where the text comparison copies it unchanged.
    pub when_shared: bool,
    /// This is the old image to show next to this one where the text
    /// comparison copies it unchanged, if its file changed.
    pub old_when_shared: Option<OldVersion>,
    /// This is the old image to show next to this one where the text
    /// comparison writes it as added, if it replaces one.
    pub old_when_added: Option<OldVersion>,
}

/// This is an image of the old version, which the output can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldVersion {
    /// This is the path of the file in the old version, relative to the
    /// main file's directory.
    pub path: std::path::PathBuf,
    pub extension: String,
    pub digest: Digest,
    /// These are the options to show the old image with, as
    /// [`old_options`] gives them.
    pub options: String,
}

impl OldVersion {
    /// Returns the old image that `o` shows, if its file was found.
    fn of(o: &Occurrence, file: Option<&Resolution>) -> Option<Self> {
        match file {
            Some(Resolution::Resolved {
                path,
                extension,
                digest,
            }) => Some(Self {
                path: path.clone(),
                extension: extension.clone(),
                digest: *digest,
                options: old_options(&o.signature.options, o.signature.starred),
            }),
            _ => None,
        }
    }
}

/// This holds the marks of the new images, by the byte where each command
/// starts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Marks {
    marks: BTreeMap<usize, Mark>,
}

impl Marks {
    /// Decides how each image of `new` is marked. `graphics` holds the files
    /// that the images of both versions load. With a `budget`, the images
    /// that replace old ones with another name are paired with them, within
    /// that budget.
    pub(crate) fn new(old: &str, new: &str, graphics: &Graphics, budget: Option<Budget>) -> Self {
        let old_list = occurrences(old).list;
        let new_list = occurrences(new).list;
        let old_file = |o: &Occurrence| graphics.old.get(&o.command_span.start);
        let new_file = |o: &Occurrence| graphics.new.get(&o.command_span.start);

        // The file of an old image with each signature. A file that is known,
        // or known to be missing, is preferred to one that is not, such as the
        // file of a copy in a loop.
        let is_known = |file: Option<&Resolution>| {
            matches!(
                file,
                Some(Resolution::Resolved { .. } | Resolution::Missing)
            )
        };
        // Signatures compare names as the text comparison sees them, so two
        // images with the same signature can still load different files, as
        // `a b` and `a  b` do. Such a signature says nothing about the file.
        let mut by_signature: HashMap<&Signature, Option<&Resolution>> = HashMap::new();
        let mut ambiguous: HashSet<&Signature> = HashSet::new();
        for o in &old_list {
            let file = old_file(o);
            let entry = by_signature.entry(&o.signature).or_insert(file);
            if is_known(file) && !is_known(*entry) {
                *entry = file;
            } else if is_known(file) && is_known(*entry) && contents(*entry) != contents(file) {
                ambiguous.insert(&o.signature);
            }
        }
        for signature in &ambiguous {
            by_signature.insert(signature, None);
        }
        // These are the old images that a new image may rename: their name no
        // longer occurs, and their file is known. They are indexed by what a
        // rename leaves unchanged (command, star, options and contents), and
        // each can be used once. The first ones are used first. An image
        // inside the options of another one is written with that one, so it
        // neither renames nor is renamed.
        let old_outer = outer(&old_list);
        let new_outer = outer(&new_list);
        let new_names: HashSet<&str> = (new_outer.iter())
            .map(|&j| new_list[j].signature.name.as_str())
            .collect();
        let old_names: HashSet<&str> = (old_outer.iter())
            .map(|&i| old_list[i].signature.name.as_str())
            .collect();
        let new_is_outer: HashSet<usize> = (new_outer.iter())
            .map(|&j| new_list[j].command_span.start)
            .collect();
        let mut renamable: HashMap<(&str, bool, &[String], Digest), Vec<usize>> = HashMap::new();
        for &i in old_outer.iter().rev() {
            let o = &old_list[i];
            if new_names.contains(o.signature.name.as_str()) {
                continue;
            }
            if let Some(Resolution::Resolved { digest, .. }) = old_file(o) {
                let s = &o.signature;
                renamable
                    .entry((s.command.as_str(), s.starred, s.options.as_slice(), *digest))
                    .or_default()
                    .push(i);
            }
        }
        // These are the old images that a rename used, by their index, and
        // the new images that rename one, by the byte where they start.
        let mut renamed: HashSet<usize> = HashSet::new();
        let mut renaming: HashSet<usize> = HashSet::new();

        // The text comparison may write an image as added only because the
        // text around it changed, as when a paragraph is rewritten or the
        // command that holds it changes. Such an image is not framed if the
        // old version has as many images with its signature and contents as
        // the new one has. The contents count only if the file was found.
        let old_counts = counts(&old_list, &graphics.old);
        let new_counts = counts(&new_list, &graphics.new);
        let more_than_before = |n: &Occurrence| {
            let key = (&n.signature, contents(new_file(n)));
            new_counts.get(&key) > old_counts.get(&key)
        };

        let mut marks = BTreeMap::new();
        for n in new_list.iter().filter(|n| n.markable) {
            let file = new_file(n);
            let old = by_signature.get(&n.signature).copied().flatten();
            let when_shared = by_signature
                .get(&n.signature)
                .is_some_and(|old| contents_changed(*old, file));
            // The old image has the same signature, and so the same options.
            let old_when_shared = OldVersion::of(n, old).filter(|_| when_shared);
            // Only an image whose name the old version does not have can be a
            // rename. The others are framed where they are added, so that they
            // do not use up an old image that another image renames.
            let new_name = !old_names.contains(n.signature.name.as_str())
                && new_is_outer.contains(&n.command_span.start);
            let renames = match file {
                Some(Resolution::Resolved { digest, .. }) if new_name => {
                    let s = &n.signature;
                    let key = (s.command.as_str(), s.starred, s.options.as_slice(), *digest);
                    let used = renamable.get_mut(&key).and_then(Vec::pop);
                    used.map(|i| renamed.insert(i)).is_some()
                }
                _ => false,
            };
            if renames {
                renaming.insert(n.command_span.start);
            }
            marks.insert(
                n.command_span.start,
                Mark {
                    span: n.span.clone(),
                    command: n.command_span.clone(),
                    in_float: n.in_float,
                    when_added: !renames && more_than_before(n),
                    when_shared,
                    old_when_shared,
                    old_when_added: None,
                },
            );
        }

        if let Some(budget) = budget {
            let images = Images {
                old: &old_list,
                new: &new_list,
                old_outer: &old_outer,
                new_outer: &new_outer,
                renamed: &renamed,
                renaming: &renaming,
            };
            pair_replacements(&images, graphics, budget, &mut marks);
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

    /// Returns true if an image that gets a frame when it is added starts
    /// inside `range`.
    pub(crate) fn any_within(&self, range: Range<usize>) -> bool {
        self.marks.range(range).any(|(_, mark)| mark.when_added)
    }
}

/// This holds the images of both versions for [`pair_replacements`].
struct Images<'a> {
    old: &'a [Occurrence],
    new: &'a [Occurrence],
    /// These are the indices of the images that do not stand inside the
    /// command of another image, as [`outer`] gives them.
    old_outer: &'a [usize],
    new_outer: &'a [usize],
    /// These are the indices of the old images that a rename used.
    renamed: &'a HashSet<usize>,
    /// These are the new images that rename an old one, by the byte where
    /// their command starts.
    renaming: &'a HashSet<usize>,
}

/// Finds the old image that each new image replaces, for the new images
/// that are framed where they are added (see the module documentation). The
/// images are lined up within `budget`.
///
/// Images inside the options of another one are written with that one, so
/// the pairing leaves them out everywhere. Of the other images, only those
/// whose signature the other version does not have take part. A new image
/// with an old signature usually stands in shared text, where it is shown
/// next to the old image with that signature. If the signature of an old
/// image is gone, every copy of that image is gone. Renames do not take part
/// either.
fn pair_replacements(
    images: &Images,
    graphics: &Graphics,
    budget: Budget,
    marks: &mut BTreeMap<usize, Mark>,
) {
    let (old_list, new_list) = (images.old, images.new);
    // The images are lined up by signature, so that an image whose file
    // changed under the same signature still lines up with its old version.
    let old_keys: Vec<&Signature> = (images.old_outer.iter())
        .map(|&i| &old_list[i].signature)
        .collect();
    let new_keys: Vec<&Signature> = (images.new_outer.iter())
        .map(|&j| &new_list[j].signature)
        .collect();
    let old_signatures: HashSet<&Signature> = old_keys.iter().copied().collect();
    let new_signatures: HashSet<&Signature> = new_keys.iter().copied().collect();
    let old_version = |i: usize| {
        let o = &old_list[i];
        OldVersion::of(o, graphics.old.get(&o.command_span.start))
    };
    let ops = diff_slices(Algorithm::Myers, &old_keys, &new_keys, budget);
    for region in regions(&ops) {
        let Region::Change { old, new } = region else {
            continue;
        };
        let olds: Vec<usize> = (images.old_outer[old].iter().copied())
            .filter(|i| !images.renamed.contains(i))
            .filter(|&i| !new_signatures.contains(&old_list[i].signature))
            .collect();
        let news = (images.new_outer[new].iter())
            .map(|&j| &new_list[j])
            .filter(|n| !images.renaming.contains(&n.command_span.start))
            .filter(|n| !old_signatures.contains(&n.signature));
        // An old and a new image that look the same are not shown as a
        // replacement, so such pairs are taken out first.
        let mut by_look: HashMap<(Digest, String), Vec<usize>> = HashMap::new();
        for &i in olds.iter().rev() {
            if let Some(v) = old_version(i) {
                by_look.entry((v.digest, v.options)).or_default().push(i);
            }
        }
        let mut taken: HashSet<usize> = HashSet::new();
        let mut rest = Vec::new();
        for n in news {
            let look = OldVersion::of(n, graphics.new.get(&n.command_span.start));
            match look.and_then(|v| by_look.get_mut(&(v.digest, v.options))?.pop()) {
                Some(i) => {
                    taken.insert(i);
                }
                None => rest.push(n.command_span.start),
            }
        }
        // Every remaining new image keeps its place in the order, even one
        // without a frame, so that the pairs after it do not shift. Only a
        // framed image shows its old image.
        let olds = olds.into_iter().filter(|i| !taken.contains(i));
        for (i, start) in olds.zip(rest) {
            if let Some(mark) = marks.get_mut(&start).filter(|m| m.when_added) {
                mark.old_when_added = old_version(i);
            }
        }
    }
}

/// Returns the indices of the images in `list` that do not stand inside the
/// command of another image, in the order in which they start.
fn outer(list: &[Occurrence]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by_key(|&i| list[i].command_span.start);
    let mut end = 0;
    order.retain(|&i| {
        let span = &list[i].command_span;
        let outer = span.start >= end;
        if outer {
            end = span.end;
        }
        outer
    });
    order
}

/// Returns the digest of `file` if it was found.
fn contents(file: Option<&Resolution>) -> Option<Digest> {
    match file {
        Some(Resolution::Resolved { digest, .. }) => Some(*digest),
        _ => None,
    }
}

/// Counts the images in `list` by their signature and the contents of their
/// file, which `files` gives by the byte where each command starts.
fn counts<'a>(
    list: &'a [Occurrence],
    files: &BTreeMap<usize, Resolution>,
) -> HashMap<(&'a Signature, Option<Digest>), usize> {
    let mut counts = HashMap::new();
    for o in list {
        let file = files.get(&o.command_span.start);
        *counts.entry((&o.signature, contents(file))).or_default() += 1;
    }
    counts
}

/// Returns true if the file of an image changed: both files are known and
/// differ, or only the new one was found.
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

/// Returns the options of an image that also apply to its old version
/// shown next to it: `page`, `trim`, `viewport`, `clip` and `angle`, with
/// plain values. Sizes are left out, because the old image is set at the
/// height of the new one. An entry whose value uses a macro is left out
/// too, because it may not work in the new preamble, and the other entries
/// are kept. A value in braces, such as `trim={1 2 3 4}`, is kept. The
/// options come in the normal form of [`Signature`], without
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
    for entry in super::split_top_level(text, ',').into_iter().map(str::trim) {
        let key = entry.split('=').next().unwrap_or("").trim();
        let plain = !entry.contains(['\\', '%', '#', '[', ']']) && super::balanced(entry);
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
