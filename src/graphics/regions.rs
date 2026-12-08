//! Finds the parts of a source that TeX does not run once where they
//! stand, by reading its tokens.
//!
//! This works on tokens and not on the parse tree, because the parser gives
//! an unknown command every group that follows it. In `\def\x{a}{b}`, the
//! tree puts both groups under `\x`, while TeX's definition ends after `{a}`
//! and runs `{b}`.

use std::ops::Range;

use crate::lex::{self, Token, TokenKind};

/// This holds the parts of a source that an image cannot be found in, or
/// that make an image unsupported.
#[derive(Debug, Default)]
pub(super) struct Regions {
    /// TeX does not run these parts where they stand: definition bodies, the
    /// argument of `\detokenize`, the operands of `\let`, false branches.
    excluded: Vec<Range<usize>>,
    /// TeX may run these parts any number of times: loops, branches of
    /// conditionals that cannot be decided, and arguments of `\ifthenelse`
    /// and similar macros.
    uncertain: Vec<Range<usize>>,
}

impl Regions {
    /// Returns true if TeX does not run the source at byte `at` where it
    /// stands.
    pub(super) fn is_excluded(&self, at: usize) -> bool {
        self.excluded.iter().any(|r| r.contains(&at))
    }

    /// Returns true if TeX may run the source at byte `at` any number of
    /// times.
    pub(super) fn is_uncertain(&self, at: usize) -> bool {
        self.uncertain.iter().any(|r| r.contains(&at))
    }
}

/// These definition commands keep their body in groups after the name. The
/// number is how many such groups there are. Optional arguments in brackets
/// may come between them.
const DEFINERS: &[(&str, usize)] = &[
    ("newcommand", 1),
    ("renewcommand", 1),
    ("providecommand", 1),
    ("DeclareRobustCommand", 1),
    ("newrobustcmd", 1),
    ("renewrobustcmd", 1),
    ("NewDocumentCommand", 2),
    ("RenewDocumentCommand", 2),
    ("ProvideDocumentCommand", 2),
    ("DeclareDocumentCommand", 2),
    ("NewExpandableDocumentCommand", 2),
    ("newenvironment", 2),
    ("renewenvironment", 2),
    ("NewDocumentEnvironment", 3),
    ("RenewDocumentEnvironment", 3),
    ("ProvideDocumentEnvironment", 3),
    ("DeclareDocumentEnvironment", 3),
];

/// These are TeX's own definitions, which have parameter text between the
/// name and the body, as in `\def\x#1#2{...}`.
const PRIMITIVE_DEFINERS: &[&str] = &["def", "gdef", "edef", "xdef"];

/// These are TeX's conditionals. Other names that start with `if` are taken
/// for conditionals made with `\newif`, unless they are known macros.
const CONDITIONALS: &[&str] = &[
    "if",
    "ifcat",
    "ifnum",
    "ifdim",
    "ifodd",
    "ifvmode",
    "ifhmode",
    "ifmmode",
    "ifinner",
    "ifvoid",
    "ifhbox",
    "ifvbox",
    "ifx",
    "ifeof",
    "iftrue",
    "iffalse",
    "ifcase",
    "ifdefined",
    "ifcsname",
    "iffontchar",
    "ifincsname",
    "ifpdfprimitive",
    "ifpdfabsnum",
    "ifpdfabsdim",
];

/// These macros from ifthen and etoolbox choose between their arguments.
/// Their names start with `if`, but they are not TeX conditionals.
const CHOOSING_MACROS: &[&str] = &[
    "ifthenelse",
    "ifdef",
    "ifundef",
    "ifcsdef",
    "ifcsundef",
    "ifdefmacro",
    "ifdefparam",
    "ifdefprefix",
    "ifdefprotected",
    "ifdefempty",
    "ifdefvoid",
    "ifdefequal",
    "ifdefstring",
    "ifdefstrequal",
    "ifcsempty",
    "ifcsvoid",
    "ifcsequal",
    "ifcsstring",
    "ifstrequal",
    "ifstrempty",
    "ifblank",
    "ifbool",
    "ifnotbool",
    "iftoggle",
    "ifnottoggle",
    "ifboolexpr",
    "ifboolexpe",
    "ifnumcomp",
    "ifnumequal",
    "ifnumgreater",
    "ifnumless",
    "ifnumodd",
    "ifdimcomp",
    "ifdimequal",
    "ifdimgreater",
    "ifdimless",
    "ifinlist",
    "ifinlistcs",
    "ifrmnum",
    "ifltxcounter",
    "ifpatchable",
];

/// These commands repeat what follows them.
const LOOPS: &[&str] = &[
    "foreach",
    "multido",
    "whiledo",
    "forloop",
    "loop",
    "forcsvlist",
    "docsvlist",
    "dolistloop",
    "dolistcsloop",
    "pgfplotsforeachungrouped",
    "pgfplotsinvokeforeach",
];

/// Finds the regions of `src`.
pub(super) fn regions(src: &str) -> Regions {
    let tokens = lex::tokenize(src);
    let mut scan = Scan {
        src,
        tokens: &tokens,
        regions: Regions::default(),
    };
    scan.run();
    scan.regions
}

struct Scan<'a> {
    src: &'a str,
    tokens: &'a [Token],
    regions: Regions,
}

impl<'a> Scan<'a> {
    fn run(&mut self) {
        let mut i = 0;
        while i < self.tokens.len() {
            i = match self.name(i) {
                Some(name) => self.command(i, name),
                None => i + 1,
            };
        }
    }

    /// Handles the command at token `i` and returns the next token to look
    /// at.
    fn command(&mut self, i: usize, name: &str) -> usize {
        let start = self.tokens[i].span.start;
        if PRIMITIVE_DEFINERS.contains(&name) {
            let end = self.primitive_definition_end(i + 1);
            return self.exclude(i, end);
        }
        if let Some(&(_, groups)) = DEFINERS.iter().find(|(definer, _)| *definer == name) {
            let end = self.definition_end(i + 1, groups);
            return self.exclude(i, end);
        }
        match name {
            "detokenize" => {
                let next = self.skip_spaces(i + 1);
                let end = if self.is(next, TokenKind::BeginGroup) {
                    self.group_end(next)
                } else {
                    Some(next)
                };
                self.exclude(i, end)
            }
            "let" => {
                // In `\let\target = \source`, neither of the two runs here.
                let target = self.skip_spaces(i + 1);
                let mut next = self.skip_spaces(target + 1);
                if self.is_other(next, "=") {
                    next = self.skip_one_space(next + 1);
                }
                self.exclude(i, Some(next + 1))
            }
            "iffalse" | "iftrue" => self.known_conditional(i, name == "iftrue"),
            _ if CHOOSING_MACROS.contains(&name) => {
                // Each argument may run or not.
                let mut end = i + 1;
                loop {
                    let next = self.skip_spaces(end);
                    if !self.is(next, TokenKind::BeginGroup) {
                        break;
                    }
                    match self.group_end(next) {
                        Some(after) => end = after,
                        None => {
                            end = self.tokens.len();
                            break;
                        }
                    }
                }
                self.mark_uncertain(start, end);
                end
            }
            _ if name.starts_with("if") => {
                // This conditional cannot be decided here, so each branch may
                // or may not run.
                let end = self.conditional_end(i + 1).fi;
                self.mark_uncertain(start, end);
                i + 1
            }
            _ if LOOPS.contains(&name) => {
                // What follows the loop command may repeat, up to the end of
                // the group that holds it.
                let end = self.enclosing_group_end(i + 1);
                self.mark_uncertain(start, end);
                i + 1
            }
            _ => i + 1,
        }
    }

    /// Handles `\iftrue` or `\iffalse` at token `i`: the branch that does not
    /// run is excluded, and the other one is looked at as usual.
    fn known_conditional(&mut self, i: usize, is_true: bool) -> usize {
        let start = self.tokens[i].span.start;
        let parts = self.conditional_end(i + 1);
        if parts.uncertain {
            // A name inside that may or may not be a conditional makes the
            // end unclear.
            self.regions.uncertain.push(start..self.byte_at(parts.fi));
        }
        if is_true {
            if let Some(else_at) = parts.else_at {
                let else_start = self.tokens[else_at].span.start;
                self.regions
                    .excluded
                    .push(else_start..self.byte_at(parts.fi));
            }
            i + 1
        } else {
            let false_end = parts.else_at.map_or(parts.fi, |e| e + 1);
            self.regions.excluded.push(start..self.byte_at(false_end));
            false_end
        }
    }

    /// Finds the `\else` and the `\fi` of a conditional whose branches start
    /// at token `from`, counting the conditionals inside it as TeX does.
    fn conditional_end(&self, from: usize) -> ConditionalEnd {
        let mut depth = 0usize;
        let mut else_at = None;
        let mut uncertain = false;
        for i in from..self.tokens.len() {
            let Some(name) = self.name(i) else {
                continue;
            };
            match name {
                "fi" if depth == 0 => {
                    return ConditionalEnd {
                        else_at,
                        fi: i + 1,
                        uncertain,
                    };
                }
                "fi" => depth -= 1,
                "else" if depth == 0 && else_at.is_none() => else_at = Some(i),
                _ if CONDITIONALS.contains(&name) => depth += 1,
                _ if name.starts_with("if") && !CHOOSING_MACROS.contains(&name) => {
                    // This is probably a conditional from \newif, but a macro
                    // with such a name would change the count.
                    uncertain = true;
                    depth += 1;
                }
                _ => {}
            }
        }
        ConditionalEnd {
            else_at,
            fi: self.tokens.len(),
            uncertain: true,
        }
    }

    /// Returns the token after `\x<parameter text>{body}`, where token `from`
    /// is the first one after `\def`. TeX's parameter text runs up to the
    /// first `{`, whatever comes before it, such as `[`.
    fn primitive_definition_end(&self, from: usize) -> Option<usize> {
        let name = self.skip_spaces(from);
        if !self.is_control_sequence(name) {
            return None;
        }
        let body = (name + 1..self.tokens.len()).find(|&i| self.is(i, TokenKind::BeginGroup))?;
        self.group_end(body)
    }

    /// Returns the token after the name and the `groups` body groups of a
    /// definition like `\newcommand`, where token `from` is the first one
    /// after the command. Optional arguments may come between the groups.
    fn definition_end(&self, from: usize, groups: usize) -> Option<usize> {
        let mut next = from;
        if self.is_other(next, "*") {
            next += 1;
        }
        next = self.skip_spaces(next);
        next = if self.is(next, TokenKind::BeginGroup) {
            self.group_end(next)?
        } else if self.is_control_sequence(next) {
            next + 1
        } else {
            return None;
        };
        let mut remaining = groups;
        while remaining > 0 {
            next = self.skip_spaces(next);
            if self.is_other(next, "[") {
                next = self.optional_end(next)?;
            } else if self.is(next, TokenKind::BeginGroup) {
                next = self.group_end(next)?;
                remaining -= 1;
            } else {
                return None;
            }
        }
        Some(next)
    }

    /// Excludes the source from token `i` up to the token `end`, or to the end
    /// of the source if `end` is `None`, and returns the next token to look
    /// at.
    fn exclude(&mut self, i: usize, end: Option<usize>) -> usize {
        let end = end
            .unwrap_or(self.tokens.len())
            .clamp(i + 1, self.tokens.len());
        let start = self.tokens[i].span.start;
        self.regions.excluded.push(start..self.byte_at(end));
        end
    }

    /// Marks the source from byte `start` up to the token `end` as uncertain.
    fn mark_uncertain(&mut self, start: usize, end: usize) {
        let end_byte = self.byte_at(end);
        self.regions.uncertain.push(start..end_byte.max(start));
    }

    /// Returns the token after the `}` that matches the `{` at token `open`,
    /// or `None` if there is none.
    fn group_end(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for i in open..self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Returns the token after the `]` that ends the optional argument at
    /// token `open`. Brackets inside braces do not count.
    fn optional_end(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for i in open + 1..self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup => depth = depth.checked_sub(1)?,
                TokenKind::Other if depth == 0 && self.text(i) == "]" => return Some(i + 1),
                _ => {}
            }
        }
        None
    }

    /// Returns the token of the `}` that closes the group around token
    /// `from`, or the end of the source at the top level.
    fn enclosing_group_end(&self, from: usize) -> usize {
        let mut depth = 0usize;
        for i in from..self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup if depth == 0 => return i,
                TokenKind::EndGroup => depth -= 1,
                _ => {}
            }
        }
        self.tokens.len()
    }

    /// Returns the name of the control word at token `i`, without the
    /// backslash.
    fn name(&self, i: usize) -> Option<&'a str> {
        let token = self.tokens.get(i)?;
        (token.kind == TokenKind::ControlWord)
            .then(|| &self.src[token.span.start + 1..token.span.end])
    }

    /// Returns the byte where token `index` starts, or the end of the source
    /// if there is no such token.
    fn byte_at(&self, index: usize) -> usize {
        self.tokens
            .get(index)
            .map_or(self.src.len(), |t| t.span.start)
    }

    fn text(&self, i: usize) -> &'a str {
        &self.src[self.tokens[i].span.clone()]
    }

    fn is(&self, i: usize, kind: TokenKind) -> bool {
        self.tokens.get(i).is_some_and(|t| t.kind == kind)
    }

    fn is_other(&self, i: usize, text: &str) -> bool {
        self.is(i, TokenKind::Other) && self.text(i) == text
    }

    fn is_control_sequence(&self, i: usize) -> bool {
        self.is(i, TokenKind::ControlWord) || self.is(i, TokenKind::ControlSymbol)
    }

    /// Returns the first token at or after `from` that is not a space or a
    /// comment.
    fn skip_spaces(&self, mut from: usize) -> usize {
        while self.is(from, TokenKind::Space) || self.is(from, TokenKind::Comment) {
            from += 1;
        }
        from
    }

    /// Skips one space token at `from`, as TeX does after `=` in `\let`.
    fn skip_one_space(&self, from: usize) -> usize {
        if self.is(from, TokenKind::Space) {
            from + 1
        } else {
            from
        }
    }
}

/// This says where a conditional ends.
struct ConditionalEnd {
    /// This is the token of its `\else`, if it has one.
    else_at: Option<usize>,
    /// This is the token after its `\fi`, or the end of the source.
    fi: usize,
    /// This is true if a name inside may or may not be a conditional, or if
    /// the `\fi` is missing.
    uncertain: bool,
}
