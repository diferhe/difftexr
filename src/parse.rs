//! Builds a tree of nodes from the tokens of a LaTeX document.
//!
//! The tree keeps commands together with their arguments and environments
//! together with their bodies. Each node records the byte range of the source
//! that it covers. The nodes of a sequence sit side by side with no gaps, so
//! the source of any run of sibling nodes is one contiguous slice.

use std::ops::Range;

use crate::commands;
use crate::lex::{self, Token, TokenKind};

/// A piece of the document and the source range that it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    pub span: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Word,
    /// A single punctuation or other character.
    Other,
    Space,
    ParBreak,
    Comment,
    AlignTab,
    /// A control symbol such as `\%` or `\,`.
    Symbol,
    /// Source that TeX reads verbatim, such as `\verb|x|`.
    Verbatim,
    /// `$...$` or `\(...\)`.
    InlineMath(Delimited),
    Command(Command),
    /// `{...}`
    Group(Delimited),
    /// `\[...\]` or `$$...$$`.
    DisplayMath(Delimited),
    Env(Env),
    /// A closing token without a matching opening token, such as a lone `}`.
    Stray,
}

/// A body between an opening and a closing delimiter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delimited {
    pub open: Range<usize>,
    pub body: Vec<Node>,
    /// `None` if the source ends before the closing delimiter.
    pub close: Option<Range<usize>>,
}

/// A command with the arguments that the parser attached to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The name without the backslash, for example `section` or `\` for `\\`.
    pub name: String,
    /// The backslash, the name and an optional `*`.
    pub head: Range<usize>,
    pub args: Vec<Arg>,
}

impl Command {
    pub fn is_starred(&self, src: &str) -> bool {
        src[self.head.clone()].ends_with('*')
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// `[...]`
    Optional,
    /// `{...}`
    Required,
    /// `{...}` that TeX reads verbatim. Its [`Arg::body`] is empty.
    Verbatim,
}

/// One argument of a command or environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arg {
    /// The position of this argument in the command's signature. Optional
    /// arguments that are left out still take up a position.
    pub slot: usize,
    pub kind: ArgKind,
    /// The argument including its delimiters.
    pub span: Range<usize>,
    /// The argument without its delimiters.
    pub inner: Range<usize>,
    pub body: Vec<Node>,
}

impl Arg {
    /// Returns true if the closing delimiter of the argument is present.
    pub fn is_closed(&self) -> bool {
        self.inner.end < self.span.end
    }
}

/// An environment from `\begin{name}` to `\end{name}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pub name: String,
    /// `\begin{name}` together with the arguments after it.
    pub begin: Range<usize>,
    pub args: Vec<Arg>,
    pub body: Vec<Node>,
    /// `\end{name}`, or `None` if the source ends first.
    pub end: Option<Range<usize>>,
}

impl Node {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.span.clone()]
    }

    pub fn as_command(&self) -> Option<&Command> {
        match &self.kind {
            NodeKind::Command(command) => Some(command),
            _ => None,
        }
    }

    pub fn is_command(&self, name: &str) -> bool {
        self.as_command().is_some_and(|c| c.name == name)
    }
}

/// Returns the source covered by a run of sibling nodes.
pub fn text_of<'a>(src: &'a str, nodes: &[Node]) -> &'a str {
    match (nodes.first(), nodes.last()) {
        (Some(first), Some(last)) => &src[first.span.start..last.span.end],
        _ => "",
    }
}

/// Parses a whole document into its top-level nodes.
pub fn parse(src: &str) -> Vec<Node> {
    let tokens = lex::tokenize(src);
    let mut parser = Parser {
        src,
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    parser.sequence(&Until::Eof)
}

/// Finds the top-level `document` environment. Returns its index in `nodes`,
/// its node, and the environment itself.
pub fn find_document(nodes: &[Node]) -> Option<(usize, &Node, &Env)> {
    nodes
        .iter()
        .enumerate()
        .find_map(|(index, node)| match &node.kind {
            NodeKind::Env(env) if env.name == "document" => Some((index, node, env)),
            _ => None,
        })
}

/// What ends the sequence that is being parsed.
enum Until<'n> {
    Eof,
    /// `}`
    Group,
    /// `]`
    Bracket,
    /// `$`
    Dollar,
    /// `$$`
    DoubleDollar,
    /// `\)`
    ParenMath,
    /// `\]`
    BracketMath,
    /// `\end{name}`
    End(&'n str),
}

/// Groups, arguments and environments nested deeper than this are not
/// parsed further. Each deeper group becomes one opaque node, so that
/// unusual input cannot exhaust the stack.
const MAX_NESTING: usize = 200;

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
    /// How many groups, arguments and environments enclose the current
    /// position.
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn token_text(&self, index: usize) -> &str {
        &self.src[self.tokens[index].span.clone()]
    }

    fn is(&self, index: usize, kind: TokenKind, text: &str) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|t| t.kind == kind && &self.src[t.span.clone()] == text)
    }

    /// The end of the last consumed token.
    fn consumed_end(&self) -> usize {
        self.tokens[self.pos - 1].span.end
    }

    fn sequence(&mut self, until: &Until) -> Vec<Node> {
        self.depth += 1;
        let mut nodes = Vec::new();
        while self.peek().is_some() && !self.at_terminator(until) {
            nodes.push(self.node());
        }
        self.depth -= 1;
        nodes
    }

    fn at_terminator(&self, until: &Until) -> bool {
        let token = &self.tokens[self.pos];
        let par_break = token.kind == TokenKind::ParBreak;
        match until {
            Until::Eof => false,
            Until::Group => token.kind == TokenKind::EndGroup,
            Until::Bracket => self.is(self.pos, TokenKind::Other, "]"),
            Until::Dollar => token.kind == TokenKind::MathShift || par_break,
            Until::DoubleDollar => token.kind == TokenKind::DisplayMathShift || par_break,
            Until::ParenMath => self.is(self.pos, TokenKind::ControlSymbol, "\\)") || par_break,
            Until::BracketMath => self.is(self.pos, TokenKind::ControlSymbol, "\\]") || par_break,
            Until::End(name) => self
                .environment_name_after(self.pos, "\\end")
                .is_some_and(|(found, _)| found == *name),
        }
    }

    fn node(&mut self) -> Node {
        let start = self.tokens[self.pos].span.start;
        let kind = self.tokens[self.pos].kind;
        if self.depth >= MAX_NESTING {
            self.skip_token_or_group();
            return Node {
                kind: NodeKind::Verbatim,
                span: start..self.consumed_end(),
            };
        }
        let simple = match kind {
            TokenKind::Word => Some(NodeKind::Word),
            TokenKind::Other => Some(NodeKind::Other),
            TokenKind::Space => Some(NodeKind::Space),
            TokenKind::ParBreak => Some(NodeKind::ParBreak),
            TokenKind::Comment => Some(NodeKind::Comment),
            TokenKind::AlignTab => Some(NodeKind::AlignTab),
            TokenKind::Verbatim => Some(NodeKind::Verbatim),
            TokenKind::EndGroup => Some(NodeKind::Stray),
            _ => None,
        };
        if let Some(kind) = simple {
            self.pos += 1;
            return Node {
                kind,
                span: start..self.consumed_end(),
            };
        }

        let kind = match kind {
            TokenKind::BeginGroup => NodeKind::Group(self.delimited(&Until::Group)),
            TokenKind::MathShift => NodeKind::InlineMath(self.delimited(&Until::Dollar)),
            TokenKind::DisplayMathShift => {
                NodeKind::DisplayMath(self.delimited(&Until::DoubleDollar))
            }
            TokenKind::ControlSymbol => match self.token_text(self.pos) {
                "\\(" => NodeKind::InlineMath(self.delimited(&Until::ParenMath)),
                "\\[" => NodeKind::DisplayMath(self.delimited(&Until::BracketMath)),
                "\\)" | "\\]" => {
                    self.pos += 1;
                    NodeKind::Stray
                }
                "\\\\" => NodeKind::Command(self.command("\\".to_owned())),
                _ => {
                    self.pos += 1;
                    NodeKind::Symbol
                }
            },
            TokenKind::ControlWord => {
                let name = self.token_text(self.pos)[1..].to_owned();
                match name.as_str() {
                    "begin" => self.environment(),
                    "end" => {
                        self.pos += 1;
                        if let Some((_, next)) = self.environment_name_after(self.pos - 1, "\\end")
                        {
                            self.pos = next;
                        }
                        NodeKind::Stray
                    }
                    _ => NodeKind::Command(self.command(name)),
                }
            }
            _ => unreachable!("simple token kinds are handled above"),
        };
        Node {
            kind,
            span: start..self.consumed_end(),
        }
    }

    /// Parses an opening token, the body and the closing token.
    fn delimited(&mut self, until: &Until) -> Delimited {
        let open = self.tokens[self.pos].span.clone();
        self.pos += 1;
        let body = self.sequence(until);
        let closes = match until {
            Until::Group => Some(TokenKind::EndGroup),
            Until::Dollar => Some(TokenKind::MathShift),
            Until::DoubleDollar => Some(TokenKind::DisplayMathShift),
            Until::ParenMath | Until::BracketMath => Some(TokenKind::ControlSymbol),
            _ => None,
        };
        let close = match self.peek().cloned() {
            Some(token) if Some(token.kind) == closes => {
                self.pos += 1;
                Some(token.span)
            }
            _ => None,
        };
        Delimited { open, body, close }
    }

    fn command(&mut self, name: String) -> Command {
        let head_start = self.tokens[self.pos].span.start;
        self.pos += 1;
        if self.is(self.pos, TokenKind::Other, "*") {
            self.pos += 1;
        }
        let head = head_start..self.consumed_end();

        let args = if name == "\\" {
            // `\\[1ex]`: only an optional argument written directly after it.
            self.greedy_args(false, false)
        } else {
            match commands::command(&name) {
                // Front matter commands have common names such as \city or
                // \state, which a document may define with more arguments.
                // Groups that follow are kept with the command, as for an
                // unknown command, and the differ then does not treat its
                // arguments as text.
                Some(spec) if spec.safety == commands::Safety::FrontMatter => {
                    let mut args = self.args(spec.args);
                    let first_extra = spec.args.len();
                    for (k, mut arg) in self.greedy_args(true, true).into_iter().enumerate() {
                        arg.slot = first_extra + k;
                        args.push(arg);
                    }
                    args
                }
                Some(spec) => self.args(spec.args),
                // TeX lets a macro find its arguments after spaces, so an
                // unknown command takes those too. Keeping too much together
                // is safe, but splitting a command from its argument is not.
                None => self.greedy_args(true, true),
            }
        };
        Command { name, head, args }
    }

    /// Returns the first token index at or after `pos` that is neither space
    /// nor a comment.
    fn skip_ignorable(&self, mut pos: usize) -> usize {
        while self
            .tokens
            .get(pos)
            .is_some_and(|t| matches!(t.kind, TokenKind::Space | TokenKind::Comment))
        {
            pos += 1;
        }
        pos
    }

    /// Returns true if the token at `index` is a braced verbatim argument such
    /// as the `{...}` after `\url`, and not a standalone `\verb|...|`.
    fn is_raw_group(&self, index: usize) -> bool {
        self.tokens.get(index).is_some_and(|t| {
            t.kind == TokenKind::Verbatim && self.src[t.span.clone()].starts_with('{')
        })
    }

    /// Parses arguments that follow the signature `pattern` (see
    /// [`commands::Spec::args`]). Spaces and comments before an argument are
    /// allowed, as in TeX.
    fn args(&mut self, pattern: &str) -> Vec<Arg> {
        let mut args = Vec::new();
        for (slot, letter) in pattern.chars().enumerate() {
            let next = self.skip_ignorable(self.pos);
            let found = match letter {
                'o' | 'O' => self.is(next, TokenKind::Other, "["),
                'm' | 'M' => self
                    .tokens
                    .get(next)
                    .is_some_and(|t| t.kind == TokenKind::BeginGroup),
                'r' => self.is_raw_group(next),
                _ => false,
            };
            if found {
                self.pos = next;
                args.push(self.arg(slot));
            } else if !matches!(letter, 'o' | 'O') {
                break;
            }
        }
        args
    }

    /// Takes every `[...]` argument, and every `{...}` argument if
    /// `allow_required` is set, that follows the current position. This keeps
    /// `\foo{x}` together for commands that difftexr does not know, which is
    /// what latexdiff does too. If `skip_spaces` is set, the arguments may be
    /// separated by spaces and comments.
    fn greedy_args(&mut self, allow_required: bool, skip_spaces: bool) -> Vec<Arg> {
        let mut args = Vec::new();
        loop {
            let next = if skip_spaces {
                self.skip_ignorable(self.pos)
            } else {
                self.pos
            };
            let optional = self.is(next, TokenKind::Other, "[");
            let required = allow_required
                && (self
                    .tokens
                    .get(next)
                    .is_some_and(|t| t.kind == TokenKind::BeginGroup)
                    || self.is_raw_group(next));
            if !optional && !required {
                return args;
            }
            self.pos = next;
            let slot = args.len();
            args.push(self.arg(slot));
        }
    }

    /// Parses one argument starting at the current token, which must be
    /// `[`, `{` or a verbatim group.
    fn arg(&mut self, slot: usize) -> Arg {
        let token = self.tokens[self.pos].clone();
        let start = token.span.start;
        self.pos += 1;
        let (kind, body, closed) = match token.kind {
            TokenKind::Verbatim => {
                let text = &self.src[token.span.clone()];
                (
                    ArgKind::Verbatim,
                    Vec::new(),
                    text.len() >= 2 && text.ends_with('}'),
                )
            }
            TokenKind::BeginGroup => {
                let body = self.sequence(&Until::Group);
                let closed = self.peek().is_some_and(|t| t.kind == TokenKind::EndGroup);
                if closed {
                    self.pos += 1;
                }
                (ArgKind::Required, body, closed)
            }
            _ => {
                let body = self.sequence(&Until::Bracket);
                let closed = self.is(self.pos, TokenKind::Other, "]");
                if closed {
                    self.pos += 1;
                }
                (ArgKind::Optional, body, closed)
            }
        };
        let span = start..self.consumed_end();
        let inner = if closed {
            span.start + 1..span.end - 1
        } else {
            span.start + 1..span.end
        };
        Arg {
            slot,
            kind,
            span,
            inner,
            body,
        }
    }

    /// Consumes one token, or a whole group if the token opens one.
    fn skip_token_or_group(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.tokens[self.pos].kind {
                TokenKind::BeginGroup => depth += 1,
                TokenKind::EndGroup => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.pos += 1;
            if depth == 0 || self.pos == self.tokens.len() {
                return;
            }
        }
    }

    /// If the token at `index` is the control word `command` (`\begin` or
    /// `\end`) followed by `{name}`, returns the name and the index of the
    /// token after the closing brace.
    fn environment_name_after(&self, index: usize, command: &str) -> Option<(&str, usize)> {
        if !self.is(index, TokenKind::ControlWord, command) {
            return None;
        }
        let open = self.skip_ignorable(index + 1);
        if self.tokens.get(open)?.kind != TokenKind::BeginGroup {
            return None;
        }
        let close = (open + 1..self.tokens.len().min(open + 9))
            .find(|&i| self.tokens[i].kind == TokenKind::EndGroup)?;
        let name_tokens = &self.tokens[open + 1..close];
        if name_tokens.is_empty()
            || !name_tokens
                .iter()
                .all(|t| matches!(t.kind, TokenKind::Word | TokenKind::Other))
        {
            return None;
        }
        let name = &self.src[name_tokens[0].span.start..name_tokens.last()?.span.end];
        Some((name, close + 1))
    }

    fn environment(&mut self) -> NodeKind {
        let Some((name, after_name)) = self.environment_name_after(self.pos, "\\begin") else {
            self.pos += 1;
            return NodeKind::Stray;
        };
        let name = name.to_owned();
        let begin_start = self.tokens[self.pos].span.start;
        self.pos = after_name;

        let args = match commands::environment_args(&name) {
            Some(pattern) => self.args(pattern),
            None => self.greedy_args(true, false),
        };
        let begin = begin_start..self.consumed_end();
        let body = self.sequence(&Until::End(&name));
        let end = match self.environment_name_after(self.pos, "\\end") {
            Some((found, next)) if found == name => {
                let start = self.tokens[self.pos].span.start;
                self.pos = next;
                Some(start..self.consumed_end())
            }
            _ => None,
        };
        NodeKind::Env(Env {
            name,
            begin,
            args,
            body,
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn assert_tiles(nodes: &[Node], range: Range<usize>) {
        let mut pos = range.start;
        for node in nodes {
            assert_eq!(node.span.start, pos, "gap before {node:?}");
            pos = node.span.end;
        }
        assert_eq!(pos, range.end);
    }

    #[test]
    fn keeps_commands_with_their_arguments() {
        let src = "\\section*[Short]{Long title} text";
        let nodes = parse(src);
        let command = nodes[0].as_command().unwrap();
        assert_eq!(command.name, "section");
        assert!(command.is_starred(src));
        assert_eq!(command.args.len(), 2);
        assert_eq!(&src[command.args[1].inner.clone()], "Long title");
        assert_eq!(nodes[0].text(src), "\\section*[Short]{Long title}");
    }

    #[test]
    fn parses_nested_environments() {
        let src = "\\begin{itemize}\n\\item A \\begin{center}x\\end{center}\n\\end{itemize}";
        let nodes = parse(src);
        assert_eq!(nodes.len(), 1);
        let NodeKind::Env(env) = &nodes[0].kind else {
            panic!("expected an environment");
        };
        assert_eq!(env.name, "itemize");
        assert!(env.end.is_some());
        assert_tiles(&env.body, env.begin.end..env.end.clone().unwrap().start);
    }

    #[test]
    fn verbatim_environment_body_is_one_node() {
        let src = "\\begin{verbatim}\n\\end{itemize} {\n\\end{verbatim}";
        let nodes = parse(src);
        let NodeKind::Env(env) = &nodes[0].kind else {
            panic!("expected an environment");
        };
        assert_eq!(env.body.len(), 1);
        assert_eq!(env.body[0].kind, NodeKind::Verbatim);
    }

    #[test]
    fn unknown_commands_take_arguments_after_spaces() {
        let src = "\\foo[a] {b}\n\n{c}";
        let nodes = parse(src);
        assert_eq!(nodes[0].as_command().unwrap().args.len(), 2);
        assert_eq!(nodes[1].kind, NodeKind::ParBreak);
    }

    #[test]
    fn unknown_commands_do_not_swallow_inline_verb() {
        let src = "\\mytool \\verb|flag|";
        let nodes = parse(src);
        assert_eq!(nodes.len(), 3);
        assert!(nodes[0].as_command().unwrap().args.is_empty());
        assert_eq!(nodes[1].kind, NodeKind::Space);
        assert_eq!(nodes[2].kind, NodeKind::Verbatim);
        assert_eq!(nodes[2].text(src), "\\verb|flag|");
    }

    #[test]
    fn line_break_command_takes_only_adjacent_optional_argument() {
        let src = "a \\\\[2pt] b \\\\ [x]";
        let nodes = parse(src);
        assert_eq!(nodes[2].text(src), "\\\\[2pt]");
        assert_eq!(nodes[6].text(src), "\\\\");
    }

    #[test]
    fn inline_math_stops_at_a_paragraph_break() {
        let src = "$a\n\nb";
        let nodes = parse(src);
        assert!(matches!(&nodes[0].kind, NodeKind::InlineMath(math) if math.close.is_none()));
        assert_eq!(nodes[0].text(src), "$a");
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let src = format!("{}x{}", "{".repeat(5000), "}".repeat(5000));
        let nodes = parse(&src);
        assert_tiles(&nodes, 0..src.len());
    }

    proptest! {
        #[test]
        fn nodes_cover_the_source(src in "[a-z \\\\{}%$&\\[\\]*\n]{0,80}|\\\\begin\\{[a-z]{1,3}\\}[a-z{} ]{0,20}\\\\end\\{[a-z]{1,3}\\}") {
            let nodes = parse(&src);
            assert_tiles(&nodes, 0..src.len());
        }
    }
}
