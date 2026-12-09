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
//! An image gets no mark if markup cannot be written around it (see
//! [`Occurrence::markable`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use super::{Digest, Graphics, Occurrence, Resolution, Signature, occurrences};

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
    /// This is the old file of an image whose file changed in shared text,
    /// for showing the old image next to the new one.
    pub old_file: Option<OldFile>,
    /// These are the texts of the optional arguments of the command.
    pub options: Vec<String>,
    /// This is true for `\includegraphics*`, which clips the image.
    pub starred: bool,
}

/// This is a file of the old version, which the output can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldFile {
    /// This is the path of the file in the old version, relative to the
    /// main file's directory.
    pub path: std::path::PathBuf,
    pub extension: String,
    pub digest: Digest,
}

/// This holds the marks of the new images, by the byte where each command
/// starts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Marks {
    marks: BTreeMap<usize, Mark>,
}

impl Marks {
    /// Decides how each image of `new` is marked. `graphics` holds the files
    /// that the images of both versions load.
    pub(crate) fn new(old: &str, new: &str, graphics: &Graphics) -> Self {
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
        // each can be used once.
        let new_names: HashSet<&str> = new_list.iter().map(|n| n.signature.name.as_str()).collect();
        let old_names: HashSet<&str> = old_list.iter().map(|o| o.signature.name.as_str()).collect();
        let mut renamable: HashMap<(&str, bool, &[String], Digest), usize> = HashMap::new();
        for o in &old_list {
            if new_names.contains(o.signature.name.as_str()) {
                continue;
            }
            if let Some(Resolution::Resolved { digest, .. }) = old_file(o) {
                let s = &o.signature;
                *renamable
                    .entry((s.command.as_str(), s.starred, s.options.as_slice(), *digest))
                    .or_default() += 1;
            }
        }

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
            let old_file = match old {
                Some(Resolution::Resolved {
                    path,
                    extension,
                    digest,
                }) if when_shared => Some(OldFile {
                    path: path.clone(),
                    extension: extension.clone(),
                    digest: *digest,
                }),
                _ => None,
            };
            // Only an image whose name the old version does not have can be a
            // rename. The others are framed where they are added, so that they
            // do not use up an old image that another image renames.
            let new_name = !old_names.contains(n.signature.name.as_str());
            let renames = match file {
                Some(Resolution::Resolved { digest, .. }) if new_name => {
                    let s = &n.signature;
                    let key = (s.command.as_str(), s.starred, s.options.as_slice(), *digest);
                    match renamable.get_mut(&key) {
                        Some(count) if *count > 0 => {
                            *count -= 1;
                            true
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
            marks.insert(
                n.command_span.start,
                Mark {
                    span: n.span.clone(),
                    command: n.command_span.clone(),
                    in_float: n.in_float,
                    when_added: !renames && more_than_before(n),
                    when_shared,
                    old_file,
                    options: n.signature.options.clone(),
                    starred: n.signature.starred,
                },
            );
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
