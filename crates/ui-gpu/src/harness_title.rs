//! Title row checks and captures in the real, cloaked window: tabs, native hit
//! codes, window buttons, sizes and both themes.
use super::*;
use crate::{
    chrome,
    titlebar::{self, Button},
};
use kwil_core_commands::{
    settings::TabLayout,
    theme::{Scheme, Theme},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Title {
    /// Opens the next fixture file, unless one is still loading or this many
    /// tabs are open. Repeated with room to spare, so a busy machine is fine.
    Open(usize),
    /// Activates the tab with this index.
    Activate(usize),
    HoverTab(usize),
    /// Presses the tab with the first index and drags it to the gap before the second.
    Drag(usize, usize),
    /// Releases a dragged tab and expects it at this index.
    Drop(usize),
    /// Types Escape into the native window.
    Escape,
    /// Expects no drag any more and the active tab still at this index.
    Cancelled(usize),
    /// Asks the native window for hit codes at sample points of every part.
    HitCodes,
    /// Opens a tab's menu over the title row, which takes the clicks there, and
    /// closes it; or, a step later, expects the row to drag the window again.
    Card(bool),
    /// Hovers, and optionally presses, a window button through native messages
    /// and captures it at once: Windows ends the hover right after, because the
    /// real pointer is elsewhere.
    Hover(Button, bool, &'static str),
    /// Presses and releases a window button through native messages and expects
    /// its system command. The command is taken from the queue instead of run:
    /// maximising activates a window, and a hidden run must not take the focus.
    Click(Button),
    /// Tells the frame that its window was (de)activated.
    Active(bool),
    /// Window borders as DWM composes them.
    Frame(&'static str),
    /// Gives the window the style and bounds of a maximised one, unactivated.
    Maximized(bool),
    Width(f64),
    Layout(TabLayout),
    Theme(Scheme),
    /// Moves the window to a monitor with this scale, as Windows announces it.
    Scale(f64),
}

const FEW_TABS: usize = 4;
const MANY_TABS: usize = 20;

pub(super) fn steps() -> Vec<(u64, Step)> {
    let open = |tabs| (100, Step::Title(Title::Open(tabs)));
    [START, &[open(FEW_TABS); 9], FEW, &[open(MANY_TABS); 48], MANY].concat()
}

const START: &[(u64, Step)] = &[
    (1800, Step::DismissSetup),
    (300, Step::Title(Title::Width(1280.0))),
    (400, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("tabs-01-dark.bmp")),
];
const FEW: &[(u64, Step)] = &[
    (600, Step::Title(Title::Activate(1))),
    (200, Step::Title(Title::HoverTab(2))),
    (200, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("tabs-04-dark.bmp")),
    (100, Step::Title(Title::Card(true))),
    (200, Step::Title(Title::Card(false))),
    (100, Step::Title(Title::Drag(1, 3))),
    (100, Step::Title(Title::Escape)),
    (200, Step::Title(Title::Cancelled(1))),
    (100, Step::Title(Title::Drag(1, 4))),
    (200, Step::UsabilityCapture("drag-dark.bmp")),
    (100, Step::Title(Title::Drop(3))),
    (200, Step::UsabilityCapture("drag-dropped.bmp")),
    (100, Step::Title(Title::Hover(Button::Close, false, "close-hover.bmp"))),
    (100, Step::Title(Title::Hover(Button::Maximize, false, "maximize-hover.bmp"))),
    (100, Step::Title(Title::Hover(Button::Maximize, true, "maximize-pressed.bmp"))),
    (100, Step::Title(Title::Active(false))),
    (200, Step::UsabilityCapture("tabs-04-inactive.bmp")),
    (100, Step::Title(Title::Active(true))),
    (200, Step::Title(Title::Frame("frame.bmp"))),
    (100, Step::Title(Title::Theme(Scheme::Light))),
    (200, Step::UsabilityCapture("tabs-04-light.bmp")),
    (100, Step::Title(Title::Layout(TabLayout::Vertical))),
    (200, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("vertical-light.bmp")),
    (100, Step::Title(Title::Drag(3, 1))),
    (200, Step::UsabilityCapture("drag-vertical-light.bmp")),
    (100, Step::Title(Title::Drop(1))),
    (100, Step::Title(Title::Theme(Scheme::Dark))),
    (200, Step::UsabilityCapture("vertical-dark.bmp")),
    (100, Step::Title(Title::Layout(TabLayout::Horizontal))),
];
const MANY: &[(u64, Step)] = &[
    (900, Step::Title(Title::Activate(9))),
    (300, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("tabs-20-dark.bmp")),
    (100, Step::Title(Title::Theme(Scheme::Light))),
    (200, Step::UsabilityCapture("tabs-20-light.bmp")),
    (100, Step::Title(Title::Theme(Scheme::Dark))),
    (100, Step::Title(Title::Width(640.0))),
    (400, Step::UsabilityCapture("small-dark.bmp")),
    (100, Step::Title(Title::Layout(TabLayout::Vertical))),
    (200, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("small-vertical-dark.bmp")),
    (100, Step::Title(Title::Width(420.0))),
    (400, Step::UsabilityCapture("narrow-vertical-dark.bmp")),
    (100, Step::Title(Title::Layout(TabLayout::Horizontal))),
    (400, Step::Title(Title::HitCodes)),
    (100, Step::UsabilityCapture("narrow-dark.bmp")),
    (100, Step::Title(Title::Width(1280.0))),
    (400, Step::Title(Title::Click(Button::Minimize))),
    (100, Step::Title(Title::Click(Button::Maximize))),
    (100, Step::Title(Title::Click(Button::Close))),
    (100, Step::Title(Title::Maximized(true))),
    (600, Step::Title(Title::HitCodes)),
    (100, Step::Title(Title::Click(Button::Maximize))),
    (200, Step::UsabilityCapture("maximized-dark.bmp")),
    (100, Step::Title(Title::Maximized(false))),
    (100, Step::Title(Title::Width(1280.0))),
    (100, Step::Title(Title::Scale(1.0))),
    (900, Step::Title(Title::Active(true))),
    (200, Step::UsabilityCapture("tabs-20-scale-100.bmp")),
    (100, Step::End),
];

fn repaint(app: &mut App) {
    app.chrome_dirty = true;
    app.apply(Damage { full: true, status: true, ..Default::default() });
}

pub(super) fn step(app: &mut App, el: &ActiveEventLoop, output: Option<&Path>, action: Title) {
    assert!(app.opts.hidden);
    #[cfg(windows)]
    assert_ne!(
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as isize,
        app.gfx.as_ref().unwrap().hwnd,
        "a hidden run never takes the focus"
    );
    match action {
        Title::Open(tabs) => {
            let open = app.view.session().tabs().len();
            if open >= tabs || app.view.document_busy(app.view.active_id()) {
                return;
            }
            let root = PathBuf::from(std::env::var_os("KWIL_WORKSPACE_ROOT").expect("isolated workspace"));
            let mut files: Vec<_> =
                std::fs::read_dir(root.join("files")).unwrap().map(|entry| entry.unwrap().path()).collect();
            files.sort();
            app.user_event(el, UserEvent::DroppedFile(files.swap_remove(open - 1)));
        }
        Title::Activate(index) => {
            let id = app.view.session().tabs()[index].id;
            assert!(app.view.activate(id));
            repaint(app);
        }
        Title::HoverTab(index) => {
            let frame = app.tab_frame();
            let area = frame.geometry.slots[index].area;
            app.pointer = (area.x + area.width / 3, area.y + area.height / 2);
            app.update_hover();
            assert_eq!(app.hover, chrome::Hover::Tab(index));
        }
        Title::Drag(from, gap) => {
            use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
            let id = app.gfx.as_ref().unwrap().window.id();
            let slots: Vec<_> = app.tab_frame().geometry.slots.iter().map(|slot| slot.area).collect();
            let vertical = app.settings.tabs.layout == TabLayout::Vertical;
            let (start, target) = (slots[from], slots[gap.min(slots.len() - 1)]);
            let mut end = (target.x + 8, target.y + target.height / 4);
            if gap == slots.len() {
                end = (target.x + target.width - 4, target.y + target.height - 4);
            }
            let start = (start.x + 40, start.y + start.height / 2);
            let moved = |at: (usize, usize)| WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: winit::dpi::PhysicalPosition::new(at.0 as f64, at.1 as f64),
            };
            app.window_event(el, id, moved(start));
            let press = ElementState::Pressed;
            let button = MouseButton::Left;
            app.window_event(el, id, WindowEvent::MouseInput { device_id: DeviceId::dummy(), state: press, button });
            app.window_event(el, id, moved(end));
            assert_eq!(app.tab_drag.and_then(|drag| drag.drop), Some(gap), "vertical={vertical}");
        }
        Title::Drop(index) => {
            use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
            let id = app.gfx.as_ref().unwrap().window.id();
            let document = app.tab_drag.expect("a drag is under way").document;
            let (state, button) = (ElementState::Released, MouseButton::Left);
            app.window_event(el, id, WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button });
            assert_eq!(app.view.session().tabs()[index].id, document);
        }
        Title::Cancelled(index) => {
            assert!(app.tab_drag.is_none(), "Escape ends the drag");
            assert_eq!(app.view.session().tabs()[index].id, app.view.active_id());
        }
        Title::Theme(scheme) => {
            crate::theme_ui::select(std::sync::Arc::new(Theme::builtin(scheme)));
            repaint(app);
        }
        Title::Layout(layout) => {
            app.settings.tabs.layout = layout;
            app.hover = chrome::Hover::None;
            repaint(app);
        }
        Title::Width(dip) => {
            let window = &app.gfx.as_ref().unwrap().window;
            let work = crate::window_placement::work(&window.current_monitor().unwrap());
            let placement = crate::window_placement::Placement {
                x: work.x + 40,
                y: work.y + 40,
                width: (dip * work.scale) as u32,
                height: (560.0 * work.scale) as u32,
                scale: work.scale,
                maximized: false,
                dock: 0,
            };
            crate::window_placement::fit_window(window, placement);
            let outer = window.outer_size();
            assert_eq!((outer.width, outer.height), (placement.width, placement.height), "exact outer bounds");
        }
        Title::Hover(..)
        | Title::Card(_)
        | Title::Click(_)
        | Title::Escape
        | Title::Maximized(_)
        | Title::Active(_)
        | Title::Frame(_)
        | Title::Scale(_)
        | Title::HitCodes => {
            native(app, output, action);
        }
    }
}

/// The whole window, borders included, rendered by DWM into a bitmap.
#[cfg(windows)]
fn print_window(hwnd: windows_sys::Win32::Foundation::HWND, (w, h): (usize, usize)) -> Option<Vec<u32>> {
    use windows_sys::Win32::Graphics::Gdi::*;
    const PW_RENDERFULLCONTENT: u32 = 2;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: windows_sys::Win32::Foundation::HWND, dc: HDC, flags: u32) -> i32;
    }
    let mut pixels = vec![0u32; w * h];
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, w as i32, h as i32);
        let old = SelectObject(memory, bitmap);
        let printed = PrintWindow(hwnd, memory, PW_RENDERFULLCONTENT) != 0;
        SelectObject(memory, old);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w as i32;
        info.bmiHeader.biHeight = -(h as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let lines =
            GetDIBits(memory, bitmap, 0, h as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS) as usize;
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        (printed && lines == h).then_some(pixels)
    }
}

#[cfg(not(windows))]
fn native(_app: &mut App, _output: Option<&Path>, _action: Title) {}

#[cfg(windows)]
fn native(app: &mut App, output: Option<&Path>, action: Title) {
    use windows_sys::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::*,
    };
    let hwnd = app.gfx.as_ref().unwrap().hwnd as HWND;
    let position = |x: usize, y: usize, dx: i32, dy: i32| {
        let mut at = POINT { x: x as i32 + dx, y: y as i32 + dy };
        unsafe { ClientToScreen(hwnd, &mut at) };
        ((at.y as u16 as isize) << 16) | at.x as u16 as isize
    };
    let hit = |x, y, dx, dy| unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, position(x, y, dx, dy)) as u32 };
    let code = |button| match button {
        Button::Minimize => HTMINBUTTON,
        Button::Maximize => HTMAXBUTTON,
        Button::Close => HTCLOSE,
    };
    match action {
        Title::Card(open) => {
            let frame = app.chrome_frame.as_ref().unwrap();
            let (last, plus, title) = (frame.geometry.slots.last().unwrap().area, frame.plus, frame.layout.title);
            let free = (plus.x + plus.width + app.ui.xs, title.height - app.ui.xs);
            if !open {
                assert_eq!(hit(free.0, free.1, 0, 0), HTCAPTION, "the strip drags the window again");
                return;
            }
            app.pointer = (last.x + last.width / 2, title.height / 2);
            app.open_context();
            assert!(app.context.is_open() && app.render());
            assert!(app.context_area.is_some_and(|card| card.contains(free)), "the menu reaches over the strip");
            assert_eq!(hit(free.0, free.1, 0, 0), HTCLIENT, "the menu takes the click");
            app.close_context();
        }
        Title::Hover(button, press, name) => {
            unsafe { SendMessageW(hwnd, WM_NCMOUSEMOVE, code(button) as usize, 0) };
            if press {
                unsafe { SendMessageW(hwnd, WM_NCLBUTTONDOWN, code(button) as usize, 0) };
            }
            let state = app.title_state();
            assert_eq!((state.hot, state.pressed), (Some(button), press.then_some(button)));
            app.chrome_dirty = true;
            assert!(app.render());
            capture(app, output, name);
        }
        Title::Escape => {
            const VK_ESCAPE: usize = 0x1b;
            const SCAN_CODE: isize = 0x01 << 16;
            const RELEASED: isize = 0xc000_0001;
            unsafe {
                PostMessageW(hwnd, WM_KEYDOWN, VK_ESCAPE, SCAN_CODE | 1);
                PostMessageW(hwnd, WM_KEYUP, VK_ESCAPE, SCAN_CODE | RELEASED);
            }
        }
        Title::Active(active) => {
            unsafe { SendMessageW(hwnd, WM_NCACTIVATE, usize::from(active), 0) };
            assert_eq!(app.title_state().active, active);
        }
        Title::Scale(scale) => {
            use windows_sys::Win32::Foundation::RECT;
            const DEFAULT_DPI: f64 = 96.0;
            let ratio = scale / app.ui.scale;
            let mut to = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut to) };
            to.right = to.left + (f64::from(to.right - to.left) * ratio) as i32;
            to.bottom = to.top + (f64::from(to.bottom - to.top) * ratio) as i32;
            let dpi = (scale * DEFAULT_DPI) as usize;
            unsafe { SendMessageW(hwnd, WM_DPICHANGED, dpi << 16 | dpi, (&to as *const RECT) as isize) };
            let mut now = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut now) };
            assert_eq!(
                (now.left, now.top, now.right, now.bottom),
                (to.left, to.top, to.right, to.bottom),
                "the suggested bounds hold; no caption height is added"
            );
        }
        Title::Frame(name) => {
            let size = app.gfx.as_ref().unwrap().window.outer_size();
            let size = (size.width as usize, size.height as usize);
            if let (Some(output), Some(pixels)) = (output, print_window(hwnd, size)) {
                write_pixels(&output.join(name), size, &pixels).unwrap();
            }
        }
        Title::Click(button) => {
            unsafe { SendMessageW(hwnd, WM_NCLBUTTONDOWN, code(button) as usize, 0) };
            assert_eq!(app.title_state().pressed, Some(button));
            unsafe { SendMessageW(hwnd, WM_NCLBUTTONUP, code(button) as usize, 0) };
            let state = app.title_state();
            assert_eq!((state.hot, state.pressed), (None, None), "a clicked button does not stay lit");
            let command = match button {
                Button::Minimize => SC_MINIMIZE,
                Button::Maximize if state.maximized => SC_RESTORE,
                Button::Maximize => SC_MAXIMIZE,
                Button::Close => SC_CLOSE,
            };
            let mut posted = MSG::default();
            let found = unsafe { PeekMessageW(&mut posted, hwnd, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE) };
            assert_eq!((found, posted.wParam as u32), (1, command), "{button:?}");
        }
        Title::Maximized(maximized) => {
            let window = &app.gfx.as_ref().unwrap().window;
            let work = crate::window_placement::work(&window.current_monitor().unwrap());
            let border = (window.outer_size().width - window.inner_size().width) as i32 / 2;
            unsafe {
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let style = if maximized { style | WS_MAXIMIZE } else { style & !WS_MAXIMIZE };
                SetWindowLongW(hwnd, GWL_STYLE, style as i32);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    work.x - border,
                    work.y - border,
                    work.width as i32 + 2 * border,
                    work.height as i32 + 2 * border,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            assert_eq!(app.title_state().maximized, maximized);
            if maximized {
                let client = app.gfx.as_ref().unwrap().window.inner_size();
                assert_eq!((client.width, client.height), (work.width, work.height), "fills the work area exactly");
            }
        }
        _ => {
            let frame = app.chrome_frame.as_ref().unwrap();
            let maximized = app.title_state().maximized;
            let middle = |area: kwil_view_model::TabArea| (area.x + area.width / 2, area.y + area.height / 2);
            let mut report = String::new();
            let mut expect = |name: &str, (x, y): (usize, usize), (dx, dy): (i32, i32), expected: u32| {
                let actual = hit(x, y, dx, dy);
                report.push_str(&format!("{name} at {x},{y} offset {dx},{dy}: {actual}\n"));
                assert_eq!(actual, expected, "{name} at {x},{y} offset {dx},{dy}, maximized={maximized}");
            };
            for (button, area) in titlebar::BUTTONS.into_iter().zip(frame.layout.buttons) {
                expect("window button", middle(area), (0, 0), code(button));
            }
            let title = frame.layout.title;
            let horizontal = frame.kind == TabLayout::Horizontal;
            let last = if horizontal {
                for slot in &frame.geometry.slots {
                    expect("tab", middle(slot.area), (0, 0), HTCLIENT);
                    expect("tab close", middle(slot.close), (0, 0), HTCLIENT);
                }
                let controls = [frame.geometry.next, frame.plus, frame.geometry.slots.last().unwrap().area];
                let last = controls.into_iter().max_by_key(|area| area.x + area.width).unwrap();
                expect("last control", middle(last), (0, 0), HTCLIENT);
                last
            } else {
                for area in &app.menu.titles {
                    expect("menu", middle(*area), (0, 0), HTCLIENT);
                }
                *app.menu.titles.last().unwrap()
            };
            let free = (last.x + last.width + app.ui.grip / 2, title.height / 2);
            expect("free strip", free, (0, 0), HTCAPTION);
            expect("logo", (app.ui.caption.lead / 2, title.height / 2), (0, 0), HTCAPTION);
            expect("row below", (title.width / 2, title.height + 2), (0, 0), HTCLIENT);
            if maximized {
                expect("top edge, maximised", (free.0, 0), (0, 0), HTCAPTION);
                expect("close corner, maximised", (title.width - 1, 0), (0, 0), HTCLOSE);
            } else {
                let (w, h) = app.size;
                expect("top edge", (free.0, 0), (0, 1), HTTOP);
                expect("top left corner", (0, 0), (1, 1), HTTOPLEFT);
                expect("top right corner", (w, 0), (-2, 1), HTTOPRIGHT);
                expect("left border", (0, h / 2), (-3, 0), HTLEFT);
                expect("right border", (w, h / 2), (3, 0), HTRIGHT);
                expect("bottom border", (w / 2, h), (0, 3), HTBOTTOM);
            }
            let window = &app.gfx.as_ref().unwrap().window;
            let (outer, inner) = (window.outer_size(), window.inner_size());
            report.push_str(&format!("outer {outer:?} client {inner:?} metrics {:?}\n\n", app.ui.caption));
            print!("{report}");
            if let Some(output) = output {
                use std::io::Write;
                let file = std::fs::OpenOptions::new().create(true).append(true).open(output.join("hit-codes.txt"));
                file.unwrap().write_all(report.as_bytes()).unwrap();
            }
        }
    }
}
