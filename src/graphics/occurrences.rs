//! Lists the `\includegraphics` commands that are written out in a source,
//! where they stand.
//!
//! A command counts if TeX runs it once where it stands. A caption or a
//! section title may run again in a list of figures or a table of contents,
//! which still counts. An image is left out if TeX does not run it where it
//! stands (see [`super::regions`]). Commands inside a comment, `\verb`, or a
//! verbatim or opaque environment (such as `tikzpicture`) are left out too.
//! An image that TeX may run any number of times, in a loop or a
//! conditional, is listed but not supported.

use crate::commands::{self, EnvClass};
use crate::diff::keys::arg_key;
use crate::lex::{self, TokenKind};
use crate::parse::{self, ArgKind, Command, Node, NodeKind};

use super::regions::{self, Regions};
use super::{Occurrence, Occurrences, Settings, Signature, split_top_level, top_level_bytes};

/// These characters make a file name depend on macros or on how TeX reads
/// it, so that the name as written is not the name of the file.
const NOT_LITERAL: &[char] = &['\\', '#', '%', '{', '}', '~', '$'];

/// Lists the `\includegraphics` commands of `src`, with the graphics
/// settings of its preamble. Without `\begin{document}`, `src` is a fragment
/// such as an included file: all of it counts as body, and the settings are
/// those of the document that includes it.
pub fn occurrences(src: &str) -> Occurrences {
    // Most documents have no images, so the search returns at once for them.
    // A root document may still hold the settings for the images of the
    // files that it includes.
    // A comment may split a word, as in `pst-%` and `pdf` on the next line,
    // so the words are looked for in the text without comments.
    let text = without_comments(src);
    let mentions = |word| text.contains(word);
    if ![
        "includegraphics",
        "graphicspath",
        "input@path",
        "Graphics",
        "epstopdf",
        "Epstopdf",
        "pst-pdf",
        "pdftricks",
        "setkeys",
    ]
    .into_iter()
    .any(mentions)
    {
        return Occurrences {
            settings: Settings {
                supported: true,
                ..Settings::default()
            },
            list: Vec::new(),
        };
    }
    let nodes = parse::parse(src);
    let mut scanner = Scanner {
        src,
        regions: regions::regions(src),
        settings: Settings {
            supported: true,
            ..Settings::default()
        },
        list: Vec::new(),
        in_preamble: false,
        changed_in_body: false,
        nesting: 0,
        floats: 0,
        maths: 0,
    };
    match parse::find_document(&nodes) {
        Some((index, node, document)) => {
            scanner.in_preamble = true;
            scanner.walk(&nodes[..index]);
            // graphicx starts its search path from LaTeX's `\input@path`, which
            // difftexr does not follow.
            if mentions_input_path(&src[..node.span.start]) {
                scanner.settings.supported = false;
            }
            scanner.in_preamble = false;
            scanner.walk(&document.body);
        }
        None => scanner.walk(&nodes),
    }
    Occurrences {
        settings: scanner.settings,
        list: scanner.list,
    }
}

struct Scanner<'a> {
    src: &'a str,
    regions: Regions,
    settings: Settings,
    list: Vec<Occurrence>,
    /// This is true while the walk is in the preamble, where settings are
    /// read and images are not listed.
    in_preamble: bool,
    /// This becomes true once the body changes a graphics setting. Images
    /// after that point cannot be found from the preamble's settings.
    changed_in_body: bool,
    /// This counts the groups, arguments and environments around the walk.
    /// A setting inside one of them may hold only until it ends, or may run
    /// later, as in `\AtBeginDocument{...}`.
    nesting: usize,
    /// This counts the floats around the walk.
    floats: usize,
    /// This counts the mathematics around the walk.
    maths: usize,
}

impl Scanner<'_> {
    fn walk(&mut self, nodes: &[Node]) {
        for (i, node) in nodes.iter().enumerate() {
            match &node.kind {
                NodeKind::Command(command) => self.command(nodes, i, command),
                NodeKind::Group(group) => self.nested(&group.body),
                NodeKind::InlineMath(math) | NodeKind::DisplayMath(math) => {
                    self.maths += 1;
                    self.nested(&math.body);
                    self.maths -= 1;
                }
                NodeKind::Env(env) => {
                    let class = commands::environment(&env.name);
                    if matches!(class, EnvClass::Verbatim | EnvClass::Opaque) {
                        continue;
                    }
                    let float = usize::from(class == EnvClass::Float);
                    let math = usize::from(class == EnvClass::Math);
                    self.floats += float;
                    self.maths += math;
                    for arg in &env.args {
                        self.nested(&arg.body);
                    }
                    self.nested(&env.body);
                    self.floats -= float;
                    self.maths -= math;
                }
                _ => {}
            }
        }
    }

    fn nested(&mut self, nodes: &[Node]) {
        self.nesting += 1;
        self.walk(nodes);
        self.nesting -= 1;
    }

    /// Handles the command at `nodes[index]`. Its arguments are walked too,
    /// and the regions say which parts of them TeX runs.
    fn command(&mut self, nodes: &[Node], index: usize, command: &Command) {
        let start = nodes[index].span.start;
        if !self.regions.is_excluded(start) {
            match command.name.as_str() {
                "graphicspath" | "DeclareGraphicsExtensions" => self.setting(start, command),
                // These change how files are found or converted in ways that
                // the search does not follow.
                "DeclareGraphicsRule"
                | "epstopdfDeclareGraphicsRule"
                | "epstopdfsetup"
                | "PrependGraphicsExtensions"
                | "AppendGraphicsExtensions" => self.lookup_changed(),
                // `\setkeys{Gin}{...}` sets keys for every image after it.
                "setkeys" if self.sets_lookup_keys(command) => self.lookup_changed(),
                "usepackage" | "RequirePackage" | "PassOptionsToPackage" if self.in_preamble => {
                    self.package(command)
                }
                "DoNotLoadEpstopdf" => self.settings.eps_conversion_changed = true,
                "includegraphics" if !self.in_preamble => self.record(nodes, index, command),
                _ => {}
            }
        }
        for arg in &command.args {
            self.nested(&arg.body);
        }
    }

    /// Notes that the way files are found changed. In the preamble, no file
    /// can be found with certainty, and in the body, none after this point.
    fn lookup_changed(&mut self) {
        if self.in_preamble {
            self.settings.supported = false;
        } else {
            self.changed_in_body = true;
        }
    }

    /// Reads the packages that `command`, a `\usepackage`, a
    /// `\RequirePackage` or a `\PassOptionsToPackage`, names. epstopdf with
    /// options can change the order of the extensions or the conversion of
    /// every image. pst-pdf and pdftricks change only how EPS files are
    /// converted.
    fn package(&mut self, command: &Command) {
        let mut required = command
            .args
            .iter()
            .enumerate()
            .filter(|(_, arg)| arg.kind == ArgKind::Required);
        let (has_options, arg) = if command.name == "PassOptionsToPackage" {
            let (Some((_, options)), Some((_, names))) = (required.next(), required.next()) else {
                return;
            };
            (!arg_key(self.src, options).trim().is_empty(), names)
        } else {
            let Some((position, names)) = required.next() else {
                return;
            };
            // Only an optional argument before the names contains options. The
            // one after them is the date of the version that is needed.
            let has_options = command.args[..position]
                .iter()
                .any(|arg| arg.kind == ArgKind::Optional);
            (has_options, names)
        };
        // Passing options does not load the package.
        let loads = command.name != "PassOptionsToPackage";
        let names = arg_key(self.src, arg);
        for name in names.split(',').map(str::trim) {
            match name {
                "epstopdf" | "epstopdf-base" if has_options => self.lookup_changed(),
                "pst-pdf" | "auto-pst-pdf" | "pdftricks" | "pdftricks2" if loads => {
                    self.settings.eps_conversion_changed = true;
                }
                _ => {}
            }
        }
    }

    /// Returns true if `command`, a `\setkeys`, sets a key of `Gin` that
    /// changes how a file is found.
    fn sets_lookup_keys(&self, command: &Command) -> bool {
        let mut required = command
            .args
            .iter()
            .filter(|arg| arg.kind == ArgKind::Required);
        let (Some(family), Some(keys)) = (required.next(), required.next()) else {
            return false;
        };
        maybe_name(&arg_key(self.src, family), &["Gin"])
            && overrides_lookup(&arg_key(self.src, keys))
    }

    /// Reads `\graphicspath` or `\DeclareGraphicsExtensions`, which starts at
    /// byte `start`. In the body, it only marks the settings as changed.
    fn setting(&mut self, start: usize, command: &Command) {
        if !self.in_preamble {
            self.changed_in_body = true;
            return;
        }
        let arg = command
            .args
            .iter()
            .find(|arg| arg.kind == ArgKind::Required && arg.is_closed());
        let certain = self.nesting == 0 && !self.regions.is_uncertain(start);
        let Some(arg) = arg.filter(|_| certain) else {
            self.settings.supported = false;
            return;
        };
        if command.name == "graphicspath" {
            match directories(self.src, &arg.body) {
                Some(paths) => self.settings.paths = paths,
                None => self.settings.supported = false,
            }
        } else {
            // graphicx removes every space from the list, also inside an entry.
            let text: String = self.src[arg.inner.clone()].split_whitespace().collect();
            if text.contains(NOT_LITERAL) {
                self.settings.supported = false;
            } else {
                self.settings.extensions = Some(
                    text.split(',')
                        .filter(|e| !e.is_empty())
                        .map(str::to_owned)
                        .collect(),
                );
            }
        }
    }

    /// Lists the `\includegraphics` at `nodes[index]`.
    fn record(&mut self, nodes: &[Node], index: usize, command: &Command) {
        let src = self.src;
        let options: Vec<String> = command
            .args
            .iter()
            .filter(|arg| arg.kind == ArgKind::Optional)
            .map(|arg| normalised_options(&arg_key(src, arg)))
            .collect();
        let required = command
            .args
            .iter()
            .find(|arg| arg.kind == ArgKind::Required);
        // The file is looked up by the name as written. The name is compared
        // as the text comparison sees it, so that an image in text that it
        // calls unchanged has the same signature.
        let file_name = required.map_or(String::new(), |arg| src[arg.inner.clone()].to_owned());
        let name = required.map_or(String::new(), |arg| arg_key(src, arg));
        // graphics' `\includegraphics[a][b]{name}` leaves the second optional
        // argument and the name outside the command, so there is no required
        // argument.
        let complete = required.is_some()
            && command.args.iter().all(|arg| arg.is_closed())
            && options.len() <= 1;
        let command_span = nodes[index].span.clone();
        let once = !self.regions.is_uncertain(command_span.start);
        // These keys of graphicx choose the type of a file or how it is read,
        // which the search does not follow.
        let overrides_lookup = options.iter().any(|text| overrides_lookup(text));
        let supported = complete
            && once
            && !overrides_lookup
            && !file_name.contains(NOT_LITERAL)
            && !self.changed_in_body
            && self.settings.supported;
        let mut end = command_span.end;
        for node in &nodes[index + 1..] {
            if node.kind != NodeKind::Space {
                break;
            }
            end = node.span.end;
        }
        self.list.push(Occurrence {
            span: command_span.start..end,
            command_span,
            in_float: self.floats > 0,
            in_math: self.maths > 0,
            markable: complete && once && self.maths == 0,
            signature: Signature {
                command: command.name.clone(),
                starred: command.is_starred(src),
                options,
                name,
            },
            file_name,
            supported,
        });
    }
}

/// Returns `src` without its comments, the way TeX reads it: a comment
/// removes the rest of its line, the line break and the spaces at the start
/// of the next line. A `%` inside `\verb` or a verbatim environment does not
/// start a comment.
fn without_comments(src: &str) -> std::borrow::Cow<'_, str> {
    if !src.contains('%') {
        return src.into();
    }
    let mut text = String::with_capacity(src.len());
    let mut after_comment = false;
    for token in lex::tokenize(src) {
        let token_text = &src[token.span.clone()];
        match token.kind {
            TokenKind::Comment => after_comment = true,
            // The spaces after a comment contain its line break and the spaces
            // at the start of the next line.
            TokenKind::Space if after_comment => after_comment = false,
            _ => {
                after_comment = false;
                text.push_str(token_text);
            }
        }
    }
    text.into()
}

/// Returns true if `options`, in the normal form of [`normalised_options`],
/// set a key of graphicx that chooses the type of a file or how it is read:
/// `ext`, `type`, `read` or `command`. The search does not follow these.
fn overrides_lookup(options: &str) -> bool {
    // keyval removes the spaces and one pair of braces around a whole
    // entry, and then around its key, so `{type=png}` and `{type}=png` set
    // the key `type`.
    let unbraced = |text: &str| {
        let text = text.trim();
        text.strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .filter(|t| super::balanced(t))
            .map_or(text, str::trim)
            .to_owned()
    };
    split_top_level(options, ',').into_iter().any(|entry| {
        let entry = unbraced(entry);
        let key = match top_level_bytes(&entry, '=').first() {
            Some(&at) => unbraced(&entry[..at]),
            None => unbraced(&entry),
        };
        maybe_name(&key, &["ext", "type", "read", "command"])
    })
}

/// Returns true if `text`, the name of a key or of a key family, may be one
/// of `names`. A name with other characters than letters and spaces, such as
/// a macro or an active character, may stand for one of them in a way that
/// is not followed here, so it counts as one. The cost of that is a missing
/// frame, never a wrong one. Spaces stay part of a name, as in the
/// `max width` key of adjustbox.
fn maybe_name(text: &str, names: &[&str]) -> bool {
    names.contains(&text) || !text.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
}

/// Returns the options of an image in a normal form, so that options which
/// differ only in comments and spaces are equal. `key` is the comparison key
/// of the argument, which has no comments and has each run of spaces made
/// one, as the text comparison sees it. The key-value parser of graphicx also
/// removes spaces around each entry and around its `=`, and empty entries do
/// nothing, so these go too.
fn normalised_options(key: &str) -> String {
    let spaced = |part: &str| {
        part.split([' ', '\t', '\n'])
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    split_top_level(key, ',')
        .into_iter()
        .map(|entry| match top_level_bytes(entry, '=').first() {
            Some(&at) => format!("{}={}", spaced(&entry[..at]), spaced(&entry[at + 1..])),
            None => spaced(entry),
        })
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// Returns true if `src` uses `\input@path` or `\Ginput@path` outside comments.
/// The lexer splits such a name into the command, `@` and the rest.
fn mentions_input_path(src: &str) -> bool {
    let tokens = crate::lex::tokenize(src);
    tokens.windows(3).any(|t| {
        let text = |i: usize| &src[t[i].span.clone()];
        t[0].kind == crate::lex::TokenKind::ControlWord
            && matches!(text(0), "\\input" | "\\Ginput")
            && text(1) == "@"
            && text(2) == "path"
            && t[1].span.start == t[0].span.end
            && t[2].span.start == t[1].span.end
    })
}

/// Returns the directories of `\graphicspath{{a/}{b/}}`, from the nodes
/// inside its argument, or `None` if they are not plain groups of text.
fn directories(src: &str, nodes: &[Node]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    for node in nodes {
        match &node.kind {
            NodeKind::Space | NodeKind::Comment => {}
            NodeKind::Group(group) if group.close.is_some() => {
                let text = parse::text_of(src, &group.body);
                if text.contains(NOT_LITERAL) {
                    return None;
                }
                paths.push(text.to_owned());
            }
            _ => return None,
        }
    }
    Some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the file names of the supported images of a body.
    fn names(body: &str) -> Vec<String> {
        let document =
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        occurrences(&document)
            .list
            .into_iter()
            .filter(|o| o.supported)
            .map(|o| o.signature.name)
            .collect()
    }

    #[test]
    fn finds_images_in_text_floats_and_arguments() {
        let body = "A \\includegraphics{a} b.\n\\begin{figure}\n\\includegraphics[width=1cm]{b}\n\
                    \\caption{\\includegraphics{c}}\n\\end{figure}\n\\resizebox{1cm}{!}{\\includegraphics{d}}\n\
                    $x \\includegraphics{e}$";
        assert_eq!(names(body), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn records_the_signature_and_the_spaces_after_the_command() {
        let src =
            "\\begin{document}\nA \\includegraphics*[width=1cm]{fig}  \n% note\n\\end{document}";
        let found = occurrences(src);
        let image = &found.list[0];
        assert_eq!(
            &src[image.command_span.clone()],
            "\\includegraphics*[width=1cm]{fig}"
        );
        assert_eq!(
            &src[image.span.clone()],
            "\\includegraphics*[width=1cm]{fig}  \n"
        );
        assert_eq!(
            image.signature,
            Signature {
                command: "includegraphics".into(),
                starred: true,
                options: vec!["width=1cm".into()],
                name: "fig".into(),
            }
        );
        assert!(image.supported);
    }

    #[test]
    fn the_spaces_stop_before_a_paragraph_break() {
        let src = "\\begin{document}\n\\includegraphics{fig}\n\nNext.\n\\end{document}";
        let image = &occurrences(src).list[0];
        assert!(
            !src[image.span.clone()].contains("\n\n"),
            "{:?}",
            &src[image.span.clone()]
        );
    }

    #[test]
    fn leaves_out_images_that_tex_does_not_run_once() {
        let body = "% \\includegraphics{comment}\n\
                    \\verb|\\includegraphics{verb}|\n\
                    \\begin{verbatim}\n\\includegraphics{verbatim}\n\\end{verbatim}\n\
                    \\begin{tikzpicture}\\node{\\includegraphics{tikz}};\\end{tikzpicture}\n\
                    \\detokenize{\\includegraphics{detok}% a comment\n}\n\
                    \\iffalse \\includegraphics{false} \\ifx a b \\fi \\includegraphics{false2}\\fi\n\
                    \\iffalse \\includegraphics{false3}\\else \\includegraphics{else}\\fi\n\
                    \\includegraphics{kept}";
        assert_eq!(names(body), ["else", "kept"]);
    }

    #[test]
    fn leaves_out_the_bodies_of_definitions() {
        let body = "\\newcommand{\\a}{\\includegraphics{a}}\n\
                    \\newcommand\\b[1]{\\includegraphics{b}}\n\
                    \\NewDocumentCommand\\c{m}{\\includegraphics{c}}\n\
                    \\newenvironment{pic}{\\includegraphics{d}}{}\n\
                    \\def\\e#1#2{\\includegraphics{e}}\n\
                    \\gdef\\f[#1]{\\includegraphics{f}}\n\
                    \\long\\edef\\g{\\includegraphics{g}}\n\
                    \\xdef\\h#1{{\\includegraphics{h}}}\n\
                    \\includegraphics{kept}";
        assert_eq!(names(body), ["kept"]);
    }

    #[test]
    fn names_with_macros_and_incomplete_commands_are_not_supported() {
        let body = "\\includegraphics{\\dir/fig} \\includegraphics{a~b} \\includegraphics[x][y]{fig}\n\
                    \\includegraphics{ok} \\includegraphics{open";
        let found: Vec<(String, bool)> = occurrences(&format!("\\begin{{document}}\n{body}"))
            .list
            .into_iter()
            .map(|o| (o.signature.name, o.supported))
            .collect();
        assert_eq!(
            found,
            [
                ("\\dir/fig".to_owned(), false),
                ("a~b".to_owned(), false),
                (String::new(), false),
                ("ok".to_owned(), true),
                ("open".to_owned(), false),
            ]
        );
    }

    #[test]
    fn reads_the_settings_of_the_preamble() {
        let src = "\\documentclass{article}\n\\graphicspath{{fig/}{ img/sub/ }}\n\
                   \\DeclareGraphicsExtensions{.pdf, .png}\n\
                   \\newcommand\\x{\\graphicspath{{other/}}}\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        let found = occurrences(src);
        assert_eq!(found.settings.paths, ["fig/", " img/sub/ "]);
        assert_eq!(
            found.settings.extensions,
            Some(vec![".pdf".into(), ".png".into()])
        );
        assert!(found.settings.supported);
        assert!(found.list[0].supported);
    }

    #[test]
    fn settings_that_cannot_be_read_make_every_image_unsupported() {
        for preamble in [
            "\\graphicspath{{\\figdir/}}",
            "\\graphicspath{fig/}",
            "{\\graphicspath{{fig/}}}",
            "\\DeclareGraphicsExtensions{\\ext}",
        ] {
            let src = format!(
                "{preamble}\n\\begin{{document}}\n\\includegraphics{{a}}\n\\end{{document}}"
            );
            let found = occurrences(&src);
            assert!(!found.settings.supported, "{preamble}");
            assert!(!found.list[0].supported, "{preamble}");
        }
    }

    #[test]
    fn a_setting_changed_in_the_body_affects_the_images_after_it() {
        let src = "\\begin{document}\n\\includegraphics{a}\n\\graphicspath{{x/}}\n\\includegraphics{b}\n\\end{document}";
        let supported: Vec<bool> = occurrences(src).list.iter().map(|o| o.supported).collect();
        assert_eq!(supported, [true, false]);
    }

    #[test]
    fn a_fragment_is_all_body() {
        let found = occurrences("Text \\includegraphics{a}\n");
        assert_eq!(found.list.len(), 1);
        assert!(found.list[0].supported);
        assert!(found.settings.paths.is_empty());
    }

    #[test]
    fn spans_are_ordered_and_do_not_overlap() {
        let src = "\\begin{document}\näö \\includegraphics{a}\\includegraphics{b} \
                   \\fbox{\\includegraphics{ü}} \\includegraphics{c}\n\\end{document}";
        let found = occurrences(src);
        assert_eq!(found.list.len(), 4);
        for pair in found.list.windows(2) {
            assert!(pair[0].span.end <= pair[1].span.start);
        }
        for o in &found.list {
            assert!(src.is_char_boundary(o.span.start) && src.is_char_boundary(o.span.end));
        }
    }

    /// Returns each image of a body with whether it is supported.
    fn listed(body: &str) -> Vec<(String, bool)> {
        let document =
            format!("\\documentclass{{article}}\n\\begin{{document}}\n{body}\n\\end{{document}}\n");
        occurrences(&document)
            .list
            .into_iter()
            .map(|o| (o.signature.name, o.supported))
            .collect()
    }

    #[test]
    fn a_branch_ends_where_tex_ends_it_even_with_groups_after_else_or_fi() {
        assert_eq!(
            names("\\iffalse no\\else{\\includegraphics{yes}}\\fi"),
            ["yes"]
        );
        assert_eq!(names("\\iffalse no\\fi{\\includegraphics{yes}}"), ["yes"]);
        // TeX counts the \iftrue inside the group while it skips, so the first
        // \fi does not end the skipped branch.
        assert!(names("\\iffalse{\\iftrue}\\fi \\includegraphics{no}\\fi").is_empty());
        assert_eq!(
            names("\\iftrue \\includegraphics{t}\\else \\includegraphics{f}\\fi"),
            ["t"]
        );
    }

    #[test]
    fn a_definition_ends_where_tex_ends_it() {
        for body in [
            "\\def\\x{unused}{\\includegraphics{yes}}",
            "\\newcommand\\x{unused}{\\includegraphics{yes}}",
            "\\newcommand*{\\x}[1][d]{unused}{\\includegraphics{yes}}",
            "\\detokenize{unused}{\\includegraphics{yes}}",
            "\\def\\x[#1{#1}\n\\includegraphics{yes}",
        ] {
            assert_eq!(names(body), ["yes"], "{body}");
        }
    }

    #[test]
    fn let_does_not_run_its_operands() {
        assert!(listed("\\let\\saved\\includegraphics{text}").is_empty());
        assert!(listed("\\let\\saved = \\includegraphics{text}").is_empty());
    }

    #[test]
    fn images_that_may_run_any_number_of_times_are_not_supported() {
        assert_eq!(
            listed(
                "\\foreach \\x in {1,2}{\\includegraphics{a}}\n\
                 \\ifthenelse{\\boolean{x}}{\\includegraphics{b}}{\\includegraphics{c}}\n\
                 \\ifdraft \\includegraphics{d}\\fi\n\
                 {\\multido{}{3}{\\includegraphics{e}}} \\includegraphics{f}"
            ),
            [
                ("a".to_owned(), false),
                ("b".to_owned(), false),
                ("c".to_owned(), false),
                ("d".to_owned(), false),
                ("e".to_owned(), false),
                ("f".to_owned(), true),
            ]
        );
        // A loop inside a group repeats only up to the end of the group.
        assert_eq!(
            listed("{\\multido{}{3}{\\includegraphics{e}}} \\includegraphics{f}"),
            [("e".to_owned(), false), ("f".to_owned(), true)]
        );
    }

    #[test]
    fn options_and_names_that_differ_in_comments_and_spaces_are_equal() {
        let options = |body: &str| occurrences(body).list[0].signature.options[0].clone();
        assert_eq!(
            options(
                "\\includegraphics[ width = 0.8\\linewidth ,\n  height=3cm, % note\n,angle=9%\n   0 ]{f}"
            ),
            "width=0.8\\linewidth,height=3cm,angle=90"
        );
        assert_eq!(
            options("\\includegraphics[trim = {1  2\n3 4 }, clip, x={a=b}]{f}"),
            "trim={1 2 3 4},clip,x={a=b}"
        );
        assert_eq!(
            options("\\includegraphics[width=50\\%,clip]{f}"),
            "width=50\\%,clip"
        );
        // An escaped brace does not end a group, so the comma inside belongs
        // to the value of `alt`.
        assert_eq!(
            options("\\includegraphics[alt={\\},trim={x},y}, clip]{f}"),
            "alt={\\},trim={x},y},clip"
        );
        // A comment ends a control word, so `\w` and `cm` stay apart.
        assert_ne!(
            options("\\includegraphics[width=\\w%\ncm]{f}"),
            options("\\includegraphics[width=\\wcm]{f}")
        );
        // Unicode spaces are not TeX's spaces.
        assert_ne!(
            options("\\includegraphics[alt=a\u{a0}b]{f}"),
            options("\\includegraphics[alt=a b]{f}")
        );
        let signature = |body: &str| occurrences(body).list[0].signature.clone();
        assert_eq!(
            signature("\\includegraphics[width=1cm,\n   angle=90]{fig}"),
            signature("\\includegraphics[width=1cm, angle=90 % turned\n]{fig%\n}")
        );
    }

    #[test]
    fn loops_repeat_only_their_bodies() {
        for body in [
            "\\foreach \\x in {1,2} {\\includegraphics{a}}",
            "\\foreach \\x [count=\\i] in {1,2} \\foreach \\y in {3} {\\includegraphics{a}}",
            "\\foreach \\x in {1,2} \\node at (\\x,0) {\\includegraphics{a}};",
            "\\multido{}{3}{\\includegraphics{a}}",
            "\\forloop[2]{n}{1}{\\value{n}<5}{\\includegraphics{a}}",
            "\\loop \\includegraphics{a}\\ifnum\\n<3 \\advance\\n 1 \\repeat",
            "\\makeatletter\\@for\\x:=a,b\\do{\\includegraphics{a}}\\makeatother",
        ] {
            assert_eq!(
                listed(&format!("{body}\n\\includegraphics{{f}}")),
                [("a".to_owned(), false), ("f".to_owned(), true)],
                "{body}"
            );
        }
    }

    #[test]
    fn names_that_only_look_like_conditionals_leave_the_rest_alone() {
        for body in [
            "$a \\iff b$",
            "\\iflanguage{english}{x}{y}",
            "\\ifpdfstringunicode{x}{y}",
            "\\ifsomething without an end",
        ] {
            assert_eq!(
                listed(&format!("{body}\n\\includegraphics{{f}}")),
                [("f".to_owned(), true)],
                "{body}"
            );
        }
        // A name that \newif declares is a conditional, so its branches are
        // uncertain, while what follows is not.
        assert_eq!(
            listed("\\ifdraft \\includegraphics{a}\\fi\n\\includegraphics{f}"),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
        assert_eq!(
            listed(
                "\\newif\\ifdraft \\ifdraft \\includegraphics{a}\\else $a\\iff b$\\fi\n\\includegraphics{f}"
            ),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
    }

    #[test]
    fn loop_syntax_is_read_as_tex_and_pgf_read_it() {
        // The `\repeat` inside a group does not end the loop.
        assert_eq!(
            listed(
                "\\loop \\def\\unused{\\repeat}\\includegraphics{a}\\ifnum\\n<2 \\repeat\n\\includegraphics{f}"
            ),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
        // A body that starts with another loop than `\foreach` runs up to the `;`.
        assert_eq!(
            listed(
                "\\foreach \\x in {1,2} \\multido{}{2}{x} \\includegraphics{a};\n\\includegraphics{f}"
            ),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
        // An `in` inside the options is not the keyword.
        assert_eq!(
            listed(
                "\\foreach \\x [remember=\\x as \\p (initially {in {a}{b}})] in {1,2} {\\includegraphics{a}}\n\\includegraphics{f}"
            ),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
    }

    #[test]
    fn a_guess_about_a_nested_name_does_not_hide_a_conditional() {
        // `\let` declares a conditional, whose value is not known.
        assert_eq!(
            listed(
                "\\let\\ifcustom\\iffalse \\ifcustom \\includegraphics{a}\\fi\n\\includegraphics{f}"
            ),
            [("a".to_owned(), false), ("f".to_owned(), true)]
        );
        // An unknown name with a `\fi` after it counts as a conditional.
        assert_eq!(
            listed("\\ifcustom \\includegraphics{a} \\ifhelper \\fi\n\\includegraphics{f}"),
            [("a".to_owned(), false), ("f".to_owned(), false)]
        );
    }

    #[test]
    fn many_uses_of_a_name_without_an_end_are_not_conditionals() {
        let body = format!("{}\\includegraphics{{f}}", "\\ifhelper ".repeat(20_000));
        assert_eq!(listed(&body), [("f".to_owned(), true)]);
    }

    #[test]
    fn definitions_of_symbols_and_active_characters_end_with_their_body() {
        for body in ["\\def\\1{x}", "\\def\\,{x}", "\\def~{x}", "\\gdef\\@{x}"] {
            assert_eq!(
                listed(&format!("{body}\n\\includegraphics{{f}}")),
                [("f".to_owned(), true)],
                "{body}"
            );
        }
    }

    #[test]
    fn a_macro_that_acts_as_a_conditional_is_taken_for_one() {
        let body = "\\def\\ifcustom{\\ifnum\\count0>0 }\n\
                    \\ifcustom\\def\\unused{\\iftrue\\iftrue}\\fi\n\
                    \\ifcustom\\includegraphics{a}\\fi";
        assert_eq!(listed(body), [("a".to_owned(), false)]);
    }

    #[test]
    fn many_names_and_comments_are_read_in_linear_time() {
        let names: String = (0..5_000)
            .map(|i| {
                let suffix: String = format!("{i}")
                    .chars()
                    .map(|d| (b'A' + d as u8 - b'0') as char)
                    .collect();
                format!("\\def\\ifcustom{suffix}{{\\iftrue}}\n\\ifcustom{suffix}\\def\\unused{{\\iftrue}}\\fi\n")
            })
            .collect();
        let started = std::time::Instant::now();
        let _ = listed(&format!("{names}\\includegraphics{{f}}"));
        let options = format!("\\includegraphics[alt={}]{{f}}", "a%\n".repeat(50_000));
        let _ = listed(&options);
        let _ = listed(&format!(
            "{}\\includegraphics{{f}}",
            "\\foreach\\x in{1}{}\n".repeat(20_000)
        ));
        // Loops whose syntax does not end, and a long chain of loops.
        let _ = listed(&format!(
            "{}\\includegraphics{{f}}",
            "\\foreach\\x \n".repeat(20_000)
        ));
        let _ = listed(&format!(
            "{}{{}}\\includegraphics{{f}}",
            "\\foreach\\x in{1}".repeat(100_000)
        ));
        let _ = listed(&format!(
            "{}\\includegraphics{{f}}",
            "\\loop x \n".repeat(20_000)
        ));
        // Brackets and names without their ends.
        for start in ["\\foreach\\x [ ", "\\foreach\\x in\\csname "] {
            let _ = listed(&format!("{}\\includegraphics{{f}}", start.repeat(20_000)));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn options_and_rules_that_change_the_lookup_make_an_image_unsupported() {
        for option in [
            "ext=.png",
            "type=png",
            "read=.bb",
            "command={gunzip}",
            "{type}=png",
            " { ext } = .png",
            "{type=png}",
            " { {read}=.png }",
            "\\k=png",
        ] {
            assert_eq!(
                listed(&format!("\\includegraphics[{option}]{{a}}")),
                [("a".to_owned(), false)],
                "{option}"
            );
        }
        // Keys of other packages, also with spaces, do not change the lookup.
        for option in ["max width=\\linewidth", "valign=c", "keepaspectratio"] {
            assert_eq!(
                listed(&format!("\\includegraphics[{option}]{{a}}")),
                [("a".to_owned(), true)],
                "{option}"
            );
        }
        let src = "\\DeclareGraphicsRule{.svg}{pdf}{.pdf}{}\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert!(!occurrences(src).settings.supported);
        assert!(!occurrences(src).list[0].supported);
        // Keys set for every image count too, but other keys do not.
        let src = "\\setkeys{Gin}{width=1cm,type=png}\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert!(!occurrences(src).settings.supported);
        let src =
            "\\setkeys{Gin}{width=1cm}\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert!(occurrences(src).settings.supported);
        for setkeys in [
            "\\setkeys{Gin}{{type=png}}",
            "\\setkeys{\\family}{type=png}",
            "\\setkeys{~}{type=png}",
        ] {
            let src = format!(
                "{setkeys}\n\\begin{{document}}\n\\includegraphics{{a}}\n\\end{{document}}"
            );
            assert!(!occurrences(&src).settings.supported, "{setkeys}");
        }
        assert_eq!(
            listed("\\includegraphics{a}\\setkeys{Gin}{ext=.png}\\includegraphics{b}"),
            [("a".to_owned(), true), ("b".to_owned(), false)]
        );
    }

    #[test]
    fn a_root_without_images_still_gives_its_settings() {
        let root = "\\graphicspath{{figures/}}\n\\begin{document}\n\\input{ch1}\n\\end{document}";
        assert_eq!(occurrences(root).settings.paths, ["figures/"]);
        let root = "\\graphicspath{{\\dir/}}\n\\begin{document}\n\\input{ch1}\n\\end{document}";
        assert!(!occurrences(root).settings.supported);
        for setting in [
            "\\DeclareGraphicsRule{.svg}{pdf}{.pdf}{}",
            "\\epstopdfsetup{update}",
            "\\AppendGraphicsExtensions{.svg}",
            "\\setkeys{Gin}{type=png}",
        ] {
            let root = format!("{setting}\n\\begin{{document}}\n\\input{{ch1}}\n\\end{{document}}");
            assert!(!occurrences(&root).settings.supported, "{setting}");
        }
    }

    #[test]
    fn settings_in_hooks_or_groups_make_every_image_unsupported() {
        for preamble in [
            "\\AtBeginDocument{\\graphicspath{{hook/}}}\n\\graphicspath{{ordinary/}}",
            "\\graphicspath{{ordinary/}}\n\\makeatletter{\\graphicspath{{local/}}}\\makeatother",
            "\\ifdraft\\graphicspath{{draft/}}\\fi",
        ] {
            let src = format!(
                "{preamble}\n\\begin{{document}}\n\\includegraphics{{a}}\n\\end{{document}}"
            );
            let found = occurrences(&src);
            assert!(!found.settings.supported, "{preamble}");
            assert!(!found.list[0].supported, "{preamble}");
        }
    }

    #[test]
    fn a_running_branch_ends_at_its_own_else_and_a_skipped_one_ignores_definitions() {
        // The \fi inside the definition belongs to the definition.
        assert_eq!(
            names("\\iftrue\\def\\x{\\fi}\\includegraphics{yes}\\else\\includegraphics{no}\\fi"),
            ["yes"]
        );
        // While TeX skips, the brace and the definition mean nothing.
        assert_eq!(
            names("\\iftrue\\else\\def\\x{\\fi\\includegraphics{yes}"),
            ["yes"]
        );
        // While TeX skips, \verb means nothing either.
        assert_eq!(
            names("\\iffalse\\verb|\\fi|\\includegraphics{yes}"),
            ["yes"]
        );
    }

    #[test]
    fn choosing_macros_take_their_own_number_of_arguments() {
        assert_eq!(
            listed("\\def\\foo{}\\ifdef\\foo{\\includegraphics{a}}{\\includegraphics{b}}"),
            [("a".to_owned(), false), ("b".to_owned(), false)]
        );
        assert_eq!(
            listed("\\ifthenelse{true}{text}{text}{\\includegraphics{yes}}"),
            [("yes".to_owned(), true)]
        );
    }

    #[test]
    fn operands_are_whole_control_sequences() {
        assert!(listed("\\makeatletter\\let\\saved@x\\includegraphics{text}").is_empty());
        assert!(
            listed("\\expandafter\\let\\csname saved\\endcsname\\includegraphics{text}").is_empty()
        );
        assert_eq!(
            names("\\makeatletter\\newcommand\\foo@bar{unused}\\includegraphics{yes}"),
            ["yes"]
        );
        // Without \makeatletter, `@` is the one-token body of `\foo`.
        assert_eq!(
            names("\\newcommand\\foo@bar{unused}\\includegraphics{yes}"),
            ["yes"]
        );
        // Without \makeatletter, `@` is what `\saved` becomes, and the
        // conditional after it runs.
        assert!(names("\\let\\saved@x\\iffalse\\includegraphics{no}\\fi").is_empty());
        assert_eq!(
            listed("\\makeatletter\\@for\\x:=a,b\\do{\\includegraphics{a}}"),
            [("a".to_owned(), false)]
        );
    }

    #[test]
    fn newif_declares_a_name_without_testing_it() {
        assert_eq!(names("\\newif\\ifdraft\n\\includegraphics{yes}"), ["yes"]);
        assert_eq!(names("\\newif\\ifx\n\\includegraphics{yes}"), ["yes"]);
    }

    #[test]
    fn conditionals_compare_their_operands_before_their_branches() {
        // \ifx compares \else with \fi, so neither ends a branch.
        assert_eq!(
            listed("\\ifx\\else\\fi\\includegraphics{no}\\else\\includegraphics{yes}\\fi"),
            [("no".to_owned(), false), ("yes".to_owned(), false)]
        );
    }

    #[test]
    fn skipping_reads_comments_and_the_rest_of_a_cut_verbatim_token() {
        assert!(names("\\iffalse\\verb|% \\fi|\n\\includegraphics{no}\\fi").is_empty());
        assert_eq!(
            listed("\\iftrue\\else\\verb|\\fi\\iffalse|\\includegraphics{no}\\fi"),
            [("no".to_owned(), false)]
        );
    }

    #[test]
    fn deep_conditionals_do_not_overflow_the_stack() {
        let body = format!("{}\\includegraphics{{deep}}", "\\iftrue ".repeat(100_000));
        assert_eq!(listed(&body), [("deep".to_owned(), false)]);
    }

    #[test]
    fn settings_follow_latex_for_paths_and_extensions() {
        let src = "\\DeclareGraphicsExtensions{.p df, .png}\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert_eq!(
            occurrences(src).settings.extensions,
            Some(vec![".pdf".into(), ".png".into()])
        );
        let src = "\\makeatletter\\def\\input@path{{fig/}}\\makeatother\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert!(!occurrences(src).settings.supported);
    }

    #[test]
    fn tex_tokens_and_catcodes_decide_where_things_end() {
        // \if compares a with b, so \iftrue opens a branch of its own.
        assert_eq!(
            listed("\\if ab\\iftrue X\\fi\\includegraphics{no}\\fi"),
            [("no".to_owned(), false)]
        );
        // The two bodies of the environment are the letters a and b.
        assert_eq!(
            names("\\newenvironment{x}ab{\\includegraphics{yes}}"),
            ["yes"]
        );
        // After \makeatletter, \fi@x is a name, not a \fi.
        assert!(
            names("\\makeatletter\\def\\fi@x{}\\iffalse\\fi@x\\includegraphics{no}\\fi").is_empty()
        );
        // The end of the group undoes \makeatletter.
        assert!(
            names("{\\makeatletter}\\let\\saved@x\\iffalse\\includegraphics{no}\\fi").is_empty()
        );
        // If a branch ends inside \verb, what follows is uncertain.
        assert_eq!(
            listed("{\\iffalse\\verb|\\fi\\iffalse|}\\includegraphics{no}\\fi}"),
            [("no".to_owned(), false)]
        );
        assert_eq!(
            listed("\\iffalse\\verb|\\fi%|\\includegraphics{no}"),
            [("no".to_owned(), false)]
        );
    }

    #[test]
    fn input_path_in_a_comment_does_not_count() {
        let src = "% \\input@path\n\\begin{document}\n\\includegraphics{a}\n\\end{document}";
        assert!(occurrences(src).settings.supported);
    }
}
