//! Splits LaTeX source into tokens.
//!
//! The tokens cover every byte of the input exactly once and in order, so
//! joining their text gives back the original source. Later stages rely on
//! this to copy unchanged source through untouched.

use std::ops::Range;

use crate::commands;

/// The kind of a [`Token`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// A backslash followed by ASCII letters, such as `\section`.
    ControlWord,
    /// A backslash followed by one other character, such as `\%` or `\\`.
    ControlSymbol,
    /// A run of letters, digits and non-ASCII characters.
    Word,
    /// Spaces and tabs with at most one line break.
    Space,
    /// Whitespace that contains a blank line, which ends a paragraph.
    ParBreak,
    /// A `%` comment, up to but not including the line break.
    Comment,
    /// `{`
    BeginGroup,
    /// `}`
    EndGroup,
    /// A single `$`.
    MathShift,
    /// `$$`
    DisplayMathShift,
    /// `&`
    AlignTab,
    /// Any other single character, including `[`, `]` and `*`.
    Other,
    /// Source that TeX reads without interpreting it: a whole `\verb|...|`,
    /// the body of a verbatim environment, or the braced argument of `\url`.
    Verbatim,
}

/// A slice of the source with a [`TokenKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Range<usize>,
}

/// Splits `src` into tokens.
pub fn tokenize(src: &str) -> Vec<Token> {
    let mut lexer = Lexer {
        src,
        pos: 0,
        end: src.len(),
        tokens: Vec::new(),
        raw_group_pending: false,
        bracket_depth: 0,
        brace_depth: 0,
    };
    lexer.run();
    lexer.tokens
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    end: usize,
    tokens: Vec<Token>,
    /// Set after commands such as `\url`, whose next braced argument TeX
    /// reads verbatim. Any optional `[...]` arguments come first.
    raw_group_pending: bool,
    bracket_depth: usize,
    brace_depth: usize,
}

impl Lexer<'_> {
    fn run(&mut self) {
        while self.pos < self.end {
            self.next_token();
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..self.end].chars().next()
    }

    fn push(&mut self, kind: TokenKind, start: usize) {
        self.tokens.push(Token {
            kind,
            span: start..self.pos,
        });
    }

    fn next_token(&mut self) {
        let start = self.pos;
        let c = self
            .peek()
            .expect("next_token is only called before the end");

        if self.raw_group_pending && c != '%' {
            self.track_raw_group(c);
            if self.raw_group_pending && c == '{' && self.bracket_depth == 0 {
                self.raw_group_pending = false;
                self.pos = find_group_end(self.src, self.pos, self.end);
                self.push(TokenKind::Verbatim, start);
                return;
            }
        }

        match c {
            '\\' => self.control_sequence(),
            '%' => {
                self.pos = self.src[start..self.end]
                    .find('\n')
                    .map_or(self.end, |i| start + i);
                self.push(TokenKind::Comment, start);
            }
            '{' => self.single(TokenKind::BeginGroup),
            '}' => self.single(TokenKind::EndGroup),
            '&' => self.single(TokenKind::AlignTab),
            '$' => {
                if self.src[start + 1..self.end].starts_with('$') {
                    self.pos += 2;
                    self.push(TokenKind::DisplayMathShift, start);
                } else {
                    self.single(TokenKind::MathShift);
                }
            }
            c if is_space(c) => self.whitespace(),
            c if is_word_char(c) => {
                self.pos = word_end(self.src, start, self.end);
                self.push(TokenKind::Word, start);
            }
            _ => self.single(TokenKind::Other),
        }
    }

    /// Updates the state that decides where the verbatim argument of a
    /// command such as `\url` or `\href` starts.
    fn track_raw_group(&mut self, c: char) {
        if self.bracket_depth > 0 {
            match c {
                '{' => self.brace_depth += 1,
                '}' => self.brace_depth = self.brace_depth.saturating_sub(1),
                '[' if self.brace_depth == 0 => self.bracket_depth += 1,
                ']' if self.brace_depth == 0 => {
                    self.bracket_depth = self.bracket_depth.saturating_sub(1);
                }
                _ => {}
            }
            return;
        }
        match c {
            '[' => {
                self.bracket_depth = 1;
                self.brace_depth = 0;
            }
            '{' => {}
            c if is_space(c) => {}
            _ => self.raw_group_pending = false,
        }
    }

    fn single(&mut self, kind: TokenKind) {
        let start = self.pos;
        self.pos += self.peek().map_or(0, char::len_utf8);
        self.push(kind, start);
    }

    fn whitespace(&mut self) {
        let start = self.pos;
        let rest = &self.src[start..self.end];
        let len = rest
            .char_indices()
            .find(|&(_, c)| !is_space(c))
            .map_or(rest.len(), |(i, _)| i);
        self.pos = start + len;
        let line_breaks = rest[..len].matches('\n').count();
        if line_breaks >= 2 {
            self.raw_group_pending = false;
            self.push(TokenKind::ParBreak, start);
        } else {
            self.push(TokenKind::Space, start);
        }
    }

    fn control_sequence(&mut self) {
        let start = self.pos;
        self.pos += 1;
        let rest = &self.src[self.pos..self.end];
        let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if letters == 0 {
            // A lone backslash at the very end is kept as an `Other` token.
            match rest.chars().next() {
                Some(c) => {
                    self.pos += c.len_utf8();
                    self.push(TokenKind::ControlSymbol, start);
                }
                None => self.push(TokenKind::Other, start),
            }
            return;
        }
        self.pos += letters;
        let name = &self.src[start + 1..self.pos];
        match name {
            "verb" => self.inline_verbatim(start),
            "lstinline" => self.inline_listing(start),
            "begin" => {
                self.push(TokenKind::ControlWord, start);
                self.maybe_verbatim_environment();
            }
            _ => {
                self.push(TokenKind::ControlWord, start);
                if commands::takes_verbatim_argument(name) {
                    self.raw_group_pending = true;
                    self.bracket_depth = 0;
                    self.brace_depth = 0;
                }
            }
        }
    }

    /// Lexes `\verb|...|` or `\verb*|...|` as one token. The command name has
    /// been consumed already.
    fn inline_verbatim(&mut self, start: usize) {
        if self.peek() == Some('*') {
            self.pos += 1;
        }
        self.delimited_verbatim(start);
    }

    /// Lexes `\lstinline[opts]|...|` or `\lstinline{...}` as one token.
    fn inline_listing(&mut self, start: usize) {
        if self.peek() == Some('[') {
            self.pos = find_bracket_end(self.src, self.pos, self.end);
        }
        if self.peek() == Some('{') {
            self.pos = find_group_end(self.src, self.pos, self.end);
            self.push(TokenKind::Verbatim, start);
        } else {
            self.delimited_verbatim(start);
        }
    }

    /// Consumes a delimiter character and everything up to its next
    /// occurrence on the same line.
    fn delimited_verbatim(&mut self, start: usize) {
        if let Some(delim) = self.peek().filter(|c| !is_space(*c)) {
            self.pos += delim.len_utf8();
            let rest = &self.src[self.pos..self.end];
            let close = rest
                .char_indices()
                .find(|&(_, c)| c == delim || c == '\n')
                .map(|(i, c)| if c == delim { i + c.len_utf8() } else { i });
            self.pos += close.unwrap_or(rest.len());
        }
        self.push(TokenKind::Verbatim, start);
    }

    /// Runs after `\begin`. If the environment is one whose body TeX reads
    /// verbatim, lexes the name and arguments normally and the body as a
    /// single [`TokenKind::Verbatim`] token.
    fn maybe_verbatim_environment(&mut self) {
        let name_start = skip_inline_ignorable(self.src, self.pos, self.end);
        let rest = &self.src[name_start..self.end];
        let Some(name) = rest
            .strip_prefix('{')
            .and_then(|r| r.split_once('}'))
            .map(|(name, _)| name)
        else {
            return;
        };
        let Some(args) = commands::verbatim_environment_args(name) else {
            return;
        };

        let mut body_start = name_start + name.len() + 2;
        for arg in args.chars() {
            let next = skip_inline_ignorable(self.src, body_start, self.end);
            match (arg, self.src[next..self.end].chars().next()) {
                ('o', Some('[')) => body_start = find_bracket_end(self.src, next, self.end),
                ('m', Some('{')) => body_start = find_group_end(self.src, next, self.end),
                _ => {}
            }
        }
        self.lex_range(self.pos..body_start);

        let terminator = format!("\\end{{{name}}}");
        let body_end = self.src[body_start..self.end]
            .find(&terminator)
            .map_or(self.end, |i| body_start + i);
        if body_end > body_start {
            self.pos = body_end;
            self.push(TokenKind::Verbatim, body_start);
        }
    }

    /// Lexes `range` normally and leaves `self.pos` at its end.
    fn lex_range(&mut self, range: Range<usize>) {
        let outer_end = self.end;
        self.pos = range.start;
        self.end = range.end;
        self.run();
        self.end = outer_end;
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// Skips horizontal spaces and `%` comments (including the newline that ends a
/// comment), without crossing a bare newline. Stopping at a bare newline is a
/// deliberate conservative choice so that a line such as `[package]` at the
/// start of a `lstlisting` body is not mistaken for an optional `[...]`
/// argument.
fn skip_inline_ignorable(src: &str, mut pos: usize, end: usize) -> usize {
    let bytes = src.as_bytes();
    while pos < end {
        match bytes[pos] {
            b' ' | b'\t' | b'\r' => pos += 1,
            b'%' => {
                pos = src[pos..end].find('\n').map_or(end, |i| pos + i + 1);
            }
            _ => break,
        }
    }
    pos
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || (!c.is_ascii() && !c.is_whitespace())
}

/// Returns the end of the word that starts at `start`. A `.` or `,` between
/// two digits is part of the word, so `1.5` and `10,000` are single words.
fn word_end(src: &str, start: usize, end: usize) -> usize {
    let text = &src[start..end];
    let bytes = text.as_bytes();
    for (i, c) in text.char_indices() {
        let separator_in_number = matches!(c, '.' | ',')
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit);
        if !is_word_char(c) && !separator_in_number {
            return start + i;
        }
    }
    end
}

/// Returns the position just after the `}` that closes the `{` at `start`,
/// or `end` if the group never closes. Backslash escapes are skipped.
fn find_group_end(src: &str, start: usize, end: usize) -> usize {
    let bytes = &src.as_bytes()[..end];
    let mut depth = 0usize;
    let mut i = start;
    while i < end {
        match bytes[i] {
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    end
}

/// Returns the position just after the `]` that closes the `[` at `start`,
/// or `end` if there is none. Brackets inside braces do not count.
fn find_bracket_end(src: &str, start: usize, end: usize) -> usize {
    let bytes = &src.as_bytes()[..end];
    let mut braces = 0usize;
    let mut i = start + 1;
    while i < end {
        match bytes[i] {
            b'\\' => i += 1,
            b'{' => braces += 1,
            b'}' => braces = braces.saturating_sub(1),
            b']' if braces == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn kinds(src: &str) -> Vec<(TokenKind, &str)> {
        tokenize(src)
            .into_iter()
            .map(|t| (t.kind, &src[t.span]))
            .collect()
    }

    #[test]
    fn splits_basic_text() {
        use TokenKind::*;
        assert_eq!(
            kinds("Hello, \\emph{world}% note\n\nx"),
            vec![
                (Word, "Hello"),
                (Other, ","),
                (Space, " "),
                (ControlWord, "\\emph"),
                (BeginGroup, "{"),
                (Word, "world"),
                (EndGroup, "}"),
                (Comment, "% note"),
                (ParBreak, "\n\n"),
                (Word, "x"),
            ]
        );
    }

    #[test]
    fn keeps_verb_together() {
        use TokenKind::*;
        assert_eq!(
            kinds("a \\verb|%{x| b"),
            vec![
                (Word, "a"),
                (Space, " "),
                (Verbatim, "\\verb|%{x|"),
                (Space, " "),
                (Word, "b"),
            ]
        );
    }

    #[test]
    fn reads_url_argument_verbatim() {
        use TokenKind::*;
        assert_eq!(
            kinds("\\href[x]{a%b}{c}"),
            vec![
                (ControlWord, "\\href"),
                (Other, "["),
                (Word, "x"),
                (Other, "]"),
                (Verbatim, "{a%b}"),
                (BeginGroup, "{"),
                (Word, "c"),
                (EndGroup, "}"),
            ]
        );
    }

    #[test]
    fn reads_verbatim_environment_body() {
        let src = "\\begin{verbatim}\n% {x\n\\end{verbatim}";
        let tokens = kinds(src);
        assert!(tokens.contains(&(TokenKind::Verbatim, "\n% {x\n")));
        assert_eq!(
            tokens[tokens.len() - 4..],
            [
                (TokenKind::ControlWord, "\\end"),
                (TokenKind::BeginGroup, "{"),
                (TokenKind::Word, "verbatim"),
                (TokenKind::EndGroup, "}"),
            ]
        );
    }

    #[test]
    fn reads_lstlisting_options_before_the_body() {
        let src = "\\begin{lstlisting}[language=C]\nint x; % {\n\\end{lstlisting}";
        let tokens = kinds(src);
        assert!(tokens.contains(&(TokenKind::Word, "language")));
        assert!(tokens.contains(&(TokenKind::Verbatim, "\nint x; % {\n")));
    }

    #[test]
    fn reads_url_across_comments_and_braces_in_optional_args() {
        let commented = "\\url%\n{https://example.com/a%20b}";
        assert!(kinds(commented).contains(&(TokenKind::Verbatim, "{https://example.com/a%20b}")));

        let braced = "\\href[key={a]b}]{https://example.com/a%20b}{text}";
        assert!(kinds(braced).contains(&(TokenKind::Verbatim, "{https://example.com/a%20b}")));
    }

    #[test]
    fn reads_verbatim_environment_with_spaces_before_arguments() {
        let minted = "\\begin{minted} [linenos] {python}\n# comment\nx = 1\n\\end{minted}";
        let tokens = kinds(minted);
        assert!(tokens.contains(&(TokenKind::Word, "linenos")));
        assert!(tokens.contains(&(TokenKind::Word, "python")));
        assert!(tokens.contains(&(TokenKind::Verbatim, "\n# comment\nx = 1\n")));

        let spaced_begin = "\\begin {verbatim}\n% {x\n\\end{verbatim}";
        assert!(kinds(spaced_begin).contains(&(TokenKind::Verbatim, "\n% {x\n")));

        // A bracket at the start of the next line is body text, not an option.
        let toml = "\\begin{lstlisting}\n[package]\nname = \"x\"\n\\end{lstlisting}";
        assert!(kinds(toml).contains(&(TokenKind::Verbatim, "\n[package]\nname = \"x\"\n")));
    }

    #[test]
    fn keeps_decimal_numbers_together() {
        use TokenKind::*;
        assert_eq!(
            kinds("1.5 and 10,000."),
            vec![
                (Word, "1.5"),
                (Space, " "),
                (Word, "and"),
                (Space, " "),
                (Word, "10,000"),
                (Other, "."),
            ]
        );
    }

    #[test]
    fn splits_double_dollar() {
        use TokenKind::*;
        assert_eq!(
            kinds("$$x$"),
            vec![(DisplayMathShift, "$$"), (Word, "x"), (MathShift, "$")]
        );
    }

    proptest! {
        #[test]
        fn tokens_cover_the_source(src in "[a-z \\\\{}%$&\\[\\]*\n|é]{0,80}") {
            let tokens = tokenize(&src);
            let mut pos = 0;
            for token in &tokens {
                prop_assert_eq!(token.span.start, pos);
                prop_assert!(token.span.end > token.span.start);
                pos = token.span.end;
            }
            prop_assert_eq!(pos, src.len());
        }
    }
}
