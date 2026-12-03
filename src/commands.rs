//! What difftexr knows about individual LaTeX commands and environments.
//!
//! Two separate questions are answered here:
//!
//! * The *signature* of a command: which arguments it takes, so that the
//!   parser can keep a command together with its arguments.
//! * The *safety class* of a command: whether it can sit inside the argument
//!   of `\DIFadd` and `\DIFdel`. This follows the role of latexdiff's
//!   SAFECMD list. Commands that difftexr does not know are treated as unsafe.

use std::collections::HashSet;

use crate::lex::{self, TokenKind};

/// Whether a command can be wrapped in `\DIFadd{...}` or `\DIFdel{...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Safety {
    /// The command typesets text and works inside a markup argument.
    Safe,
    /// The command typesets text, but the `ulem` package, which draws the
    /// underlines and strike-outs, cannot process it. It works inside markup
    /// that only changes the colour. Citations are like this.
    ColourOnly,
    /// The command must stay outside markup. When it is added, it is kept as
    /// it is. When it is deleted, it is commented out.
    Unsafe,
}

/// The arguments of a command and how to treat them.
#[derive(Debug, Clone, Copy)]
pub struct Spec {
    /// One character per argument: `o` for an optional `[...]` argument,
    /// `m` for a required `{...}` argument, and `r` for a braced argument
    /// that TeX reads verbatim (the lexer has already marked it).
    pub args: &'static str,
    /// Positions in `args` of the arguments that hold document text. Only
    /// these get markup inside them, and the others are copied unchanged.
    pub text_args: &'static [usize],
    pub safety: Safety,
}

const fn spec(args: &'static str, text_args: &'static [usize], safety: Safety) -> Spec {
    Spec {
        args,
        text_args,
        safety,
    }
}

const SAFE_SYMBOL: Spec = spec("", &[], Safety::Safe);
const SAFE_TEXT: Spec = spec("m", &[0], Safety::Safe);
const SAFE_REF: Spec = spec("m", &[], Safety::Safe);
const SECTION: Spec = spec("om", &[1], Safety::Unsafe);
const UNSAFE_PLAIN: Spec = spec("", &[], Safety::Unsafe);
const UNSAFE_ONE: Spec = spec("m", &[], Safety::Unsafe);
const UNSAFE_OPTIONAL: Spec = spec("o", &[], Safety::Unsafe);
const CITE: Spec = spec("oom", &[], Safety::ColourOnly);
const COLOUR_ONLY_ONE: Spec = spec("m", &[], Safety::ColourOnly);

/// Looks up the specification of `\name`. Returns `None` for commands that
/// difftexr does not know.
pub fn command(name: &str) -> Option<Spec> {
    Some(match name {
        // Symbols and logos that typeset a fixed piece of text.
        "ldots" | "dots" | "textellipsis" | "LaTeX" | "TeX" | "LaTeXe" | "today" | "S" | "P"
        | "dag" | "ddag" | "copyright" | "textregistered" | "texttrademark" | "pounds"
        | "textendash" | "textemdash" | "textbullet" | "textquoteleft" | "textquoteright"
        | "textquotedblleft" | "textquotedblright" | "textbackslash" | "textasciitilde"
        | "textasciicircum" | "textbar" | "textless" | "textgreater" | "textdegree" | "ss"
        | "ae" | "AE" | "oe" | "OE" | "o" | "O" | "l" | "L" | "i" | "j" | "aa" | "AA"
        | "xspace" | "slash" | "nobreakspace" | "quad" | "qquad" | "enspace" | "thinspace" => {
            SAFE_SYMBOL
        }

        // Font changes with a text argument.
        "emph" | "textbf" | "textit" | "texttt" | "textsc" | "textsf" | "textrm" | "textsl"
        | "textup" | "textmd" | "textnormal" | "textsuperscript" | "textsubscript" | "mbox"
        | "enquote" => SAFE_TEXT,

        // Cross references.
        "ref" | "eqref" | "pageref" | "autoref" | "vref" | "nameref" => SAFE_REF,
        "cref" | "Cref" | "cpageref" | "Cpageref" | "labelcref" | "namecref" | "nameCref" => {
            COLOUR_ONLY_ONE
        }
        "crefrange" | "Crefrange" => spec("mm", &[], Safety::ColourOnly),

        // Quantities and units from siunitx.
        // `\SI[options]{number}[pre-unit]{unit}` and `\qty[options]{number}{unit}`.
        "SI" => spec("omom", &[], Safety::ColourOnly),
        "qty" => spec("omm", &[], Safety::ColourOnly),
        "si" | "unit" | "num" | "ang" => spec("om", &[], Safety::ColourOnly),

        // Sectioning commands: `[short title]{title}`.
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph"
        | "subparagraph" => SECTION,

        "caption" | "footnote" | "footnotetext" | "title" => spec("om", &[1], Safety::Unsafe),
        // Front matter that classes such as sn-jnl take as commands.
        "abstract" | "keywords" => spec("m", &[0], Safety::Unsafe),
        "marginpar" => spec("om", &[0, 1], Safety::Unsafe),
        "thanks" | "fbox" => spec("m", &[0], Safety::Unsafe),
        "textcolor" | "colorbox" => spec("omm", &[2], Safety::Unsafe),
        "href" => spec("orm", &[2], Safety::Unsafe),
        "url" | "path" => spec("r", &[], Safety::Unsafe),
        "multicolumn" => spec("mmm", &[2], Safety::Unsafe),
        "multirow" => spec("omomm", &[4], Safety::Unsafe),
        "item" => spec("o", &[0], Safety::Unsafe),
        "bibitem" => spec("om", &[], Safety::Unsafe),

        // Citations. A whole call is marked as one unit: changing the keys
        // inside one call would change how the citation package sorts and
        // compresses them.
        "cite" | "citep" | "citet" | "citealp" | "citealt" | "citeauthor" | "citeyear"
        | "parencite" | "textcite" | "autocite" | "fullcite" | "Citet" | "Citep" | "Parencite"
        | "Textcite" | "Autocite" => CITE,
        // These add a bibliography entry or a footnote, which must not
        // happen inside a box or for deleted text.
        "nocite" => UNSAFE_ONE,
        "footcite" => spec("oom", &[], Safety::Unsafe),

        "label" | "input" | "include" | "vspace" | "hspace" | "cline" | "bibliography"
        | "bibliographystyle" | "index" | "glossary" | "addbibresource" | "pagestyle"
        | "thispagestyle" | "stepcounter" | "refstepcounter" => UNSAFE_ONE,
        "setcounter" | "addtocounter" | "setlength" | "addtolength" => {
            spec("mm", &[], Safety::Unsafe)
        }
        "hyperref" => spec("om", &[1], Safety::Unsafe),
        "includegraphics" => spec("om", &[], Safety::Unsafe),
        "linebreak" | "pagebreak" | "nolinebreak" | "nopagebreak" | "toprule" | "midrule"
        | "bottomrule" | "addlinespace" | "footnotemark" => UNSAFE_OPTIONAL,
        "newline" | "newpage" | "clearpage" | "cleardoublepage" | "centering" | "raggedright"
        | "raggedleft" | "hline" | "maketitle" | "tableofcontents" | "listoffigures"
        | "listoftables" | "appendix" | "noindent" | "indent" | "par" | "smallskip" | "medskip"
        | "bigskip" | "vfill" | "hfill" | "printbibliography" | "endhead" | "endfirsthead"
        | "endfoot" | "endlastfoot" | "tabularnewline" | "phantomsection" | "bf" | "it" | "rm"
        | "sf" | "tt" | "sc" | "sl" | "em" | "bfseries" | "itshape" | "mdseries" | "upshape"
        | "normalfont" | "ttfamily" | "sffamily" | "rmfamily" | "scshape" | "slshape" | "tiny"
        | "scriptsize" | "footnotesize" | "small" | "normalsize" | "large" | "Large" | "LARGE"
        | "huge" | "Huge" => UNSAFE_PLAIN,

        _ => return None,
    })
}

/// Returns true for commands that change the state of the document, for
/// example a counter, a label or a definition. Deleted text that contains
/// them must not be typeset, because the new version of the document does
/// not have those changes.
pub fn has_side_effects(name: &str) -> bool {
    matches!(
        name,
        "label"
            | "tag"
            | "stepcounter"
            | "refstepcounter"
            | "addtocounter"
            | "setcounter"
            | "setlength"
            | "addtolength"
            | "index"
            | "glossary"
            | "footnote"
            | "footnotemark"
            | "write"
            | "immediate"
            | "global"
            | "def"
            | "gdef"
            | "edef"
            | "xdef"
            | "let"
            | "newcommand"
            | "renewcommand"
            | "providecommand"
            | "DeclareMathOperator"
            | "newcounter"
            | "newlength"
    )
}

/// Returns the names of the commands that `preamble` defines with
/// `\newcommand`, `\def` and similar commands.
pub fn defined_commands(preamble: &str) -> HashSet<String> {
    let tokens = lex::tokenize(preamble);
    let mut names = HashSet::new();
    for (i, token) in tokens.iter().enumerate() {
        let text = &preamble[token.span.clone()];
        let defines = token.kind == TokenKind::ControlWord
            && matches!(
                &text[1..],
                "newcommand"
                    | "renewcommand"
                    | "providecommand"
                    | "DeclareRobustCommand"
                    | "NewDocumentCommand"
                    | "RenewDocumentCommand"
                    | "ProvideDocumentCommand"
                    | "DeclareDocumentCommand"
                    | "DeclareMathOperator"
                    | "def"
                    | "gdef"
                    | "edef"
                    | "xdef"
                    | "let"
            );
        if !defines {
            continue;
        }
        // The name is the next control word, possibly after `*`, `{`,
        // spaces or comments: `\newcommand*{\name}`, `\def\name`.
        let name = tokens[i + 1..]
            .iter()
            .take(8)
            .take_while(|t| {
                matches!(
                    t.kind,
                    TokenKind::ControlWord
                        | TokenKind::BeginGroup
                        | TokenKind::Space
                        | TokenKind::Comment
                        | TokenKind::Other
                )
            })
            .find(|t| t.kind == TokenKind::ControlWord);
        if let Some(name) = name {
            names.insert(preamble[name.span.start + 1..name.span.end].to_owned());
        }
    }
    names
}

/// The packages that `preamble` loads with `\usepackage` or
/// `\RequirePackage`, plus `class:<name>` for the document class.
pub fn loaded_packages(preamble: &str) -> HashSet<String> {
    let tokens = lex::tokenize(preamble);
    let mut packages = HashSet::new();
    for token in &tokens {
        if token.kind != TokenKind::ControlWord {
            continue;
        }
        let Some(argument) = first_braced_argument(&preamble[token.span.end..]) else {
            continue;
        };
        match &preamble[token.span.clone()] {
            "\\usepackage" | "\\RequirePackage" => {
                packages.extend(argument.split(',').map(|name| name.trim().to_owned()));
            }
            "\\documentclass" => {
                packages.insert(format!("class:{}", argument.trim()));
            }
            _ => {}
        }
    }
    packages
}

/// Returns true if the packages include amsmath, directly, through a
/// package that loads it, or through an AMS document class. Environments
/// such as `align` need it.
pub fn has_amsmath(packages: &HashSet<String>) -> bool {
    packages.iter().any(|name| {
        matches!(name.as_str(), "amsmath" | "mathtools" | "empheq") || name.starts_with("class:ams")
    })
}

/// Returns the packages that define `\name`, if it comes from a package
/// that difftexr knows. The command exists if any one of them is loaded.
pub fn defining_packages(name: &str) -> &'static [&'static str] {
    match name {
        "citet" | "citep" | "citealp" | "citealt" | "Citet" | "Citep" | "citeauthor"
        | "citeyear" => &["natbib", "biblatex"],
        "parencite" | "textcite" | "autocite" | "fullcite" | "footcite" | "smartcite"
        | "Parencite" | "Textcite" | "Autocite" | "Smartcite" => &["biblatex"],
        "cref" | "Cref" | "cpageref" | "Cpageref" | "labelcref" | "namecref" | "nameCref"
        | "crefrange" | "Crefrange" => &["cleveref"],
        "SI" | "si" | "unit" | "num" | "ang" => &["siunitx"],
        "qty" => &["siunitx", "physics"],
        "bm" => &["bm"],
        "mathbb" | "mathfrak" => &["amssymb", "amsfonts"],
        "mathscr" => &["mathrsfs"],
        "dv" | "pdv" | "fdv" | "dd" | "abs" | "norm" | "ket" | "bra" | "braket" | "ketbra"
        | "expval" | "ev" | "mel" | "matrixel" | "comm" | "acomm" | "pb" | "vb" | "vu" | "va"
        | "vdot" | "cross" | "grad" | "curl" | "laplacian" | "Tr" | "tr" | "Res" | "order"
        | "eval" | "var" | "mqty" | "pmqty" | "bmqty" | "vqty" | "Bqty" | "pqty" | "bqty" => {
            &["physics"]
        }
        _ => &[],
    }
}

/// Returns true if biblatex is set up so that `\autocite` puts citations in
/// footnotes, either with `autocite=footnote` or with a footnote style.
pub fn autocite_makes_footnotes(preamble: &str) -> bool {
    let compact: String = preamble.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("autocite=footnote")
        || [
            "style=verbose",
            "citestyle=verbose",
            "style=authortitle-icomp",
        ]
        .iter()
        .any(|option| compact.contains(option))
}

/// Returns the text inside the first `{...}` of `text`, skipping
/// whitespace and one optional `[...]` argument before it.
fn first_braced_argument(text: &str) -> Option<&str> {
    let mut rest = text.trim_start();
    if rest.starts_with('[') {
        rest = rest[rest.find(']')? + 1..].trim_start();
    }
    let rest = rest.strip_prefix('{')?;
    Some(&rest[..rest.find('}')?])
}

/// Returns true for commands whose braced argument TeX reads verbatim, so
/// that `%` and `#` inside it are ordinary characters.
pub fn takes_verbatim_argument(name: &str) -> bool {
    matches!(name, "url" | "path" | "href")
}

/// How difftexr compares and marks up an environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvClass {
    /// The body is ordinary text and is compared like the rest of the document.
    Transparent,
    /// A figure or table float. Like `Transparent`, but markup inside uses
    /// the `FL` variants of the commands.
    Float,
    /// A list whose body is a series of `\item`s.
    List,
    /// A table whose body is rows separated by `\\` and cells separated by `&`.
    Tabular,
    /// Display mathematics. A changed equation is replaced as a whole.
    Math,
    /// The body is read verbatim and never gets markup.
    Verbatim,
    /// The body is not text (for example a TikZ picture). A change replaces
    /// the whole environment.
    Opaque,
}

/// Classifies an environment by name. Unknown environments are treated as
/// [`EnvClass::Transparent`].
pub fn environment(name: &str) -> EnvClass {
    match name.trim_end_matches('*') {
        "figure" | "table" | "wrapfigure" | "wraptable" | "sidewaysfigure" | "sidewaystable"
        | "SCfigure" | "SCtable" | "algorithm" => EnvClass::Float,

        "itemize" | "enumerate" | "description" | "compactitem" | "compactenum" | "compactdesc"
        | "asparaitem" | "asparaenum" | "inparaitem" | "inparaenum" => EnvClass::List,

        "tabular" | "tabularx" | "tabulary" | "longtable" | "supertabular" | "xltabular" => {
            EnvClass::Tabular
        }

        "equation" | "align" | "alignat" | "flalign" | "gather" | "multline" | "eqnarray"
        | "displaymath" | "split" | "aligned" | "gathered" | "alignedat" | "cases" | "array"
        | "matrix" | "pmatrix" | "bmatrix" | "Bmatrix" | "vmatrix" | "Vmatrix" | "smallmatrix"
        | "dmath" | "dgroup" => EnvClass::Math,

        "tikzpicture" | "picture" | "pgfpicture" | "axis" | "circuitikz" | "forest"
        | "thebibliography" | "tabbing" | "math" => EnvClass::Opaque,

        _ if verbatim_environment_args(name).is_some() => EnvClass::Verbatim,

        _ => EnvClass::Transparent,
    }
}

/// Returns the arguments that follow `\begin{name}`, using the same letters
/// as [`Spec::args`]. Returns `None` for environments that difftexr does not
/// know. For those, the parser takes any arguments written directly after
/// `\begin{name}`.
pub fn environment_args(name: &str) -> Option<&'static str> {
    Some(match name {
        "tabular" | "longtable" | "array" => "om",
        "tabular*" | "tabularx" | "tabulary" | "xltabular" => "mom",
        "figure" | "figure*" | "table" | "table*" | "itemize" | "enumerate" | "description" => "o",
        "wrapfigure" | "wraptable" => "omom",
        "minipage" => "ooom",
        "alignat" | "alignat*" | "multicols" | "thebibliography" => "m",
        "center" | "flushleft" | "flushright" | "abstract" | "quote" | "quotation" | "verse"
        | "document" | "equation" | "equation*" | "align" | "align*" | "gather" | "gather*"
        | "multline" | "multline*" | "displaymath" => "",
        _ => return verbatim_environment_args(name),
    })
}

/// For environments whose body TeX reads verbatim, returns the arguments
/// that come between `\begin{name}` and the body.
pub fn verbatim_environment_args(name: &str) -> Option<&'static str> {
    Some(match name {
        "verbatim" | "verbatim*" | "comment" => "",
        "Verbatim" | "Verbatim*" | "BVerbatim" | "LVerbatim" | "lstlisting" => "o",
        "minted" | "filecontents" | "filecontents*" => "om",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_arguments_point_at_real_arguments() {
        for name in [
            "section",
            "caption",
            "href",
            "multicolumn",
            "multirow",
            "item",
            "emph",
        ] {
            let spec = command(name).unwrap();
            for &i in spec.text_args {
                assert!(
                    i < spec.args.len(),
                    "{name}: text argument {i} out of range"
                );
            }
        }
    }

    #[test]
    fn classifies_environments() {
        assert_eq!(environment("figure*"), EnvClass::Float);
        assert_eq!(environment("align*"), EnvClass::Math);
        assert_eq!(environment("lstlisting"), EnvClass::Verbatim);
        assert_eq!(environment("theorem"), EnvClass::Transparent);
    }

    #[test]
    fn finds_loaded_packages() {
        let packages = loaded_packages(
            "\\documentclass[a4paper]{amsart}\n\\usepackage[numbers]{natbib}\n\\usepackage{a, b}",
        );
        for name in ["class:amsart", "natbib", "a", "b"] {
            assert!(packages.contains(name), "{name} missing from {packages:?}");
        }
        assert!(has_amsmath(&packages));
    }

    #[test]
    fn finds_defined_commands() {
        let preamble =
            "\\newcommand*{\\a}{x}\n\\def\\b#1{#1}\n\\DeclareMathOperator{\\c}{c}\n\\usepackage{d}";
        let names = defined_commands(preamble);
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["a", "b", "c"]);
    }
}
