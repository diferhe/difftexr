//! Lists the `\includegraphics` commands that TeX runs once, where they
//! stand in the source.
//!
//! Only commands that are written out count. A command inside a comment,
//! `\verb`, a verbatim or opaque environment (such as `tikzpicture`), the
//! argument of `\detokenize`, the body of a macro definition, or the false
//! branch of `\iffalse` is left out. TeX does not run those, or runs them
//! where the macro is used, which the source does not show. Conditionals
//! other than `\iffalse`, and macros that drop their arguments, cannot be
//! known without running TeX.

use crate::commands::{self, EnvClass};
use crate::parse::{self, ArgKind, Command, Node, NodeKind};

use super::{Occurrence, Occurrences, Settings, Signature};

/// Commands that define a macro or an environment, and keep its body in
/// their arguments, or in the arguments of the name after them when the name
/// is not in braces (`\newcommand\x[1]{...}`).
const DEFINERS: &[&str] = &[
    "newcommand",
    "renewcommand",
    "providecommand",
    "DeclareRobustCommand",
    "newrobustcmd",
    "renewrobustcmd",
    "NewDocumentCommand",
    "RenewDocumentCommand",
    "ProvideDocumentCommand",
    "DeclareDocumentCommand",
    "NewExpandableDocumentCommand",
    "newenvironment",
    "renewenvironment",
    "NewDocumentEnvironment",
    "RenewDocumentEnvironment",
    "ProvideDocumentEnvironment",
    "DeclareDocumentEnvironment",
];

/// TeX's own definitions: `\def\x#1#2{...}`. The parameter text comes
/// between the name and the body.
const PRIMITIVE_DEFINERS: &[&str] = &["def", "gdef", "edef", "xdef"];

/// Characters that make a file name depend on macros or on how TeX reads
/// it, so that the name as written is not the name of the file.
const NOT_LITERAL: &[char] = &['\\', '#', '%', '{', '}', '~', '$'];

/// Lists the `\includegraphics` commands of `src` that TeX runs once, with
/// the graphics settings of its preamble. Without `\begin{document}`, `src`
/// is a fragment such as an included file: all of it counts as body, and
/// the settings are those of the document that includes it.
pub fn occurrences(src: &str) -> Occurrences {
    let nodes = parse::parse(src);
    let mut scanner = Scanner {
        src,
        settings: Settings {
            supported: true,
            ..Settings::default()
        },
        list: Vec::new(),
        in_preamble: false,
        changed_in_body: false,
        depth: 0,
    };
    match parse::find_document(&nodes) {
        Some((index, _, document)) => {
            scanner.in_preamble = true;
            scanner.walk(&nodes[..index]);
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
    settings: Settings,
    list: Vec<Occurrence>,
    /// True while walking the preamble, where settings are read and images
    /// are not listed.
    in_preamble: bool,
    /// True once the body has changed a graphics setting. Images after that
    /// point cannot be found from the preamble's settings.
    changed_in_body: bool,
    /// How many groups the walk is inside. A setting in a group only holds
    /// until the group ends.
    depth: usize,
}

impl Scanner<'_> {
    fn walk(&mut self, nodes: &[Node]) {
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            i += 1;
            match &node.kind {
                NodeKind::Command(command) => i = self.command(nodes, i, command),
                NodeKind::Group(group) => {
                    self.depth += 1;
                    self.walk(&group.body);
                    self.depth -= 1;
                }
                NodeKind::InlineMath(math) | NodeKind::DisplayMath(math) => self.walk(&math.body),
                NodeKind::Env(env) => match commands::environment(&env.name) {
                    EnvClass::Verbatim | EnvClass::Opaque => {}
                    _ => {
                        for arg in &env.args {
                            self.walk(&arg.body);
                        }
                        self.walk(&env.body);
                    }
                },
                _ => {}
            }
        }
    }

    /// Handles the command that ends just before `nodes[next]`, and returns
    /// the index of the first sibling that the walk has not passed yet.
    fn command(&mut self, nodes: &[Node], next: usize, command: &Command) -> usize {
        let name = command.name.as_str();
        if DEFINERS.contains(&name) {
            let braced = command
                .args
                .first()
                .is_some_and(|arg| arg.kind == ArgKind::Required);
            return if braced {
                next
            } else {
                // The name and the arguments it took, which hold the body.
                significant(nodes, next).map_or(nodes.len(), |name| name + 1)
            };
        }
        if PRIMITIVE_DEFINERS.contains(&name) {
            return skip_primitive_definition(nodes, next);
        }
        match name {
            "detokenize" => next,
            "iffalse" => skip_false_branch(nodes, next),
            "graphicspath" | "DeclareGraphicsExtensions" => {
                self.setting(command);
                next
            }
            "includegraphics" => {
                if !self.in_preamble {
                    self.record(nodes, next - 1, command);
                }
                next
            }
            _ => {
                for arg in &command.args {
                    self.walk(&arg.body);
                }
                next
            }
        }
    }

    /// Reads `\graphicspath` or `\DeclareGraphicsExtensions`. In the body,
    /// it only marks the settings as changed.
    fn setting(&mut self, command: &Command) {
        if !self.in_preamble {
            self.changed_in_body = true;
            return;
        }
        let arg = command
            .args
            .iter()
            .find(|arg| arg.kind == ArgKind::Required && arg.is_closed());
        let Some(arg) = arg.filter(|_| self.depth == 0) else {
            self.settings.supported = false;
            return;
        };
        if command.name == "graphicspath" {
            match directories(self.src, &arg.body) {
                Some(paths) => self.settings.paths = paths,
                None => self.settings.supported = false,
            }
        } else {
            let text = &self.src[arg.inner.clone()];
            if text.contains(NOT_LITERAL) {
                self.settings.supported = false;
            } else {
                self.settings.extensions = Some(
                    text.split(',')
                        .map(str::trim)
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
            .map(|arg| src[arg.inner.clone()].to_owned())
            .collect();
        let required = command
            .args
            .iter()
            .find(|arg| arg.kind == ArgKind::Required);
        let name = required.map_or(String::new(), |arg| src[arg.inner.clone()].to_owned());
        // graphics' `\includegraphics[a][b]{name}` leaves the second optional
        // argument and the name outside the command, so there is no required
        // argument.
        let complete = required.is_some()
            && command.args.iter().all(|arg| arg.is_closed())
            && options.len() <= 1;
        let supported = complete
            && !name.contains(NOT_LITERAL)
            && !self.changed_in_body
            && self.settings.supported;
        let command_span = nodes[index].span.clone();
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
            signature: Signature {
                command: command.name.clone(),
                starred: command.is_starred(src),
                options,
                name,
            },
            supported,
        });
    }
}

/// Returns the index of the first node at or after `from` that is neither a
/// space nor a comment.
fn significant(nodes: &[Node], from: usize) -> Option<usize> {
    (from..nodes.len()).find(|&i| !matches!(nodes[i].kind, NodeKind::Space | NodeKind::Comment))
}

/// Skips `\x#1#2{body}` after `\def`, starting at `nodes[next]`, and returns
/// the index after the body. The name may have taken the parameter text and
/// the body as its arguments, as for `\def\x[#1]{body}`.
fn skip_primitive_definition(nodes: &[Node], next: usize) -> usize {
    let Some(name) = significant(nodes, next) else {
        return nodes.len();
    };
    let body_taken = nodes[name]
        .as_command()
        .and_then(|command| command.args.last())
        .is_some_and(|arg| arg.kind == ArgKind::Required);
    if body_taken {
        return name + 1;
    }
    (name + 1..nodes.len())
        .find(|&i| matches!(nodes[i].kind, NodeKind::Group(_)))
        .map_or(nodes.len(), |body| body + 1)
}

/// Skips the false branch after `\iffalse`, starting at `nodes[next]`, and
/// returns the index after its `\fi`, or after its `\else`, whose branch TeX
/// runs. Conditionals inside the branch are counted, as TeX does.
fn skip_false_branch(nodes: &[Node], next: usize) -> usize {
    let mut depth = 0usize;
    for (i, node) in nodes.iter().enumerate().skip(next) {
        let Some(command) = node.as_command() else {
            continue;
        };
        match command.name.as_str() {
            "fi" if depth == 0 => return i + 1,
            "fi" => depth -= 1,
            "else" if depth == 0 => return i + 1,
            name if name.starts_with("if") => depth += 1,
            _ => {}
        }
    }
    nodes.len()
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
}
