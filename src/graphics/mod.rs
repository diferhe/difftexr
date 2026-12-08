//! Finds the images that a document includes, so that a changed image file
//! can be marked even when the line that includes it stays the same.
//!
//! [`occurrences`] lists each `\includegraphics` that is written out in the
//! source, where it stands, and says whether its file can be found from the
//! source alone. [`resolve`] finds the file that each one loads and hashes
//! its contents.

mod occurrences;
mod regions;
mod resolve;

pub use occurrences::occurrences;
pub use resolve::{Digest, Resolution, Resolved, resolve};

use std::ops::Range;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// This is the command name without the backslash, such as
    /// `includegraphics`.
    pub command: String,
    pub starred: bool,
    /// These are the texts inside the optional arguments, in order.
    pub options: Vec<String>,
    /// This is the text inside the required argument, which is the file name.
    pub name: String,
}
