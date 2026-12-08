//! Finds the images that a document includes, so that a changed image file
//! can be marked even when the line that includes it stays the same.
//!
//! [`occurrences`] lists each `\includegraphics` that is written out in the
//! source, where it stands, and says whether its file can be found from the
//! source alone. [`resolve`] finds the file that each one loads and hashes
//! its contents.

mod occurrences;
pub(crate) mod pairing;
mod regions;
mod resolve;

pub use occurrences::occurrences;
pub use resolve::{Digest, Resolution, Resolved, resolve};

use std::collections::BTreeMap;
use std::ops::Range;

/// This holds what the caller found about the image files of both versions,
/// for [`crate::diff_with_graphics`]. Each map gives the resolution of an
/// image by the byte where its command starts, in the text that is compared.
/// An image that is not in a map counts as [`Resolution::Unknown`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graphics {
    pub old: BTreeMap<usize, Resolution>,
    pub new: BTreeMap<usize, Resolution>,
    /// This is the directory for copies of old images with
    /// [`crate::GraphicsMarkup::Both`], relative to where the output is
    /// compiled. Without it, `Both` behaves like `NewOnly`. The caller writes the copies that
    /// [`crate::Diff::old_images`] lists.
    pub old_images_dir: Option<String>,
}

/// This is a copy of an old image that the output shows and the caller
/// must write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldImage {
    /// This is the path of the image in the old version, relative to the
    /// main file's directory.
    pub source: std::path::PathBuf,
    /// This is the hash of its contents, which the copy must have.
    pub digest: Digest,
    /// This is the name of the copy in [`Graphics::old_images_dir`].
    pub name: String,
}

/// This holds the `\includegraphics` commands of one document and the
/// settings in its preamble that decide where their files are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Occurrences {
    pub settings: Settings,
    pub list: Vec<Occurrence>,
}

/// This holds the settings from the preamble that graphicx uses to find a
/// file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// These are the directories from `\graphicspath{{dir/}...}`, as
    /// written and in order.
    pub paths: Vec<String>,
    /// These are the extensions from `\DeclareGraphicsExtensions{.pdf,...}`.
    /// `None` means that the driver's own list applies.
    pub extensions: Option<Vec<String>>,
    /// This is false if a setting could not be read for certain, for example
    /// because it uses a macro or stands in a group or a hook. Then no file
    /// can be found with certainty.
    pub supported: bool,
}

/// This describes one `\includegraphics` in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    /// This covers the command, its arguments and the spaces after it, up to
    /// a comment, a paragraph break or anything else. Both versions keep
    /// these spaces, so that latexrevise can give back the text around the
    /// image.
    pub span: Range<usize>,
    /// This covers the command and its arguments only.
    pub command_span: Range<usize>,
    pub signature: Signature,
    /// This is true if the image stands in a figure or table float, where
    /// markup uses the `FL` commands.
    pub in_float: bool,
    /// This is true if the image stands in mathematics.
    pub in_math: bool,
    /// This is true if markup can be written around the command: it is
    /// complete, TeX runs it once, and it is not in mathematics. Its file
    /// need not be known.
    pub markable: bool,
    /// This is false if the file cannot be found from the source alone, or
    /// if TeX may run the command any number of times. The name may use a
    /// macro, the command may be incomplete, a graphics setting may change in
    /// the body before it, or it may stand in a loop or a conditional.
    pub supported: bool,
}

/// This is what an `\includegraphics` says, as written. Two signatures are
/// equal when their text is equal. With the same settings and files, equal
/// signatures load the same file with the same options, unless an option
/// uses a macro whose meaning changed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Signature {
    /// This is the command name without the backslash, such as
    /// `includegraphics`.
    pub command: String,
    pub starred: bool,
    /// These are the texts inside the optional arguments, in order, without
    /// comments and with the spaces that the key-value parser ignores taken
    /// out. Options that differ only in comments, spaces and line breaks are
    /// equal.
    pub options: Vec<String>,
    /// This is the text inside the required argument, which is the file name,
    /// without comments.
    pub name: String,
}

/// This holds the files of the images of one text, in the form that
/// [`Graphics::old`] and [`Graphics::new`] take, and every path that was
/// looked at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextFiles {
    pub resolutions: BTreeMap<usize, Resolution>,
    pub dependencies: Vec<std::path::PathBuf>,
}

/// Finds the images of `text` and the files that they load in `files`.
/// `settings` replaces the text's own graphics settings, for an included
/// file whose settings are those of the root document.
pub fn resolve_text(
    text: &str,
    files: &dyn crate::project::Files,
    settings: Option<&Settings>,
) -> TextFiles {
    let found = occurrences(text);
    let settings = settings.unwrap_or(&found.settings);
    let resolved = resolve(files, &found.list, settings);
    TextFiles {
        resolutions: found
            .list
            .iter()
            .map(|o| o.command_span.start)
            .zip(resolved.resolutions)
            .collect(),
        dependencies: resolved.dependencies,
    }
}
