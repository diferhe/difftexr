//! Finds the parts of a source that TeX does not run once where they
//! stand, by reading its tokens.
//!
//! This works on tokens and not on the parse tree, because the parser gives
//! an unknown command every group that follows it. In `\def\x{a}{b}`, the
//! tree puts both groups under `\x`, while TeX's definition ends after `{a}`
//! and runs `{b}`.

use std::cell::RefCell;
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
        covers(&self.excluded, at)
    }

    /// Returns true if TeX may run the source at byte `at` any number of
    /// times.
    pub(super) fn is_uncertain(&self, at: usize) -> bool {
        covers(&self.uncertain, at)
    }
}

/// Sorts `ranges` and joins those that overlap or touch, so that
/// [`covers`] can search them.
fn merged(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| !r.is_empty());
    ranges.sort_by_key(|r| r.start);
    let mut result: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match result.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => result.push(range),
        }
    }
    result
}

/// Returns true if one of `ranges`, which are sorted and do not overlap,
/// contains byte `at`.
fn covers(ranges: &[Range<usize>], at: usize) -> bool {
    let index = ranges.partition_point(|r| r.start <= at);
    index > 0 && ranges[index - 1].contains(&at)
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

/// This is how many tokens and groups the search for the keyword of a loop,
/// such as the `in` of `\foreach`, looks at.
const MAX_HEADER: usize = 64;

/// Finds the regions of `src`.
pub(super) fn regions(src: &str) -> Regions {
    let tokens = lex::tokenize(src);
    let mut scan = Scan {
        src,
        tokens: &tokens,
        declared: declared_conditionals(src, &tokens),
        last_end: last_end(src, &tokens),
        levels: levels(src, &tokens),
        foreach_ends: RefCell::default(),
        regions: Regions::default(),
        letter_at: false,
        groups: Vec::new(),
        depth: 0,
    };
    scan.run(0, false);
    // There can be as many regions as commands, so they are sorted once for
    // a search that does not look at each of them.
    Regions {
        excluded: merged(scan.regions.excluded),
        uncertain: merged(scan.regions.uncertain),
    }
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
}

struct Scan<'a> {
    src: &'a str,
    tokens: &'a [Token],
    /// These are the names, such as `ifdraft`, that `\newif` or `\let`
    /// declares as conditionals in the source.
    declared: HashSet<&'a str>,
    /// This is the byte where the last `\else`, `\or` or `\fi` of the source
    /// starts, if there is one.
    last_end: Option<usize>,
    levels: Levels,
    /// This holds the end of each `\foreach` whose end was found, by the
    /// token after its name. The loops of a chain all end with the body of
    /// the last one, so the chain is read once.
    foreach_ends: RefCell<HashMap<usize, Option<usize>>>,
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
    /// taken for a conditional. Another name that starts with `if` than TeX's
    /// conditionals and those declared in the source may be one, from
    /// `\newif` in a package or from a macro. It counts as one, unless no
    /// `\else`, `\or` or `\fi` follows that could end it. Known macros such as
    /// the `\iff` of amsmath are not conditionals.
    fn is_conditional(&self, name: &str, after: usize) -> bool {
        if CONDITIONALS.contains(&name) || self.declared.contains(name) {
            return true;
        }
        name.starts_with("if")
            && !NOT_CONDITIONALS.contains(&name)
            && self.ends_after(self.byte_at(after))
    }

    /// Returns true if a `\else`, `\or` or `\fi` starts at byte `at` or
    /// later.
    fn ends_after(&self, at: usize) -> bool {
        self.last_end.is_some_and(|end| end >= at)
    }

    /// Returns the token after the body of the loop `name`, whose name ends
    /// before token `after`, or `None` if its syntax is not recognised.
    fn loop_end(&self, name: &str, after: usize) -> Option<usize> {
        let operands =
            |count: usize, from: usize| (0..count).try_fold(from, |next, _| self.operand_end(next));
        match name {
            // `\foreach \x [options] in {list} body`, where the body is a
            // group, another loop or a statement that ends with `;`.
            "foreach" | "pgfplotsforeachungrouped" => self.foreach_end(after),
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
                .levels
                .next_repeat
                .get(after)
                .copied()
                .flatten()
                .map(|i| i + 1),
            // `\@for \x := list \do {body}`
            "@for" | "@tfor" => {
                let keyword =
                    self.find_outside_groups(after, false, |i| self.name(i) == Some("do"))?;
                self.operand_end(keyword + 1)
            }
            _ => None,
        }
    }

    /// Returns the first token from `from` for which `wanted` is true,
    /// outside groups and, if `skip_options` is true, outside optional
    /// arguments in brackets. TeX finds the delimiter of a macro argument the
    /// same way, at the outer level of braces. The search stops at the end of
    /// the group around `from`, and after [`MAX_HEADER`] steps, since it looks
    /// for a keyword near the start of a loop.
    fn find_outside_groups(
        &self,
        from: usize,
        skip_options: bool,
        wanted: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut i = from;
        for _ in 0..MAX_HEADER {
            if i >= self.tokens.len() {
                break;
            }
            if self.is(i, TokenKind::EndGroup) {
                return None;
            } else if self.is(i, TokenKind::BeginGroup) {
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

    /// Returns the token after the body of a `\foreach` whose name ends
    /// before token `after`: `\foreach \x [options] in {list} body`. The body
    /// is a group, a statement that ends with `;`, or another `\foreach`, the
    /// only loop that PGF treats as a body of its own. A chain of these is
    /// followed one after the other.
    fn foreach_end(&self, after: usize) -> Option<usize> {
        let mut chain = Vec::new();
        let mut next = after;
        let end = loop {
            if let Some(&known) = self.foreach_ends.borrow().get(&next) {
                break known;
            }
            chain.push(next);
            let Some(body) = self
                .find_outside_groups(next, true, |i| {
                    self.is(i, TokenKind::Word) && self.text(i) == "in"
                })
                .and_then(|keyword| self.operand_end(keyword + 1))
                .map(|list| self.skip_spaces(list))
            else {
                break None;
            };
            if self.is(body, TokenKind::BeginGroup) {
                break self.group_end(body);
            }
            match self.control_sequence(body) {
                Some(("foreach", inner)) => next = inner,
                _ => {
                    break self
                        .levels
                        .next_semicolon
                        .get(body)
                        .copied()
                        .flatten()
                        .map(|i| i + 1);
                }
            }
        };
        let mut ends = self.foreach_ends.borrow_mut();
        for start in chain {
            ends.insert(start, end);
        }
        end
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
                let end = self.endcsname_after(after).unwrap_or(self.tokens.len());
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
                        };
                    }
                    "fi" => depth -= 1,
                    _ if CONDITIONALS.contains(&name) || self.declared.contains(name) => {
                        depth += 1;
                    }
                    _ if name.starts_with("if")
                        && !NOT_CONDITIONALS.contains(&name)
                        && !CHOOSING_MACROS.iter().any(|(m, _)| *m == name)
                        && self.ends_after(end) =>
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
            Some(("csname", after)) => self.endcsname_after(after),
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
        self.levels
            .close
            .get(open)
            .copied()
            .flatten()
            .map(|close| close + 1)
    }

    /// Returns the token after the `]` that ends the optional argument at
    /// token `open`. Brackets inside braces do not count.
    fn optional_end(&self, open: usize) -> Option<usize> {
        self.levels
            .next_bracket
            .get(open + 1)
            .copied()
            .flatten()
            .map(|close| close + 1)
    }

    /// Returns the token after the first `\endcsname` at or after token
    /// `from`.
    fn endcsname_after(&self, from: usize) -> Option<usize> {
        self.levels
            .next_endcsname
            .get(from)
            .copied()
            .flatten()
            .map(|i| i + 1)
    }

    /// Returns the token of the `}` that closes the group around token
    /// `from`, or the end of the source at the top level.
    fn enclosing_group_end(&self, from: usize) -> usize {
        self.levels
            .group_end
            .get(from)
            .copied()
            .unwrap_or(self.tokens.len())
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

/// This says, for each token, where groups and some delimiters end, found
/// once for the whole source.
struct Levels {
    /// This is the token of the `}` that matches each `{`.
    close: Vec<Option<usize>>,
    /// This is the token of the `}` that closes the group around each token,
    /// or the number of tokens at the top level.
    group_end: Vec<usize>,
    /// This is the next `;` in the same group, outside groups inside it.
    next_semicolon: Vec<Option<usize>>,
    /// This is the next `\repeat` in the same group, outside groups inside it.
    next_repeat: Vec<Option<usize>>,
    /// This is the next `]` in the same group, outside groups inside it.
    next_bracket: Vec<Option<usize>>,
    /// This is the next `\endcsname`, wherever it is.
    next_endcsname: Vec<Option<usize>>,
}

/// Finds the [`Levels`] of `tokens` in one pass. Each group keeps the tokens
/// whose answers it does not know yet, and gives them their answer when it
/// meets a `;`, a `\repeat` or its own end.
fn levels(src: &str, tokens: &[Token]) -> Levels {
    #[derive(Default)]
    struct Level {
        open: Option<usize>,
        inside: Vec<usize>,
        before_semicolon: Vec<usize>,
        before_repeat: Vec<usize>,
        before_bracket: Vec<usize>,
    }
    let n = tokens.len();
    let mut levels = Levels {
        close: vec![None; n],
        group_end: vec![n; n],
        next_semicolon: vec![None; n],
        next_repeat: vec![None; n],
        next_bracket: vec![None; n],
        next_endcsname: vec![None; n],
    };
    let mut stack = vec![Level::default()];
    for (i, token) in tokens.iter().enumerate() {
        let text = &src[token.span.clone()];
        let top = stack.last_mut().expect("the top level stays");
        top.inside.push(i);
        top.before_semicolon.push(i);
        top.before_repeat.push(i);
        top.before_bracket.push(i);
        match token.kind {
            TokenKind::BeginGroup => stack.push(Level {
                open: Some(i),
                ..Level::default()
            }),
            TokenKind::EndGroup => {
                // A `}` without its `{` ends the top level for the tokens
                // before it, as it ends the search there.
                let level = if stack.len() > 1 {
                    stack.pop().expect("checked above")
                } else {
                    std::mem::take(&mut stack[0])
                };
                if let Some(open) = level.open {
                    levels.close[open] = Some(i);
                }
                for t in level.inside {
                    levels.group_end[t] = i;
                }
                levels.group_end[i] = i;
            }
            TokenKind::Other if text == ";" => {
                for t in top.before_semicolon.drain(..) {
                    levels.next_semicolon[t] = Some(i);
                }
            }
            TokenKind::Other if text == "]" => {
                for t in top.before_bracket.drain(..) {
                    levels.next_bracket[t] = Some(i);
                }
            }
            TokenKind::ControlWord if text == "\\repeat" => {
                for t in top.before_repeat.drain(..) {
                    levels.next_repeat[t] = Some(i);
                }
            }
            _ => {}
        }
    }
    let mut next = None;
    for (i, token) in tokens.iter().enumerate().rev() {
        if token.kind == TokenKind::ControlWord && &src[token.span.clone()] == "\\endcsname" {
            next = Some(i);
        }
        levels.next_endcsname[i] = next;
    }
    levels
}

/// Returns the byte where the last `\else`, `\or` or `\fi` of `src` starts,
/// also inside verbatim tokens, which TeX reads while it skips.
fn last_end(src: &str, tokens: &[Token]) -> Option<usize> {
    let is_end = |name: &str| matches!(name, "else" | "or" | "fi");
    tokens.iter().rev().find_map(|token| match token.kind {
        TokenKind::ControlWord => {
            is_end(&src[token.span.start + 1..token.span.end]).then_some(token.span.start)
        }
        TokenKind::Verbatim => control_words(src, token.span.clone())
            .into_iter()
            .rev()
            .find(|(name, _)| is_end(name))
            .map(|(name, end)| end - name.len() - 1),
        _ => None,
    })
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
