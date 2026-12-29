use super::*;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Fake {
    directory: PathBuf,
    script: PathBuf,
}
impl Fake {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "kwil-format-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        let script = directory.join(if cfg!(windows) { "fake.ps1" } else { "fake.sh" });
        #[cfg(windows)]
        let source = r#"param([string]$mode, [int]$first=0, [int]$last=0)
$text = [Console]::In.ReadToEnd()
if ($mode -eq 'fail') { exit 7 }
if ($mode -eq 'wait') { Start-Sleep -Seconds 4 }
if ($mode -eq 'range') {
  $line = 0
  foreach ($match in [regex]::Matches($text, '[^\n]*\n|[^\n]+$')) {
    $line++
    $value = $match.Value
    if ($line -ge $first -and $line -le $last) { $value = $value.Replace('bad', 'good') }
    [Console]::Out.Write($value)
  }
} else { [Console]::Out.Write($text.Replace('bad', 'good')) }
"#;
        #[cfg(not(windows))]
        let source = r#"case "$1" in
fail) exit 7 ;;
wait) sleep 4 ;;
range) sed "${2},${3}s/bad/good/g"; exit ;;
esac
sed 's/bad/good/g'
"#;
        std::fs::write(&script, source).unwrap();
        Self { directory, script }
    }
    fn config(&self, mode: &str) -> Formatter {
        #[cfg(windows)]
        let (executable, mut args) = (
            "powershell.exe",
            vec!["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
        #[cfg(not(windows))]
        let (executable, mut args) = ("/bin/sh", Vec::new());
        args.extend([self.script.to_string_lossy().into_owned(), mode.into()]);
        Formatter {
            executable: executable.into(),
            args,
            range_args: vec!["{start_line}".into(), "{end_line}".into()],
            // Generous: several PowerShell starts in parallel on a busy runner.
            timeout_ms: 60_000,
        }
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.script);
        let _ = std::fs::remove_dir(&self.directory);
    }
}
fn editor(text: &str) -> Editor {
    let mut editor = Editor::new(Document::new());
    editor.insert_text(text, Duration::ZERO).unwrap();
    editor
}
fn bytes(editor: &Editor) -> Vec<u8> {
    let mut output = Vec::new();
    editor.document().snapshot().write_to(&mut output).unwrap();
    output
}

fn json_selection_boundaries(ending: &str, end_at_line_start: bool) {
    let prefix = format!("[{ending}{{\"keep\": [3,2]}},{ending}");
    let selected = format!(" \t{{  \"target\": [1,2] }}\t {ending}");
    let suffix = format!("]{ending}");
    let input = format!("{prefix}{selected}{suffix}");
    let mut editor = editor(&input);
    editor.settings.editor.tab_size = 2;
    let end = prefix.len() + if end_at_line_start { selected.len() } else { selected.find('}').unwrap() + 1 };
    assert_eq!(editor.position_at(end as u64).unwrap().1 == 0, end_at_line_start);
    let cursors = vec![Cursor { anchor: prefix.len() as u64, head: end as u64, desired_column: None }];
    editor.set_cursors(cursors.clone(), 0).unwrap();
    editor.apply_formatting(true, Some("json".into())).unwrap();
    let object = "{\n  \"target\": [\n    1,\n    2\n  ]\n}".replace('\n', ending);
    let expected = format!("{prefix} \t{object}\t {ending}{suffix}");
    assert_eq!(bytes(&editor), expected.as_bytes(), "preserve the selected line's exact boundary whitespace");
    editor.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), input.as_bytes());
    assert_eq!(editor.cursors(), cursors);
    editor.execute("edit.redo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), expected.as_bytes());
}

#[test]
fn formatting_selection_boundary_ending_at_line_start_preserves_lf_and_crlf() {
    for ending in ["\n", "\r\n"] {
        json_selection_boundaries(ending, true);
    }
}

#[test]
fn formatting_selection_boundary_ending_mid_line_preserves_whitespace_and_line_ending() {
    for ending in ["\n", "\r\n"] {
        json_selection_boundaries(ending, false);
    }
}

#[test]
fn only_changed_lines_are_replaced_in_every_line_ending() {
    let parts = |old: &str, new: &str| -> Vec<(String, String)> {
        let text = |text: &str, range: Range<usize>| text[range].to_owned();
        changed_lines(old.as_bytes(), new.as_bytes())
            .into_iter()
            .map(|(left, right)| (text(old, left), text(new, right)))
            .collect()
    };
    let owned = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs.iter().map(|(old, new)| ((*old).into(), (*new).into())).collect()
    };
    for end in ["\n", "\r\n", "\r"] {
        let text = |lines: &[&str]| lines.join(end);
        let changed = parts(&text(&["a", "b", "c", "d", ""]), &text(&["a", "B", "c", "d", "e", ""]));
        assert_eq!(changed, owned(&[(&format!("b{end}"), &format!("B{end}")), ("", &format!("e{end}"))]), "{end:?}");
        assert_eq!(parts(&text(&["a", "b"]), &text(&["a", "b", ""])), owned(&[("b", &format!("b{end}"))]));
    }
    assert_eq!(parts("", "a\n"), owned(&[("", "a\n")]));
    assert_eq!(parts("a\n", ""), owned(&[("a\n", "")]));
}

#[test]
fn formatting_external_is_one_undoable_edit() {
    let fake = Fake::new();
    let mut editor = editor("bad bad\n");
    editor.settings.formatters.insert("custom".into(), fake.config("all"));
    editor.apply_formatting(false, Some("custom".into())).unwrap();
    assert_eq!(bytes(&editor), b"good good\n");
    editor.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), b"bad bad\n");
    editor.execute("edit.redo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), b"good good\n");
}

#[test]
fn formatting_external_handles_unicode_at_eof_without_a_newline() {
    let fake = Fake::new();
    let mut editor = editor("bad😀");
    editor.settings.formatters.insert("custom".into(), fake.config("all"));
    editor.apply_formatting(false, Some("custom".into())).unwrap();
    assert_eq!(String::from_utf8(bytes(&editor)).unwrap().trim_end(), "good😀");
    editor.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), "bad😀".as_bytes());
}

#[test]
fn formatting_selection_expands_to_lines_and_preserves_crlf_and_unicode() {
    let fake = Fake::new();
    let input = "bad 😀\r\nbad selected\r\nbad outside\r\n";
    let mut editor = editor(input);
    let start = input.find("selected").unwrap() as u64;
    editor.set_cursors(vec![Cursor { anchor: start, head: start + 2, desired_column: None }], 0).unwrap();
    editor.settings.formatters.insert("custom".into(), fake.config("range"));
    editor.apply_formatting(true, Some("custom".into())).unwrap();
    assert_eq!(bytes(&editor), "bad 😀\r\ngood selected\r\nbad outside\r\n".as_bytes());
    editor.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
    assert_eq!(bytes(&editor), input.as_bytes());
}

#[test]
fn formatting_refuses_outside_edits_missing_tools_failures_and_timeouts() {
    let fake = Fake::new();
    for mode in ["all", "fail", "wait", "missing", "no-ranges"] {
        let mut editor = editor("bad first\nbad selected\nbad last\n");
        let before = bytes(&editor);
        editor.set_cursors(vec![Cursor { anchor: 12, head: 13, desired_column: None }], 0).unwrap();
        let mut config = fake.config(mode);
        match mode {
            "wait" => config.timeout_ms = 30,
            "missing" => {
                config.executable = fake.directory.join("missing-formatter.exe").to_string_lossy().into_owned()
            }
            "no-ranges" => config.range_args.clear(),
            _ => {}
        }
        editor.settings.formatters.insert("custom".into(), config);
        let message = editor.apply_formatting(true, Some("custom".into())).unwrap_err().to_string();
        assert!(
            message.contains(match mode {
                "all" => "outside the selection",
                "fail" => "exited with",
                "wait" => "timed out",
                "missing" => "formatters.custom.executable",
                _ => "formatters.custom.range_args",
            }),
            "{mode}: {message}"
        );
        assert_eq!(bytes(&editor), before);
    }
}

#[test]
fn formatting_defaults_and_missing_configuration_are_clear() {
    assert_eq!(default_formatter("rust").unwrap().executable, "rustfmt");
    assert!(default_formatter("rust").unwrap().range_args.is_empty());
    assert_eq!(default_formatter("python").unwrap().executable, "black");
    assert_eq!(default_formatter("javascript").unwrap().executable, "prettier");
    let mut unknown = editor("plain text\n");
    assert!(
        unknown
            .apply_formatting(false, Some("unknown".into()))
            .unwrap_err()
            .to_string()
            .contains("formatters.unknown.executable")
    );
    let mut json = editor("{\"a\":1}\n");
    json.apply_formatting(false, Some("json".into())).unwrap();
    let formatted = bytes(&json);
    assert!(String::from_utf8(formatted.clone()).unwrap().contains("    \"a\": 1"));
    let revision = json.document().revision();
    json.apply_formatting(false, Some("json".into())).unwrap();
    assert_eq!(bytes(&json), formatted);
    assert_eq!(json.document().revision(), revision, "unchanged output must not create an edit");
    assert!(json.apply_formatting(true, Some("json".into())).unwrap_err().to_string().contains("Select the lines"));
}

/// Lines of a formatted number array: many lines, few different ones.
fn number_lines(count: usize) -> Vec<String> {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % 8
    };
    let lines = ["0,", "1,", "{", "}", "},", "\"a\": 0,", "[", "],"];
    (0..count).map(|_| format!("    {}", lines[next()])).collect()
}
fn rebuilt(old: &str, new: &str, parts: &[(Range<usize>, Range<usize>)]) -> String {
    let (mut text, mut at) = (String::new(), 0);
    for (left, right) in parts {
        text += &old[at..left.start];
        text += &new[right.clone()];
        at = left.end;
    }
    text + &old[at..]
}

#[test]
fn long_number_arrays_are_compared_at_once() {
    let lines = number_lines(130_000);
    let old = lines.join("\n");
    let every = |step: usize, change: &dyn Fn(&str) -> String| {
        let line = |(n, line): (usize, &String)| if n % step == 0 { change(line) } else { line.clone() };
        lines.iter().enumerate().map(line).collect::<Vec<_>>().join("\n")
    };
    let texts = [
        ("every second indentation", every(2, &|line| format!(" {line}")), 1),
        ("one indentation in 100", every(100, &|line| format!("  {line}")), 1_300),
        ("one indentation in 40", every(40, &|line| format!("  {line}")), 1),
        ("every indentation", every(1, &|line| line.trim_start().to_owned()), 1),
        ("other numbers", every(2, &|line| format!("{line}5,")), 1),
        ("two far places", every(129_000, &|line| format!("{line} 5,")), 1),
    ];
    for (name, new, parts) in texts {
        let start = std::time::Instant::now();
        let found = changed_lines(old.as_bytes(), new.as_bytes());
        // Seconds even on a slow machine; an unbounded comparison takes far longer.
        assert!(start.elapsed() < Duration::from_secs(3), "{name}: {:?}", start.elapsed());
        assert_eq!(found.len(), parts, "{name}");
        assert_eq!(rebuilt(&old, &new, &found), new, "{name}");
    }
}

/// Put `<` and `>` around the selection, or `|` at the caret.
fn shown(editor: &Editor) -> String {
    let mut text = String::from_utf8(bytes(editor)).unwrap();
    let cursor = editor.primary_cursor();
    if cursor.is_caret() {
        text.insert(cursor.head as usize, '|');
    } else {
        text.insert(cursor.selection().end as usize, '>');
        text.insert(cursor.selection().start as usize, '<');
    }
    text
}

#[test]
fn the_caret_and_the_selection_stay_where_they_were() {
    for ending in ["\n", "\r\n", "\r"] {
        for (before, after) in [
            // On changed lines: at the same text, or as far into the indentation.
            ("{\n  \"a|\": 1,\n    \"b\": 2\n}\n", "{\n    \"a|\": 1,\n    \"b\": 2\n}\n"),
            ("{\n  |\"a\": 1,\n    \"b\": 2\n}\n", "{\n  |  \"a\": 1,\n    \"b\": 2\n}\n"),
            ("{\n|  \"a\": 1,\n    \"b\": 2\n}\n", "{\n|    \"a\": 1,\n    \"b\": 2\n}\n"),
            ("{\n        | \"a\": 1,\n    \"b\": 2\n}\n", "{\n    |\"a\": 1,\n    \"b\": 2\n}\n"),
            ("{\n  \"a\": 1,|\n    \"b\": 2\n}\n", "{\n    \"a\": 1,|\n    \"b\": 2\n}\n"),
            ("{\"a\":1,\"b|\":2}\n", "{\n    \"a\": 1,\n    \"b|\": 2\n}\n"),
            ("{\n    \"a\":\n  7|\n}\n", "{\n    \"a\": 7|\n}\n"),
            ("{\n\"a\": 1,\n|\n\n    \"b\": 2\n}\n", "{\n    \"a\": 1,\n|    \"b\": 2\n}\n"),
            // Below a changed line, and on the last, empty line.
            ("{\n  \"a\": 1,\n |   \"b\": 2\n}\n", "{\n    \"a\": 1,\n |   \"b\": 2\n}\n"),
            ("{\n  \"a\": 1\n}\n|", "{\n    \"a\": 1\n}\n|"),
            // Selections on an untouched line, a changed line, and across both.
            ("{\n  \"a\": 1,\n    \"<b>\": 2\n}\n", "{\n    \"a\": 1,\n    \"<b>\": 2\n}\n"),
            ("{\n  <\"a\">: 1,\n    \"b\": 2\n}\n", "{\n  <  \"a\">: 1,\n    \"b\": 2\n}\n"),
            ("{\n  \"<a\": 1,\n    \"b\"> : 2\n}\n", "{\n    \"<a\": 1,\n    \"b\">: 2\n}\n"),
        ] {
            let (before, after) = (before.replace('\n', ending), after.replace('\n', ending));
            let place = |mark: char| before.find(mark).map(|at| at as u64);
            let cursor = match (place('|'), place('<'), place('>')) {
                (Some(at), ..) => Cursor::caret(at),
                (_, Some(start), Some(end)) => Cursor { anchor: end - 1, head: start, desired_column: None },
                _ => unreachable!(),
            };
            let mut editor = editor(&before.replace(['|', '<', '>'], ""));
            editor.set_cursors(vec![cursor.clone()], 0).unwrap();
            editor.apply_formatting(false, Some("json".into())).unwrap();
            assert_eq!(shown(&editor), after, "from {before:?}");
            let placed = editor.cursors().to_vec();
            assert!(cursor.is_caret() || placed[0].head < placed[0].anchor, "the caret end of a selection stays");
            editor.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
            assert_eq!(editor.cursors(), [cursor]);
            editor.execute("edit.redo", &CommandArgs::default(), 1).unwrap();
            assert_eq!(editor.cursors(), placed, "redo puts them there again");
        }
    }
}

#[test]
fn every_caret_stays_on_its_line_when_a_formatter_changes_characters() {
    let old = "let a = 'x'\nlet b = f(a,\n  b)\nlet c = 1;;\n\nlet d = 'y'\n";
    let new = "let a = \"x\";\nlet b = f(\n  a,\n  b,\n);\nlet c = 1;\n\nlet d = \"y\";\n";
    let parts = changed_lines(old.as_bytes(), new.as_bytes());
    let place = |text: &str, wanted: &str| text.find(wanted).unwrap() + wanted.len();
    let names = ["let a", "x", "let b", "f(", "let c", "= 1", "\n\n", "let d", "y"];
    let places: Vec<_> = names.iter().map(|name| place(old, name)).collect();
    let wanted: Vec<_> = names.iter().map(|name| place(new, name)).collect();
    assert_eq!(follow(old.as_bytes(), new.as_bytes(), &parts, &places), wanted);
}

#[test]
fn random_texts_are_rebuilt_from_their_changed_lines() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let mut several = 0;
    for case in 0..3_000 {
        let ends = ["\n", "\r\n", "\r", "\n\n", "\r\r\n"];
        let end = next(3);
        let mut text = |only_blanks: bool| {
            let (mut old, mut new) = (String::new(), String::new());
            for _ in 0..next(12) {
                let line = ["", "a", "b", "é", "}", "a b", "日本"][next(7)];
                let ending = if next(4) == 0 { ends[next(5)] } else { ends[end] };
                old += &format!("{}{line}{ending}", ["", " ", "\t"][next(3)]);
                new += &match next(if only_blanks { 4 } else { 7 }) {
                    0 => format!("  {line}{ending}"),
                    1 => format!("{line}{ending}{ending}"),
                    2 => line.to_owned(),
                    3 | 4 => format!("{line}{ending}"),
                    5 => format!("{line};{ending}"),
                    _ => String::new(),
                };
            }
            (old, new)
        };
        let (old, new) = text(case % 2 == 0);
        let parts = changed_lines(old.as_bytes(), new.as_bytes());
        several += usize::from(parts.len() > 1);
        assert_eq!(rebuilt(&old, &new, &parts), new, "{old:?}");
        let places: Vec<_> = (0..=old.len()).filter(|at| old.is_char_boundary(*at)).collect();
        let moved = follow(old.as_bytes(), new.as_bytes(), &parts, &places);
        assert!(moved.is_sorted(), "{old:?} to {new:?}: {moved:?}");
        for (from, to) in places.into_iter().zip(moved) {
            assert!(new.is_char_boundary(to), "{old:?} to {new:?}: {from} to {to}");
            let content = |text: &str| text.chars().filter(|c| !c.is_ascii_whitespace()).collect::<String>();
            if case % 2 == 0 {
                assert_eq!(content(&old[..from]), content(&new[..to]), "{old:?} to {new:?}: {from} to {to}");
            }
        }
    }
    assert!(several > 500, "{several}");
}
