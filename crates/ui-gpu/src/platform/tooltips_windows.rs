//! Standard Windows tooltips for the SVG command buttons; text owners outlive TOOLINFO.
use super::super::{Rect, menu};
use std::collections::HashMap;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Controls::*, WindowsAndMessaging::*},
};
struct Tip {
    _text: Vec<u16>,
}
fn tool_name(command: &str) -> &str {
    match command {
        "file.new" => "New file",
        "file.open" => "Open file",
        "file.save" => "Save",
        "edit.undo" => "Undo",
        "edit.redo" => "Redo",
        "search.find" => "Find",
        "navigation.goToLine" => "Go to line",
        "view.settings" => "Settings",
        _ => command,
    }
}

fn source_unchanged(
    tools: &[menu::Tool],
    plus: Option<&menu::Tool>,
    labels: &HashMap<&'static str, String>,
    source: &[(&'static str, Rect, Option<String>)],
) -> bool {
    tools.len() + usize::from(plus.is_some()) == source.len()
        && tools.iter().chain(plus).zip(source).all(|(t, (cmd, rect, key_label))| {
            t.command == *cmd && t.rect == *rect && labels.get(t.command).map(String::as_str) == key_label.as_deref()
        })
}

#[derive(Default)]
pub(super) struct Tips {
    window: HWND,
    source: Vec<(&'static str, Rect, Option<String>)>,
    tips: Vec<Tip>,
}
impl Tips {
    pub fn update(
        &mut self,
        owner: HWND,
        tools: &[menu::Tool],
        plus: Option<&menu::Tool>,
        labels: &HashMap<&'static str, String>,
    ) {
        if source_unchanged(tools, plus, labels, &self.source) {
            return;
        }
        if self.window.is_null() {
            let init = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            unsafe {
                InitCommonControlsEx(&init);
                self.window = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                    TOOLTIPS_CLASSW,
                    std::ptr::null(),
                    WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                    0,
                    0,
                    0,
                    0,
                    owner,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
            }
            if self.window.is_null() {
                return;
            }
            unsafe {
                SendMessageW(self.window, TTM_SETMAXTIPWIDTH, 0, 480);
            }
        }
        for index in 0..self.tips.len() {
            let info = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                hwnd: owner,
                uId: index + 1,
                ..Default::default()
            };
            unsafe {
                SendMessageW(self.window, TTM_DELTOOLW, 0, (&info as *const TTTOOLINFOW) as isize);
            }
        }
        self.tips.clear();
        self.source.clear();
        self.source.extend(tools.iter().chain(plus).map(|t| (t.command, t.rect, labels.get(t.command).cloned())));
        for (index, (command, rect, key_label)) in self.source.iter().enumerate() {
            let name = tool_name(command);
            let mut text: Vec<u16> = match key_label {
                Some(keys) => format!("{name} ({keys})").encode_utf16().chain(Some(0)).collect(),
                None => name.encode_utf16().chain(Some(0)).collect(),
            };
            let info = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS | TTF_TRANSPARENT,
                hwnd: owner,
                uId: index + 1,
                rect: windows_sys::Win32::Foundation::RECT {
                    left: rect.x as i32,
                    top: rect.y as i32,
                    right: (rect.x + rect.w) as i32,
                    bottom: (rect.y + rect.h) as i32,
                },
                lpszText: text.as_mut_ptr(),
                ..Default::default()
            };
            unsafe {
                SendMessageW(self.window, TTM_ADDTOOLW, 0, (&info as *const TTTOOLINFOW) as isize);
            }
            self.tips.push(Tip { _text: text });
        }
    }
}

impl Drop for Tips {
    fn drop(&mut self) {
        if !self.window.is_null() {
            unsafe {
                DestroyWindow(self.window);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_unchanged_detects_command_rect_and_shortcut_changes() {
        let rect = Rect { x: 1, y: 2, w: 20, h: 20 };
        let tools = vec![menu::Tool {
            command: "file.open",
            icon: crate::icons::Icon::Open,
            rect,
            enabled: true,
            selected: false,
            label: None,
        }];
        let mut labels = HashMap::from([("file.open", "Ctrl+O".to_owned())]);
        let stored = vec![("file.open", rect, Some("Ctrl+O".to_owned()))];
        assert!(source_unchanged(&tools, None, &labels, &stored));
        assert!(!source_unchanged(&tools, Some(&tools[0]), &labels, &stored), "+ appeared");
        labels.insert("file.open", "Ctrl+Shift+O".to_owned());
        assert!(!source_unchanged(&tools, None, &labels, &stored));
        labels.insert("file.open", "Ctrl+O".to_owned());
        let moved = vec![menu::Tool {
            command: "file.open",
            icon: crate::icons::Icon::Open,
            rect: Rect { x: 5, ..rect },
            enabled: true,
            selected: false,
            label: None,
        }];
        assert!(!source_unchanged(&moved, None, &labels, &stored));
    }
}
