//! Native hex body adapter. The host resolves its effective Hex-context
//! keymap first; only unsuppressed/unbound keys reach this body fallback.
//! Use the existing monospace Font and theme. No worker submission or reads
//! occur during draw. Call Session::set_rows on layout changes, request a page
//! after bind/scroll/resize/edit completion, and damage only body/status.
//! `key` returns None only for closed hex or explicit ROOT chrome shortcuts.
//! Consume all other body input, including unsupported commands and releases.
//! Route IME/paste with the Source + input_epoch captured at input origin;
//! focus loss calls cancel_input. Never feed committed IME twice as key text.
//! ROOT routes palette/menu command ids for edits through `command` too.
use super::{Font, Rect, bg, draw_text, fg, theme_ui};
use crate::canvas::Canvas;
use kwil_core_commands::theme::UiRole;
use kwil_view_model::{
    Damage,
    hex::{ASCII_COLUMN, hex_column},
    hex_session::{Input, Outcome, Session, Source},
};
use winit::keyboard::{Key, ModifiersState, NamedKey};

fn dispatch(session: &mut Session, input: Input<'_>) -> Result<Outcome, String> {
    let source = session.source().ok_or("Hex view is closed")?;
    session.input(source, session.input_epoch(), input).map_err(|e| e.to_string())
}
pub(super) fn key(session: &mut Session, key: &Key, mods: ModifiersState) -> Option<Result<Outcome, String>> {
    if !session.is_open() {
        return None;
    }
    let command = mods.control_key() || mods.super_key();
    let extend = mods.shift_key();
    let input = match key {
        Key::Character(text) if command => match text.to_ascii_lowercase().as_str() {
            "z" if extend => Some(Input::Redo),
            "z" => Some(Input::Undo),
            "y" => Some(Input::Redo),
            "a" => Some(Input::SelectAll),
            "g" => Some(Input::BeginGoto),
            "f" => Some(Input::BeginFind),
            "c" => Some(Input::Copy),
            // ROOT handles save/open/new/close, palette and tab switching.
            // Ctrl+V/C require explicit ROOT hex clipboard hooks; otherwise
            // consume them here, never fall through to hidden text clipboard.
            "s" | "o" | "n" | "w" | "p" => return None,
            _ => None,
        },
        Key::Named(NamedKey::Tab) if command => return None,
        Key::Named(NamedKey::ArrowLeft) => Some(Input::Move { bytes: -1, extend }),
        Key::Named(NamedKey::ArrowRight) => Some(Input::Move { bytes: 1, extend }),
        Key::Named(NamedKey::ArrowUp) => Some(Input::Move { bytes: -16, extend }),
        Key::Named(NamedKey::ArrowDown) => Some(Input::Move { bytes: 16, extend }),
        Key::Named(NamedKey::PageUp) => {
            Some(Input::Move { bytes: -(session.view().rows().max(1) as i64 * 16), extend })
        }
        Key::Named(NamedKey::PageDown) => Some(Input::Move { bytes: session.view().rows().max(1) as i64 * 16, extend }),
        Key::Named(NamedKey::Home) => Some(Input::Home { document: command, extend }),
        Key::Named(NamedKey::End) => Some(Input::End { document: command, extend }),
        Key::Named(NamedKey::Tab) => Some(Input::ToggleColumn),
        Key::Named(NamedKey::Enter) if session.prompt_open() => Some(Input::Accept),
        Key::Named(NamedKey::Insert) => Some(Input::ToggleInsert),
        Key::Named(NamedKey::Delete) => Some(Input::Delete { backwards: false }),
        Key::Named(NamedKey::Backspace) => Some(Input::Delete { backwards: true }),
        Key::Named(NamedKey::Escape) => Some(Input::Cancel),
        Key::Character(text) if !command && !mods.alt_key() => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(digit), None) if digit.is_ascii() => Some(Input::Digit(digit)),
                _ => None,
            }
        }
        _ => None,
    };
    Some(input.map_or_else(|| Ok(Outcome::default()), |input| dispatch(session, input)))
}
pub(super) fn command(session: &mut Session, id: &str, extend: bool) -> Option<Result<Outcome, String>> {
    if !session.is_open() {
        return None;
    }
    let input = kwil_view_model::hex_session::command_input(id, session.view().rows(), extend);
    if let Some(input) = input {
        return Some(dispatch(session, input));
    }
    // Unknown body commands are consumed; only explicit chrome leaves hex.
    if id.starts_with("file.")
        || id.starts_with("tab.")
        || id.starts_with("palette.")
        || id.starts_with("settings.")
        || id == "view.toggleHex"
    {
        return None;
    }
    Some(Ok(Outcome::default()))
}
pub(super) fn text(session: &mut Session, source: Source, epoch: u64, text: &str) -> Result<Outcome, String> {
    let mut chars = text.chars();
    let input = match (chars.next(), chars.next()) {
        (Some(digit), None) => Input::Digit(digit),
        _ => Input::Paste(text),
    };
    session.input(source, epoch, input).map_err(|e| e.to_string())
}
pub(super) fn paste(session: &mut Session, source: Source, epoch: u64, text: &str) -> Result<Outcome, String> {
    session.input(source, epoch, Input::Paste(text)).map_err(|e| e.to_string())
}
pub(super) fn mouse(
    session: &mut Session,
    body: Rect,
    font: &Font,
    at: (usize, usize),
    extend: bool,
) -> Option<Result<Outcome, String>> {
    if !session.is_open() || !body.contains(at) {
        return None;
    }
    let visual_row = (at.1 - body.y) / font.ch.max(1);
    if visual_row == 0 {
        return None;
    }
    Some(dispatch(session, Input::Click { row: visual_row - 1, column: (at.0 - body.x) / font.cw.max(1), extend }))
}
pub(super) fn wheel(session: &mut Session, rows: i64) -> Result<Outcome, String> {
    dispatch(session, Input::Scroll(rows))
}
/// Body-local retained buffer, excluding status/scrollbars. Stale pages paint
/// blank; ROOT never paints ordinary source bytes behind an active hex body.
pub(super) struct Paint<'a> {
    pub current: Option<Source>,
    pub horizontal: usize,
    pub read_only: bool,
    pub damage: &'a Damage,
}
/// Fixed 00..0F header aligned to `hex::hex_column` and `hex::ASCII_COLUMN`.
fn header_text() -> &'static str {
    static HEADER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HEADER.get_or_init(|| {
        let mut out = String::with_capacity(ASCII_COLUMN + 16);
        out.push_str("Offset            ");
        for byte in 0..16u8 {
            if byte == 8 {
                out.push(' ');
            }
            use std::fmt::Write;
            write!(out, "{byte:02X} ").expect("String write cannot fail");
        }
        out.push_str(" | ASCII");
        out
    })
}

/// Apply the hex scroll copy to this body-local retained buffer, then paint
/// only damaged/exposed rows. ROOT forwards the same copy/dirty rectangles to
/// the backend present; it must not copy this buffer a second time.
/// The retained body host can combine borrowed, independently charged damage
/// without copying either row allocation. Scroll is supplied only once.
pub(super) fn draw_borrowed(
    session: &Session,
    pixels: &mut [u32],
    stride: usize,
    font: &mut Font,
    paint: Paint<'_>,
    dirty: impl Fn(usize) -> bool,
) -> bool {
    let Paint { current, horizontal, read_only, damage } = paint;
    if !session.is_open() {
        return false;
    }
    let (cw, ch) = (font.cw.max(1), font.ch.max(1));
    if stride == 0 {
        return true;
    }
    let (columns, height) = (stride / cw, pixels.len() / stride);
    let total_rows = height / ch;
    let rows = total_rows.saturating_sub(1).min(session.view().rows());
    let full = damage.full || current != session.source();
    if full {
        pixels.fill(bg());
    }
    if !full && damage.scroll != 0 {
        let shift = damage.scroll.unsigned_abs() as usize;
        if shift < rows {
            let start = ch * stride;
            let count = shift * ch * stride;
            let end = (1 + rows) * ch * stride;
            if damage.scroll > 0 {
                pixels.copy_within(start + count..end, start);
            } else {
                pixels.copy_within(start..end - count, start + count);
            }
        }
    }
    let theme = theme_ui::chrome();
    let header_bg = super::chrome::mix(bg(), fg(), 0x0e);
    let header_fg = super::chrome::mix(bg(), fg(), 0x98);
    let separator = super::chrome::mix(bg(), fg(), 0x1c);
    let selected_bg = theme_ui::rgb(&theme, UiRole::Selection);
    let paired_bg = super::chrome::mix(bg(), theme_ui::rgb(&theme, UiRole::Accent), 0x30);
    let draw_separators = |pixels: &mut [u32], y: usize, h: usize| {
        for col in [17usize, 42usize] {
            if let Some(screen) = col.checked_sub(horizontal) {
                let x = screen * cw + cw / 2;
                if x < stride {
                    Canvas::new(pixels, stride).fill(Rect { x, y, w: 1, h }, separator);
                }
            }
        }
    };
    if total_rows > 0 {
        let header = header_text();
        Canvas::new(pixels, stride).fill(Rect { x: 0, y: 0, w: stride, h: ch }, header_bg);
        draw_text(
            pixels,
            stride,
            font,
            0,
            0,
            header.as_bytes().get(horizontal..).unwrap_or_default(),
            columns,
            header_fg,
            header_bg,
        );
        draw_separators(pixels, 0, ch);
        Canvas::new(pixels, stride).fill(Rect { x: 0, y: ch.saturating_sub(1), w: stride, h: 1 }, separator);
    }
    let selection = session.view().selection();
    let view = session.view();
    let cursor_offset = (current == session.source()).then_some(view.cursor());
    for index in 0..rows {
        if !full && !dirty(index) {
            continue;
        }
        let y = (index + 1) * ch;
        Canvas::new(pixels, stride).fill(Rect { x: 0, y, w: stride, h: ch }, bg());
        let Some(row) = session.row(current, index) else {
            draw_separators(pixels, y, ch);
            continue;
        };
        let line = row.text();
        draw_text(
            pixels,
            stride,
            font,
            0,
            y,
            line.as_bytes().get(horizontal..).unwrap_or_default(),
            columns,
            fg(),
            bg(),
        );
        for (byte, _) in row.bytes.iter().enumerate() {
            let abs = row.offset + byte as u64;
            let is_selected = selection.contains(&abs);
            let is_cursor = cursor_offset == Some(abs);
            if !is_selected && !is_cursor {
                continue;
            }
            let fill = if is_selected { selected_bg } else { paired_bg };
            for (column, width) in [(hex_column(byte), 2), (ASCII_COLUMN + byte, 1)] {
                let Some(screen) = column.checked_sub(horizontal) else {
                    continue;
                };
                if screen + width > columns {
                    continue;
                }
                let text_slice = line.as_bytes().get(column..column + width).unwrap_or_default();
                Canvas::new(pixels, stride).fill(Rect { x: screen * cw, y, w: width * cw, h: ch }, fill);
                draw_text(pixels, stride, font, screen * cw, y, text_slice, width, fg(), fill);
            }
        }
        draw_separators(pixels, y, ch);
    }
    // Caret and pending high digit are scalar UI state; no page read needed.
    if !read_only
        && current == session.source()
        && let Some(row) = (view.cursor() / 16).checked_sub(view.top()).filter(|&r| r < rows as u64)
    {
        let caret = if session.ascii_column() {
            ASCII_COLUMN + (view.cursor() % 16) as usize
        } else {
            hex_column((view.cursor() % 16) as usize)
        };
        let Some(column) = caret.checked_sub(horizontal) else {
            return true;
        };
        let y = (row as usize + 1) * ch;
        if y + ch <= height
            && column + if session.ascii_column() { 1 } else { 2 } <= columns
            && (full || dirty(row as usize))
        {
            if let Some(high) = view.pending_high_nibble() {
                let text = format!("{high:X}_");
                Canvas::new(pixels, stride).fill(Rect { x: column * cw, y, w: 2 * cw, h: ch }, bg());
                draw_text(pixels, stride, font, column * cw, y, text.as_bytes(), 2, fg(), bg());
            }
            let nibble = usize::from(view.pending_high_nibble().is_some());
            Canvas::new(pixels, stride).fill(Rect { x: (column + nibble) * cw, y: y + ch - 1, w: cw, h: 1 }, fg());
        }
    }
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    use kwil_view_model::hex_session::{Mutation, Representation};
    fn session() -> Session {
        let mut session = Session::new(3);
        session.bind(Source { document: 1, revision: 0, epoch: 1, len: 0, representation: Representation::RawBytes });
        session
    }
    #[test]
    fn gui_keys_route_raw_bytes_and_consume_hidden_editor_commands() {
        let mut session = session();
        let mods = ModifiersState::empty();
        key(&mut session, &Key::Character("f".into()), mods).unwrap().unwrap();
        let result = key(&mut session, &Key::Character("f".into()), mods).unwrap().unwrap();
        assert_eq!(result.edit.unwrap().mutation, Mutation::Replace { range: 0..0, bytes: vec![255] });
        assert!(command(&mut session, "edit.cut", false).unwrap().unwrap().edit.is_none());
        assert!(key(&mut session, &Key::Character("s".into()), ModifiersState::CONTROL).is_none());
        assert!(key(&mut session, &Key::Named(NamedKey::Enter), mods).unwrap().unwrap().edit.is_none());
    }
    #[test]
    fn gui_ime_commit_is_fenced_and_odd_clipboard_paste_is_atomic() {
        let mut session = session();
        let source = session.source().unwrap();
        let epoch = session.input_epoch();
        assert!(paste(&mut session, source, epoch, "F").is_err());
        assert!(text(&mut session, source, epoch, "F").unwrap().edit.is_none());
        assert!(text(&mut session, source, epoch, "F").is_err());
        let epoch = session.input_epoch();
        assert!(text(&mut session, source, epoch, "F").unwrap().edit.is_some());
    }

    #[test]
    fn hex_header_aligns_columns_and_mouse_ignores_header_row() {
        let header = header_text();
        assert_eq!(header.find("00"), Some(hex_column(0)));
        assert_eq!(header.find("07"), Some(hex_column(7)));
        assert_eq!(header.find("08"), Some(hex_column(8)));
        assert_eq!(header.find("0F"), Some(hex_column(15)));
        assert_eq!(header.find("ASCII"), Some(ASCII_COLUMN));
        let Some(font) = Font::load(14.0) else { return };
        let mut session = session();
        let body = Rect { x: 0, y: 0, w: 1000, h: font.ch * 4 };
        assert!(mouse(&mut session, body, &font, (10, font.ch / 2), false).is_none(), "header row ignores clicks");
    }
}
