//! Typed characters: brackets and quotes close themselves, the closing one is
//! typed over, and an opening one wraps a selection. Only typed text comes
//! here. Pasted text, IME commits and repeated commands stay exact.
use super::nesting::{Part, Syntax};
use super::*;

/// How much text in front of the cursors one key looks through.
const LOOK_BACK: u64 = 1 << 20;
/// The part of a line that is searched for a comment.
const LINE_LOOK: u64 = 4 << 10;
/// Outside words and blanks, a pair may close in front of these.
const CLOSE_BEFORE: &str = ";:.,=}])>`";
/// In these `'` is an apostrophe, a lifetime, a quoted symbol or a comment.
/// The empty name is a file without an extension.
const LONE_APOSTROPHE: &[&str] = &[
    "",
    "txt",
    "text",
    "plaintext",
    "generic",
    "diff",
    "log",
    "md",
    "markdown",
    "mdown",
    "mkd",
    "rst",
    "adoc",
    "org",
    "tex",
    "latex",
    "rs",
    "rust",
    "lisp",
    "cl",
    "el",
    "scm",
    "clj",
    "rkt",
    "vb",
    "vbs",
    "bas",
];

/// Both characters of a pair that closed itself and still holds a cursor. The
/// list of them is sorted by the closing one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FreshPair {
    open: u64,
    close: u64,
    closing: u8,
    /// Typed at the main cursor, so Vim's repeat needs its closing character.
    main: bool,
}

/// One cursor passes the closing character of its pair.
struct StepOver {
    /// Blanks in front of the closing character that go.
    gap: Range<u64>,
    close: u64,
    /// The place behind the closing character once all gaps are gone.
    behind: u64,
}

fn closing(open: u8) -> Option<u8> {
    Some(match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'"' | b'\'' | b'`' => open,
        _ => return None,
    })
}
fn opening(close: u8) -> Option<u8> {
    b"([{".iter().copied().find(|open| closing(*open) == Some(close))
}
fn is_quote(byte: u8) -> bool {
    matches!(byte, b'"' | b'\'' | b'`')
}

/// Where `at` is after `plan`; `None` when its character was deleted.
fn follow(plan: &[Edit], shifts: &[i128], at: u64) -> Option<u64> {
    let index = plan.partition_point(|edit| edit.range.end <= at);
    let deleted = plan.get(index).is_some_and(|edit| edit.range.contains(&at));
    if deleted { None } else { u64::try_from(at as i128 + shifts[index]).ok() }
}

impl Editor {
    /// One character from the keyboard. Anything longer is inserted as it is.
    pub fn type_text(&mut self, text: &str, at: Duration) -> io::Result<Damage> {
        let &[byte] = text.as_bytes() else { return self.insert_text(text, at) };
        if !self.settings.editor.auto_close_brackets {
            return self.insert_text(text, at);
        }
        kwil_core_text::with_checked_read_batch(|| {
            let snapshot = self.document.snapshot();
            if let Some(steps) = self.up_to_fresh_close(&snapshot, byte)? {
                return self.step_over(byte, steps, at);
            }
            if let Some(close) = self.pair(byte) {
                if self.cursors.iter().all(|cursor| !cursor.is_caret()) {
                    return self.wrap_selections(byte, close);
                }
                if self.closes_here(&snapshot, byte)? {
                    return self.insert_pair(byte, close, at);
                }
            }
            self.insert_text(text, at)
        })
    }

    /// The closing character `open` gets in this file.
    fn pair(&self, open: u8) -> Option<u8> {
        closing(open).filter(|_| open != b'\'' || !LONE_APOSTROPHE.contains(&self.kind().as_str()))
    }
    /// The chosen or detected language, or else the file extension.
    fn kind(&self) -> String {
        let extension = self.document.path().and_then(|path| path.extension()).and_then(|name| name.to_str());
        let kind = self.typing_language.or(self.language.as_deref()).or(extension);
        kind.unwrap_or_default().to_ascii_lowercase()
    }
    fn syntax(&self) -> Syntax {
        let kind = self.kind();
        Syntax::new(&kind, LONE_APOSTROPHE.contains(&kind.as_str()))
    }

    /// Every cursor has to agree, so all of them do the same.
    fn closes_here(&self, s: &Snapshot, open: u8) -> io::Result<bool> {
        let syntax = (open == b'\'').then(|| self.syntax());
        let characters = LONE_APOSTROPHE.contains(&self.kind().as_str());
        for cursor in &self.cursors {
            if !cursor.is_caret() {
                return Ok(false);
            }
            // A column selection fills short lines up first; that stays plain.
            if let Some(column) = self.box_column
                && column > text::column(s, cursor.head, self.settings.editor.tab_size)?
            {
                return Ok(false);
            }
            if cursor.head < s.len() {
                let next = text::character(s, cursor.head)?.0;
                if !next.is_whitespace() && !CLOSE_BEFORE.contains(next) {
                    return Ok(false);
                }
            }
            if cursor.head > 0 && (is_quote(open) || characters) {
                let previous = text::character(s, text::previous(s, cursor.head)?)?.0;
                let joined = text::is_word(previous) || previous == char::from(open) || previous == '\\';
                // '{' and '"' are single characters in Rust.
                if is_quote(open) && joined || characters && previous == '\'' {
                    return Ok(false);
                }
            }
            // In a comment it is an apostrophe.
            if let Some(syntax) = &syntax {
                let line = text::line(s, text::row(s, cursor.head)?)?.start;
                let (_, part) = if cursor.head - line <= LINE_LOOK {
                    syntax.open_at_end(&text::read(s, line..cursor.head, LINE_LOOK)?, (open, open))
                } else {
                    (0, Part::Code)
                };
                if matches!(part, Part::LineComment | Part::BlockComment) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn insert_pair(&mut self, open: u8, close: u8, at: Duration) -> io::Result<Damage> {
        let continuing = self.continues_burst(at);
        let edits = self.cursors.iter().map(|c| Edit::bytes(c.head..c.head, &[open, close])).collect();
        let damage = self.apply(edits, Some(at), true)?;
        // The carets are behind both characters now.
        self.fresh_pairs.extend(self.cursors.iter().enumerate().map(|(index, cursor)| FreshPair {
            open: cursor.head - 2,
            close: cursor.head - 1,
            closing: close,
            main: index == self.primary,
        }));
        self.fresh_pairs.sort_by_key(|pair| pair.close);
        self.place_carets(&vec![1; self.cursors.len()]);
        self.note_typed(&[open], Some(at), continuing);
        Ok(damage)
    }

    fn wrap_selections(&mut self, open: u8, close: u8) -> io::Result<Damage> {
        let before = self.cursors.clone();
        let primary = self.primary;
        let edits = before
            .iter()
            .flat_map(|cursor| {
                let selection = cursor.selection();
                [
                    Edit::bytes(selection.start..selection.start, &[open]),
                    Edit::bytes(selection.end..selection.end, &[close]),
                ]
            })
            .collect();
        let damage = self.apply(edits, None, false)?;
        self.cursors = before
            .into_iter()
            .enumerate()
            .map(|(index, cursor)| {
                let shift = 2 * index as u64 + 1;
                Cursor { anchor: cursor.anchor + shift, head: cursor.head + shift, desired_column: None }
            })
            .collect();
        self.primary = primary;
        self.cursors_placed();
        Ok(damage)
    }

    /// The innermost pair around `at` that closed itself.
    fn fresh_pair_around(&self, at: u64) -> Option<&FreshPair> {
        let index = self.fresh_pairs.partition_point(|pair| pair.close < at);
        self.fresh_pairs.get(index).filter(|pair| pair.open < at)
    }

    /// Where typing `byte` steps over a closing character Kwil added, for every
    /// cursor. It stands right behind the cursor or, after Enter between fresh
    /// braces, behind nothing but blanks on a later line.
    fn up_to_fresh_close(&self, s: &Snapshot, byte: u8) -> io::Result<Option<Vec<StepOver>>> {
        let mut steps: Vec<StepOver> = Vec::with_capacity(self.cursors.len());
        let (mut removed, mut budget) = (0, LOOK_BACK);
        for cursor in &self.cursors {
            let at = cursor.head;
            let Some(pair) = self.fresh_pair_around(at).filter(|pair| cursor.is_caret() && pair.closing == byte) else {
                return Ok(None);
            };
            let mut gap = at..at;
            if pair.close > at {
                if pair.close - at > text::WINDOW {
                    return Ok(None);
                }
                let blank = text::read(s, at..pair.close, text::WINDOW)?;
                if !blank.iter().all(u8::is_ascii_whitespace) || !blank.iter().any(|byte| matches!(byte, b'\r' | b'\n'))
                {
                    return Ok(None);
                }
                // On an empty line the closing character keeps its own line and indent.
                let line = text::line(s, text::row(s, at)?)?.start;
                let own = at - line <= text::WINDOW
                    && text::read(s, line..at, text::WINDOW)?.iter().all(|byte| matches!(byte, b' ' | b'\t'));
                if !self.ends_the_pair(s, pair, at, own, &mut budget)? {
                    return Ok(None);
                }
                gap = if own { line..text::line(s, text::row(s, pair.close)?)?.start } else { at..pair.close };
            }
            // Two cursors in one pair can't both end it.
            if steps.last().is_some_and(|last| last.close >= pair.close || last.gap.end > gap.start) {
                return Ok(None);
            }
            removed += gap.end - gap.start;
            let Some(behind) = (pair.close + 1).checked_sub(removed) else { return Ok(None) };
            steps.push(StepOver { gap, close: pair.close, behind });
        }
        Ok(Some(steps))
    }

    /// Whether a closing bracket typed at `at` belongs to `pair` and not to
    /// something later in its block: nothing is open in between, and it stands
    /// in no comment or string. In a block too long to look through, one on a
    /// line of its own (`own`) does.
    fn ends_the_pair(&self, s: &Snapshot, pair: &FreshPair, at: u64, own: bool, budget: &mut u64) -> io::Result<bool> {
        let Some(open) = opening(pair.closing) else { return Ok(true) };
        let inside = pair.open + 1..at;
        let length = inside.end - inside.start;
        if length > text::WINDOW || length > *budget {
            return Ok(own);
        }
        *budget -= length;
        let (open, part) = self.syntax().open_at_end(&text::read(s, inside, text::WINDOW)?, (open, pair.closing));
        Ok(part == Part::Code && open == 0)
    }

    fn step_over(&mut self, close: u8, steps: Vec<StepOver>, at: Duration) -> io::Result<Damage> {
        let continuing = self.continues_burst(at);
        let edits: Vec<_> =
            steps.iter().filter(|step| !step.gap.is_empty()).map(|step| Edit::delete(step.gap.clone())).collect();
        // These closing characters are typed now.
        self.fresh_pairs.retain(|pair| steps.binary_search_by_key(&pair.close, |step| step.close).is_err());
        let place = |editor: &mut Self| {
            editor.cursors = steps.iter().map(|step| Cursor::caret(step.behind)).collect();
        };
        let damage = if edits.is_empty() {
            let old = self.cursor_rows()?;
            place(self);
            self.box_column = None;
            self.normalize();
            if continuing {
                // Typing on after the pair stays one undo step with it.
                self.burst = Some((at, self.cursors.clone()));
            } else {
                self.end_burst();
            }
            self.finish_damage(old, None)?
        } else {
            self.apply_and_place(edits, |editor| {
                place(editor);
                Ok(())
            })?
        };
        self.note_typed(&[close], Some(at), continuing);
        Ok(damage)
    }

    pub(super) fn continues_burst(&self, at: Duration) -> bool {
        self.burst.as_ref().is_some_and(|(previous, cursors)| {
            *cursors == self.cursors && at.checked_sub(*previous).is_some_and(|gap| gap <= BURST_GAP)
        })
    }

    /// Backspace takes both characters of a pair, if Kwil added the closing one.
    pub(super) fn empty_pair_at(&self, at: u64) -> bool {
        self.fresh_pair_around(at).is_some_and(|pair| pair.close == at && pair.open + 1 == at)
    }

    /// Whether Enter at `at` opens a block between braces just typed.
    pub(super) fn fresh_braces_at(&self, at: u64) -> bool {
        self.empty_pair_at(at) && self.fresh_pair_around(at).is_some_and(|pair| pair.closing == b'}')
    }

    /// Move each caret back by the bytes inserted after its place.
    pub(super) fn place_carets(&mut self, back: &[u64]) {
        if self.cursors.len() != back.len() {
            return;
        }
        for (cursor, back) in self.cursors.iter_mut().zip(back) {
            *cursor = Cursor::caret(cursor.head.saturating_sub(*back));
        }
        self.cursors_placed();
    }

    /// The history step and the typing burst end where the cursors are now.
    pub(super) fn cursors_placed(&mut self) {
        self.note_external_cursor_change();
        if self.compound.is_none()
            && let Some(entry) = self.undo.back_mut()
            && entry.after.revision == self.document.revision
        {
            entry.after.cursors.clone_from(&self.cursors);
            entry.after.primary = self.primary;
            entry.after.fresh_pairs.clone_from(&self.fresh_pairs);
        }
        if let Some((_, cursors)) = &mut self.burst {
            cursors.clone_from(&self.cursors);
        }
    }

    pub(super) fn follow_fresh_pairs(&mut self, plan: &[Edit]) {
        if self.fresh_pairs.is_empty() {
            return;
        }
        let mut shifts = vec![0_i128];
        for edit in plan {
            let shift = edit.insert.len() as i128 - (edit.range.end - edit.range.start) as i128;
            shifts.push(shifts[shifts.len() - 1] + shift);
        }
        self.fresh_pairs.retain_mut(|pair| {
            let moved = follow(plan, &shifts, pair.open).zip(follow(plan, &shifts, pair.close));
            moved.is_some_and(|(open, close)| {
                (pair.open, pair.close) = (open, close);
                true
            })
        });
    }

    /// A pair no cursor is in any more is ordinary text.
    pub(super) fn forget_left_pairs(&mut self) {
        let cursors = &self.cursors;
        let mut left = Vec::new();
        self.fresh_pairs.retain(|pair| {
            let inside = cursors.partition_point(|cursor| cursor.head <= pair.open);
            let stays = cursors.get(inside).is_some_and(|cursor| cursor.head <= pair.close);
            if !stays && pair.main {
                left.push(pair.closing);
            }
            stays
        });
        self.repeat_closes(&left);
    }

    /// What Vim repeats includes the closing characters nobody typed.
    fn repeat_closes(&mut self, closes: &[u8]) {
        if self.mode == Mode::Insert && !self.inserted.is_empty() {
            self.inserted.extend_from_slice(closes);
        }
    }
    pub(super) fn repeat_open_pairs(&mut self) {
        let closes: Vec<u8> = self.fresh_pairs.iter().filter(|pair| pair.main).map(|pair| pair.closing).collect();
        self.repeat_closes(&closes);
        self.fresh_pairs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(name: Option<&str>, content: &str) -> Editor {
        let mut editor = Editor::new(Document::new());
        editor.document.path = name.map(Into::into);
        editor.insert_text(content, Duration::ZERO).unwrap();
        editor.end_burst();
        editor
    }
    /// The text with `|` at every caret and `<`…`>` around every selection.
    fn shown(editor: &Editor) -> String {
        let mut bytes = Vec::new();
        editor.document.snapshot().write_to(&mut bytes).unwrap();
        for cursor in editor.cursors.iter().rev() {
            let selection = cursor.selection();
            if cursor.is_caret() {
                bytes.insert(selection.start as usize, b'|');
            } else {
                bytes.insert(selection.end as usize, b'>');
                bytes.insert(selection.start as usize, b'<');
            }
        }
        String::from_utf8(bytes).unwrap()
    }
    fn carets(editor: &mut Editor, at: &[u64]) {
        editor.set_cursors(at.iter().map(|&at| Cursor::caret(at)).collect(), 0).unwrap();
    }
    fn keys(editor: &mut Editor, text: &str, from: u64) {
        for (index, key) in text.chars().enumerate() {
            editor
                .type_text(&key.to_string(), Duration::from_secs(from) + Duration::from_millis(index as u64))
                .unwrap();
        }
    }

    #[test]
    fn pairs_close_are_typed_over_and_deleted_together() {
        for (open, close) in [("(", ")"), ("[", "]"), ("{", "}"), ("\"", "\""), ("'", "'"), ("`", "`")] {
            let mut editor = editor(Some("a.js"), "");
            keys(&mut editor, open, 1);
            assert_eq!(shown(&editor), format!("{open}|{close}"));
            keys(&mut editor, "x", 1);
            keys(&mut editor, close, 1);
            assert_eq!(shown(&editor), format!("{open}x{close}|"));
            keys(&mut editor, ";", 1);
            editor.undo().unwrap();
            assert_eq!(shown(&editor), "|", "typing through a pair is one undo step");
            editor.redo().unwrap();
            assert_eq!(shown(&editor), format!("{open}x{close};|"));

            let mut editor = self::editor(Some("a.js"), "");
            keys(&mut editor, open, 1);
            editor.delete(true, false).unwrap();
            assert_eq!(shown(&editor), "|");
            editor.undo().unwrap();
            assert_eq!(shown(&editor), format!("{open}|{close}"));
        }
        let mut editor = editor(Some("a.js"), "");
        keys(&mut editor, "f(a[1], {b: \"c\"})", 1);
        assert_eq!(shown(&editor), "f(a[1], {b: \"c\"})|", "nested pairs type through unchanged");
    }

    #[test]
    fn a_closing_character_that_was_already_there_is_not_typed_over() {
        let mut editor = editor(Some("a.js"), "f(g()");
        carets(&mut editor, &[4]);
        keys(&mut editor, ")", 1);
        assert_eq!(shown(&editor), "f(g()|)");
        // Leaving a fresh pair makes it ordinary text.
        let mut editor = self::editor(Some("a.js"), "a ");
        carets(&mut editor, &[2]);
        keys(&mut editor, "(", 1);
        carets(&mut editor, &[0]);
        carets(&mut editor, &[3]);
        keys(&mut editor, ")", 9);
        assert_eq!(shown(&editor), "a ()|)");
    }

    #[test]
    fn words_apostrophes_and_the_setting_keep_single_characters() {
        let typed = |name: Option<&str>, before: &str, key: &str, after: &str| {
            let mut editor = editor(name, &format!("{before}{after}"));
            carets(&mut editor, &[before.len() as u64]);
            keys(&mut editor, key, 1);
            shown(&editor)
        };
        assert_eq!(typed(Some("a.js"), "", "(", "word"), "(|word");
        assert_eq!(typed(Some("a.js"), "", "(", "日本"), "(|日本");
        assert_eq!(typed(Some("a.js"), "", "(", " word"), "(|) word");
        assert_eq!(typed(Some("a.js"), "", "(", "\r\n"), "(|)\r\n");
        assert_eq!(typed(Some("a.js"), "f(", "\"", ")"), "f(\"|\")");
        assert_eq!(typed(Some("a.js"), "don", "'", ""), "don'|");
        assert_eq!(typed(Some("a.js"), "é", "\"", ""), "é\"|");
        assert_eq!(typed(Some("a.js"), "\"\"", "\"", ""), "\"\"\"|", "a third quote starts no pair");
        assert_eq!(typed(Some("a.js"), "\\", "\"", ""), "\\\"|");
        for plain in [None, Some("notes.txt"), Some("README.md"), Some("Makefile"), Some("main.rs")] {
            assert_eq!(typed(plain, "", "'", ""), "'|", "{plain:?}");
            assert_eq!(typed(plain, "", "\"", ""), "\"|\"", "{plain:?}");
        }
        let mut editor = editor(Some("a.js"), "");
        editor.settings.editor.auto_close_brackets = false;
        keys(&mut editor, "(", 1);
        assert_eq!(shown(&editor), "(|");
    }

    #[test]
    fn backspace_takes_only_a_closing_character_that_was_added() {
        for (content, at, left) in [
            ("\"abc\"\"def\"", 5, "\"abc|\"def\""),
            ("'it''s'", 4, "'it|'s'"),
            ("\"\\\"\"", 3, "\"\\|\""),
            ("()", 1, "|)"),
        ] {
            let mut editor = editor(Some("a.js"), content);
            carets(&mut editor, &[at]);
            editor.delete(true, false).unwrap();
            assert_eq!(shown(&editor), left);
        }
    }

    /// Key presses, as terminals without paste events send them.
    fn press(editor: &mut Editor, text: &str) {
        for (index, key) in text.chars().enumerate() {
            if key == '\n' {
                editor.newline().unwrap();
            } else {
                let at = Duration::from_secs(1) + Duration::from_millis(index as u64);
                editor.type_text(&key.to_string(), at).unwrap();
            }
        }
    }

    #[test]
    fn two_cursors_in_one_block_type_the_brace_as_it_is() {
        for before in ["", "a long line in front, so that no position falls below zero\n"] {
            for (keys, add, result, next) in [
                ("{\n\n", "edit.addCursorAbove", "{\n    }|\n    }|\n}", "{\n    }x|\n    }x|\n}"),
                ("{\n", "edit.addCursorBelow", "{\n    }|\n}}|", "{\n    }x|\n}}x|"),
                ("({\n\n", "edit.addCursorAbove", "({\n    }|\n    }|\n})", "({\n    }x|\n    }x|\n})"),
            ] {
                let mut editor = editor(Some("a.js"), before);
                carets(&mut editor, &[before.len() as u64]);
                press(&mut editor, keys);
                editor.execute(add, &CommandArgs::default(), 1).unwrap();
                assert_eq!(editor.cursors.len(), 2);
                let start = shown(&editor);
                self::keys(&mut editor, "}", 50);
                let length = editor.document.buffer.len();
                assert!(editor.cursors.iter().all(|cursor| cursor.head <= length), "{:?}", editor.cursors);
                assert_eq!(shown(&editor), format!("{before}{result}"), "{keys:?} {start:?}");
                self::keys(&mut editor, "x", 60);
                assert_eq!(shown(&editor), format!("{before}{next}"));
                editor.undo().unwrap();
                editor.undo().unwrap();
                assert_eq!(shown(&editor), start);
            }
        }
    }

    #[test]
    fn a_brace_that_belongs_to_the_line_leaves_the_block_alone() {
        for (name, keys, result) in [
            ("a.js", "if (a) {\n// closes }", "if (a) {\n    // closes }|\n}"),
            ("a.js", "if (a) {\n/* closes }", "if (a) {\n    /* closes }|\n}"),
            ("a.js", "if (a) {\nb(); // it's\nc(); }", "if (a) {\n    b(); // it's\n    c(); }|"),
            ("a.js", "if (a) {\nx = /}/;", "if (a) {\n    x = /}/;|\n}"),
            ("a.js", "if (a) {\nreturn /}/;", "if (a) {\n    return /}/;|\n}"),
            ("a.js", "if (a) {\nx = b / 2; }", "if (a) {\n    x = b / 2; }|"),
            ("a.rs", "match c {\n'}' => 1,", "match c {\n    '}' => 1,|\n}"),
            ("a.rs", "match c {\n'\\'' | '}' => 1,", "match c {\n    '\\'' | '}' => 1,|\n}"),
            ("a.rs", "match c {\n'\"' => 1, '(' => 2 }", "match c {\n    '\"' => 1, '(' => 2 }|"),
            ("a.rs", "match c {\n'{' => 1 }", "match c {\n    '{' => 1 }|"),
            ("a.rs", "match c {\n'{' => 1,\n}", "match c {\n    '{' => 1,\n}|"),
            ("a.rs", "f {\nx::<'a>() }", "f {\n    x::<'a>() }|"),
            ("a.py", "{\n1: 2 # one }", "{\n    1: 2 # one }|\n}"),
            ("a.sh", "f() {\nrm b/*; }", "f() {\n    rm b/*; }|"),
            ("a.css", "a {\ncolor: red /* } */ }", "a {\n    color: red /* } */ }|"),
        ] {
            let mut editor = editor(Some(name), "");
            press(&mut editor, keys);
            assert_eq!(shown(&editor), result, "{name} {keys:?}");
        }
        // An opening brace in front of a word gets no partner, so the next
        // closing one is its own.
        let mut editor = editor(Some("a.js"), "");
        press(&mut editor, "if (a) {\nx = b: 1");
        carets(&mut editor, &[17]);
        press(&mut editor, "{");
        assert_eq!(shown(&editor), "if (a) {\n    x = {|b: 1\n}");
        editor.execute("motion.lineEnd", &CommandArgs::default(), 1).unwrap();
        press(&mut editor, "};");
        assert_eq!(shown(&editor), "if (a) {\n    x = {b: 1};|\n}");
        press(&mut editor, "\n}");
        assert_eq!(shown(&editor), "if (a) {\n    x = {b: 1};\n}|");
    }

    /// Type `block`, Enter and `statement`, then `opening` in front of the
    /// statement, and close first that one and then the block.
    fn closed_in_turn(block: &str, statement: &str, opening: &str) -> [String; 2] {
        let mut editor = editor(Some("a.js"), "");
        press(&mut editor, &format!("{block}\n{statement}"));
        let start = editor.primary_cursor().head - statement.len() as u64;
        carets(&mut editor, &[start]);
        // In front of a word it gets no partner.
        press(&mut editor, &format!("{opening}\n"));
        editor.execute("motion.lineEnd", &CommandArgs::default(), 1).unwrap();
        ["\n}", "\n}"].map(|keys| {
            press(&mut editor, keys);
            shown(&editor)
        })
    }
    #[test]
    fn a_brace_on_its_own_line_closes_the_if_in_front_of_a_statement() {
        let shown = closed_in_turn("function f() {", "doIt();", "if (x) {");
        assert_eq!(shown[0], "function f() {\n    if (x) {\n    doIt();\n    }|\n}");
        assert_eq!(shown[1], "function f() {\n    if (x) {\n    doIt();\n    }\n}|", "now the block's own one");
    }
    #[test]
    fn a_brace_on_its_own_line_closes_the_object_in_a_callback() {
        let shown = closed_in_turn("g(() => {", "a: 1", "return {");
        assert_eq!(shown[0], "g(() => {\n    return {\n    a: 1\n    }|\n})");
        assert_eq!(shown[1], "g(() => {\n    return {\n    a: 1\n    }\n}|)", "now the block's own one");
    }

    #[test]
    fn an_apostrophe_in_a_comment_stays_single() {
        for (name, keys, result) in [
            ("a.js", "// '90s", "// '90s|"),
            ("a.js", "x = 1; // '90s", "x = 1; // '90s|"),
            ("a.js", "/* '90s", "/* '90s|"),
            ("a.py", "# '90s", "# '90s|"),
            ("a.sql", "-- '90s", "-- '90s|"),
            ("a.js", "x = '//", "x = '//|'"),
            ("a.js", "x = \"//\" + '", "x = \"//\" + '|'"),
            ("a.js", "// x\n'", "// x\n'|'"),
            ("a.js", "// (", "// (|)"),
        ] {
            let mut editor = editor(Some(name), "");
            press(&mut editor, keys);
            assert_eq!(shown(&editor), result, "{name} {keys:?}");
        }
    }

    #[test]
    fn a_closing_brace_after_enter_meets_the_added_one() {
        for ending in [crate::DocumentLineEnding::Lf, crate::DocumentLineEnding::CrLf, crate::DocumentLineEnding::Cr] {
            let br = std::str::from_utf8(ending.bytes()).unwrap();
            for (keys, result) in [
                ("if (a) {\nb;\n}\n", "if (a) {\n    b;\n}\n|"),
                ("{ b; }", "{ b; }|"),
                ("{\nb; }", "{\n    b; }|"),
                ("{\n}", "{\n}|"),
                (
                    "{\n\"a\": {\n\"b\": [\n1\n]\n}\n}\n",
                    "{\n    \"a\": {\n        \"b\": [\n        1\n        ]\n    }\n}\n|",
                ),
            ] {
                let mut editor = editor(Some("a.js"), "");
                editor.document.line_ending = ending;
                press(&mut editor, keys);
                assert_eq!(shown(&editor), result.replace('\n', br), "{keys:?}");
            }
        }
        let mut two = editor(Some("a.js"), "x \ny ");
        carets(&mut two, &[2, 5]);
        press(&mut two, "{\nb;\n}");
        assert_eq!(shown(&two), "x {\n    b;\n}|\ny {\n    b;\n}|");
        two.undo().unwrap();
        assert_eq!(shown(&two), "x {\n    b;\n    |\n}\ny {\n    b;\n    |\n}", "one step back");
        // Text in between, or a brace that was there before, is not met.
        let mut other = editor(Some("a.js"), "{\n\n}");
        carets(&mut other, &[2]);
        press(&mut other, "}");
        assert_eq!(shown(&other), "{\n}|\n}");
    }

    #[test]
    fn undo_and_redo_inside_a_pair_keep_it_fresh() {
        let mut editor = editor(Some("a.js"), "");
        keys(&mut editor, "f(", 1);
        keys(&mut editor, "ab", 9);
        editor.undo().unwrap();
        assert_eq!(shown(&editor), "f(|)");
        keys(&mut editor, "x)", 20);
        assert_eq!(shown(&editor), "f(x)|");
        editor.undo().unwrap();
        editor.undo().unwrap();
        assert_eq!(shown(&editor), "|");
        assert!(editor.fresh_pairs.is_empty());
        editor.redo().unwrap();
        assert_eq!(shown(&editor), "f(|)");
        editor.delete(true, false).unwrap();
        assert_eq!(shown(&editor), "f|", "the pair is still known after redo");
    }

    #[test]
    fn the_apostrophe_follows_the_chosen_language() {
        for (name, language, result) in [
            (None, Some("javascript"), "'|'"),
            (Some("notes.txt"), Some("python"), "'|'"),
            (Some("a.js"), Some("rust"), "'|"),
            (Some("a.js"), Some("plaintext"), "'|"),
            (Some("a.vb"), None, "'|"),
        ] {
            let mut editor = editor(name, "");
            editor.set_typing_language(language);
            keys(&mut editor, "'", 1);
            assert_eq!(shown(&editor), result, "{name:?} {language:?}");
        }
    }

    #[test]
    fn vim_repeats_a_pair_the_cursor_left() {
        for (first, motion, second, repeated) in [
            ("f(x", "motion.lineEnd", ";", "f(x);"),
            ("f(ab", "motion.left", "", "f(ab)"),
            ("f(x)", "motion.left", "", "f(x)"),
        ] {
            let mut editor = editor(Some("a.js"), "");
            editor.execute("mode.insert", &CommandArgs::default(), 1).unwrap();
            keys(&mut editor, first, 1);
            editor.execute(motion, &CommandArgs::default(), 1).unwrap();
            keys(&mut editor, second, 9);
            editor.execute("mode.normal", &CommandArgs::default(), 1).unwrap();
            let end = editor.document.buffer.len();
            editor.insert_text("", Duration::ZERO).unwrap();
            carets(&mut editor, &[end]);
            editor.execute("edit.repeat", &CommandArgs::default(), 1).unwrap();
            assert_eq!(shown(&editor), format!("{repeated}{repeated}|"), "{first}");
        }
    }

    #[test]
    fn pasted_and_committed_text_stays_exact() {
        let mut editor = editor(Some("a.js"), "");
        editor.insert_text("(", Duration::from_secs(1)).unwrap();
        assert_eq!(shown(&editor), "(|");
        let args = CommandArgs { text: Some("[".into()), at: Duration::from_secs(2), ..Default::default() };
        editor.execute("edit.insert", &args, 1).unwrap();
        assert_eq!(shown(&editor), "([|");
        editor.execute("edit.insert", &CommandArgs { typed: true, ..args }, 1).unwrap();
        assert_eq!(shown(&editor), "([[|]");
    }

    #[test]
    fn an_opening_character_wraps_selections_and_keeps_them() {
        let mut editor = editor(Some("a.js"), "one 二 three");
        let cursors = [(0, 3), (7, 4), (8, 13)];
        editor
            .set_cursors(cursors.map(|(anchor, head)| Cursor { anchor, head, desired_column: None }).to_vec(), 1)
            .unwrap();
        keys(&mut editor, "(", 1);
        assert_eq!(shown(&editor), "(<one>) (<二>) (<three>)");
        assert_eq!((editor.primary_index(), editor.primary_cursor().head), (1, 7), "direction and primary stay");
        keys(&mut editor, "\"", 2);
        assert_eq!(shown(&editor), "(\"<one>\") (\"<二>\") (\"<three>\")");
        editor.undo().unwrap();
        editor.undo().unwrap();
        assert_eq!(shown(&editor), "<one> <二> <three>");
        editor.redo().unwrap();
        assert_eq!(shown(&editor), "(<one>) (<二>) (<three>)");
    }

    #[test]
    fn several_cursors_close_step_over_and_delete_together() {
        let mut editor = editor(Some("a.js"), "a \nb \nc x");
        carets(&mut editor, &[2, 5]);
        keys(&mut editor, "(1)", 1);
        assert_eq!(shown(&editor), "a (1)|\nb (1)|\nc x");
        editor.undo().unwrap();
        assert_eq!(shown(&editor), "a |\nb |\nc x");
        keys(&mut editor, "[", 5);
        editor.delete(true, false).unwrap();
        assert_eq!(shown(&editor), "a |\nb |\nc x");
        carets(&mut editor, &[2, 8]);
        keys(&mut editor, "(", 9);
        assert_eq!(shown(&editor), "a (|\nb \nc (|x", "one cursor before a word keeps all of them plain");
    }

    #[test]
    fn enter_between_fresh_braces_opens_an_indented_block() {
        for (ending, bytes) in [
            (crate::DocumentLineEnding::Lf, "\n"),
            (crate::DocumentLineEnding::CrLf, "\r\n"),
            (crate::DocumentLineEnding::Cr, "\r"),
        ] {
            let mut editor = editor(Some("a.js"), &format!("{bytes}  if x "));
            editor.document.line_ending = ending;
            keys(&mut editor, "{", 1);
            editor.newline().unwrap();
            assert_eq!(shown(&editor), format!("{bytes}  if x {{{bytes}      |{bytes}  }}"));
            keys(&mut editor, "y", 2);
            assert_eq!(shown(&editor), format!("{bytes}  if x {{{bytes}      y|{bytes}  }}"));
            editor.undo().unwrap();
            assert_eq!(shown(&editor), format!("{bytes}  if x {{{bytes}      |{bytes}  }}"));
            editor.undo().unwrap();
            assert_eq!(shown(&editor), format!("{bytes}  if x {{|}}"));
        }
        let mut tabs = editor(Some("a.js"), "\t");
        tabs.settings.editor.insert_spaces = false;
        keys(&mut tabs, "{", 1);
        tabs.newline().unwrap();
        assert_eq!(shown(&tabs), "\t{\n\t\t|\n\t}");
        let mut old = editor(Some("a.js"), "{}");
        carets(&mut old, &[1]);
        old.newline().unwrap();
        assert_eq!(shown(&old), "{\n|}", "braces that were already there stay ordinary text");
    }

    #[test]
    fn a_column_selection_past_short_lines_fills_them_up_without_a_pair() {
        let mut editor = editor(Some("a.js"), "abcd\nx");
        editor.column_selection(0, 4, 1, 4).unwrap();
        keys(&mut editor, "(", 1);
        assert_eq!(shown(&editor), "abcd(|\nx   (|");
    }

    #[test]
    fn vim_repeats_a_pair_as_it_looks() {
        let mut editor = editor(Some("a.js"), "a \nb ");
        carets(&mut editor, &[2]);
        editor.execute("mode.insert", &CommandArgs::default(), 1).unwrap();
        keys(&mut editor, "(x", 1);
        editor.execute("mode.normal", &CommandArgs::default(), 1).unwrap();
        carets(&mut editor, &[8]);
        editor.execute("edit.repeat", &CommandArgs::default(), 1).unwrap();
        let mut bytes = Vec::new();
        editor.document.snapshot().write_to(&mut bytes).unwrap();
        assert_eq!(bytes, b"a (x)\nb (x)");
    }

    #[test]
    fn thousands_of_cursors_keep_their_pairs() {
        let mut editor = editor(Some("a.js"), &"\n".repeat(MAX_CURSORS));
        carets(&mut editor, &(0..MAX_CURSORS as u64).collect::<Vec<_>>());
        keys(&mut editor, "(1)", 1);
        assert_eq!(editor.document.buffer.len(), 4 * MAX_CURSORS as u64);
        editor.undo().unwrap();
        assert_eq!(editor.document.buffer.len(), MAX_CURSORS as u64);
        assert!(editor.fresh_pairs.is_empty());
    }
}
