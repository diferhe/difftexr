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
    /// that only changes the colour. Cross references from `cleveref` and
    /// `siunitx` quantities are like this.
    ColourOnly,
    /// Like `ColourOnly`, for citation commands, which `--citation-markup off`
    /// leaves unmarked.
    Citation,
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
    /// One character per argument: `o` or `O` for an optional `[...]`
    /// argument, `m` or `M` for a required `{...}` argument, and `r` for a
    /// braced argument that TeX reads verbatim (the lexer has already marked
    /// it). Uppercase `O` and `M` mark arguments that hold document text.
    pub args: &'static str,
    /// Bitmask of argument positions in `args` that hold document text. Only
    /// these get markup inside them, and the others are copied unchanged.
    text_mask: u16,
    pub safety: Safety,
}

impl Spec {
    pub const fn has_text_args(&self) -> bool {
        self.text_mask != 0
    }

    pub const fn is_text_arg(&self, slot: usize) -> bool {
        slot < u16::BITS as usize && (self.text_mask & (1u16 << slot)) != 0
    }
}

const fn spec(args: &'static str, safety: Safety) -> Spec {
    let bytes = args.as_bytes();
    assert!(
        bytes.len() <= 16,
        "command signature has too many arguments"
    );
    let mut text_mask = 0u16;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'M' | b'O' => text_mask |= 1u16 << i,
            b'm' | b'o' | b'r' => {}
            _ => panic!("invalid letter in command signature"),
        }
        i += 1;
    }
    Spec {
        args,
        text_mask,
        safety,
    }
}

macro_rules! command_specs {
    (
        $(
            $safety:ident ($args:literal): $($name:literal)|+ ;
        )+
    ) => {
        /// Looks up the specification of `\name`. Returns `None` for commands
        /// that difftexr does not know.
        pub fn command(name: &str) -> Option<Spec> {
            Some(match name {
                $(
                    $($name)|+ => const { spec($args, Safety::$safety) },
                )+
                _ => return None,
            })
        }
    };
}

command_specs! {
    // Symbols and logos that typeset a fixed piece of text.
    Safe(""):
        "ldots" | "dots" | "textellipsis" | "LaTeX" | "TeX" | "LaTeXe" | "today" | "S" | "P"
        | "dag" | "ddag" | "copyright" | "textregistered" | "texttrademark" | "pounds"
        | "textendash" | "textemdash" | "textbullet" | "textquoteleft" | "textquoteright"
        | "textquotedblleft" | "textquotedblright" | "textbackslash" | "textasciitilde"
        | "textasciicircum" | "textbar" | "textless" | "textgreater" | "textdegree" | "ss"
        | "ae" | "AE" | "oe" | "OE" | "o" | "O" | "l" | "L" | "i" | "j" | "aa" | "AA"
        | "xspace" | "slash" | "nobreakspace" | "quad" | "qquad" | "enspace" | "thinspace";

    // Font changes with a text argument.
    Safe("M"):
        "emph" | "textbf" | "textit" | "texttt" | "textsc" | "textsf" | "textrm" | "textsl"
        | "textup" | "textmd" | "textnormal" | "textsuperscript" | "textsubscript" | "mbox"
        | "enquote";

    // Cross references.
    Safe("m"): "ref" | "eqref" | "pageref" | "autoref" | "vref" | "nameref";
    ColourOnly("m"):
        "cref" | "Cref" | "cpageref" | "Cpageref" | "labelcref" | "namecref" | "nameCref";
    ColourOnly("mm"): "crefrange" | "Crefrange";

    // Quantities and units from siunitx.
    // `\SI[options]{number}[pre-unit]{unit}` and `\qty[options]{number}{unit}`.
    ColourOnly("omom"): "SI";
    ColourOnly("omm"): "qty";
    ColourOnly("om"): "si" | "unit" | "num" | "ang";

    // Sectioning commands: `[short title]{title}`.
    Unsafe("oM"):
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph"
        | "subparagraph";
    Unsafe("oM"): "caption" | "footnote" | "footnotetext" | "hyperref";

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
    FrontMatter("oM"):
        "title" | "author" | "address" | "curraddr" | "altaffiliation" | "tnotetext" | "fntext"
        | "cortext" | "department" | "affil" | "date" | "subtitle" | "institute" | "affiliation";
    // `{text}`: the standard and KOMA fields, AMS, REVTeX, IEEEtran,
    // llncs, the parts of an acmart affiliation and of a Springer Nature
    // name or affiliation.
    FrontMatter("M"):
        "abstract" | "keywords" | "dedication" | "subject" | "publishers" | "dedicatory"
        | "translator" | "collaboration" | "IEEEauthorblockN" | "IEEEauthorblockA"
        | "titlerunning" | "authorrunning" | "institution" | "streetaddress" | "city" | "state"
        | "postcode" | "country" | "fnm" | "sur" | "pfx" | "sfx" | "tanm" | "dgr" | "orgdiv"
        | "orgname" | "orgaddress" | "street";

    Unsafe("OM"): "marginpar";
    Unsafe("M"): "thanks" | "fbox";
    Unsafe("omM"): "textcolor" | "colorbox";
    Unsafe("orM"): "href";
    Unsafe("r"): "url" | "path";
    Unsafe("mmM"): "multicolumn";
    Unsafe("omomM"): "multirow";
    Unsafe("O"): "item";
    Unsafe("om"): "bibitem" | "includegraphics";

    // Citations. A whole call is marked as one unit: changing the keys
    // inside one call would change how the citation package sorts and
    // compresses them.
    Citation("oom"):
        "cite" | "citep" | "citet" | "citealp" | "citealt" | "citeauthor" | "citeyear"
        | "parencite" | "textcite" | "autocite" | "fullcite" | "Citet" | "Citep" | "Parencite"
        | "Textcite" | "Autocite";
    // These add a bibliography entry or a footnote, which must not
    // happen inside a box or for deleted text.
    Unsafe("m"): "nocite";
    Unsafe("oom"): "footcite";

    Unsafe("m"):
        "label" | "input" | "include" | "vspace" | "hspace" | "cline" | "bibliography"
        | "bibliographystyle" | "index" | "glossary" | "addbibresource" | "pagestyle"
        | "thispagestyle" | "stepcounter" | "refstepcounter";
    Unsafe("moom"): "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand";
    Unsafe("mm"): "setcounter" | "addtocounter" | "setlength" | "addtolength";
    Unsafe("o"):
        "linebreak" | "pagebreak" | "nolinebreak" | "nopagebreak" | "toprule" | "midrule"
        | "bottomrule" | "addlinespace" | "footnotemark";
    Unsafe(""):
        "newline" | "newpage" | "clearpage" | "cleardoublepage" | "centering" | "raggedright"
        | "raggedleft" | "hline" | "maketitle" | "tableofcontents" | "listoffigures"
        | "listoftables" | "appendix" | "noindent" | "indent" | "par" | "smallskip" | "medskip"
        | "bigskip" | "vfill" | "hfill" | "printbibliography" | "endhead" | "endfirsthead"
        | "endfoot" | "endlastfoot" | "tabularnewline" | "phantomsection" | "bf" | "it" | "rm"
        | "sf" | "tt" | "sc" | "sl" | "em" | "bfseries" | "itshape" | "mdseries" | "upshape"
        | "normalfont" | "ttfamily" | "sffamily" | "rmfamily" | "scshape" | "slshape" | "tiny"
        | "scriptsize" | "footnotesize" | "small" | "normalsize" | "large" | "Large" | "LARGE"
        | "huge" | "Huge" | "begingroup" | "endgroup";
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

/// Returns true if `text` may typeset a hyperlink, such as a reference, a
/// citation, a URL or a footnote mark.
///
/// When in doubt, the function returns true. It returns false only for text
/// without commands, or with commands that are known not to make links. `defined` holds
/// the commands that the document defines. They may make links, such as
/// `\newcommand\figref[1]{Figure~\ref{#1}}`, even if their names are known,
/// because the document may have redefined them. `defined` can also hold an
/// active character that the document defines, named by [`active_name`].
pub fn may_have_links(text: &str, defined: &HashSet<String>) -> bool {
    lex::tokenize(text).iter().any(|token| {
        let text = &text[token.span.clone()];
        match token.kind {
            TokenKind::ControlWord => !makes_no_links(&text[1..]) || defined.contains(&text[1..]),
            TokenKind::ControlSymbol => {
                !is_plain_symbol(&text[1..]) || defined.contains(&text[1..])
            }
            TokenKind::Other => defined.contains(&active_name(text)),
            _ => false,
        }
    })
}

/// Returns true for the control symbols that LaTeX defines for accents,
/// spacing, special characters and line breaks, such as `\'`, `\,` and
/// `\%`.
fn is_plain_symbol(name: &str) -> bool {
    matches!(
        name,
        "'" | "`"
            | "^"
            | "\""
            | "~"
            | "="
            | "."
            | ","
            | ";"
            | ":"
            | "!"
            | " "
            | "%"
            | "&"
            | "#"
            | "$"
            | "_"
            | "{"
            | "}"
            | "\\"
            | "@"
            | "/"
            | "-"
            | "("
            | ")"
            | "["
            | "]"
            | "|"
    )
}

/// Returns true for commands that are known not to make links: font
/// changes, accents, letters, spacing and common symbols of text and
/// mathematics.
fn makes_no_links(name: &str) -> bool {
    matches!(
        name,
        // Fonts and emphasis.
        "emph" | "textbf" | "textit" | "texttt" | "textsc" | "textsf" | "textrm"
            | "textup" | "textsl" | "textmd" | "textnormal" | "underline"
            | "bfseries" | "itshape" | "ttfamily" | "scshape" | "sffamily"
            | "rmfamily" | "upshape" | "slshape" | "mdseries" | "normalfont"
            | "em" | "bf" | "it" | "tt" | "sf" | "rm" | "sc" | "sl"
            | "tiny" | "scriptsize" | "footnotesize" | "small" | "normalsize"
            | "large" | "Large" | "LARGE" | "huge" | "Huge"
            | "mathrm" | "mathbf" | "mathit" | "mathsf" | "mathtt" | "mathcal"
            | "mathbb" | "mathfrak" | "boldsymbol" | "text"
            // Accents, letters and text symbols.
            | "c" | "d" | "b" | "H" | "k" | "r" | "t" | "u" | "v"
            | "ss" | "ae" | "AE" | "oe" | "OE" | "aa" | "AA" | "o" | "O"
            | "l" | "L" | "i" | "j" | "dag" | "ddag" | "S" | "P"
            | "copyright" | "pounds" | "euro" | "textendash" | "textemdash"
            | "textquoteleft" | "textquoteright" | "textquotedblleft"
            | "textquotedblright" | "textasciitilde" | "textbackslash"
            | "textdegree" | "textbullet" | "ldots" | "dots" | "TeX" | "LaTeX"
            | "today"
            // Spacing and line breaks.
            | "quad" | "qquad" | "enspace" | "thinspace" | "hspace" | "vspace"
            | "hfill" | "vfill" | "newline" | "linebreak" | "nolinebreak"
            | "par" | "noindent" | "indent" | "smallskip" | "medskip"
            | "bigskip" | "nobreakspace" | "xspace" | "mbox" | "makebox"
            | "fbox" | "framebox" | "hbox" | "phantom" | "hphantom"
            | "vphantom"
            // Mathematics.
            | "alpha" | "beta" | "gamma" | "delta" | "epsilon" | "varepsilon"
            | "zeta" | "eta" | "theta" | "vartheta" | "iota" | "kappa"
            | "lambda" | "mu" | "nu" | "xi" | "pi" | "varpi" | "rho"
            | "varrho" | "sigma" | "varsigma" | "tau" | "upsilon" | "phi"
            | "varphi" | "chi" | "psi" | "omega" | "Gamma" | "Delta"
            | "Theta" | "Lambda" | "Xi" | "Pi" | "Sigma" | "Upsilon" | "Phi"
            | "Psi" | "Omega" | "frac" | "dfrac" | "tfrac" | "sqrt" | "sum"
            | "prod" | "int" | "iint" | "oint" | "lim" | "sup" | "inf" | "max"
            | "min" | "log" | "ln" | "exp" | "sin" | "cos" | "tan" | "det"
            | "partial" | "nabla" | "infty" | "cdot" | "cdots" | "ldotp"
            | "vdots" | "ddots" | "times" | "div" | "pm" | "mp" | "leq" | "le"
            | "geq" | "ge" | "neq" | "ne" | "approx" | "sim" | "simeq"
            | "equiv" | "propto" | "ll" | "gg" | "in" | "notin" | "subset"
            | "subseteq" | "supset" | "supseteq" | "cup" | "cap" | "setminus"
            | "emptyset" | "forall" | "exists" | "neg" | "land" | "lor"
            | "to" | "rightarrow" | "leftarrow" | "Rightarrow" | "Leftarrow"
            | "leftrightarrow" | "Leftrightarrow" | "mapsto" | "langle"
            | "rangle" | "left" | "right" | "big" | "Big" | "bigg" | "Bigg"
            | "hat" | "bar" | "vec" | "dot" | "ddot" | "tilde" | "widehat"
            | "widetilde" | "overline" | "underbrace" | "overbrace" | "prime"
            | "ell" | "hbar" | "Re" | "Im" | "circ" | "bullet" | "star"
            | "ast" | "perp" | "parallel" | "mid" | "colon" | "displaystyle"
            | "textstyle" | "scriptstyle" | "operatorname" | "mathop"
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
    (count <= 9 && text < count).then(|| Spec {
        args: &ARGS[..count],
        text_mask: 1u16 << text,
        safety: Safety::Unsafe,
    })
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
        let mut seen = HashSet::new();
        collect_text_macros(src, nodes, &mut text_macros, &mut seen, MacroScope::Top);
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
    let mut defined = HashSet::new();
    collect_text_macros(preamble, &nodes, &mut found, &mut defined, MacroScope::Top);
    found
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MacroScope {
    /// Top-level preamble: definitions persist into the document body.
    Top,
    /// Inside a TeX group (`{...}` or `\begingroup...\endgroup`): non-global
    /// definitions end with the group.
    LocalGroup,
    /// Inside an argument of another command (such as `\makeatletter{...}` or
    /// `\AtBeginDocument{...}`): new definitions may be discovered, but
    /// conflicting redefinitions of an already-defined macro drop it safely.
    CommandArg,
}

fn collect_text_macros(
    src: &str,
    nodes: &[Node],
    found: &mut Vec<(String, usize, usize)>,
    defined: &mut HashSet<String>,
    scope: MacroScope,
) {
    let mut begingroup_depth = 0usize;
    let mut global_prefix = false;
    for (i, node) in nodes.iter().enumerate() {
        if matches!(node.kind, NodeKind::Space | NodeKind::Comment) {
            continue;
        }
        if let NodeKind::Group(group) = &node.kind {
            global_prefix = false;
            collect_text_macros(src, &group.body, found, defined, MacroScope::LocalGroup);
            continue;
        }
        let Some(command) = node.as_command() else {
            global_prefix = false;
            continue;
        };
        if command.name == "global" {
            global_prefix = true;
            continue;
        }
        let has_global = std::mem::take(&mut global_prefix);
        if command.name == "begingroup" {
            begingroup_depth += 1;
            for arg in &command.args {
                collect_text_macros(src, &arg.body, found, defined, MacroScope::LocalGroup);
            }
            continue;
        }
        if command.name == "endgroup" {
            begingroup_depth = begingroup_depth.saturating_sub(1);
            continue;
        }
        let current_scope = if begingroup_depth > 0 {
            MacroScope::LocalGroup
        } else {
            scope
        };
        let is_text_definer = matches!(
            command.name.as_str(),
            "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand"
        );
        let is_other_definer = matches!(
            command.name.as_str(),
            "NewDocumentCommand"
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
        if !is_text_definer && !is_other_definer {
            // A group after an unknown command, such as `\makeatletter`,
            // is parsed as its argument, and may hold definitions.
            let child_scope = match current_scope {
                MacroScope::LocalGroup => MacroScope::LocalGroup,
                MacroScope::Top | MacroScope::CommandArg => MacroScope::CommandArg,
            };
            for arg in &command.args {
                collect_text_macros(src, &arg.body, found, defined, child_scope);
            }
            continue;
        }
        let definer = command;
        let is_global = has_global || matches!(definer.name.as_str(), "gdef" | "xdef");
        // Local definitions inside `{...}` or `\begingroup...\endgroup` do not
        // survive past the group unless marked global (`\gdef`, `\xdef`, `\global`).
        if current_scope == MacroScope::LocalGroup && !is_global {
            continue;
        }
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
        let provide_only = matches!(
            definer.name.as_str(),
            "providecommand" | "ProvideDocumentCommand"
        );
        let already_defined = defined.contains(name);
        if provide_only && already_defined {
            continue;
        }
        defined.insert(name.to_owned());
        // A later definition replaces any earlier text-macro entry, even if
        // the new definition does not pass its argument straight to text.
        found.retain(|(existing, _, _)| existing != name);
        // Inside an unknown command's argument (which may itself be a local
        // group such as `\makeatletter{...}`), do not adopt a replacement
        // signature for a macro that was already defined.
        if current_scope == MacroScope::CommandArg && already_defined && !is_global {
            continue;
        }
        if !is_text_definer {
            continue;
        }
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
                .filter(|arg| spec.is_text_arg(arg.slot))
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

/// Returns the name under which an active character `c`, such as `~`, is
/// kept among the commands that a document defines. It differs from the
/// name of the control symbol `\~`.
pub fn active_name(c: &str) -> String {
    format!("active:{c}")
}

/// Returns the commands that the whole document `src`, preamble and body,
/// defines (see [`defined_commands`]).
pub fn document_commands(src: &str) -> HashSet<String> {
    defined_commands(src, &lex::tokenize(src))
}

/// Returns the names of the commands that `src` defines with `\newcommand`,
/// `\def` and similar commands. An active character that `\def` or `\let`
/// defines, such as `~`, is returned under the name that [`active_name`]
/// gives it.
fn defined_commands(src: &str, tokens: &[lex::Token]) -> HashSet<String> {
    let mut names = HashSet::new();
    for (i, token) in tokens.iter().enumerate() {
        let text = &src[token.span.clone()];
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
        // With the usual category codes, only an active character can follow
        // `\def` or `\let` as a single character, as in `\def~{...}`.
        let next = tokens[i + 1..]
            .iter()
            .find(|t| !matches!(t.kind, TokenKind::Space | TokenKind::Comment));
        if matches!(&text[1..], "def" | "gdef" | "edef" | "xdef" | "let")
            && let Some(next) = next.filter(|t| t.kind == TokenKind::Other)
        {
            names.insert(active_name(&src[next.span.clone()]));
            continue;
        }
        // The name is the next control word or symbol, possibly after `*`,
        // `{`, spaces or comments: `\newcommand*{\name}`, `\def\name`,
        // `\newcommand\?`.
        let name = tokens[i + 1..]
            .iter()
            .take(8)
            .take_while(|t| {
                matches!(
                    t.kind,
                    TokenKind::ControlWord
                        | TokenKind::ControlSymbol
                        | TokenKind::BeginGroup
                        | TokenKind::Space
                        | TokenKind::Comment
                        | TokenKind::Other
                )
            })
            .find(|t| matches!(t.kind, TokenKind::ControlWord | TokenKind::ControlSymbol));
        if let Some(name) = name {
            names.insert(src[name.span.start + 1..name.span.end].to_owned());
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
    fn finds_text_that_may_have_links() {
        for plain in [
            "",
            "new words",
            "\\emph{new} \\textbf{bold} words~here\\,\\%",
            "E = m c^2 + \\frac{\\alpha}{\\beta_{1}}",
            "\\\"o and \\'e",
        ] {
            assert!(!may_have_links(plain, &HashSet::new()), "{plain}");
        }
        for linked in [
            "see \\ref{a}",
            "\\emph{\\cite{k}}",
            "\\mbox{\\eqref{e}}",
            "\\footnote{x}",
            "q\\at{sec:end}",
            "a\\?",
            "\\url{https://example.org}",
        ] {
            assert!(may_have_links(linked, &HashSet::new()), "{linked}");
        }
        // A command that the document defines may make links, even if its
        // name is known.
        let defined = HashSet::from(["Re".to_owned()]);
        assert!(!may_have_links("x + \\Re", &HashSet::new()));
        assert!(may_have_links("x + \\Re", &defined));
        // Text with characters of more than one byte does not panic.
        assert!(!may_have_links("caf\u{e9} na\u{ef}ve", &HashSet::new()));
        // An active character that the document defines may make links.
        let defined = HashSet::from([active_name("~")]);
        assert!(!may_have_links("a~b", &HashSet::new()));
        assert!(may_have_links("a~b", &defined));
    }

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
        assert_eq!(spec.args, "mm");
        assert!(!spec.is_text_arg(0));
        assert!(spec.is_text_arg(1));
        assert!(text_macro(1, 1).is_none());
    }

    #[test]
    fn text_arguments_point_at_real_arguments() {
        let cases: &[(&str, &[usize])] = &[
            ("section", &[1]),
            ("caption", &[1]),
            ("href", &[2]),
            ("multicolumn", &[2]),
            ("multirow", &[4]),
            ("item", &[0]),
            ("emph", &[0]),
            ("marginpar", &[0, 1]),
            ("bibitem", &[]),
        ];
        for &(name, expected) in cases {
            let spec = command(name).unwrap();
            assert_eq!(spec.has_text_args(), !expected.is_empty(), "{name}");
            let actual: Vec<usize> = (0..=spec.args.len())
                .filter(|&slot| spec.is_text_arg(slot))
                .collect();
            assert_eq!(actual, expected, "{name}");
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
        let preamble = "\\newcommand*{\\a}{x}\n\\def\\b#1{#1}\n\\DeclareMathOperator{\\c}{c}\n\\newcommand\\?{y}\n\\def~{z}\n\\usepackage{d}";
        let names = defined_commands(preamble, &lex::tokenize(preamble));
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["?", "a", "active:~", "b", "c"]);
        // A comment between `\let` and the active character does not hide
        // it.
        let preamble = "\\let% the tie\n~\\ref";
        let names = defined_commands(preamble, &lex::tokenize(preamble));
        assert!(names.contains(&active_name("~")), "{names:?}");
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

    #[test]
    fn redefined_macros_stop_counting_as_text_macros() {
        let preamble = r"
\newcommand{\foo}[1]{\textbf{#1}}
\renewcommand{\foo}[1]{\hspace{#1}}
\newcommand{\bar}[1]{\emph{#1}}
\renewcommand{\bar}[2]{\textcolor{#1}{#2}}
\newcommand{\baz}[1]{\textbf{#1}}
\def\baz#1{\hspace{#1}}
\newcommand{\keep}[1]{\textbf{#1}}
\providecommand{\keep}[1]{\hspace{#1}}
";
        let mut found = text_macros(preamble);
        found.sort();
        assert_eq!(
            found,
            vec![("bar".to_owned(), 2, 1), ("keep".to_owned(), 1, 0)]
        );
    }

    #[test]
    fn local_redefinitions_do_not_overwrite_global_text_macros() {
        let preamble = r"
\newcommand{\foo}[2]{\textcolor{#2}{#1}}
{\renewcommand{\foo}[2]{\textcolor{#1}{#2}}}
\newcommand{\bar}[2]{\textcolor{#2}{#1}}
\begingroup
\renewcommand{\bar}[2]{\textcolor{#1}{#2}}
\endgroup
\newcommand{\baz}[1]{\textbf{#1}}
{\gdef\baz#1{\hspace{#1}}}
\newcommand{\qux}[1]{\textbf{#1}}
{\global\renewcommand{\qux}[1]{\hspace{#1}}}
";
        let mut found = text_macros(preamble);
        found.sort();
        assert_eq!(
            found,
            vec![("bar".to_owned(), 2, 0), ("foo".to_owned(), 2, 0)]
        );

        // End-to-end: changing the colour argument must not insert diff
        // markup inside it.
        let old = "\\documentclass{article}\n\\usepackage{xcolor}\n\
            \\newcommand{\\foo}[2]{\\textcolor{#2}{#1}}\n\
            \\begingroup\\renewcommand{\\foo}[2]{\\textcolor{#1}{#2}}\\endgroup\n\
            \\begin{document}\n\\foo{Text}{red}\n\\end{document}\n";
        let new = "\\documentclass{article}\n\\usepackage{xcolor}\n\
            \\newcommand{\\foo}[2]{\\textcolor{#2}{#1}}\n\
            \\begingroup\\renewcommand{\\foo}[2]{\\textcolor{#1}{#2}}\\endgroup\n\
            \\begin{document}\n\\foo{Text}{blue}\n\\end{document}\n";
        let diff = crate::diff(old, new, &crate::Options::default()).text;
        assert!(!diff.contains("\\foo{Text}{\\DIF"), "{diff}");
    }
}
