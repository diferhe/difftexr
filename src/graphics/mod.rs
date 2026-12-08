//! Finds the images that a document includes, so that a changed image file
//! can be marked even when the line that includes it stays the same.
//!
//! [`occurrences`] lists each `\includegraphics` that is written out in the
//! source and that TeX runs once, where it stands. Finding the file that
//! each one loads, and comparing its contents, comes later.

mod occurrences;

pub use occurrences::occurrences;

use std::ops::Range;

/// The `\includegraphics` commands of one document, and the settings in its
/// preamble that decide where their files are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Occurrences {
    pub settings: Settings,
    pub list: Vec<Occurrence>,
}

/// The settings from the preamble that graphicx uses to find a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// The directories from `\graphicspath{{dir/}...}`, as written, in order.
    pub paths: Vec<String>,
    /// The extensions from `\DeclareGraphicsExtensions{.pdf,...}`, or `None`
    /// for the driver's own list.
    pub extensions: Option<Vec<String>>,
    /// False if a setting could not be read, for example because it uses a
    /// macro. Then no file can be found with certainty.
    pub supported: bool,
}

/// One `\includegraphics` in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    /// The command, its arguments and the spaces after it, up to a comment,
    /// a paragraph break or anything else. Both versions keep these spaces,
    /// so that latexrevise can give back the text around the image.
    pub span: Range<usize>,
    /// The command and its arguments only.
    pub command_span: Range<usize>,
    pub signature: Signature,
    /// False if the file cannot be found from the source alone: the name
    /// uses a macro, the command is incomplete, or the graphics settings
    /// change in the body before it.
    pub supported: bool,
}

/// What an `\includegraphics` says, as written. Two occurrences with the same
/// signature load the same file with the same options, as long as the
/// settings and the files are the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// The command name without the backslash, such as `includegraphics`.
    pub command: String,
    pub starred: bool,
    /// The text inside each optional argument, in order.
    pub options: Vec<String>,
    /// The text inside the required argument, the file name.
    pub name: String,
}
