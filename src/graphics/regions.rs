//! Finds the parts of a source that TeX does not run once where they
//! stand, by reading its tokens.
//!
//! This works on tokens and not on the parse tree, because the parser gives
//! an unknown command every group that follows it. In `\def\x{a}{b}`, the
//! tree puts both groups under `\x`, while TeX's definition ends after `{a}`
//! and runs `{b}`.

use std::collections::{HashMap, HashSet};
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

/// These are TeX's conditionals. Another name that starts with `if` is taken
/// for a conditional made with `\newif` if the source declares it that way,
/// or if a `\else` or `\fi` that could end it follows. Known macros with such
/// names are not conditionals.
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

/// These macros have names that start with `if`, but they are neither TeX
/// conditionals nor macros that choose between their arguments. `\iff` is
/// the arrow of amsmath.
const NOT_CONDITIONALS: &[&str] = &["iff"];

/// These macros choose between their arguments, like those of ifthen and
/// etoolbox, babel's `\iflanguage` and hyperref's `\ifpdfstringunicode`.
/// Their names start with `if`, but they are not TeX conditionals. The
/// number is how many arguments each one takes.
const CHOOSING_MACROS: &[(&str, usize)] = &[
    ("ifthenelse", 3),
    ("iflanguage", 3),
    ("ifpdfstringunicode", 2),
    ("ifmtarg", 3),
    ("ifdef", 3),
    ("ifundef", 3),
    ("ifcsdef", 3),
    ("ifcsundef", 3),
    ("ifdefmacro", 3),
    ("ifcsmacro", 3),
    ("ifdefparam", 3),
    ("ifcsparam", 3),
    ("ifdefprefix", 3),
    ("ifcsprefix", 3),
    ("ifdefprotected", 3),
    ("ifcsprotected", 3),
    ("ifdefltxprotect", 3),
    ("ifcsltxprotect", 3),
    ("ifdefempty", 3),
    ("ifcsempty", 3),
    ("ifdefvoid", 3),
    ("ifcsvoid", 3),
    ("ifdefequal", 4),
    ("ifcsequal", 4),
    ("ifdefstring", 4),
    ("ifcsstring", 4),
    ("ifdefstrequal", 4),
    ("ifcsstrequal", 4),
    ("ifdefcounter", 3),
    ("ifcscounter", 3),
    ("ifltxcounter", 3),
    ("ifdeflength", 3),
    ("ifcslength", 3),
    ("ifdefdimen", 3),
    ("ifcsdimen", 3),
    ("ifstrequal", 4),
    ("ifstrempty", 3),
    ("ifblank", 3),
    ("ifbool", 3),
    ("ifnotbool", 3),
    ("iftoggle", 3),
    ("ifnottoggle", 3),
    ("ifboolexpr", 3),
    ("ifboolexpe", 3),
    ("ifnumcomp", 5),
    ("ifnumequal", 4),
    ("ifnumgreater", 4),
    ("ifnumless", 4),
    ("ifnumodd", 3),
    ("ifdimcomp", 5),
    ("ifdimequal", 4),
    ("ifdimgreater", 4),
    ("ifdimless", 4),
    ("ifinlist", 4),
    ("ifinlistcs", 4),
    ("ifrmnum", 3),
    ("ifpatchable", 4),
];

/// These commands repeat what follows them.
const LOOPS: &[&str] = &[
    "foreach",
    "multido",
    "whiledo",
    "forloop",
    "loop",
    "@for",
    "@tfor",
    "forcsvlist",
    "docsvlist",
    "dolistloop",
    "dolistcsloop",
    "pgfplotsforeachungrouped",
    "pgfplotsinvokeforeach",
];

/// This is how many conditionals, one inside the other, are followed.
const MAX_DEPTH: usize = 200;

/// Finds the regions of `src`.
pub(super) fn regions(src: &str) -> Regions {
    let tokens = lex::tokenize(src);
    let mut scan = Scan {
        src,
        tokens: &tokens,
        declared: declared_conditionals(src, &tokens),
        classified: HashMap::new(),
        regions: Regions::default(),
        letter_at: false,
        groups: Vec::new(),
        depth: 0,
    };
    scan.run(0, false);
    scan.regions
}

/// This says where TeX stopped skipping a branch.
struct Skipped {
    /// This is the token where running starts again.
    resume: usize,
    /// This is the byte where the skipped source ends.
    end: usize,
    /// This is true if the skipped branch ended at an `\else`, so that the
    /// other branch runs.
    at_else: bool,
    /// This is true if the branch ended inside a verbatim token, whose rest
    /// TeX then reads as ordinary source.
    cut: bool,
    /// This is true if a name inside may or may not be a conditional, or if
    /// the branch does not end.
    uncertain: bool,
    /// This is true if a name inside was taken for a conditional without
    /// knowing that it is one.
    guessed: bool,
    /// This is true if a `\else` or `\fi` ended the branch, and false if the
    /// source ended first.
    ended: bool,
}

struct Scan<'a> {
    src: &'a str,
    tokens: &'a [Token],
    /// These are the names, such as `ifdraft`, that `\newif` or `\let`
    /// declares as conditionals in the source.
    declared: HashSet<&'a str>,
    /// This says for each name that starts with `if`, and that is neither
    /// one of TeX's conditionals nor declared, whether it was taken for a
    /// conditional.
    classified: HashMap<&'a str, bool>,
    regions: Regions,
    /// This is true after `\makeatletter`, when `@` is a letter in names.
    letter_at: bool,
    /// This holds `letter_at` as it was at each open `{`, because the end of
    /// the group undoes `\makeatletter`.
    groups: Vec<bool>,
    /// This counts the conditionals that are being run, one inside the other.
    depth: usize,
}

impl<'a> Scan<'a> {
    /// Goes through the tokens from `from` as TeX runs them. In a branch of
    /// a conditional (`in_branch`), it stops at the `\else` or `\fi` that
    /// ends the branch and returns that token. Otherwise it goes to the end.
    fn run(&mut self, from: usize, in_branch: bool) -> usize {
        if in_branch && self.depth >= MAX_DEPTH {
            // Conditionals this deep are not followed. Everything after them
            // may run any number of times.
            self.mark_uncertain(self.byte_at(from), self.src.len());
            return self.tokens.len();
        }
        self.depth += usize::from(in_branch);
        let end = self.run_tokens(from, in_branch);
        self.depth -= usize::from(in_branch);
        end
    }

    fn run_tokens(&mut self, from: usize, in_branch: bool) -> usize {
        let mut i = from;
        while i < self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::BeginGroup => self.groups.push(self.letter_at),
                TokenKind::EndGroup => {
                    if let Some(letter_at) = self.groups.pop() {
                        self.letter_at = letter_at;
                    }
                }
                _ => {}
            }
            let Some((name, after)) = self.control_sequence(i) else {
                i += 1;
                continue;
            };
            if in_branch && matches!(name, "else" | "fi" | "or") {
                return i;
            }
            i = self.command(i, name, after);
        }
        self.tokens.len()
    }

    /// Handles the command `name` at token `i`, whose name ends before token
    /// `after`, and returns the next token to look at.
    fn command(&mut self, i: usize, name: &'a str, after: usize) -> usize {
        let start = self.tokens[i].span.start;
        if PRIMITIVE_DEFINERS.contains(&name) {
            let end = self.primitive_definition_end(after);
            return self.exclude(i, end);
        }
        if let Some(&(_, groups)) = DEFINERS.iter().find(|(definer, _)| *definer == name) {
            let end = self.definition_end(after, groups);
            return self.exclude(i, end);
        }
        if let Some(&(_, count)) = CHOOSING_MACROS.iter().find(|(m, _)| *m == name) {
            // Each argument may run or not. What is inside them is still
            // looked at, for definitions and the like.
            let mut end = after;
            for _ in 0..count {
                match self.operand_end(end) {
                    Some(next) => end = next,
                    None => {
                        end = self.tokens.len();
                        break;
                    }
                }
            }
            self.mark_uncertain(start, self.byte_at(end));
            return after;
        }
        match name {
            "detokenize" => {
                let end = self.operand_end(after);
                self.exclude(i, end)
            }
            "let" => {
                // In `\let\target = \source`, neither of the two runs here.
                let Some(target) = self.operand_end(after) else {
                    return self.exclude(i, None);
                };
                let mut next = self.skip_spaces(target);
                if self.is_other(next, "=") {
                    next = self.skip_one_space(next + 1);
                }
                let end = self.single_operand_end(next);
                self.exclude(i, end)
            }
            "makeatletter" => {
                self.letter_at = true;
                after
            }
            "makeatother" => {
                self.letter_at = false;
                after
            }
            "newif" => {
                // `\newif\ifdraft` declares a name. It does not test it.
                let end = self.operand_end(after);
                self.exclude(i, end)
            }
            "iffalse" => {
                let skipped = self.skip(after);
                self.regions.excluded.push(start..skipped.end);
                self.after_skip(start, &skipped);
                if skipped.at_else {
                    let end = self.run(skipped.resume, true);
                    end + 1
                } else {
                    skipped.resume
                }
            }
            "iftrue" => {
                let end = self.run(after, true);
                if self.name(end) == Some("fi") || end >= self.tokens.len() {
                    return end + 1;
                }
                let else_start = self.tokens[end].span.start;
                let skipped = self.skip(end + 1);
                self.regions.excluded.push(else_start..skipped.end);
                self.after_skip(else_start, &skipped);
                skipped.resume
            }
            _ if self.is_conditional(name, after) => {
                // This conditional cannot be decided here, so each branch may
                // or may not run. Both are looked at as if they ran, after the
                // tokens that the conditional compares.
                let (branches, expands) = self.condition_end(name, after);
                if expands {
                    // What the operands expand to is not known, so where the
                    // branches end is not known either.
                    let end = self.enclosing_group_end(after);
                    self.mark_uncertain(start, self.byte_at(end));
                }
                let mut end = self.run(branches, true);
                while matches!(self.name(end), Some("else" | "or")) {
                    end = self.run(end + 1, true);
                }
                let end_byte = self.tokens.get(end).map_or(self.src.len(), |t| t.span.end);
                self.mark_uncertain(start, end_byte);
                end + 1
            }
            _ if LOOPS.contains(&name) => {
                // The body of the loop may run any number of times. Where the
                // syntax of the loop is not recognised, everything up to the
                // end of the group that holds it may repeat.
                let end = self
                    .loop_end(name, after)
                    .unwrap_or_else(|| self.enclosing_group_end(after));
                self.mark_uncertain(start, self.byte_at(end));
                if name == "loop" {
                    // The conditional in `\loop ... \if... \repeat` has no
                    // `\fi`, because `\repeat` takes its place. So the body
                    // is not looked at, and its conditional is not followed.
                    return end;
                }
                after
            }
            _ => after,
        }
    }

    /// Returns true if `name`, whose token ends before token `after`, is
    /// taken for a conditional. A name that starts with `if` and is neither
    /// one of TeX's conditionals nor declared with `\newif` in the source
    /// counts only if a `\else` or `\fi` follows that could end it. Otherwise,
    /// like the `\iff` of amsmath, it would leave the rest of the source
    /// uncertain.
    fn is_conditional(&mut self, name: &'a str, after: usize) -> bool {
        if CONDITIONALS.contains(&name) || self.declared.contains(name) {
            return true;
        }
        if !name.starts_with("if") || NOT_CONDITIONALS.contains(&name) {
            return false;
        }
        // A name means the same everywhere, so it is looked up once. The
        // lookahead assumes that the name is not a conditional, and finds
        // out whether a `\else` or `\fi` still follows that could end it.
        // A lookahead that had to guess whether another name inside is a
        // conditional proves nothing, so the name counts as one then.
        if let Some(&known) = self.classified.get(name) {
            return known;
        }
        let skipped = self.skip_assuming(after, Some(name));
        let conditional = skipped.ended || skipped.guessed;
        self.classified.insert(name, conditional);
        conditional
    }

    /// Returns the token after the body of the loop `name`, whose name ends
    /// before token `after`, or `None` if its syntax is not recognised.
    fn loop_end(&self, name: &str, after: usize) -> Option<usize> {
        let operands =
            |count: usize, from: usize| (0..count).try_fold(from, |next, _| self.operand_end(next));
        match name {
            // `\foreach \x [options] in {list} body`, where the body is a
            // group, another loop or a statement that ends with `;`.
            "foreach" | "pgfplotsforeachungrouped" => {
                let limit = self.enclosing_group_end(after);
                let keyword = self.find_outside_groups(after, limit, true, |i| {
                    self.is(i, TokenKind::Word) && self.text(i) == "in"
                })?;
                let list = self.operand_end(keyword + 1)?;
                self.statement_end(list, limit)
            }
            "multido" => operands(3, after),
            "whiledo" | "pgfplotsinvokeforeach" | "forcsvlist" => operands(2, after),
            "docsvlist" | "dolistloop" | "dolistcsloop" => operands(1, after),
            "forloop" => {
                let mut next = self.skip_spaces(after);
                if self.is_other(next, "[") {
                    next = self.optional_end(next)?;
                }
                operands(4, next)
            }
            // `\loop ... \repeat`
            "loop" => self
                .find_outside_groups(after, self.tokens.len(), false, |i| {
                    self.name(i) == Some("repeat")
                })
                .map(|i| i + 1),
            // `\@for \x := list \do {body}`
            "@for" | "@tfor" => {
                let limit = self.enclosing_group_end(after);
                let keyword =
                    self.find_outside_groups(after, limit, false, |i| self.name(i) == Some("do"))?;
                self.operand_end(keyword + 1)
            }
            _ => None,
        }
    }

    /// Returns the first token from `from` up to `limit` for which `wanted`
    /// is true, outside groups and, if `skip_options` is true, outside
    /// optional arguments in brackets. TeX finds the delimiter of a macro
    /// argument the same way, at the outer level of braces.
    fn find_outside_groups(
        &self,
        from: usize,
        limit: usize,
        skip_options: bool,
        wanted: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut i = from;
        while i < limit {
            if self.is(i, TokenKind::BeginGroup) {
                i = self.group_end(i)?;
            } else if skip_options && self.is_other(i, "[") {
                i = self.optional_end(i)?;
            } else if wanted(i) {
                return Some(i);
            } else {
                i += 1;
            }
        }
        None
    }

    /// Returns the token after the body of a `\foreach` that starts at token
    /// `from`. The body ends before token `limit` at the latest.
    fn statement_end(&self, from: usize, limit: usize) -> Option<usize> {
        let next = self.skip_spaces(from);
        if self.is(next, TokenKind::BeginGroup) {
            return self.group_end(next);
        }
        // PGF treats only another `\foreach` as a body of its own. Any other
        // body runs up to the `;`.
        if let Some(("foreach", after)) = self.control_sequence(next) {
            return self.loop_end("foreach", after);
        }
        let mut depth = 0usize;
        for i in next..limit {
            match self.tokens[i].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup => depth = depth.saturating_sub(1),
                TokenKind::Other if depth == 0 && self.text(i) == ";" => return Some(i + 1),
                _ => {}
            }
        }
        None
    }

    /// Marks the source that is uncertain after a skipped branch. `start` is
    /// where the skipped source starts.
    fn after_skip(&mut self, start: usize, skipped: &Skipped) {
        if skipped.uncertain {
            self.mark_uncertain(start, skipped.end);
        }
        if skipped.cut {
            // The rest of the verbatim token is source that TeX reads, which
            // the lexer did not split into commands. Where its effects end is
            // not known.
            self.mark_uncertain(skipped.end, self.src.len());
        }
    }

    /// Returns the token after the operands of the conditional `name`, and
    /// whether the operands may expand to something else. Token `after` is the
    /// first one after the conditional. `\ifx`, `\if` and `\ifcat` compare two
    /// TeX tokens, and each letter of a word is one token. `\ifdefined` looks
    /// at one token, and `\ifcsname` reads up to `\endcsname`. Numbers and
    /// dimensions do not contain `\else` or `\fi`.
    fn condition_end(&self, name: &str, after: usize) -> (usize, bool) {
        let operands = match name {
            "ifx" | "if" | "ifcat" => 2,
            "ifdefined" => 1,
            "ifcsname" => {
                let end = (after..self.tokens.len())
                    .find(|&i| self.name(i) == Some("endcsname"))
                    .map_or(self.tokens.len(), |i| i + 1);
                return (end, false);
            }
            _ => 0,
        };
        // \if and \ifcat expand macros in their operands. \ifx does not.
        let expanding = name != "ifx" && name != "ifdefined";
        let mut expands = false;
        let mut remaining: usize = operands;
        let mut next = after;
        while remaining > 0 {
            let at = self.skip_spaces(next);
            if self.is(at, TokenKind::Word) {
                remaining = remaining.saturating_sub(self.text(at).chars().count());
                next = at + 1;
                continue;
            }
            expands |= expanding && self.control_sequence(at).is_some();
            match self.single_operand_end(at) {
                Some(end) => next = end,
                None => return (self.tokens.len(), expands),
            }
            remaining -= 1;
        }
        (next, expands)
    }

    /// Skips a branch that does not run, from token `from`, as TeX does: it
    /// only counts conditionals, so definitions and braces do not matter.
    /// TeX also does not treat `\verb` specially while it skips, so the
    /// names inside verbatim tokens count too.
    fn skip(&self, from: usize) -> Skipped {
        self.skip_assuming(from, None)
    }

    /// Skips like [`Scan::skip`], but takes `ordinary`, if given, for a name
    /// that is not a conditional. This tests whether a name could be a
    /// conditional: if it is not one, its other uses do not count either.
    fn skip_assuming(&self, from: usize, ordinary: Option<&str>) -> Skipped {
        let mut depth = 0usize;
        let mut uncertain = false;
        for i in from..self.tokens.len() {
            let token = &self.tokens[i];
            let names: Vec<(&str, usize)> = match token.kind {
                // The name is joined as TeX reads it, so `\fi@x` after
                // `\makeatletter` is not a `\fi`.
                TokenKind::ControlWord => match self.control_sequence(i) {
                    Some((name, after)) => vec![(name, self.tokens[after - 1].span.end)],
                    None => continue,
                },
                TokenKind::Verbatim => control_words(self.src, token.span.clone()),
                _ => continue,
            };
            for (name, end) in names {
                match name {
                    "fi" | "else" if depth == 0 => {
                        return Skipped {
                            resume: i + 1,
                            end,
                            at_else: name == "else",
                            // The rest of the token matters only if TeX would
                            // read commands or groups in it.
                            cut: self.src[end..token.span.end].contains(['\\', '{', '}', '%']),
                            uncertain,
                            guessed: uncertain,
                            ended: true,
                        };
                    }
                    "fi" => depth -= 1,
                    _ if Some(name) == ordinary => {}
                    _ if CONDITIONALS.contains(&name) || self.declared.contains(name) => {
                        depth += 1;
                    }
                    _ if self.classified.contains_key(name) => {
                        depth += usize::from(self.classified[name]);
                    }
                    _ if name.starts_with("if")
                        && !NOT_CONDITIONALS.contains(&name)
                        && !CHOOSING_MACROS.iter().any(|(m, _)| *m == name) =>
                    {
                        // This is probably a conditional from \newif, but a
                        // macro with such a name would change the count.
                        uncertain = true;
                        depth += 1;
                    }
                    _ => {}
                }
            }
        }
        Skipped {
            resume: self.tokens.len(),
            end: self.src.len(),
            at_else: false,
            cut: false,
            uncertain: true,
            guessed: uncertain,
            ended: false,
        }
    }

    /// Returns the token after `\x<parameter text>{body}`, where token `from`
    /// is the first one after `\def`. The name is one TeX token, such as
    /// `\x`, `\,` or the active character `~`. TeX's parameter text runs up
    /// to the first `{`, whatever comes before it, such as `[`.
    fn primitive_definition_end(&self, from: usize) -> Option<usize> {
        let name = self.skip_spaces(from);
        let after = self.single_operand_end(name)?;
        let body = (after..self.tokens.len()).find(|&i| self.is(i, TokenKind::BeginGroup))?;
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
        next = self.operand_end(next)?;
        let mut remaining = groups;
        while remaining > 0 {
            next = self.skip_spaces(next);
            if self.is_other(next, "[") {
                next = self.optional_end(next)?;
            } else if self.is(next, TokenKind::Word) {
                // Each letter of a word is an argument of its own, as in
                // `\newenvironment{x}ab`.
                remaining = remaining.saturating_sub(self.text(next).chars().count());
                next += 1;
            } else {
                // An argument is a group or, as in `\newcommand\x@`, one
                // token.
                next = self.operand_end(next)?;
                remaining -= 1;
            }
        }
        Some(next)
    }

    /// Returns the token that follows the argument at token `from`, after
    /// skipping spaces. The argument is a group, a control sequence or one
    /// token.
    fn operand_end(&self, from: usize) -> Option<usize> {
        let next = self.skip_spaces(from);
        if self.is(next, TokenKind::BeginGroup) {
            self.group_end(next)
        } else {
            self.single_operand_end(next)
        }
    }

    /// Returns the token after the single TeX token at token `at`: a control
    /// sequence, including `\csname...\endcsname`, or one character.
    fn single_operand_end(&self, at: usize) -> Option<usize> {
        if at >= self.tokens.len() {
            return None;
        }
        match self.control_sequence(at) {
            Some(("csname", after)) => (after..self.tokens.len())
                .find(|&i| self.name(i) == Some("endcsname"))
                .map(|i| i + 1),
            Some((_, after)) => Some(after),
            None => Some(at + 1),
        }
    }

    /// Returns the name of the control sequence at token `i`, without the
    /// backslash, and the token after it. After `\makeatletter`, a name can go
    /// on with `@` and letters, as in `\saved@x` or `\@for`, which the lexer
    /// splits.
    fn control_sequence(&self, i: usize) -> Option<(&'a str, usize)> {
        let token = self.tokens.get(i)?;
        let text = &self.src[token.span.clone()];
        let mut seen_at = match token.kind {
            TokenKind::ControlWord => false,
            TokenKind::ControlSymbol if text == "\\@" && self.letter_at => true,
            TokenKind::ControlSymbol => return None,
            _ => return None,
        };
        let mut end = i + 1;
        let mut end_byte = token.span.end;
        while let Some(next) = self.tokens.get(end) {
            let piece = &self.src[next.span.clone()];
            let joins = self.letter_at
                && next.span.start == end_byte
                && ((next.kind == TokenKind::Other && piece == "@")
                    || (seen_at
                        && next.kind == TokenKind::Word
                        && piece.bytes().all(|b| b.is_ascii_alphabetic())));
            if !joins {
                break;
            }
            seen_at |= piece == "@";
            end_byte = next.span.end;
            end += 1;
        }
        Some((&self.src[token.span.start + 1..end_byte], end))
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

    /// Marks the source from byte `start` to byte `end` as uncertain.
    fn mark_uncertain(&mut self, start: usize, end: usize) {
        self.regions.uncertain.push(start..end.max(start));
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

/// Returns the names, such as `ifdraft` or `if@draft`, that `\newif` declares
/// in `src`, and the names that start with `if` and that `\let` defines, as in
/// `\let\ifcustom\iffalse`. A name may contain `@`, which the lexer splits off, so it is read
/// from the source up to the first byte that is neither a letter nor `@`.
fn declared_conditionals<'a>(src: &'a str, tokens: &[Token]) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    for (i, token) in tokens.iter().enumerate() {
        let command = &src[token.span.clone()];
        if token.kind != TokenKind::ControlWord || !matches!(command, "\\newif" | "\\let") {
            continue;
        }
        let Some(next) = tokens[i + 1..]
            .iter()
            .find(|t| !matches!(t.kind, TokenKind::Space | TokenKind::Comment))
        else {
            continue;
        };
        if next.kind != TokenKind::ControlWord {
            continue;
        }
        let start = next.span.start + 1;
        let len = src[start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphabetic() || *b == b'@')
            .count();
        let name = &src[start..start + len];
        if command == "\\newif" || name.starts_with("if") {
            names.insert(name);
        }
    }
    names
}

/// Returns the control words in `src[span]`, each with the byte where it
/// ends, as TeX reads them while it skips: a `%` starts a comment up to the
/// end of the line.
fn control_words(src: &str, span: std::ops::Range<usize>) -> Vec<(&str, usize)> {
    let bytes = src.as_bytes();
    let mut words = Vec::new();
    let mut i = span.start;
    while i < span.end {
        if bytes[i] == b'%' {
            while i < span.end && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'\\' {
            let start = i + 1;
            let mut end = start;
            while end < span.end && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            if end > start {
                words.push((&src[start..end], end));
                i = end;
                continue;
            }
            // A control symbol such as `\\` or `\{` takes the next byte too.
            i += 2;
            continue;
        }
        i += 1;
    }
    words
}
