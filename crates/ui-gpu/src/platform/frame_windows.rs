//! The title row as part of the native window frame. Only the caption is taken
//! away: Windows keeps the side and bottom borders, the shadow, the rounded
//! corners, edge resizing, snapping and the size animations. Hit codes tell it
//! which points of the title row drag, resize, or are its window buttons; Kwil
//! draws the buttons and turns a click into the matching system command.
use super::super::{
    chrome,
    titlebar::{Button, Contrast, Edge, Map, Part, State},
};
use std::sync::{Mutex, MutexGuard, PoisonError};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute},
        Gdi::{
            COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetMonitorInfoW, GetSysColor,
            MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient,
        },
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent},
        Shell::{
            ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA,
            DefSubclassProc, SHAppBarMessage,
        },
        WindowsAndMessaging::*,
    },
};

const DEFAULT_DPI: f64 = 96.0;
/// Pixels a maximised window leaves free so an auto-hidden taskbar can appear.
const TASKBAR_REVEAL: i32 = 2;

/// What the App has to know about a frame message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    /// The window buttons look different now.
    Look,
    /// The title bar was pressed: open menus close, as with a native caption.
    Pressed,
}

#[derive(Default)]
struct Inner {
    map: Map,
    state: State,
    tracking: bool,
    /// winit posts one mouse move to (0, 0) after a caption press. The first
    /// control of the title row is near that corner and must not light up.
    skip_move: bool,
}

#[derive(Default)]
pub(super) struct Frame(Mutex<Inner>);

fn system_metric(metric: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    unsafe { GetSystemMetricsForDpi(metric, dpi) }
}

/// Height of the native sizing border, which a maximised window hides off-screen.
fn border(dpi: u32) -> i32 {
    system_metric(SM_CYSIZEFRAME, dpi) + system_metric(SM_CXPADDEDBORDER, dpi)
}

/// Height of the border line DWM draws around the window. Windows 11 draws it
/// inside that much non-client area at the top; Windows 10 does not know the
/// attribute and would draw a whole caption there, so it gets none.
fn border_line(hwnd: HWND) -> i32 {
    let mut line = 0u32;
    let known = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_VISIBLE_FRAME_BORDER_THICKNESS as u32,
            (&mut line as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        ) >= 0
    };
    if known { line as i32 } else { 0 }
}

fn has_style(hwnd: HWND, style: u32) -> bool {
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & style != 0 }
}

/// Title row metrics for one monitor scale.
pub(crate) fn caption(m: &chrome::Metrics) -> chrome::Caption {
    let dpi = (m.scale * DEFAULT_DPI).round() as u32;
    // The classic button metric excludes the padding DWM adds on both sides.
    let button = system_metric(SM_CXSIZE, dpi) + 2 * system_metric(SM_CXPADDEDBORDER, dpi);
    chrome::Caption { client: true, lead: m.dip(chrome::tok::LOGO_LEAD), button: button.max(1) as usize }
}

fn contrast() -> Option<Contrast> {
    let mut info = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let known = unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, (&mut info as *mut HIGHCONTRASTW).cast(), 0) != 0
    };
    let rgb = |index| {
        let color = unsafe { GetSysColor(index) };
        ((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff)
    };
    (known && info.dwFlags & HCF_HIGHCONTRASTON != 0).then(|| Contrast {
        background: rgb(COLOR_WINDOW),
        text: rgb(COLOR_WINDOWTEXT),
        highlight: rgb(COLOR_HIGHLIGHT),
        highlight_text: rgb(COLOR_HIGHLIGHTTEXT),
    })
}

/// Bounds of the monitor that `window` covers most.
fn monitor_area(window: &RECT) -> Option<RECT> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let known = unsafe { GetMonitorInfoW(MonitorFromRect(window, MONITOR_DEFAULTTONEAREST), &mut info) } != 0;
    known.then_some(info.rcMonitor)
}

/// Whether a taskbar hides itself at this edge of the monitor.
fn taskbar_hides(monitor: &RECT, edge: u32) -> bool {
    let size = std::mem::size_of::<APPBARDATA>() as u32;
    let mut data = APPBARDATA { cbSize: size, uEdge: edge, rc: *monitor, ..Default::default() };
    unsafe {
        SHAppBarMessage(ABM_GETSTATE, &mut data) as u32 & ABS_AUTOHIDE != 0
            && SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) != 0
    }
}

/// The edge where a taskbar hides itself on the monitor that `proposed` is
/// about to cover. While Windows sizes a window, the window itself still has its
/// old bounds, which can lie on another monitor.
fn hidden_taskbar_edge(
    proposed: &RECT,
    monitor: impl Fn(&RECT) -> Option<RECT>,
    hides: impl Fn(&RECT, u32) -> bool,
) -> Option<u32> {
    let monitor = monitor(proposed)?;
    [ABE_BOTTOM, ABE_TOP, ABE_LEFT, ABE_RIGHT].into_iter().find(|edge| hides(&monitor, *edge))
}

/// Client rectangle for `window`, given the one Windows computed below a caption.
fn client_rect(
    window: RECT,
    below_caption: RECT,
    maximized: bool,
    border: i32,
    line: i32,
    hidden: Option<u32>,
) -> RECT {
    let mut client = below_caption;
    client.top = window.top + if maximized { border } else { line };
    if maximized {
        match hidden {
            Some(ABE_TOP) => client.top += TASKBAR_REVEAL,
            Some(ABE_BOTTOM) => client.bottom -= TASKBAR_REVEAL,
            Some(ABE_LEFT) => client.left += TASKBAR_REVEAL,
            Some(ABE_RIGHT) => client.right -= TASKBAR_REVEAL,
            _ => {}
        }
    }
    client.bottom = client.bottom.max(client.top);
    client
}

fn code(part: Part) -> u32 {
    match part {
        Part::Client => HTCLIENT,
        Part::Caption => HTCAPTION,
        Part::Button(Button::Minimize) => HTMINBUTTON,
        Part::Button(Button::Maximize) => HTMAXBUTTON,
        Part::Button(Button::Close) => HTCLOSE,
        Part::Top => HTTOP,
        Part::TopLeft => HTTOPLEFT,
        Part::TopRight => HTTOPRIGHT,
    }
}

fn button(hit: WPARAM) -> Option<Button> {
    match hit as u32 {
        HTMINBUTTON => Some(Button::Minimize),
        HTMAXBUTTON => Some(Button::Maximize),
        HTCLOSE => Some(Button::Close),
        _ => None,
    }
}

fn point(l: LPARAM) -> POINT {
    POINT { x: i32::from(l as u16 as i16), y: i32::from((l >> 16) as u16 as i16) }
}

impl Frame {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_map(&self, map: Map) {
        self.lock().map = map;
    }

    pub fn state(&self, hwnd: HWND) -> State {
        State { maximized: has_style(hwnd, WS_MAXIMIZE), ..self.lock().state }
    }

    /// Removes the caption. Call before the window is shown.
    pub fn attach(&self, hwnd: HWND) {
        self.lock().state.contrast = contrast();
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn look(&self, notify: &dyn Fn(Change), change: impl FnOnce(&mut State)) {
        let mut inner = self.lock();
        let before = inner.state;
        change(&mut inner.state);
        let changed = inner.state != before;
        drop(inner);
        if changed {
            notify(Change::Look);
        }
    }

    /// Handles one message of the subclassed window; `None` passes it on.
    pub fn message(&self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, notify: &dyn Fn(Change)) -> Option<LRESULT> {
        let next = || unsafe { DefSubclassProc(hwnd, msg, w, l) };
        match msg {
            WM_NCCALCSIZE if w != 0 && !has_style(hwnd, WS_MINIMIZE) => {
                // SAFETY: with a nonzero wParam, lParam is this structure for the whole call.
                let rect = unsafe { &raw mut (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0] };
                let window = unsafe { *rect };
                let result = next();
                if result != 0 {
                    return Some(result);
                }
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let maximized = has_style(hwnd, WS_MAXIMIZE);
                let hidden = maximized.then(|| hidden_taskbar_edge(&window, monitor_area, taskbar_hides)).flatten();
                unsafe { *rect = client_rect(window, *rect, maximized, border(dpi), border_line(hwnd), hidden) };
                Some(0)
            }
            WM_NCHITTEST => {
                // Windows still owns the side and bottom borders.
                let native = next();
                if native != HTCLIENT as LRESULT {
                    return Some(native);
                }
                let mut at = point(l);
                unsafe { ScreenToClient(hwnd, &mut at) };
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let edge = (!has_style(hwnd, WS_MAXIMIZE)).then(|| Edge {
                    free: border(dpi).max(1) as usize,
                    control: (chrome::tok::XS * f64::from(dpi) / DEFAULT_DPI).round() as usize,
                });
                Some(code(self.lock().map.part((at.x, at.y), edge)) as LRESULT)
            }
            WM_NCMOUSEMOVE => {
                let hot = button(w);
                self.look(notify, |state| {
                    state.hot = hot;
                    state.pressed = state.pressed.filter(|pressed| Some(*pressed) == hot);
                });
                hot?;
                if !std::mem::replace(&mut self.lock().tracking, true) {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { TrackMouseEvent(&mut track) };
                }
                Some(0)
            }
            WM_NCMOUSELEAVE => {
                self.lock().tracking = false;
                self.look(notify, |state| (state.hot, state.pressed) = (None, None));
                None
            }
            WM_MOUSEMOVE if w == 0 && l == 0 && std::mem::take(&mut self.lock().skip_move) => Some(0),
            // The default handler would track the press itself and draw classic
            // buttons, so button presses end here and act on release.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                notify(Change::Pressed);
                self.lock().skip_move = msg == WM_NCLBUTTONDOWN && w as u32 == HTCAPTION;
                let pressed = button(w)?;
                self.look(notify, |state| (state.hot, state.pressed) = (Some(pressed), Some(pressed)));
                Some(0)
            }
            WM_NCLBUTTONUP => {
                let released = button(w)?;
                let clicked = self.lock().state.pressed == Some(released);
                // The click may move, hide or close the window; the next mouse
                // move lights the button up again if it is still there.
                self.look(notify, |state| (state.hot, state.pressed) = (None, None));
                if clicked {
                    let command = match released {
                        Button::Minimize => SC_MINIMIZE,
                        Button::Maximize if has_style(hwnd, WS_MAXIMIZE) => SC_RESTORE,
                        Button::Maximize => SC_MAXIMIZE,
                        Button::Close => SC_CLOSE,
                    };
                    unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, l) };
                }
                Some(0)
            }
            // Windows opens the window menu only for captions it lays out itself.
            WM_NCRBUTTONDOWN if w as u32 == HTCAPTION => {
                notify(Change::Pressed);
                Some(0)
            }
            WM_NCRBUTTONUP if w as u32 == HTCAPTION => {
                window_menu(hwnd, point(l));
                Some(0)
            }
            WM_NCACTIVATE => {
                self.look(notify, |state| state.active = w != 0);
                None
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                let contrast = contrast();
                self.look(notify, |state| state.contrast = contrast);
                None
            }
            WM_DPICHANGED => {
                // winit adds the height of a caption this window no longer has.
                // The rectangle Windows suggests keeps the outer size right.
                // SAFETY: lParam points to that rectangle for the whole call.
                let to = unsafe { *(l as *const RECT) };
                let result = next();
                place(hwnd, to);
                Some(result)
            }
            _ => None,
        }
    }
}

/// Moves the window to exact outer bounds without activating it.
pub(super) fn place(hwnd: HWND, to: RECT) {
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            to.left,
            to.top,
            to.right - to.left,
            to.bottom - to.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn window_menu(hwnd: HWND, at: POINT) {
    let maximized = has_style(hwnd, WS_MAXIMIZE);
    let mut command = 0;
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if menu.is_null() {
            return;
        }
        for (item, enabled) in [
            (SC_RESTORE, maximized),
            (SC_MOVE, !maximized),
            (SC_SIZE, !maximized),
            (SC_MINIMIZE, true),
            (SC_MAXIMIZE, !maximized),
            (SC_CLOSE, true),
        ] {
            EnableMenuItem(menu, item, MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED });
        }
        SetMenuDefaultItem(menu, SC_CLOSE, 0);
        command =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, hwnd, std::ptr::null()).max(command);
        if command != 0 {
            PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: RECT = RECT { left: 100, top: 50, right: 1100, bottom: 750 };
    /// Windows' own answer for `WINDOW`: 8 px borders and a 31 px caption.
    const BELOW_CAPTION: RECT = RECT { left: 108, top: 81, right: 1092, bottom: 742 };

    fn bounds(r: RECT) -> [i32; 4] {
        [r.left, r.top, r.right, r.bottom]
    }

    #[test]
    fn only_the_caption_is_taken_from_the_native_frame() {
        let normal = client_rect(WINDOW, BELOW_CAPTION, false, 8, 1, None);
        assert_eq!(bounds(normal), [108, 51, 1092, 742], "sides and bottom stay native; DWM keeps its border line");
        assert_eq!(client_rect(WINDOW, BELOW_CAPTION, false, 8, 0, None).top, 50, "Windows 10");
        // A taskbar only matters to a maximised window.
        assert_eq!(bounds(client_rect(WINDOW, BELOW_CAPTION, false, 8, 1, Some(ABE_BOTTOM))), bounds(normal));
    }

    #[test]
    fn a_maximised_window_stays_on_its_monitor_and_lets_a_hidden_taskbar_out() {
        // 1920x1080 monitor: the borders hang off every edge.
        let window = RECT { left: -8, top: -8, right: 1928, bottom: 1088 };
        let native = RECT { left: 0, top: 23, right: 1920, bottom: 1080 };
        let full = |edge| bounds(client_rect(window, native, true, 8, 1, edge));
        assert_eq!(full(None), [0, 0, 1920, 1080]);
        assert_eq!(full(Some(ABE_BOTTOM)), [0, 0, 1920, 1078]);
        assert_eq!(full(Some(ABE_TOP)), [0, 2, 1920, 1080]);
        assert_eq!(full(Some(ABE_LEFT)), [2, 0, 1920, 1080]);
        assert_eq!(full(Some(ABE_RIGHT)), [0, 0, 1918, 1080]);
    }

    #[test]
    fn the_taskbar_is_looked_up_on_the_monitor_the_window_moves_to() {
        const PRIMARY: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        const SECOND: RECT = RECT { left: 1920, top: 0, right: 4480, bottom: 1440 };
        let monitor = |window: &RECT| {
            let middle = (window.left + window.right) / 2;
            Some(if middle < PRIMARY.right { PRIMARY } else { SECOND })
        };
        // Only the second monitor hides its taskbar, at the left edge.
        let hides = |monitor: &RECT, edge| monitor.left == SECOND.left && edge == ABE_LEFT;
        let around = |r: RECT| RECT { left: r.left - 8, top: r.top - 8, right: r.right + 8, bottom: r.bottom + 8 };
        assert_eq!(hidden_taskbar_edge(&around(SECOND), monitor, hides), Some(ABE_LEFT));
        assert_eq!(hidden_taskbar_edge(&around(PRIMARY), monitor, hides), None);
        assert_eq!(hidden_taskbar_edge(&around(SECOND), |_| None, hides), None, "no monitor information");
        // Windows' own lookup follows the rectangle too: borders that hang over
        // the edges of a monitor do not change the answer.
        let here = monitor_area(&RECT { left: 0, top: 0, right: 100, bottom: 100 }).expect("a monitor");
        assert_eq!(monitor_area(&around(here)).map(bounds), Some(bounds(here)));
    }

    #[test]
    fn hit_codes_and_buttons_round_trip() {
        for part in [Button::Minimize, Button::Maximize, Button::Close] {
            assert_eq!(button(code(Part::Button(part)) as WPARAM), Some(part));
        }
        assert_eq!(code(Part::Button(Button::Maximize)), HTMAXBUTTON, "snap layouts need this code");
        assert_eq!(button(HTCAPTION as WPARAM), None);
        let at = point(((-20i16 as u16 as isize) << 16) | (-5i16 as u16 as isize));
        assert_eq!((at.x, at.y), (-5, -20), "monitors left of and above the primary one");
    }

    #[test]
    fn button_width_follows_the_monitor_scale() {
        let widths = [1.0, 1.5, 2.0].map(|scale| caption(&chrome::Metrics::new(scale)).button);
        assert!(widths[0] >= 32 && widths[0] < widths[1] && widths[1] < widths[2], "{widths:?}");
    }
}
