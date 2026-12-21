//! Finds the file that each `\includegraphics` loads, the way graphicx does,
//! and hashes its contents.
//!
//! graphicx finds a file by trying, for each extension in its list, the
//! name with that extension in the current directory and then in each
//! `\graphicspath` directory. The list and the extensions it can load
//! depend on the engine. difftexr does not know the engine, so it follows
//! the search for pdfTeX and for XeTeX and only trusts a file that both
//! would load. Files found through TeX's own search paths (kpathsea and
//! `TEXINPUTS`) are not looked for.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::project::{Files, Probe};

use super::{Occurrence, Settings};

/// This is the BLAKE3 hash of a file's contents. Two files with the same
/// digest have the same contents.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({self})")
    }
}

/// This says what file an `\includegraphics` loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The file was found, relative to the main file's directory.
    Resolved {
        path: PathBuf,
        /// This is the extension that graphicx loads the file with, such as
        /// `.png`.
        extension: String,
        digest: Digest,
    },
    /// No file was found in any place that graphicx looks.
    Missing,
    /// The file cannot be found for certain: the name or the settings use
    /// macros, the engines would load different files, or the preamble
    /// changes how an EPS file is converted.
    Unknown,
    /// Looking for or reading the file failed. The text says why. This is
    /// never taken to mean that the file is missing.
    ReadError(String),
}

/// This holds what [`resolve`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// There is one resolution for each occurrence, in the same order.
    pub resolutions: Vec<Resolution>,
    /// These are all the paths that were looked at, whether a file was
    /// there or not. A change at any of them can change a resolution.
    pub dependencies: Vec<PathBuf>,
}

/// This is pdfTeX's list of extensions, from `pdftex.def`. `.eps` comes last because pdftex.def
/// adds it at `\begin{document}` when it loads epstopdf.
const PDFTEX_EXTENSIONS: &[&str] = &[
    ".pdf", ".png", ".jpg", ".mps", ".jpeg", ".jbig2", ".jb2", ".PDF", ".PNG", ".JPG", ".JPEG",
    ".JBIG2", ".JB2", ".eps",
];

/// These are the extensions that pdfTeX has a rule to load.
const PDFTEX_RULES: &[&str] = &[
    ".eps", ".jb2", ".jbig2", ".jpeg", ".JPEG", ".jpg", ".JPG", ".mps", ".pdf", ".PDF", ".png",
    ".PNG",
];

/// This is XeTeX's list of extensions, from `xetex.def`.
const XETEX_EXTENSIONS: &[&str] = &[
    ".pdf", ".PDF", ".ai", ".AI", ".png", ".PNG", ".jpg", ".JPG", ".jpeg", ".JPEG", ".jp2", ".JP2",
    ".jpf", ".JPF", ".bmp", ".BMP", ".ps", ".PS", ".eps", ".EPS", ".mps", ".MPS",
];

/// These are the extensions that XeTeX has a rule to load. It also loads
/// any other extension, as EPS.
const XETEX_RULES: &[&str] = &[
    ".ai", ".AI", ".bmp", ".BMP", ".eps", ".EPS", ".jp2", ".JP2", ".jpeg", ".JPEG", ".jpf", ".JPF",
    ".jpg", ".JPG", ".mps", ".MPS", ".pdf", ".PDF", ".png", ".PNG", ".ps", ".PS",
];

/// pdfTeX has no rule for these extensions, so only XeTeX could load them,
/// and the engines never agree on them. They are listed so that such a file
/// never counts, whatever the settings say.
const UNCONVERTED: &[&str] = &[".EPS", ".ps", ".PS"];

/// pdfTeX converts a file with this extension to PDF through epstopdf while
/// it runs, and XeTeX passes it to Ghostscript through xdvipdfmx. The picture
/// comes from the file alone, so its contents are compared like those of any
/// other image, unless the preamble changes how EPS files are converted.
const EPS: &str = ".eps";

/// This is how one engine searches.
struct Profile<'a> {
    extensions: Vec<&'a str>,
    rules: &'static [&'static str],
    /// This is true if the engine loads an extension without a rule.
    loads_any: bool,
}

/// Finds the file of each occurrence in `files`, with `settings` (those of
/// the document's own preamble, or of the root document for an included
/// file).
pub fn resolve(files: &dyn Files, occurrences: &[Occurrence], settings: &Settings) -> Resolved {
    let directories = search_directories(settings);
    let profiles = directories.as_ref().map(|_| profiles(settings));
    let names: Vec<Option<Name>> = occurrences
        .iter()
        .map(|o| {
            let ready = o.supported && directories.is_some();
            ready.then(|| Name::parse(&o.file_name)).flatten()
        })
        .collect();

    // Every path that a search may look at is probed at once.
    let mut candidates: Vec<String> = Vec::new();
    if let (Some(directories), Some(profiles)) = (&directories, &profiles) {
        for name in names.iter().flatten() {
            for profile in profiles {
                for stem in name.stems(profile) {
                    for directory in directories {
                        candidates.push(format!("{directory}{stem}"));
                    }
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|c| seen.insert(c.clone()));
    let paths: Vec<&Path> = candidates.iter().map(Path::new).collect();
    let probes: HashMap<&str, Probe> = candidates
        .iter()
        .map(String::as_str)
        .zip(files.probe(&paths))
        .collect();

    let outcomes: Vec<Outcome> = names
        .iter()
        .map(|name| {
            let (Some(name), Some(directories), Some(profiles)) = (name, &directories, &profiles)
            else {
                return Outcome::Unknown;
            };
            let outcomes: Vec<Outcome> = profiles
                .iter()
                .map(|profile| name.search(profile, directories, &probes))
                .collect();
            combine(&outcomes, settings.eps_conversion_changed)
        })
        .collect();

    // Every file that was found is hashed at once.
    let mut found: Vec<&str> = outcomes
        .iter()
        .filter_map(|o| match o {
            Outcome::Found { path, .. } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    let found_paths: Vec<&Path> = found.iter().map(Path::new).collect();
    let digests: HashMap<&str, Result<Digest, String>> = found
        .iter()
        .copied()
        .zip(
            files
                .digests(&found_paths)
                .into_iter()
                .map(|d| d.map(Digest)),
        )
        .collect();

    let resolutions = outcomes
        .iter()
        .map(|outcome| match outcome.clone() {
            Outcome::Found { path, extension } => {
                let digest = digests
                    .get(path.as_str())
                    .cloned()
                    .unwrap_or_else(|| Err("the file was not hashed".to_owned()));
                match digest {
                    Ok(digest) => Resolution::Resolved {
                        path: PathBuf::from(path),
                        extension,
                        digest,
                    },
                    Err(message) => Resolution::ReadError(message),
                }
            }
            Outcome::NotFound => Resolution::Missing,
            Outcome::Unknown => Resolution::Unknown,
            Outcome::Error(message) => Resolution::ReadError(message),
        })
        .collect();
    Resolved {
        resolutions,
        dependencies: candidates.into_iter().map(PathBuf::from).collect(),
    }
}

/// Returns the directories that graphicx searches, as prefixes: the current
/// directory first, then each `\graphicspath` entry. Returns `None` if the
/// settings cannot be followed.
fn search_directories(settings: &Settings) -> Option<Vec<String>> {
    if !settings.supported {
        return None;
    }
    let mut directories = vec![String::new()];
    for path in &settings.paths {
        // An absolute directory, or one with spaces at its ends, cannot be
        // mapped into the document's files for certain.
        if path.starts_with('/') || path.trim() != path || path.contains('"') {
            return None;
        }
        // LaTeX adds the slash that a directory lacks.
        if path.is_empty() || path.ends_with('/') {
            directories.push(path.clone());
        } else {
            directories.push(format!("{path}/"));
        }
    }
    Some(directories)
}

fn profiles(settings: &Settings) -> [Profile<'_>; 2] {
    let declared: Option<Vec<&str>> = settings
        .extensions
        .as_ref()
        .map(|list| list.iter().map(String::as_str).collect());
    let mut pdftex = declared
        .clone()
        .unwrap_or_else(|| PDFTEX_EXTENSIONS.to_vec());
    if !pdftex.contains(&".eps") {
        pdftex.push(".eps");
    }
    [
        Profile {
            extensions: pdftex,
            rules: PDFTEX_RULES,
            loads_any: false,
        },
        Profile {
            extensions: declared.unwrap_or_else(|| XETEX_EXTENSIONS.to_vec()),
            rules: XETEX_RULES,
            loads_any: true,
        },
    ]
}

/// This is a file name split the way LaTeX's `\filename@parse` splits it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Name {
    /// This is everything up to the last `/`, including it.
    area: String,
    /// This is the rest up to the last dot, or all of the rest.
    base: String,
    /// This is what follows the last dot, if there is one.
    extension: Option<String>,
}

impl Name {
    /// Splits `name`, or returns `None` for a name that graphicx would not
    /// read as written: an absolute path, quotes, spaces at its ends, an
    /// empty base, or a compressed file.
    fn parse(name: &str) -> Option<Name> {
        if name.is_empty() || name.trim() != name || name.starts_with('/') || name.contains('"') {
            return None;
        }
        let (area, rest) = match name.rfind('/') {
            Some(slash) => (&name[..=slash], &name[slash + 1..]),
            None => ("", name),
        };
        let (base, extension) = match rest.rfind('.') {
            Some(dot) => (&rest[..dot], Some(&rest[dot + 1..])),
            None => (rest, None),
        };
        if base.is_empty() || extension.is_some_and(|e| e.is_empty() || e == "gz") {
            return None;
        }
        Some(Name {
            area: area.to_owned(),
            base: base.to_owned(),
            extension: extension.map(str::to_owned),
        })
    }

    /// Returns every name without a directory that a search with `profile`
    /// may look for.
    fn stems(&self, profile: &Profile) -> Vec<String> {
        let stem = format!("{}{}", self.area, self.base);
        match &self.extension {
            None => profile
                .extensions
                .iter()
                .map(|e| format!("{stem}{e}"))
                .collect(),
            Some(extension) => {
                let written = format!("{stem}.{extension}");
                let mut stems = vec![written.clone()];
                stems.extend(profile.extensions.iter().map(|e| format!("{written}{e}")));
                stems
            }
        }
    }

    /// Follows graphicx's search with `profile`.
    fn search(
        &self,
        profile: &Profile,
        directories: &[String],
        probes: &HashMap<&str, Probe>,
    ) -> Outcome {
        let stem = format!("{}{}", self.area, self.base);
        let found = match &self.extension {
            None => search_extensions(&stem, profile, directories, probes),
            Some(extension) => {
                let written = format!("{stem}.{extension}");
                let dotted = format!(".{extension}");
                let direct = first_existing(&written, directories, probes).found(&dotted);
                // Without the file, or without a rule for its extension,
                // graphicx also tries the whole name with each extension
                // appended, and keeps the first search's result if that
                // finds nothing.
                let has_rule = profile.rules.contains(&dotted.as_str());
                let keep = match direct {
                    Outcome::Found { .. } => has_rule,
                    Outcome::NotFound => false,
                    Outcome::Unknown | Outcome::Error(_) => true,
                };
                if keep {
                    direct
                } else {
                    match search_extensions(&written, profile, directories, probes) {
                        Outcome::NotFound => direct,
                        other => other,
                    }
                }
            }
        };
        match found {
            Outcome::Found { extension, .. }
                if !profile.loads_any && !profile.rules.contains(&extension.as_str()) =>
            {
                // LaTeX stops with "Unknown graphics extension".
                Outcome::Unknown
            }
            other => other,
        }
    }
}

/// Tries `stem` with each extension of `profile` in turn.
fn search_extensions(
    stem: &str,
    profile: &Profile,
    directories: &[String],
    probes: &HashMap<&str, Probe>,
) -> Outcome {
    for extension in &profile.extensions {
        match first_existing(&format!("{stem}{extension}"), directories, probes).found(extension) {
            Outcome::NotFound => {}
            other => return other,
        }
    }
    Outcome::NotFound
}

/// This is the result of looking for a name in the search directories.
enum Lookup {
    Found(String),
    NotFound,
    Unknown,
    Error(String),
}

impl Lookup {
    fn found(self, extension: &str) -> Outcome {
        match self {
            Lookup::Found(path) => Outcome::Found {
                path,
                extension: extension.to_owned(),
            },
            Lookup::NotFound => Outcome::NotFound,
            Lookup::Unknown => Outcome::Unknown,
            Lookup::Error(message) => Outcome::Error(message),
        }
    }
}

/// Looks for `name` in each directory in turn, as `\IfFileExists` does with
/// `\graphicspath`. A directory and the name are joined as text, as TeX
/// joins them.
fn first_existing(name: &str, directories: &[String], probes: &HashMap<&str, Probe>) -> Lookup {
    for directory in directories {
        let path = format!("{directory}{name}");
        match probes.get(path.as_str()) {
            Some(Probe::File) => return Lookup::Found(path),
            Some(Probe::Missing) => {}
            Some(Probe::Unsupported(_)) | None => return Lookup::Unknown,
            Some(Probe::Error(message)) => return Lookup::Error(message.clone()),
        }
    }
    Lookup::NotFound
}

/// This is the result of one engine's search.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Found { path: String, extension: String },
    NotFound,
    Unknown,
    Error(String),
}

/// Combines the outcomes of the engines. A file counts only if every engine
/// loads the same one. An EPS file does not count if `eps_conversion_changed`
/// is true (see [`Settings::eps_conversion_changed`]).
fn combine(outcomes: &[Outcome], eps_conversion_changed: bool) -> Outcome {
    if let Some(Outcome::Error(message)) = outcomes.iter().find(|o| matches!(o, Outcome::Error(_)))
    {
        return Outcome::Error(message.clone());
    }
    match outcomes {
        [first, rest @ ..] if rest.iter().all(|o| o == first) => match first {
            Outcome::Found { extension, .. }
                if UNCONVERTED.contains(&extension.as_str())
                    || (extension == EPS && eps_conversion_changed) =>
            {
                Outcome::Unknown
            }
            other => other.clone(),
        },
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::occurrences;
    use crate::project::MemoryFiles;

    /// Resolves the images of `body`, with `preamble`, in `files`.
    fn resolve_in(files: &[(&str, &str)], preamble: &str, body: &str) -> Vec<Resolution> {
        let src = format!("{preamble}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        let found = occurrences(&src);
        resolve(
            &MemoryFiles::from_slice(files),
            &found.list,
            &found.settings,
        )
        .resolutions
    }

    fn path_of(resolution: &Resolution) -> Option<&str> {
        match resolution {
            Resolution::Resolved { path, .. } => path.to_str(),
            _ => None,
        }
    }

    #[test]
    fn tries_extensions_before_directories() {
        let files = [("fig.png", "local"), ("img/fig.pdf", "found by the path")];
        let found = resolve_in(&files, "\\graphicspath{{img/}}", "\\includegraphics{fig}");
        assert_eq!(path_of(&found[0]), Some("img/fig.pdf"));
    }

    #[test]
    fn engines_that_load_different_files_give_unknown() {
        // pdfTeX tries .png before .PDF, and XeTeX .PDF before .png.
        let files = [("fig.png", "a"), ("fig.PDF", "b")];
        assert_eq!(
            resolve_in(&files, "", "\\includegraphics{fig}"),
            [Resolution::Unknown]
        );
    }

    #[test]
    fn finds_names_with_and_without_an_extension() {
        let files = [("a.png", "a"), ("dir/b.pdf", "b"), ("c.d.png", "c")];
        let found = resolve_in(
            &files,
            "",
            "\\includegraphics{a} \\includegraphics{a.png} \\includegraphics{dir/b} \\includegraphics{c.d}",
        );
        let paths: Vec<Option<&str>> = found.iter().map(path_of).collect();
        assert_eq!(
            paths,
            [
                Some("a.png"),
                Some("a.png"),
                Some("dir/b.pdf"),
                Some("c.d.png")
            ]
        );
        match &found[0] {
            Resolution::Resolved { extension, .. } => assert_eq!(extension, ".png"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_missing_explicit_file_is_looked_for_with_appended_extensions() {
        let files = [("fig.pdf.png", "x")];
        let found = resolve_in(&files, "", "\\includegraphics{fig.pdf}");
        assert_eq!(path_of(&found[0]), Some("fig.pdf.png"));
    }

    #[test]
    fn an_unknown_suffix_tries_appended_extensions_first() {
        let found = resolve_in(
            &[("plot.v2", "raw"), ("plot.v2.pdf", "pdf")],
            "",
            "\\includegraphics{plot.v2}",
        );
        assert_eq!(path_of(&found[0]), Some("plot.v2.pdf"));
        // Alone, plot.v2 is an error in pdfTeX and EPS in XeTeX.
        let alone = resolve_in(&[("plot.v2", "raw")], "", "\\includegraphics{plot.v2}");
        assert_eq!(alone, [Resolution::Unknown]);
    }

    #[test]
    fn finds_eps_files_after_the_other_extensions() {
        let only_eps = [("fig.eps", "eps")];
        for body in ["\\includegraphics{fig}", "\\includegraphics{fig.eps}"] {
            let found = resolve_in(&only_eps, "", body);
            assert_eq!(path_of(&found[0]), Some("fig.eps"), "{body}");
        }
        // Both engines try .pdf before .eps, unless the extension is given.
        let both = [("fig.eps", "eps"), ("fig.pdf", "pdf")];
        let found = resolve_in(&both, "", "\\includegraphics{fig}");
        assert_eq!(path_of(&found[0]), Some("fig.pdf"));
        let found = resolve_in(&both, "", "\\includegraphics{fig.eps}");
        assert_eq!(path_of(&found[0]), Some("fig.eps"));
        // The PDF that epstopdf writes is not a candidate for `fig`.
        let converted = [("fig.eps", "eps"), ("fig-eps-converted-to.pdf", "pdf")];
        let found = resolve_in(&converted, "", "\\includegraphics{fig}");
        assert_eq!(path_of(&found[0]), Some("fig.eps"));
    }

    #[test]
    fn eps_with_another_conversion_and_ps_give_unknown() {
        // pdfTeX has no rule for .ps or .EPS, so only XeTeX would load them.
        for (file, body) in [
            ("fig.ps", "\\includegraphics{fig}"),
            ("fig.ps", "\\includegraphics{fig.ps}"),
            ("fig.EPS", "\\includegraphics{fig}"),
            ("fig.EPS", "\\includegraphics{fig.EPS}"),
        ] {
            assert_eq!(
                resolve_in(&[(file, "x")], "", body),
                [Resolution::Unknown],
                "{file} {body}"
            );
        }
        // These change how EPS files are converted, but not other images.
        for preamble in [
            "\\usepackage{pst-pdf}",
            "\\usepackage[pdf]{auto-pst-pdf}",
            "\\usepackage{graphicx,pdftricks}",
            "\\DoNotLoadEpstopdf\n\\documentclass{article}",
        ] {
            let files = [("fig.eps", "eps"), ("other.png", "png")];
            let found = resolve_in(
                &files,
                preamble,
                "\\includegraphics{fig}\\includegraphics{other}",
            );
            assert_eq!(found[0], Resolution::Unknown, "{preamble}");
            assert_eq!(path_of(&found[1]), Some("other.png"), "{preamble}");
        }
        // epstopdf with options can change the order of the extensions, so
        // no image is compared. Without options it changes nothing.
        let files = [("fig.png", "png")];
        for preamble in [
            "\\usepackage[prepend]{epstopdf}",
            "\\PassOptionsToPackage{prepend}{epstopdf}\n\\usepackage{epstopdf}",
            "\\PassOptionsToPackage{prepend}{graphicx,epstopdf-base}",
        ] {
            let found = resolve_in(&files, preamble, "\\includegraphics{fig}");
            assert_eq!(found, [Resolution::Unknown], "{preamble}");
        }
        // The optional argument after the name is the date of the version.
        for preamble in [
            "\\usepackage{epstopdf}",
            "\\usepackage{epstopdf}[2020/01/24]",
            "\\PassOptionsToPackage{}{epstopdf}",
        ] {
            let found = resolve_in(&files, preamble, "\\includegraphics{fig}");
            assert_eq!(path_of(&found[0]), Some("fig.png"), "{preamble}");
        }
    }

    #[test]
    fn a_comment_does_not_hide_a_package_from_a_root_without_images() {
        // The images are in an included file, so only the settings come
        // from the root.
        let root =
            "\\usepackage{pst-%\n  pdf}\n\\begin{document}\n\\input{chapter}\n\\end{document}\n";
        assert!(occurrences(root).settings.eps_conversion_changed);
        let escaped = "\\usepackage{graphicx}\\% pst-pdf\n\\begin{document}\n\\end{document}\n";
        assert!(!occurrences(escaped).settings.eps_conversion_changed);
        // A `%` inside `\verb` starts no comment, so the one after it does.
        let verbatim = "\\setbox0=\\hbox{\\verb|%|}\\usepackage{pst-%\n  pdf}\n\
                        \\begin{document}\n\\input{chapter}\n\\end{document}\n";
        assert!(occurrences(verbatim).settings.eps_conversion_changed);
        // Passing options to pst-pdf does not load it.
        let passed = "\\PassOptionsToPackage{pdf}{pst-pdf}\n\\begin{document}\n\\end{document}\n";
        assert!(!occurrences(passed).settings.eps_conversion_changed);
    }

    #[test]
    fn settings_that_cannot_be_followed_give_unknown() {
        assert_eq!(
            resolve_in(
                &[("fig.png", "x")],
                "\\graphicspath{{/abs/}}",
                "\\includegraphics{fig}"
            ),
            [Resolution::Unknown]
        );
        for name in ["/abs/fig.png", " fig", "\"fig\"", "fig.png.gz", "\\x"] {
            let body = format!("\\includegraphics{{{name}}}");
            assert_eq!(
                resolve_in(&[("fig.png", "x")], "", &body),
                [Resolution::Unknown],
                "{name}"
            );
        }
    }

    #[test]
    fn a_directory_without_a_slash_gets_one() {
        let files = [
            ("imgfig.pdf", "joined"),
            ("img/fig.pdf", "in the directory"),
        ];
        let found = resolve_in(&files, "\\graphicspath{{img}}", "\\includegraphics{fig}");
        assert_eq!(path_of(&found[0]), Some("img/fig.pdf"));
    }

    #[test]
    fn declared_extensions_replace_the_lists() {
        let files = [("fig.png", "png"), ("fig.jpg", "jpg")];
        let found = resolve_in(
            &files,
            "\\DeclareGraphicsExtensions{.jpg,.png}",
            "\\includegraphics{fig}",
        );
        assert_eq!(path_of(&found[0]), Some("fig.jpg"));
    }

    #[test]
    fn missing_files_and_equal_contents() {
        let files = [("a.png", "same"), ("b.png", "same"), ("c.png", "other")];
        let found = resolve_in(
            &files,
            "",
            "\\includegraphics{a} \\includegraphics{b} \\includegraphics{c} \\includegraphics{none}",
        );
        let digest = |r: &Resolution| match r {
            Resolution::Resolved { digest, .. } => *digest,
            other => panic!("{other:?}"),
        };
        assert_eq!(digest(&found[0]), digest(&found[1]));
        assert_ne!(digest(&found[0]), digest(&found[2]));
        assert_eq!(found[3], Resolution::Missing);
    }

    #[test]
    fn lists_every_path_looked_at() {
        let src = "\\begin{document}\n\\includegraphics{fig}\n\\end{document}";
        let found = occurrences(src);
        let resolved = resolve(&MemoryFiles::from_slice(&[]), &found.list, &found.settings);
        assert_eq!(resolved.resolutions, [Resolution::Missing]);
        assert!(resolved.dependencies.contains(&PathBuf::from("fig.pdf")));
        assert!(resolved.dependencies.contains(&PathBuf::from("fig.BMP")));
    }

    #[test]
    fn git_and_the_disk_give_the_same_digests() {
        use crate::project::{Disk, GitRevision};
        let dir = std::env::temp_dir().join(format!("difftexr-resolve-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::write(dir.join("img/a.png"), [0u8, 1, 2, 0xff]).unwrap();
        std::fs::write(dir.join("b.pdf"), "pdf").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("b.pdf", dir.join("link.pdf")).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "init"]);

        let src = "\\graphicspath{{img/}}\n\\begin{document}\n\\includegraphics{a}\n\
                   \\includegraphics{b}\n\\includegraphics{link}\n\\includegraphics{none}\n\\end{document}";
        let found = occurrences(src);
        let from_disk = resolve(&Disk::new(&dir), &found.list, &found.settings);
        let from_git = resolve(
            &GitRevision::open(&dir, "HEAD").unwrap(),
            &found.list,
            &found.settings,
        );
        assert!(matches!(
            from_disk.resolutions[0],
            Resolution::Resolved { .. }
        ));
        assert_eq!(from_disk.resolutions[..2], from_git.resolutions[..2]);
        #[cfg(unix)]
        {
            // Git keeps a symbolic link as a link, which TeX on the disk follows.
            assert!(matches!(
                from_disk.resolutions[2],
                Resolution::Resolved { .. }
            ));
            assert_eq!(from_git.resolutions[2], Resolution::Unknown);
        }
        assert_eq!(from_git.resolutions[3], Resolution::Missing);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
