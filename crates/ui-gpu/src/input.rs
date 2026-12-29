//! Logical input translation. IME commits bypass shortcut interpretation.
use winit::keyboard::{Key, ModifiersState, NamedKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Command(&'static str),
    Text(String),
}

/// A clipboard shortcut in a one-line field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clip {
    Copy,
    Cut,
    Paste,
}

/// Ctrl+C / Ctrl+Insert copy, Ctrl+X cuts, Ctrl+V / Shift+Insert paste
/// (Cmd for Ctrl on macOS). Alt combinations are text (AltGr), not shortcuts.
pub fn clip_shortcut(key: &Key, mods: ModifiersState) -> Option<Clip> {
    let ctrl = mods.control_key() || mods.super_key();
    if mods.alt_key() {
        return None;
    }
    match key {
        Key::Named(NamedKey::Insert) if ctrl && !mods.shift_key() => Some(Clip::Copy),
        Key::Named(NamedKey::Insert) if mods.shift_key() && !ctrl => Some(Clip::Paste),
        Key::Character(c) if ctrl && !mods.shift_key() => match c.to_ascii_lowercase().as_str() {
            "c" => Some(Clip::Copy),
            "x" => Some(Clip::Cut),
            "v" => Some(Clip::Paste),
            _ => None,
        },
        _ => None,
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Byte offset of the previous word boundary at or before `cursor` (snapped to
/// a valid UTF-8 boundary). Skips non-word characters, then word characters.
pub(super) fn prev_word_boundary(text: &str, cursor: usize) -> usize {
    let mut end = cursor.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut iter = text[..end].char_indices().rev().peekable();
    while let Some(&(_, c)) = iter.peek() {
        if is_word_char(c) {
            break;
        }
        iter.next();
    }
    let mut start = 0;
    for (idx, c) in iter {
        if !is_word_char(c) {
            start = idx + c.len_utf8();
            break;
        }
        start = idx;
    }
    start
}

/// Byte offset of the next word boundary at or after `cursor` (snapped to a
/// valid UTF-8 boundary). Skips word characters, then non-word characters.
pub(super) fn next_word_boundary(text: &str, cursor: usize) -> usize {
    let mut start = cursor.min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut iter = text[start..].char_indices().peekable();
    let starts_in_word = iter.peek().is_some_and(|&(_, c)| is_word_char(c));
    if starts_in_word {
        while let Some(&(_, c)) = iter.peek() {
            if !is_word_char(c) {
                break;
            }
            iter.next();
        }
    } else {
        while let Some(&(_, c)) = iter.peek() {
            if is_word_char(c) {
                break;
            }
            iter.next();
        }
    }
    iter.peek().map_or(text.len(), |&(rel, _)| start + rel)
}

pub fn commit(text: String, path: &mut Option<String>, insert_mode: bool) -> Option<Action> {
    if let Some(path) = path {
        path.push_str(&text);
        None
    } else if insert_mode {
        Some(Action::Text(text))
    } else {
        None
    }
}

/// A key that does nothing without another one.
pub(super) fn modifier(key: &Key) -> bool {
    matches!(
        key,
        Key::Named(
            NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::Super
                | NamedKey::Meta
                | NamedKey::CapsLock
                | NamedKey::NumLock
                | NamedKey::ScrollLock
                | NamedKey::Fn
                | NamedKey::FnLock
        )
    )
}

pub fn translate(key: &Key, text: Option<&str>, mods: ModifiersState, composing: bool) -> Option<Action> {
    if composing {
        return None;
    }
    let ctrl = mods.control_key();
    let command = match key {
        Key::Character(c) if ctrl => match c.to_ascii_lowercase().as_str() {
            "z" if mods.shift_key() => "edit.redo",
            "z" => "edit.undo",
            "y" => "edit.redo",
            "a" => "edit.selectAll",
            "s" => "file.save",
            "c" => "edit.copy",
            "x" => "edit.cut",
            "v" => "edit.paste",
            _ => return None,
        },
        Key::Named(NamedKey::ArrowLeft) => {
            if ctrl {
                "motion.wordBackward"
            } else {
                "motion.left"
            }
        }
        Key::Named(NamedKey::ArrowRight) => {
            if ctrl {
                "motion.wordForward"
            } else {
                "motion.right"
            }
        }
        Key::Named(NamedKey::ArrowUp) => "motion.up",
        Key::Named(NamedKey::ArrowDown) => "motion.down",
        Key::Named(NamedKey::Home) => {
            if ctrl {
                "motion.firstLine"
            } else {
                "motion.smartHome"
            }
        }
        Key::Named(NamedKey::End) => {
            if ctrl {
                "motion.lastLine"
            } else {
                "motion.lineEnd"
            }
        }
        Key::Named(NamedKey::PageUp) => "motion.pageUp",
        Key::Named(NamedKey::PageDown) => "motion.pageDown",
        Key::Named(NamedKey::Backspace) => {
            if ctrl {
                "edit.deleteWordBackward"
            } else {
                "edit.backspace"
            }
        }
        Key::Named(NamedKey::Delete) => {
            if ctrl {
                "edit.deleteWordForward"
            } else {
                "edit.delete"
            }
        }
        Key::Named(NamedKey::Enter) if !ctrl && !mods.alt_key() => "edit.newline",
        Key::Named(NamedKey::Tab) if !ctrl && !mods.alt_key() => {
            if mods.shift_key() {
                "edit.outdent"
            } else {
                "edit.indent"
            }
        }
        _ if !ctrl && !mods.super_key() && !mods.alt_key() => {
            let text = text.filter(|text| !text.is_empty() && !text.chars().any(char::is_control))?;
            return Some(Action::Text(text.into()));
        }
        _ => return None,
    };
    Some(Action::Command(command))
}

pub fn chord(key: &Key, mods: ModifiersState) -> Option<kwil_core_commands::KeyChord> {
    use kwil_core_commands::{Key as K, KeyChord, Modifiers, NamedKey as N};
    let key = match key {
        Key::Character(text) => {
            let mut chars = text.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            K::Character(c)
        }
        Key::Named(key) if FUNCTION_KEYS.contains(key) => {
            K::Function((FUNCTION_KEYS.iter().position(|candidate| candidate == key)? + 1) as u8)
        }
        Key::Named(key) => K::Named(match key {
            NamedKey::Enter => N::Enter,
            NamedKey::Escape => N::Escape,
            NamedKey::Tab => N::Tab,
            NamedKey::Backspace => N::Backspace,
            NamedKey::Delete => N::Delete,
            NamedKey::Insert => N::Insert,
            NamedKey::Home => N::Home,
            NamedKey::End => N::End,
            NamedKey::PageUp => N::PageUp,
            NamedKey::PageDown => N::PageDown,
            NamedKey::ArrowLeft => N::Left,
            NamedKey::ArrowRight => N::Right,
            NamedKey::ArrowUp => N::Up,
            NamedKey::ArrowDown => N::Down,
            _ => return None,
        }),
        _ => return None,
    };
    Some(KeyChord::new(
        key,
        Modifiers {
            ctrl: mods.control_key(),
            alt: mods.alt_key(),
            shift: mods.shift_key(),
            super_key: mods.super_key(),
        },
    ))
}

pub fn is_function_key(key: &Key) -> bool {
    matches!(key, Key::Named(key) if FUNCTION_KEYS.contains(key))
}

const FUNCTION_KEYS: [NamedKey; 24] = [
    NamedKey::F1,
    NamedKey::F2,
    NamedKey::F3,
    NamedKey::F4,
    NamedKey::F5,
    NamedKey::F6,
    NamedKey::F7,
    NamedKey::F8,
    NamedKey::F9,
    NamedKey::F10,
    NamedKey::F11,
    NamedKey::F12,
    NamedKey::F13,
    NamedKey::F14,
    NamedKey::F15,
    NamedKey::F16,
    NamedKey::F17,
    NamedKey::F18,
    NamedKey::F19,
    NamedKey::F20,
    NamedKey::F21,
    NamedKey::F22,
    NamedKey::F23,
    NamedKey::F24,
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn function_chords_preserve_numbers_and_modifiers() {
        for (index, named) in FUNCTION_KEYS.into_iter().enumerate() {
            let chord = chord(&Key::Named(named), ModifiersState::CONTROL | ModifiersState::SHIFT).unwrap();
            assert_eq!(chord.key, kwil_core_commands::Key::Function(index as u8 + 1));
            assert!(chord.modifiers.ctrl && chord.modifiers.shift);
        }
        assert!(chord(&Key::Named(NamedKey::F25), ModifiersState::empty()).is_none());
    }
    #[test]
    fn ime_commit_targets_the_save_prompt_and_respects_normal_mode() {
        let mut path = Some("notes-".to_string());
        assert_eq!(commit("日本語.txt".into(), &mut path, true), None);
        assert_eq!(path.as_deref(), Some("notes-日本語.txt"));
        assert_eq!(commit("界".into(), &mut None, false), None);
        assert_eq!(commit("界".into(), &mut None, true), Some(Action::Text("界".into())));
    }
    #[test]
    fn printable_and_composed_text_are_never_shortcuts() {
        let key = Key::Character("é".into());
        assert_eq!(translate(&key, Some("é"), ModifiersState::empty(), false), Some(Action::Text("é".into())));
        assert_eq!(translate(&key, Some("é"), ModifiersState::empty(), true), None);
        assert_eq!(translate(&key, Some("é"), ModifiersState::CONTROL, false), None);
    }
    #[test]
    fn navigation_deletion_and_undo_are_edit_commands() {
        assert_eq!(
            translate(&Key::Named(NamedKey::Backspace), None, ModifiersState::CONTROL, false),
            Some(Action::Command("edit.deleteWordBackward"))
        );
        assert_eq!(
            translate(&Key::Character("z".into()), None, ModifiersState::CONTROL | ModifiersState::SHIFT, false),
            Some(Action::Command("edit.redo"))
        );
        assert_eq!(
            translate(&Key::Named(NamedKey::ArrowDown), None, ModifiersState::SHIFT, false),
            Some(Action::Command("motion.down"))
        );
    }
    #[test]
    fn field_clipboard_shortcuts() {
        let ctrl = ModifiersState::CONTROL;
        let shift = ModifiersState::SHIFT;
        let insert = Key::Named(NamedKey::Insert);
        assert_eq!(clip_shortcut(&Key::Character("c".into()), ctrl), Some(Clip::Copy));
        assert_eq!(clip_shortcut(&Key::Character("X".into()), ctrl), Some(Clip::Cut));
        assert_eq!(clip_shortcut(&Key::Character("v".into()), ctrl), Some(Clip::Paste));
        assert_eq!(clip_shortcut(&insert, ctrl), Some(Clip::Copy));
        assert_eq!(clip_shortcut(&insert, shift), Some(Clip::Paste));
        assert_eq!(clip_shortcut(&insert, ModifiersState::empty()), None);
        // AltGr text and Ctrl+Shift chords are not clipboard shortcuts.
        assert_eq!(clip_shortcut(&Key::Character("c".into()), ctrl | ModifiersState::ALT), None);
        assert_eq!(clip_shortcut(&Key::Character("v".into()), ctrl | shift), None);
        assert_eq!(clip_shortcut(&Key::Character("v".into()), ModifiersState::empty()), None);
    }

    #[test]
    fn word_boundaries_handle_ascii_punctuation_and_unicode() {
        let s = "hello  world_2! foo";
        assert_eq!(prev_word_boundary(s, s.len()), 16);
        assert_eq!(prev_word_boundary(s, 16), 7);
        assert_eq!(prev_word_boundary(s, 7), 0);
        assert_eq!(prev_word_boundary(s, 0), 0);
        assert_eq!(next_word_boundary(s, 0), 5);
        assert_eq!(next_word_boundary(s, 5), 7);
        assert_eq!(next_word_boundary(s, 7), 14);
        assert_eq!(next_word_boundary(s, 14), 16);
        assert_eq!(next_word_boundary(s, s.len()), s.len());
        let u = "café 日本語";
        assert_eq!(prev_word_boundary(u, u.len()), "café ".len());
        assert_eq!(next_word_boundary(u, 0), "café".len());
    }
}
