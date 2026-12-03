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
use crate::parse::{self, ArgKind, Node, NodeKind};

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
    /// Like `Unsafe`, for front matter such as `\author`, which a class prints
    /// in its title block or not at all. A deleted one is commented out whole,
    /// text included, because its text shown in place would end up at the
    /// start of the body.
    FrontMatter,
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
const FRONT_MATTER: Spec = spec("m", &[0], Safety::FrontMatter);
const FRONT_MATTER_OPTIONAL: Spec = spec("om", &[1], Safety::FrontMatter);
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

        "caption" | "footnote" | "footnotetext" => spec("om", &[1], Safety::Unsafe),
        // Front matter of the common classes. Only the syntax counts here:
        // which arguments hold text. What a class does with the text, such
        // as storing it for \maketitle or typesetting it at once, differs,
        // so the commands themselves never go inside markup.
        //
        // `[short]{text}`: \title, \author, \date, \subtitle and \institute
        // (with beamer's short forms), \address and \curraddr (AMS,
        // elsarticle), \affil (Springer Nature, authblk), \affiliation
        // (REVTeX and acmart, and elsarticle's `[label]{key=value}`, which
        // diff.rs does not treat as text), elsarticle's notes, acmart's
        // \department.
        "title" | "author" | "address" | "curraddr" | "altaffiliation" | "tnotetext" | "fntext"
        | "cortext" | "department" | "affil" | "date" | "subtitle" | "institute"
        | "affiliation" => FRONT_MATTER_OPTIONAL,
        // `{text}`: the standard and KOMA fields, AMS, REVTeX, IEEEtran,
        // llncs, the parts of an acmart affiliation and of a Springer Nature
        // name or affiliation.
        "abstract" | "keywords" | "dedication" | "subject" | "publishers" | "dedicatory"
        | "translator" | "collaboration" | "IEEEauthorblockN" | "IEEEauthorblockA"
        | "titlerunning" | "authorrunning" | "institution" | "streetaddress" | "city" | "state"
        | "postcode" | "country" | "fnm" | "sur" | "pfx" | "sfx" | "tanm" | "dgr" | "orgdiv"
        | "orgname" | "orgaddress" | "street" => FRONT_MATTER,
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

/// Returns true if, in the document class `class`, giving the front matter
/// command `\name` a second time replaces its value. This holds for the
/// standard classes, KOMA-Script and memoir, and for the title and authors in
/// IEEEtran. Other classes collect authors, addresses or even titles, so
/// giving the command again would add to what they print.
pub fn overwrites(class: &str, name: &str) -> bool {
    match class {
        "article" | "report" | "book" | "scrartcl" | "scrreprt" | "scrbook" | "memoir" => {
            matches!(name, "title" | "subtitle" | "author" | "date")
        }
        "IEEEtran" => matches!(name, "title" | "author"),
        _ => false,
    }
}

/// Packages that change how front matter commands store their values.
pub const FRONT_MATTER_PACKAGES: &[&str] = &["authblk", "titling"];

/// Returns the specification of a macro with `count` required arguments, of
/// which argument `text` (counted from 0) holds document text. Returns
/// `None` for more than nine arguments, the most that TeX allows.
pub fn text_macro(count: usize, text: usize) -> Option<Spec> {
    const ARGS: &str = "mmmmmmmmm";
    const SLOTS: [&[usize]; 9] = [&[0], &[1], &[2], &[3], &[4], &[5], &[6], &[7], &[8]];
    (count <= 9 && text < count).then(|| spec(&ARGS[..count], SLOTS[text], Safety::Unsafe))
}

/// A preamble together with its tokens, packages, and command definitions,
/// collected from one tokenization and the parsed document tree.
#[derive(Debug)]
pub struct PreambleInfo<'a> {
    pub src: &'a str,
    pub nodes: &'a [Node],
    pub tokens: Vec<lex::Token>,
    pub packages: HashSet<String>,
    pub defined_commands: HashSet<String>,
    pub text_macros: Vec<(String, usize, usize)>,
    pub autocite_footnotes: bool,
}

impl<'a> PreambleInfo<'a> {
    pub fn new(src: &'a str, nodes: &'a [Node]) -> Self {
        let tokens = lex::tokenize(src);
        let packages = loaded_packages(src, &tokens);
        let defined_commands = defined_commands(src, &tokens);
        let mut text_macros = Vec::new();
        collect_text_macros(src, nodes, &mut text_macros);
        let autocite_footnotes = autocite_makes_footnotes(src, &tokens);
        Self {
            src,
            nodes,
            tokens,
            packages,
            defined_commands,
            text_macros,
            autocite_footnotes,
        }
    }

    /// Returns the document class name from `\documentclass`, if present.
    pub fn class_name(&self) -> Option<&str> {
        self.packages.iter().find_map(|p| p.strip_prefix("class:"))
    }
}

/// Finds the macros that `preamble` defines with `\newcommand`,
/// `\renewcommand`, `\providecommand` or `\DeclareRobustCommand`, and whose
/// definition passes one argument directly to a command with a text argument,
/// as in `\newcommand{\red}[1]{\textcolor{red}{#1}}`, or to a group of
/// declarations, as in `\newcommand{\red}[1]{{\color{red}#1}}`. Returns each
/// name with the number of arguments and the argument that holds text,
/// counted from 0.
pub fn text_macros(preamble: &str) -> Vec<(String, usize, usize)> {
    let nodes = parse::parse(preamble);
    let mut found = Vec::new();
    collect_text_macros(preamble, &nodes, &mut found);
    found
}

fn collect_text_macros(src: &str, nodes: &[Node], found: &mut Vec<(String, usize, usize)>) {
    for (i, node) in nodes.iter().enumerate() {
        if let NodeKind::Group(group) = &node.kind {
            collect_text_macros(src, &group.body, found);
            continue;
        }
        let Some(command) = node.as_command() else {
            continue;
        };
        let defines = matches!(
            command.name.as_str(),
            "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand"
        );
        if !defines {
            // A group after an unknown command, such as `\makeatletter`,
            // is parsed as its argument, and may hold definitions.
            for arg in &command.args {
                collect_text_macros(src, &arg.body, found);
            }
            continue;
        }
        let definer = command;
        // `\newcommand{\name}[1]{...}` keeps everything in its arguments.
        // In `\newcommand\name[1]{...}`, the name takes them instead.
        let (name, args) = match definer.args.first() {
            Some(first) if first.kind == ArgKind::Required => {
                let name = src[first.inner.clone()].trim();
                (name, &definer.args[1..])
            }
            Some(_) => continue,
            None => {
                let next = nodes[i + 1..]
                    .iter()
                    .find(|n| !matches!(n.kind, NodeKind::Space | NodeKind::Comment));
                match next.and_then(Node::as_command) {
                    Some(command) => (&src[command.head.clone()], command.args.as_slice()),
                    None => continue,
                }
            }
        };
        let Some(name) = name.strip_prefix('\\') else {
            continue;
        };
        // An optional argument with a default makes the first argument
        // optional, which this does not handle.
        let (count, body) = match args {
            [count, body] if count.kind == ArgKind::Optional && body.kind == ArgKind::Required => {
                (src[count.inner.clone()].trim().parse::<usize>().ok(), body)
            }
            _ => continue,
        };
        let Some(count) = count.filter(|&n| (1..=9).contains(&n)) else {
            continue;
        };
        if let Some(text) = text_parameter(src, &body.body, count) {
            found.push((name.to_owned(), count, text));
        }
    }
}

/// Returns which parameter, counted from 0, the body of a macro passes
/// directly to a text argument, if the body is only that.
fn text_parameter(src: &str, body: &[Node], count: usize) -> Option<usize> {
    let solid: Vec<&Node> = body
        .iter()
        .filter(|n| !matches!(n.kind, NodeKind::Space | NodeKind::Comment))
        .collect();
    let parameter = |text: &str| -> Option<usize> {
        let digit = text.trim().strip_prefix('#')?.parse::<usize>().ok()?;
        (1..=count).contains(&digit).then(|| digit - 1)
    };
    match solid.as_slice() {
        // `\textcolor{red}{#1}`: a known command with the parameter as one of
        // its text arguments.
        [single] if single.as_command().is_some() => {
            let call = single.as_command()?;
            let spec = command(&call.name)?;
            call.args
                .iter()
                .filter(|arg| spec.text_args.contains(&arg.slot))
                .find_map(|arg| parameter(&src[arg.inner.clone()]))
        }
        // `{\color{red}#1}`: declarations followed by the parameter.
        [single] => {
            let NodeKind::Group(group) = &single.kind else {
                return None;
            };
            let inner = group
                .close
                .as_ref()
                .map(|close| group.open.end..close.start)?;
            let text = src[inner].trim_end();
            let hash = text.rfind('#')?;
            let index = parameter(&text[hash..])?;
            let declarations = parse::parse(&text[..hash]);
            declarations
                .iter()
                .all(|n| {
                    matches!(n.kind, NodeKind::Space | NodeKind::Command(_))
                        && !n.text(&text[..hash]).contains('#')
                })
                .then_some(index)
        }
        _ => None,
    }
}

/// Returns the names of the commands that `preamble` defines with
/// `\newcommand`, `\def` and similar commands.
fn defined_commands(preamble: &str, tokens: &[lex::Token]) -> HashSet<String> {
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
fn loaded_packages(preamble: &str, tokens: &[lex::Token]) -> HashSet<String> {
    let mut packages = HashSet::new();
    for (i, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::ControlWord {
            continue;
        }
        let command = &preamble[token.span.clone()];
        if !matches!(
            command,
            "\\usepackage" | "\\RequirePackage" | "\\documentclass"
        ) {
            continue;
        }
        let Some(argument) = first_braced_argument(preamble, tokens, i + 1) else {
            continue;
        };
        match command {
            "\\usepackage" | "\\RequirePackage" => {
                packages.extend(
                    argument
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned),
                );
            }
            "\\documentclass" => {
                let class = argument.trim();
                if !class.is_empty() {
                    packages.insert(format!("class:{class}"));
                }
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
fn autocite_makes_footnotes(preamble: &str, tokens: &[lex::Token]) -> bool {
    let mut compact = String::new();
    for token in tokens {
        if !matches!(
            token.kind,
            TokenKind::Comment | TokenKind::Space | TokenKind::ParBreak
        ) {
            compact.push_str(&preamble[token.span.clone()]);
        }
    }
    compact.contains("autocite=footnote")
        || [
            "style=verbose",
            "citestyle=verbose",
            "style=authortitle-icomp",
        ]
        .iter()
        .any(|option| compact.contains(option))
}

fn skip_ignorable(tokens: &[lex::Token], mut pos: usize) -> usize {
    while tokens
        .get(pos)
        .is_some_and(|t| matches!(t.kind, TokenKind::Space | TokenKind::Comment))
    {
        pos += 1;
    }
    pos
}

/// Reads the text inside the first `{...}` starting at token `pos`, skipping
/// spaces, comments, and one optional `[...]` argument before it.
fn first_braced_argument(preamble: &str, tokens: &[lex::Token], mut pos: usize) -> Option<String> {
    pos = skip_ignorable(tokens, pos);
    if tokens
        .get(pos)
        .is_some_and(|t| t.kind == TokenKind::Other && &preamble[t.span.clone()] == "[")
    {
        pos += 1;
        let mut groups = 0usize;
        loop {
            let token = tokens.get(pos)?;
            pos += 1;
            match token.kind {
                TokenKind::BeginGroup => groups += 1,
                TokenKind::EndGroup => groups = groups.saturating_sub(1),
                TokenKind::Other if groups == 0 && &preamble[token.span.clone()] == "]" => break,
                _ => {}
            }
        }
        pos = skip_ignorable(tokens, pos);
    }
    if tokens.get(pos)?.kind != TokenKind::BeginGroup {
        return None;
    }
    pos += 1;
    let mut depth = 1usize;
    let mut argument = String::new();
    while depth > 0 {
        let token = tokens.get(pos)?;
        pos += 1;
        match token.kind {
            TokenKind::BeginGroup => {
                depth += 1;
                argument.push_str(&preamble[token.span.clone()]);
            }
            TokenKind::EndGroup => {
                depth -= 1;
                if depth > 0 {
                    argument.push_str(&preamble[token.span.clone()]);
                }
            }
            TokenKind::Comment | TokenKind::Space | TokenKind::ParBreak => {}
            _ => argument.push_str(&preamble[token.span.clone()]),
        }
    }
    Some(argument)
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
    fn finds_macros_that_hand_text_to_a_text_command() {
        let preamble = r"
            \newcommand{\red}[1]{\textcolor{red}{#1}}
            \newcommand\hl[2]{\textcolor{#1}{#2}}
            \renewcommand*{\new}[1]{{\color{blue}\bfseries #1}}
            \newcommand{\vect}[1]{\mathbf{#1}}
            \newcommand{\opt}[2][x]{\emph{#2}}
            \newcommand{\both}[1]{\emph{#1} and #1}
            \makeatletter{\providecommand{\inner}[1]{\emph{#1}}}\makeatother
        ";
        let found = text_macros(preamble);
        assert_eq!(
            found,
            [
                ("red".to_owned(), 1, 0),
                ("hl".to_owned(), 2, 1),
                ("new".to_owned(), 1, 0),
                ("inner".to_owned(), 1, 0),
            ]
        );
        let spec = text_macro(2, 1).unwrap();
        assert_eq!((spec.args, spec.text_args), ("mm", &[1usize][..]));
        assert!(text_macro(1, 1).is_none());
    }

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
        let preamble =
            "\\documentclass[a4paper]{amsart}\n\\usepackage[numbers]{natbib}\n\\usepackage{a, b}";
        let packages = loaded_packages(preamble, &lex::tokenize(preamble));
        for name in ["class:amsart", "natbib", "a", "b"] {
            assert!(packages.contains(name), "{name} missing from {packages:?}");
        }
        assert!(has_amsmath(&packages));
    }

    #[test]
    fn finds_defined_commands() {
        let preamble =
            "\\newcommand*{\\a}{x}\n\\def\\b#1{#1}\n\\DeclareMathOperator{\\c}{c}\n\\usepackage{d}";
        let names = defined_commands(preamble, &lex::tokenize(preamble));
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn ignores_comments_in_package_and_biblatex_options() {
        let preamble = "\\documentclass[\n  11pt, % [draft]\n]{amsart}\n\
                        \\usepackage[\n  numbers, % ] inside comment\n]{natbib}\n\
                        \\usepackage{\n  bm, % inline note\n  siunitx\n}\n\
                        % \\usepackage{cleveref}\n";
        let tokens = lex::tokenize(preamble);
        let packages = loaded_packages(preamble, &tokens);
        for name in ["class:amsart", "natbib", "bm", "siunitx"] {
            assert!(packages.contains(name), "{name} missing from {packages:?}");
        }
        assert!(!packages.contains("cleveref"));
        assert!(has_amsmath(&packages));

        let commented = "% \\usepackage[style=verbose]{biblatex}\n\
                         \\usepackage[\n  % autocite=footnote,\n  style=numeric\n]{biblatex}\n";
        assert!(!autocite_makes_footnotes(
            commented,
            &lex::tokenize(commented)
        ));

        let active = "\\usepackage[\n  % note\n  style = verbose\n]{biblatex}\n";
        assert!(autocite_makes_footnotes(active, &lex::tokenize(active)));
    }
}
