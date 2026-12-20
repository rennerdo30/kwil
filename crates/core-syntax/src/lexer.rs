use crate::{Class, Error, Language, Span, TextSource, read_chunk};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

struct KeywordTable {
    sorted: Box<[&'static [u8]]>,
    min_len: usize,
    max_len: usize,
    insensitive: bool,
}

impl KeywordTable {
    fn new(raw: &'static str, insensitive: bool) -> Self {
        let mut sorted: Vec<&'static [u8]> = raw.split_whitespace().map(str::as_bytes).collect();
        if insensitive {
            sorted.sort_unstable_by(|a, b| cmp_ignore_ascii_case(a, b));
        } else {
            sorted.sort_unstable();
        }
        sorted.dedup_by(|a, b| if insensitive { a.eq_ignore_ascii_case(b) } else { a == b });
        let min_len = sorted.iter().map(|k| k.len()).min().unwrap_or(usize::MAX);
        let max_len = sorted.iter().map(|k| k.len()).max().unwrap_or(0);
        Self { sorted: sorted.into_boxed_slice(), min_len, max_len, insensitive }
    }

    fn contains(&self, token: &[u8]) -> bool {
        let len = token.len();
        if len < self.min_len || len > self.max_len {
            return false;
        }
        if self.insensitive {
            self.sorted.binary_search_by(|k| cmp_ignore_ascii_case(k, token)).is_ok()
        } else {
            self.sorted.binary_search(&token).is_ok()
        }
    }
}

fn cmp_ignore_ascii_case(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    for (&x, &y) in a.iter().zip(b.iter()) {
        let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn is_case_insensitive(language: Language) -> bool {
    matches!(
        language,
        Language::Sql | Language::Dockerfile | Language::Batch | Language::PowerShell | Language::Ini | Language::Yaml
    )
}

fn keyword_table(language: Language) -> Option<&'static KeywordTable> {
    static TABLES: OnceLock<HashMap<Language, KeywordTable>> = OnceLock::new();
    TABLES
        .get_or_init(|| {
            Language::CATALOGUE
                .iter()
                .copied()
                .map(|lang| (lang, KeywordTable::new(lang.lexical().keywords, is_case_insensitive(lang))))
                .collect()
        })
        .get(&language)
}

/// Deliberately window-local: a bounded lookbehind margin recovers nearby state,
/// but an opener farther away may be unrecognised. No scan from BOF on huge files.
pub(crate) fn highlight(
    source: &dyn TextSource,
    language: Language,
    window: Range<usize>,
    requested: Range<usize>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Span>, Error> {
    let mut bytes = Vec::with_capacity(window.len());
    let mut offset = window.start;
    while offset < window.end {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let chunk = read_chunk(source, offset, (window.end - offset).min(16 * 1024))?;
        offset += chunk.len();
        bytes.extend_from_slice(&chunk);
    }
    if language == Language::Log {
        return crate::logs::highlight(&bytes, window.start, requested, cancelled);
    }
    let table = language.lexical();
    let keywords = keyword_table(language);
    let mut spans = Vec::new();
    let leading = if language == Language::Generic && window.start == 0 {
        bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len())
    } else {
        usize::MAX
    };
    let mut i = 0;
    while i < bytes.len() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let start = i;
        let tail = &bytes[i..];
        let class;
        if !table.open.is_empty() && tail.starts_with(table.open.as_bytes()) {
            i += table.open.len();
            while i < bytes.len() && !bytes[i..].starts_with(table.close.as_bytes()) {
                i += 1;
            }
            i = bytes.len().min(i.saturating_add(table.close.len()));
            class = if table.open.contains('"') { Class::String } else { Class::Comment };
        } else if (!table.line.is_empty() && starts_comment(tail, table.line, language))
            || (language == Language::Generic
                && [b"#".as_slice(), b"//", b";", b"--"].iter().any(|marker| tail.starts_with(marker)))
            || (language == Language::Ini && tail.starts_with(b"#"))
            || (language == Language::Php && tail.starts_with(b"#"))
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            class = Class::Comment;
        } else if language == Language::Markdown && (i == 0 || bytes[i - 1] == b'\n') && bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            class = Class::Heading;
        } else if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            let triple = language == Language::Python && bytes[i..].starts_with(&[quote; 3]);
            let width = if triple { 3 } else { 1 };
            i += width;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = bytes.len().min(i + 2);
                } else if bytes[i..].starts_with(&[quote; 3][..width]) {
                    i += width;
                    break;
                } else {
                    i += 1;
                }
            }
            class = Class::String;
        } else if bytes[i].is_ascii_digit() && (i == 0 || !word(bytes[i - 1])) {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            class = Class::Number;
        } else if language == Language::Generic && matches!(bytes[i], b'(' | b')' | b'[' | b']' | b'{' | b'}') {
            i += 1;
            class = Class::Punctuation;
        } else if word(bytes[i]) {
            i += 1;
            while i < bytes.len() && word(bytes[i]) {
                i += 1;
            }
            let token = &bytes[start..i];
            if language == Language::Generic {
                // Compatibility for leading level records in generic text;
                // severity words later in prose are ordinary words.
                if start == leading
                    && let Some(class) = crate::detection::log_class(token)
                {
                    let range = (window.start + start).max(requested.start)..(window.start + i).min(requested.end);
                    if !range.is_empty() {
                        spans.push(Span { range, class });
                    }
                }
                continue;
            }
            if !keywords.is_some_and(|kw| kw.contains(token)) {
                continue;
            }
            class = Class::Keyword;
        } else {
            i += 1;
            continue;
        }
        let range = (window.start + start).max(requested.start)..(window.start + i).min(requested.end);
        if !range.is_empty() {
            spans.push(Span { range, class });
        }
    }
    Ok(spans)
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 128
}
fn starts_comment(tail: &[u8], marker: &str, language: Language) -> bool {
    if language == Language::Batch {
        tail.len() >= 3 && tail[..3].eq_ignore_ascii_case(b"rem") && tail.get(3).is_none_or(u8::is_ascii_whitespace)
    } else {
        tail.starts_with(marker.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_keyword_table_matches_linear_scan_for_every_language() {
        for &lang in Language::CATALOGUE {
            let lex = lang.lexical();
            let ins = is_case_insensitive(lang);
            let table = keyword_table(lang).unwrap();
            for kw in lex.keywords.split_whitespace() {
                assert!(table.contains(kw.as_bytes()), "{lang:?} missing {kw}");
                let upper = kw.to_ascii_uppercase();
                let expected = lex.keywords.split_whitespace().any(|k| {
                    if ins {
                        k.as_bytes().eq_ignore_ascii_case(upper.as_bytes())
                    } else {
                        k.as_bytes() == upper.as_bytes()
                    }
                });
                assert_eq!(table.contains(upper.as_bytes()), expected, "{lang:?} case check failed for {upper}");
            }
            assert!(!table.contains(b"__definitely_not_a_keyword__"));
            assert!(!table.contains(b""));
        }
    }
}
