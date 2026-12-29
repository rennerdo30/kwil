//! A quick look at source text for a typed bracket or quote: what is still open
//! at its end. It knows the comments and strings most languages share.

/// What the end of a text is part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Code,
    LineComment,
    BlockComment,
    /// A string, a character or a regular expression, and what ends it.
    Quoted(u8),
}

/// How a language writes comments and characters.
pub(super) struct Syntax {
    /// Starts a comment up to the end of the line.
    line_comment: Option<&'static str>,
    /// `/* … */` is a comment.
    block_comments: bool,
    /// `'` only quotes a single character. Elsewhere it is an apostrophe.
    lone_apostrophe: bool,
}
impl Syntax {
    /// `kind` is a language or a file extension in lower case.
    pub fn new(kind: &str, lone_apostrophe: bool) -> Self {
        let line_comment = match kind {
            "rust" | "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hxx" | "csharp" | "cs" | "java"
            | "javascript" | "js" | "mjs" | "cjs" | "jsx" | "typescript" | "ts" | "mts" | "cts" | "tsx" | "go"
            | "swift" | "kotlin" | "kt" | "kts" | "scala" | "dart" | "php" | "zig" | "scss" | "less" | "jsonc"
            | "json5" | "proto" => "//",
            "python" | "py" | "pyi" | "ruby" | "rb" | "bash" | "shell" | "sh" | "zsh" | "toml" | "yaml" | "yml"
            | "powershell" | "ps1" | "perl" | "pl" | "r" | "cmake" | "make" | "dockerfile" => "#",
            "sql" | "lua" | "haskell" | "hs" => "--",
            "ini" | "lisp" | "clj" | "el" | "scm" => ";",
            _ => "",
        };
        Self {
            line_comment: Some(line_comment).filter(|comment| !comment.is_empty()),
            block_comments: line_comment == "//" || matches!(kind, "css" | "sql"),
            lone_apostrophe,
        }
    }

    /// How many `pair.0` still wait for their `pair.1` at the end of `text`,
    /// and what that end is part of. `text` starts in code.
    pub fn open_at_end(&self, text: &[u8], pair: (u8, u8)) -> (usize, Part) {
        let (mut open, mut part) = (0_usize, Part::Code);
        // The last byte of code that is no blank.
        let mut before = None;
        let mut at = 0;
        while let Some(&byte) = text.get(at) {
            let rest = &text[at..];
            let mut step = 1;
            match part {
                Part::Code => {
                    if self.starts_line_comment(text, at) {
                        part = Part::LineComment;
                    } else if self.block_comments && rest.starts_with(b"/*") {
                        (part, step) = (Part::BlockComment, 2);
                    } else if byte == b'/' && self.starts_expression(&text[..at], before) {
                        part = Part::Quoted(byte);
                    } else if byte == b'\'' && self.lone_apostrophe {
                        match rest.get(1) {
                            None | Some(b'\\') => part = Part::Quoted(byte),
                            Some(_) => {
                                let next = 2 + rest[2..].iter().take_while(|byte| **byte & 0xC0 == 0x80).count();
                                step = if rest.get(next) == Some(&byte) { next + 1 } else { 1 };
                            }
                        }
                    } else if matches!(byte, b'"' | b'\'' | b'`') {
                        part = Part::Quoted(byte);
                    } else if byte == pair.0 {
                        open += 1;
                    } else if byte == pair.1 {
                        open = open.saturating_sub(1);
                    }
                    if !byte.is_ascii_whitespace() {
                        before = Some(byte);
                    }
                }
                Part::LineComment if matches!(byte, b'\r' | b'\n') => part = Part::Code,
                Part::BlockComment if rest.starts_with(b"*/") => (part, step) = (Part::Code, 2),
                Part::LineComment | Part::BlockComment => {}
                Part::Quoted(_) if byte == b'\\' => step = 2,
                // Only a template string goes on in the next line.
                Part::Quoted(quote) if byte == quote || quote != b'`' && matches!(byte, b'\r' | b'\n') => {
                    part = Part::Code;
                }
                Part::Quoted(_) => {}
            }
            at += step;
        }
        (open, part)
    }

    fn starts_line_comment(&self, text: &[u8], at: usize) -> bool {
        self.line_comment.is_some_and(|comment| {
            // `$#` and `a#b` are no comments.
            let apart = comment != "#" || at == 0 || text[at - 1].is_ascii_whitespace();
            apart && text[at..].starts_with(comment.as_bytes())
        })
    }

    /// Whether `/` starts a regular expression: it follows no value to divide.
    fn starts_expression(&self, text: &[u8], before: Option<u8>) -> bool {
        self.line_comment == Some("//")
            && (before.is_none_or(|before| b"=(,:[!&|?{};>+-*%~^".contains(&before))
                || text.trim_ascii_end().ends_with(b"return"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_braces_comments_and_strings_are_found_at_the_end() {
        for (kind, text, wanted) in [
            ("js", "a { b { c } ", (1, Part::Code)),
            ("js", "} } {", (1, Part::Code)),
            ("js", "x = '{' + \"{\\\"{\" + `{\n{`", (0, Part::Code)),
            ("js", "x = \"{\n{", (1, Part::Code)),
            ("js", "x = `\n", (0, Part::Quoted(b'`'))),
            ("js", "x = /[{]/ + a / {", (1, Part::Code)),
            ("js", "return /{", (0, Part::Quoted(b'/'))),
            ("js", "// {\r{ /* { \n { */ {", (2, Part::Code)),
            ("js", "a /* b", (0, Part::BlockComment)),
            ("js", "a // b", (0, Part::LineComment)),
            ("html", "<b>x</b> // {", (1, Part::Code)),
            ("rs", "'{' '\\'' '日' 'a: {", (1, Part::Code)),
            ("rs", "x '", (0, Part::Quoted(b'\''))),
            ("txt", "it's {", (1, Part::Code)),
            ("sh", "$# { ls a/* # {", (1, Part::LineComment)),
            ("css", "a { /* } */", (1, Part::Code)),
        ] {
            let syntax = Syntax::new(kind, matches!(kind, "rs" | "txt"));
            assert_eq!(syntax.open_at_end(text.as_bytes(), (b'{', b'}')), wanted, "{kind} {text:?}");
        }
    }
}
