//! The native window frame. On Windows the title row replaces the caption while
//! the system keeps the frame; elsewhere the caption controls stay with the OS.
//! All Windows hooks live in one UI-thread guard, which unregisters before the
//! window dies.
#[cfg(windows)]
pub(crate) mod file_dialog_windows;
#[cfg(windows)]
mod frame_windows;
#[cfg(windows)]
mod tooltips_windows;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(not(windows))]
pub(crate) fn decorate_window(_hwnd: isize, _dark: bool, _remote: bool, _dialog: bool) {}

/// What the system leaves to the title row of the main window. In full screen
/// macOS hides its window buttons and they slide in over the content.
#[cfg(target_os = "macos")]
pub(crate) fn caption(m: &super::chrome::Metrics, fullscreen: bool) -> super::chrome::Caption {
    let lead = if fullscreen { 0 } else { m.dip(super::chrome::tok::TRAFFIC_LIGHTS) };
    super::chrome::Caption { client: true, lead, button: 0 }
}
/// Linux keeps the title bar of its window manager or compositor.
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn caption(_m: &super::chrome::Metrics, _fullscreen: bool) -> super::chrome::Caption {
    Default::default()
}
#[cfg(windows)]
pub(crate) fn caption(m: &super::chrome::Metrics, _fullscreen: bool) -> super::chrome::Caption {
    frame_windows::caption(m)
}

/// AppKit moves a window that is dragged by a view under its title bar, unless
/// the view declines; views that are not opaque accept by default. Kwil's title
/// row holds tabs and starts window drags itself, so winit's view declines.
/// Call before the window is shown: AppKit remembers the answer.
#[cfg(target_os = "macos")]
pub(crate) fn own_title_drags(window: &winit::window::Window) {
    use objc2::{
        encode::Encode,
        ffi, msg_send,
        runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
        sel,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    extern "C-unwind" fn decline(_view: &AnyObject, _selector: Sel) -> Bool {
        Bool::NO
    }
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    let Ok(types) = std::ffi::CString::new(format!("{}@:", Bool::ENCODING)) else { return };
    // SAFETY: winit's borrowed handle is a valid NSView on this thread. The
    // method is added to winit's own view class, which does not define it, with
    // the signature NSView declares: no arguments, returning BOOL.
    unsafe {
        let view: &AnyObject = handle.ns_view.cast().as_ref();
        let class: *const AnyClass = view.class();
        let method = std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(decline);
        ffi::class_addMethod(class.cast_mut(), sel!(mouseDownCanMoveWindow), method, types.as_ptr());
        let can_move: bool = msg_send![view, mouseDownCanMoveWindow];
        debug_assert!(!can_move, "winit's view must not move the window");
    }
}

/// The Win32 handle of `window`; 0 on other systems.
pub(crate) fn hwnd(window: &winit::window::Window) -> isize {
    match raw_window_handle::HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        #[cfg(windows)]
        Ok(raw_window_handle::RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => 0,
    }
}

#[cfg(not(windows))]
pub(crate) struct Native;
#[cfg(not(windows))]
impl Native {
    #[cfg(feature = "gpu")]
    pub fn in_size_move(&self) -> bool {
        false
    }
    pub fn attach(_hwnd: isize, _send: impl Fn(super::UserEvent) + Send + Sync + 'static) -> Self {
        Self
    }
    pub fn connect(&mut self) {}
    pub fn title_state(&self) -> super::titlebar::State {
        Default::default()
    }
    pub fn set_title_map(&self, _map: super::titlebar::Map) {}
    pub fn toolbar_tooltips(
        &mut self,
        _tools: &[super::menu::Tool],
        _plus: Option<&super::menu::Tool>,
        _labels: &std::collections::HashMap<&'static str, String>,
    ) {
    }
    pub fn user_placed(&self) -> bool {
        false
    }
    pub fn theme(&self, _dark: bool, _remote: bool) {}
}

/// X11 has an actual server-side copy command (VNC can encode it as CopyRect).
/// Wayland has no copy protocol: the moved pixels must be included in damage.
#[cfg(target_os = "linux")]
pub(crate) fn x11_copy(
    window: &winit::window::Window,
    origin_x: usize,
    w: usize,
    h: usize,
    from: usize,
    to: usize,
) -> bool {
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else { return false };
    let (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(handle)) = (display.as_raw(), handle.as_raw()) else {
        return false;
    };
    let Some(display) = display.display else { return false };
    static XLIB: std::sync::OnceLock<Option<x11_dl::xlib::Xlib>> = std::sync::OnceLock::new();
    let Some(x) = XLIB.get_or_init(|| x11_dl::xlib::Xlib::open().ok()) else { return false };
    unsafe {
        let display = display.as_ptr().cast();
        let gc = (x.XCreateGC)(display, handle.window, 0, std::ptr::null_mut());
        if gc.is_null() {
            return false;
        }
        (x.XSetGraphicsExposures)(display, gc, 0);
        (x.XCopyArea)(
            display,
            handle.window,
            handle.window,
            gc,
            origin_x as i32,
            from as i32,
            w as u32,
            h as u32,
            origin_x as i32,
            to as i32,
        );
        (x.XFreeGC)(display, gc);
        (x.XFlush)(display);
    }
    true
}
