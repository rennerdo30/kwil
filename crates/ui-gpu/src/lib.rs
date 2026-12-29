//! GUI frontend: window, renderer, damage-only presents.
//!
//! Renderer path B from `docs/decisions/0001-renderer.md`: winit for the
//! window and input, softbuffer as the CPU renderer. Drawing is
//! event-driven (no frame loop): a present happens only after input, a
//! worker result or a window event, and covers only the damaged rects.
//! Scrolling moves existing pixels and draws only the newly exposed rows.
//! The wgpu takeover path (DX12 only on Windows) is M1 work (KW-11).

mod about;
mod accessibility;
mod aids_ui;
mod binary_offer;
mod canvas;
mod chrome;
mod clipboard;
mod close_dialog;
mod command_line_ui;
mod compare_ui;
mod context_menu;
mod desktop;
mod desktop_window;
mod document_ui;
mod file_dialog;
mod file_prompt;
mod window_placement;
// Until ROOT adopts the file-type registration backend; then `mod filetypes_ui;`.
mod filetypes_ui;
mod folder_ui;
mod font;
#[cfg(all(windows, feature = "gpu"))]
mod gpu_surface;
mod hex_host;
mod hex_ui;
mod hit;
mod icons;
mod ime;
mod input;
mod language_ui;
mod log_ui;
#[cfg(any(target_os = "macos", test))]
mod macos_damage;
#[cfg(target_os = "macos")]
mod macos_presenter;
mod markdown_diagram;
mod markdown_images;
mod markdown_ui;
mod menu;
mod mouse_ui;
mod notification;
mod palette_ui;
mod palette_view;
mod prompt_ui;
mod registration_host;
pub use registration_host::remove_file_types;

/// Whether this platform offers the command-line registration (Windows only).
pub const COMMAND_LINE_SUPPORTED: bool = kwil_core_commands::command_line::SUPPORTED;

/// `kwil --register-command-line` (`add`) and the uninstaller's cleanup through
/// `--unregister-file-types` (`!add`): the same function the first-run choice,
/// the settings switch and the palette commands run. Returns the sentence to print.
pub fn command_line_registration(add: bool) -> Result<String, String> {
    use kwil_core_commands::command_line as cl;
    let request = if add { cl::Request::Register } else { cl::Request::Unregister };
    cl::run(request, cl::gate(false, cfg!(test))).map(|report| report.message)
}
mod scrollbar;
mod search_dock;
mod search_ui;
mod search_view;
mod settings_ui;
mod surfaces;
mod tabs;
#[cfg(test)]
mod test_support;
mod theme_ui;
mod titlebar;
mod welcome;
mod welcome_ui;
mod wheel;
mod wrap_input;
mod wrap_ui;

/// Both frontends call this only after presenting their first frame.
pub fn repair_file_type_registrations_after_first_frame(hidden: bool) {
    registration_host::spawn_repair(hidden);
}
mod zoom;

use crate::canvas::Canvas;
use font::Font;
use kwil_view_model::{CommandArgs, CommandStatus, Damage, Notify, View, Workspace};
use notification::HostProxy;
#[cfg(all(feature = "gpu", not(windows)))]
mod gpu;
#[cfg(all(feature = "gpu", windows))]
#[path = "gpu_windows.rs"]
mod gpu;
#[cfg(feature = "frame-harness")]
mod harness;
mod platform;
pub mod remote;
mod shaping;
mod shutdown;
pub use document_ui::{FontSettlementReason as GuiFontSettlementReason, GuiStartReason, GuiStartRefusal};
pub use log_ui::SettlementReason as GuiLogSettlementReason;
pub use markdown_ui::SettlementReason as GuiMarkdownSettlementReason;
pub use shutdown::{Failure as GuiShutdownFailure, Status as GuiShutdownStatus};
pub mod text;
mod trace;
pub use kwil_core_commands::settings::RenderBackend;
pub use remote::RenderPolicy;
#[cfg(feature = "frame-harness")]
#[doc(hidden)]
pub use trace::mark as trace_startup;

use kwil_core_commands::settings::Settings;

use softbuffer::{Context, Surface};
use std::num::NonZeroU32;
use std::sync::Arc as Rc;
use surfaces::Layer;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
use winit::window::{Window, WindowId};

fn bg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::Background)
}
fn fg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::Foreground)
}
fn gutter_bg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::GutterBackground)
}
fn gutter_fg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::GutterForeground)
}
#[cfg(test)]
fn status_bg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::StatusBackground)
}
#[cfg(test)]
fn status_fg() -> u32 {
    theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::StatusForeground)
}
const GUTTER_COLS: usize = 9;
const SELECTION_BLEND: u8 = 180;
const SEARCH_BLEND: u8 = 140;
/// The selected match: nearly the full match colour, plus an accent frame.
const CURRENT_BLEND: u8 = 230;

fn gutter_cols_for_lines(line_count: Option<u64>) -> usize {
    let lines = line_count.unwrap_or(1).max(1);
    let digits = lines.ilog10() as usize + 1;
    // Min 4 digits + 1 left space + 1 mark slot + 1 right space (7 cols for <=9,999 lines,
    // growing cleanly for 100M+ lines).
    digits.max(4) + 3
}

fn text_pad_left(m: &chrome::Metrics) -> usize {
    m.dip(chrome::tok::SM)
}

fn caret_width(m: &chrome::Metrics) -> usize {
    (m.scale * 1.5).round().max(2.0) as usize
}

fn caret_inset(m: &chrome::Metrics, ch: usize) -> usize {
    m.dip(1.5).min(ch / 6)
}

/// Minimum clip reserved by the row painters; the DPI-sized scrollbar
/// (`chrome::Metrics::bar`) is always painted over the body edge afterwards.
const BAR: usize = 14;

#[derive(Debug, Default, Clone, Copy)]
pub struct GuiOptions {
    /// Agent and test runs: the window is DWM-cloaked (composed but never
    /// shown), unfocused and has no taskbar entry (Windows only).
    pub hidden: bool,
    /// An explicit CLI choice wins over the settings file for this invocation.
    pub renderer: Option<kwil_core_commands::settings::RenderBackend>,
}

#[derive(Debug)]
pub enum GuiError {
    /// No display or the windowing system refused; the caller may fall back
    /// to the terminal UI.
    Unavailable(String),
    NoFont,
    /// The window closed, but accepted settings or a worker could not drain.
    /// This is not a display failure and must not launch another frontend.
    Settings(String),
    /// Exact failed owners remain available for explicit off-UI retry.
    Shutdown(Box<shutdown::Failure>),
}

impl std::fmt::Display for GuiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuiError::Unavailable(e) => write!(f, "no window available: {e}"),
            GuiError::NoFont => write!(f, "no monospace font found"),
            GuiError::Settings(error) => write!(f, "settings save failed during exit: {error}"),
            GuiError::Shutdown(failure) => std::fmt::Display::fmt(failure, f),
        }
    }
}

/// Without an event loop, in tests, the application goes on.
fn exit(el: Option<&ActiveEventLoop>) {
    if let Some(el) = el {
        el.exit();
    }
}

enum UserEvent {
    Accessibility(accesskit_winit::Event),
    FileDialog(notification::Receipt<file_dialog::Event>),
    CloseDialog(notification::Receipt<close_dialog::Reply>),
    HighlightsReady,
    WrapReady,
    StartupFontReady,
    SearchReady,
    FolderReady,
    WindowPlacementLoaded(Result<Option<window_placement::Placement>, String>),
    WindowPlacementProgress,
    #[cfg(windows)]
    ResizeReady,
    #[cfg(windows)]
    WindowPlacementTouched,
    /// A window button is hovered or pressed, or the window became (in)active.
    #[cfg(windows)]
    TitleChanged,
    /// The title bar was pressed outside Kwil's own controls.
    #[cfg(windows)]
    TitlePressed,
    PaletteRoot(Result<std::path::PathBuf, String>),
    PaletteReady,
    ThemeReady,
    SettingsPath(Result<std::path::PathBuf, String>),
    SettingsPanelReady,
    WelcomeReady,
    RegistrationReady,
    CommandLine(kwil_core_commands::command_line::Request, Result<kwil_core_commands::command_line::Report, String>),
    RegistrationStarted(
        notification::Delivery<Result<Box<kwil_view_model::file_type_registration::FileTypeRegistration>, String>>,
    ),
    /// Owner-free wake for the single bounded worker result slot.
    DocumentReady,
    OpenExternal,
    Notice(String),
    GlyphReady(shaping::Tile, u64),
    SettingsReady(Box<Settings>, kwil_view_model::language_selection::AcceptedLanguageMappings),
    DiagnosticsReady(String),
    LogReady,
    MarkdownReady(Box<markdown_ui::Completion>),
    FontReady(Option<Box<Font>>),
    UiFontReady(Option<Box<font::UiFont>>),
    /// Wide-coverage face read for the chrome face with this id.
    UiFallbackReady(u64, font::UiFallback),
    SessionChanged(bool),
    DroppedFile(std::path::PathBuf),
    #[cfg(feature = "gpu")]
    GpuReady(notification::Delivery<Result<Box<gpu::Gpu>, String>>, f64),
    #[cfg(feature = "gpu")]
    GpuAvailable(Result<(), String>),
    #[cfg(feature = "frame-harness")]
    Harness(harness::Step),
}

impl UserEvent {
    /// Something the user did, not a result that is ready.
    fn is_input(&self) -> bool {
        let action = |event: &accesskit_winit::Event| {
            matches!(event.window_event, accesskit_winit::WindowEvent::ActionRequested(_))
        };
        matches!(self, Self::DroppedFile(_)) || matches!(self, Self::Accessibility(event) if action(event))
    }
    fn notification_policy(&self) -> notification::Policy {
        use notification::Policy;
        match self {
            Self::HighlightsReady
            | Self::WrapReady
            | Self::StartupFontReady
            | Self::SearchReady
            | Self::FolderReady
            | Self::PaletteReady
            | Self::ThemeReady
            | Self::SettingsPanelReady
            | Self::WelcomeReady
            | Self::RegistrationReady
            | Self::DocumentReady
            | Self::LogReady => Policy::Wake,
            #[cfg(windows)]
            Self::ResizeReady | Self::TitleChanged | Self::TitlePressed => Policy::Wake,
            Self::Accessibility(_)
            | Self::PaletteRoot(_)
            | Self::SettingsPath(_)
            | Self::Notice(_)
            | Self::WindowPlacementLoaded(_)
            | Self::DiagnosticsReady(_)
            | Self::FontReady(_)
            | Self::UiFontReady(_)
            | Self::UiFallbackReady(_, _)
            | Self::GlyphReady(_, _)
            | Self::SettingsReady(_, _)
            | Self::CommandLine(_, _)
            | Self::MarkdownReady(_) => Policy::Value,
            Self::SessionChanged(_) | Self::WindowPlacementProgress | Self::DroppedFile(_) => Policy::Intent,
            #[cfg(windows)]
            Self::WindowPlacementTouched => Policy::Intent,
            #[cfg(feature = "frame-harness")]
            Self::Harness(_) => Policy::Intent,
            Self::OpenExternal => Policy::ExternalOpen,
            Self::FileDialog(_) | Self::CloseDialog(_) => Policy::Control,
            Self::RegistrationStarted(_) => Policy::Owner,
            #[cfg(feature = "gpu")]
            Self::GpuReady(_, _) => Policy::Owner,
            #[cfg(feature = "gpu")]
            Self::GpuAvailable(Ok(())) => Policy::Readiness,
            #[cfg(feature = "gpu")]
            Self::GpuAvailable(Err(_)) => Policy::GpuError,
        }
    }
    fn notification_name(&self) -> &'static str {
        match self {
            Self::Accessibility(_) => "Accessibility",
            Self::FileDialog(_) => "FileDialog",
            Self::CloseDialog(_) => "CloseDialog",
            Self::HighlightsReady => "HighlightsReady",
            Self::WrapReady => "WrapReady",
            Self::StartupFontReady => "StartupFontReady",
            Self::SearchReady => "SearchReady",
            Self::FolderReady => "FolderReady",
            Self::WindowPlacementLoaded(_) => "WindowPlacementLoaded",
            Self::WindowPlacementProgress => "WindowPlacementProgress",
            #[cfg(windows)]
            Self::ResizeReady => "ResizeReady",
            #[cfg(windows)]
            Self::WindowPlacementTouched => "WindowPlacementTouched",
            #[cfg(windows)]
            Self::TitleChanged => "TitleChanged",
            #[cfg(windows)]
            Self::TitlePressed => "TitlePressed",
            Self::PaletteRoot(_) => "PaletteRoot",
            Self::PaletteReady => "PaletteReady",
            Self::ThemeReady => "ThemeReady",
            Self::SettingsPath(_) => "SettingsPath",
            Self::SettingsPanelReady => "SettingsPanelReady",
            Self::WelcomeReady => "WelcomeReady",
            Self::RegistrationReady => "RegistrationReady",
            Self::CommandLine(_, _) => "CommandLine",
            Self::RegistrationStarted(_) => "RegistrationStarted",
            Self::DocumentReady => "DocumentReady",
            Self::OpenExternal => "OpenExternal",
            Self::Notice(_) => "Notice",
            Self::GlyphReady(_, _) => "GlyphReady",
            Self::SettingsReady(_, _) => "SettingsReady",
            Self::DiagnosticsReady(_) => "DiagnosticsReady",
            Self::LogReady => "LogReady",
            Self::MarkdownReady(_) => "MarkdownReady",
            Self::FontReady(_) => "FontReady",
            Self::UiFontReady(_) => "UiFontReady",
            Self::UiFallbackReady(_, _) => "UiFallbackReady",
            Self::SessionChanged(_) => "SessionChanged",
            Self::DroppedFile(_) => "DroppedFile",
            #[cfg(feature = "gpu")]
            Self::GpuReady(_, _) => "GpuReady",
            #[cfg(feature = "gpu")]
            Self::GpuAvailable(_) => "GpuAvailable",
            #[cfg(feature = "frame-harness")]
            Self::Harness(_) => "Harness",
        }
    }
}

/// Events for the app integration package. A dropped file is a request, never
/// an implicit replacement of an edited buffer.
#[derive(Clone, Debug)]
pub enum GuiEvent {
    DroppedFile(std::path::PathBuf),
    RenderPolicyChanged(RenderPolicy),
}

struct Gfx {
    #[cfg(target_os = "macos")]
    macos_presenter: macos_presenter::Presenter,
    #[cfg(all(windows, feature = "gpu"))]
    gpu_canvas: Option<gpu_surface::Canvas>,
    native: Option<platform::Native>,
    window: Rc<Window>,
    surface: Surface<Rc<Window>, Rc<Window>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    hwnd: isize,
    pixels: Vec<u32>,
    cpu_target_synced: bool,
}

// Actual origin-only owners, moved here after dispatch and retained on failure.
type OriginUiOwners = (
    Option<accessibility::Host>,
    Option<Gfx>,
    Option<desktop_window::Dialog>,
    file_dialog::Dialogs,
    Option<close_dialog::Ticket>,
);

#[cfg(feature = "gpu")]
struct GpuNotificationCallback {
    capability: notification::CallbackCapability,
}
#[cfg(feature = "gpu")]
impl GpuNotificationCallback {
    fn send(&self, result: Result<(), String>) {
        let wake = self.capability.proxy();
        let result = match result {
            Ok(()) => Ok(()),
            Err(original) => match wake.retain_gpu_error(original) {
                Ok(diagnostic) => Err(diagnostic),
                Err(reason) => {
                    wake.fail(reason);
                    return;
                }
            },
        };
        let _ = wake.send_event(UserEvent::GpuAvailable(result));
    }
}
#[cfg(feature = "gpu")]
struct GpuNotificationProducer {
    proxy: HostProxy,
    transfer: notification::ProducerTransfer,
    callback: GpuNotificationCallback,
}
#[cfg(feature = "gpu")]
impl GpuNotificationProducer {
    fn run(self) {
        let Self { proxy, transfer, callback } = self;
        transfer.start();
        let start = std::time::Instant::now();
        let result = gpu::Gpu::init_with_wake(move |result| callback.send(result));
        if result.is_err() {
            transfer.no_owner_created();
        }
        let _ = proxy.send_event(UserEvent::GpuReady(
            transfer.publish(result.map(Box::new)),
            start.elapsed().as_secs_f64() * 1000.0,
        ));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum UnboundKey {
    Quit,
    Edit(input::Action),
    Ignore,
}

fn command_notice(status: CommandStatus) -> Option<String> {
    match status {
        CommandStatus::Message(message) | CommandStatus::NotImplemented(message) => Some(message),
        CommandStatus::IndexNotReady => Some("Indexing: editing will be available when ready".into()),
        CommandStatus::Applied | CommandStatus::SaveRequested => None,
    }
}

#[cfg(test)]
mod input_dispatch_tests {
    use super::*;
    use kwil_core_commands::{Binding, Preset, keymap::KeymapEngine, vim::VimResult};

    #[test]
    fn cancelling_save_as_cancels_its_close_intent() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace.file_command("file.saveAndQuit").unwrap();
        workspace.file_prompt_mut().unwrap().text = "unfinished.txt".into();
        file_prompt::cancel(&mut workspace);
        assert!(workspace.file_prompt().is_none());
        assert!(!workspace.close_pending(), "a later ordinary save must not close the window");
    }

    #[test]
    fn blank_save_submission_keeps_the_input_destination_and_cancel_intent() {
        for value in ["", "   ", "\t"] {
            let mut workspace = Workspace::new(View::new(None)).unwrap();
            workspace
                .execute("edit.insert", &CommandArgs { text: Some("keep".into()), ..Default::default() }, 1)
                .unwrap();
            workspace.request_window_close(false).unwrap();
            workspace.file_command("file.save").unwrap();
            workspace.file_prompt_mut().unwrap().text = value.into();
            file_prompt::submit(&mut workspace);
            assert_eq!(workspace.file_prompt().unwrap().text, value);
            assert!(workspace.close_pending());
            let mut prompt = Some(workspace.file_prompt().unwrap().text.clone());
            assert!(input::commit("\u{65e5}\u{672c}\u{8a9e}.txt".into(), &mut prompt, false).is_none());
            workspace.file_prompt_mut().unwrap().text = prompt.unwrap();
            assert!(workspace.file_prompt().unwrap().text.ends_with("\u{65e5}\u{672c}\u{8a9e}.txt"));
            assert_eq!(workspace.editor().unwrap().document().snapshot().len(), 4);
            file_prompt::cancel(&mut workspace);
            assert!(!workspace.close_pending());
        }
    }

    #[test]
    fn vim_and_bound_command_notices_remain_visible() {
        for status in [
            CommandStatus::Message("register is empty".into()),
            CommandStatus::NotImplemented("command not implemented: view.settings".into()),
            CommandStatus::IndexNotReady,
        ] {
            let mut view = View::new(None);
            let notice = command_notice(status).expect("non-applied command must explain its result");
            let damage = view.set_notice(notice.clone());
            assert!(damage.status);
            assert!(view.status_text().contains(&notice));
        }
        assert!(command_notice(CommandStatus::Applied).is_none());
    }

    #[test]
    fn gui_tombstones_suppress_selection_quit_and_chord_fallbacks() {
        let bindings = ["shift+left", "ctrl+q", "ctrl+k ctrl+q"].map(|keys| Binding {
            keys: keys.into(),
            command: String::new(),
            context: None,
            mode: None,
        });
        let mut keys = KeymapEngine::new(Preset::VsCode, &bindings).unwrap();
        for (key, mods) in [
            (Key::Named(NamedKey::ArrowLeft), ModifiersState::SHIFT),
            (Key::Character("q".into()), ModifiersState::CONTROL),
        ] {
            assert_eq!(keys.feed_with_selection(input::chord(&key, mods).unwrap()), VimResult::Unbound);
            assert_eq!(App::unbound_key(&keys, &key, None, mods), UnboundKey::Ignore);
        }
        assert_eq!(keys.feed_with_selection("ctrl+k".parse().unwrap()), VimResult::Pending);
        assert_eq!(keys.feed_with_selection("ctrl+q".parse().unwrap()), VimResult::Unbound);
        assert_eq!(
            App::unbound_key(&keys, &Key::Character("q".into()), None, ModifiersState::CONTROL),
            UnboundKey::Ignore
        );
        assert_eq!(keys.feed_with_selection("\u{754c}".parse().unwrap()), VimResult::Unbound);
        assert_eq!(
            App::unbound_key(&keys, &Key::Character("\u{754c}".into()), Some("\u{754c}"), ModifiersState::empty()),
            UnboundKey::Edit(input::Action::Text("\u{754c}".into()))
        );
        assert_eq!(keys.feed_with_selection("cmd+s".parse().unwrap()), VimResult::Unbound);
        assert_eq!(
            App::unbound_key(&keys, &Key::Character("s".into()), Some("s"), ModifiersState::SUPER),
            UnboundKey::Ignore
        );
        let mut keys = KeymapEngine::new(Preset::NotepadPlusPlus, &[]).unwrap();
        assert!(
            matches!(keys.feed_with_selection("ctrl+shift+up".parse().unwrap()), VimResult::Command(call) if call.id == "edit.moveLineUp")
        );
        let mut keys = KeymapEngine::new(Preset::VsCode, &[]).unwrap();
        assert_eq!(keys.feed_with_selection("ctrl+q".parse().unwrap()), VimResult::Unbound);
        assert_eq!(
            App::unbound_key(&keys, &Key::Character("q".into()), None, ModifiersState::CONTROL),
            UnboundKey::Quit
        );
    }

    #[test]
    fn copy_rect_slice_updates_only_requested_rectangles() {
        let stride = 8;
        let src: Vec<u32> = (0u32..64).collect();
        let mut dst = vec![0xFFFFu32; 64];
        copy_rect_slice(&mut dst, &src, stride, Rect { x: 2, y: 1, w: 3, h: 2 });
        for y in 0..8 {
            for x in 0..8 {
                let expected =
                    if (1..3).contains(&y) && (2..5).contains(&x) { (y * stride + x) as u32 } else { 0xFFFF };
                assert_eq!(dst[y * stride + x], expected);
            }
        }
    }

    #[test]
    fn draw_row_single_pass_with_tabs_and_syntax_matches_direct_tiles() {
        let Some(mut font) = Font::load(14.0) else { return };
        let line_text = "\tfn main() { return 42; }\n";
        let mut view = View::new(None);
        view.set_rows(2);
        let damage = view.editor_mut().unwrap().insert_text(line_text, std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);

        let w = (GUTTER_COLS + 40) * font.cw + BAR;
        let h = font.ch;
        let mut actual = vec![0u32; w * h];
        let mut expected = vec![0u32; w * h];
        let spans = [
            kwil_view_model::highlighting::Span { range: 1..3, class: kwil_core_syntax::Class::Keyword },
            kwil_view_model::highlighting::Span { range: 19..21, class: kwil_core_syntax::Class::Number },
        ];
        let span_refs: Vec<_> = spans.iter().collect();
        draw_row(&mut actual, w, &mut font, &view, 0, 0, &span_refs);

        // Reference: explicit gutter + hairline + background + tab-expanded per-char tiles.
        let gutter = GUTTER_COLS * font.cw;
        let border = theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::Border);
        Canvas::new(&mut expected, w).fill(Rect { x: 0, y: 0, w: gutter, h }, gutter_bg());
        Canvas::new(&mut expected, w)
            .fill(Rect { x: gutter - 1, y: 0, w: 1, h }, chrome::mix(gutter_bg(), border, 0xa0));
        Canvas::new(&mut expected, w).fill(Rect { x: gutter, y: 0, w: w - gutter, h }, bg());
        draw_text(&mut expected, w, &mut font, 0, 0, b"      1 ", GUTTER_COLS - 1, gutter_fg(), gutter_bg());
        let kw = theme_ui::syntax_rgb(kwil_core_syntax::Class::Keyword);
        let num = theme_ui::syntax_rgb(kwil_core_syntax::Class::Number);
        for (idx, b) in line_text[1..line_text.len() - 1].bytes().enumerate() {
            let col = 4 + idx; // leading \t advances to tab stop 4
            let abs = idx + 1;
            let color = if (1..3).contains(&abs) {
                kw
            } else if (19..21).contains(&abs) {
                num
            } else {
                fg()
            };
            if b != b' ' {
                copy_tile(&mut expected, w, gutter + col * font.cw, 0, font.cw, font.ch, font.tile(b, color, bg()));
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn horizontal_extent_long_lines_fast_path_and_timing() {
        let mut view = View::new(None);
        view.set_rows(60);
        let line = format!("{}\n", "abcd_1234_".repeat(1000)); // 10 KiB line
        let big = line.repeat(60);
        let damage = view.editor_mut().unwrap().insert_text(&big, std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        let started = std::time::Instant::now();
        let extent = horizontal_extent(&view, 120, 4);
        let elapsed = started.elapsed();
        assert_eq!(extent, (120, 10_000));
        eprintln!("kwil-bench horizontal_extent_60x10k_us={:.2}", elapsed.as_secs_f64() * 1_000_000.0);
    }

    #[test]
    fn draw_row_preserves_ligatures_inside_highlighted_ascii_runs() {
        let Some(mut font) = Font::load(14.0) else { return };
        font.ligatures = true;
        font.ligature_mask = u16::MAX;
        let line_text = "\tfn f() -> !=\n";
        let mut view = View::new(None);
        view.set_rows(2);
        let damage = view.editor_mut().unwrap().insert_text(line_text, std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);

        let kw = theme_ui::syntax_rgb(kwil_core_syntax::Class::Keyword);
        let num = theme_ui::syntax_rgb(kwil_core_syntax::Class::Number);
        font.accept(shaping::Tile {
            key: shaping::TileKey { text: "fn f() ->".into(), columns: 9, fg: kw, bg: bg() },
            pixels: vec![0x00AA_55AA; 9 * font.cw * font.ch],
        });
        font.accept(shaping::Tile {
            key: shaping::TileKey { text: "!=".into(), columns: 2, fg: num, bg: bg() },
            pixels: vec![0x0055_AA55; 2 * font.cw * font.ch],
        });

        let w = (GUTTER_COLS + 32) * font.cw + BAR;
        let h = font.ch;
        let mut actual = vec![0u32; w * h];
        let mut expected = vec![0u32; w * h];
        let spans = [
            kwil_view_model::highlighting::Span { range: 1..10, class: kwil_core_syntax::Class::Keyword },
            kwil_view_model::highlighting::Span { range: 11..13, class: kwil_core_syntax::Class::Number },
        ];
        let span_refs: Vec<_> = spans.iter().collect();
        draw_row(&mut actual, w, &mut font, &view, 0, 0, &span_refs);

        let cw = font.cw;
        let gutter = GUTTER_COLS * cw;
        let border = theme_ui::rgb(&theme_ui::chrome(), kwil_core_commands::theme::UiRole::Border);
        Canvas::new(&mut expected, w).fill(Rect { x: 0, y: 0, w: gutter, h }, gutter_bg());
        Canvas::new(&mut expected, w)
            .fill(Rect { x: gutter - 1, y: 0, w: 1, h }, chrome::mix(gutter_bg(), border, 0xa0));
        Canvas::new(&mut expected, w).fill(Rect { x: gutter, y: 0, w: w - gutter, h }, bg());
        draw_text(&mut expected, w, &mut font, 0, 0, b"      1 ", GUTTER_COLS - 1, gutter_fg(), gutter_bg());
        draw_text(&mut expected, w, &mut font, gutter + 4 * cw, 0, b"fn f() ->", 9, kw, bg());
        draw_text(&mut expected, w, &mut font, gutter + 14 * cw, 0, b"!=", 2, num, bg());
        assert_eq!(actual, expected);
        assert_eq!(actual[gutter + 4 * cw], 0x00AA_55AA);
        assert_eq!(actual[gutter + 14 * cw], 0x0055_AA55);
    }

    #[test]
    fn gutter_cols_scale_dynamically_for_huge_files() {
        assert_eq!(gutter_cols_for_lines(None), 7);
        assert_eq!(gutter_cols_for_lines(Some(1)), 7);
        assert_eq!(gutter_cols_for_lines(Some(9_999)), 7);
        assert_eq!(gutter_cols_for_lines(Some(10_000)), 8);
        assert_eq!(gutter_cols_for_lines(Some(999_999)), 9);
        assert_eq!(gutter_cols_for_lines(Some(100_000_000)), 12);
    }

    #[test]
    fn find_matching_bracket_handles_nested_pairs_both_directions() {
        let mut view = View::new(None);
        view.set_rows(5);
        let text = "fn f(a: [i32; 2]) {\n    let x = (1 + (2));\n}\n";
        let damage = view.editor_mut().unwrap().insert_text(text, std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        let set_caret = |view: &mut View, offset: u64| {
            let d = view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(offset)], 0).unwrap();
            view.refresh_after_cursor(d);
        };
        let open_brace = text.find('{').unwrap() as u64;
        let close_brace = text.find('}').unwrap() as u64;
        let open_paren = text.find("(1").unwrap() as u64;
        // Cursor at `{` matches `}` on row 2 col 0.
        set_caret(&mut view, open_brace);
        assert_eq!(find_matching_bracket(&view, view.editor().unwrap(), 4), Some([(0, open_brace as usize), (2, 0)]));
        // Cursor right after `}` matches `{` on row 0 col `open_brace`.
        set_caret(&mut view, close_brace + 1);
        assert_eq!(find_matching_bracket(&view, view.editor().unwrap(), 4), Some([(2, 0), (0, open_brace as usize)]));
        // Nested paren on row 1.
        set_caret(&mut view, open_paren);
        assert_eq!(find_matching_bracket(&view, view.editor().unwrap(), 4), Some([(1, 12), (1, 20)]));
        // Non-bracket position yields None.
        set_caret(&mut view, 0);
        assert_eq!(find_matching_bracket(&view, view.editor().unwrap(), 4), None);
    }

    #[test]
    fn matching_bracket_search_passes_empty_lines_in_both_directions() {
        let mut view = View::new(None);
        view.set_rows(8);
        let text = "\nfn f() {\n\n    g();\n\n}\n";
        let damage = view.editor_mut().unwrap().insert_text(text, std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        let mut pair = |offset: usize| {
            let caret = vec![kwil_view_model::Cursor::caret(offset as u64)];
            let damage = view.editor_mut().unwrap().set_cursors(caret, 0).unwrap();
            view.refresh_after_cursor(damage);
            find_matching_bracket(&view, view.editor().unwrap(), 4)
        };
        let close = text.find('}').unwrap();
        assert_eq!(pair(close), Some([(5, 0), (1, 7)]));
        assert_eq!(pair(close + 1), Some([(5, 0), (1, 7)]));
        assert_eq!(pair(text.find('{').unwrap()), Some([(1, 7), (5, 0)]));
        // An unmatched bracket walks past the empty first line and ends there.
        let damage = view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        view.refresh_after_cursor(damage);
        let damage = view.editor_mut().unwrap().insert_text("\n)", std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        assert_eq!(find_matching_bracket(&view, view.editor().unwrap(), 4), None);
    }

    #[test]
    fn highlight_renders_behind_glyphs_keeping_crisp_foreground_contrast() {
        let Some(mut font) = Font::load(14.0) else { return };
        let mut view = View::new(None);
        view.set_rows(3);
        let damage = view.editor_mut().unwrap().insert_text("X\n", std::time::Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        let damage = view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 0, head: 1, desired_column: None }], 0)
            .unwrap();
        view.refresh_after_cursor(damage);

        let theme = &theme_ui::chrome();
        let active_bg = theme_ui::rgb(theme, kwil_core_commands::theme::UiRole::LineHighlight);
        let sel_bg = crate::canvas::blend(
            active_bg,
            theme_ui::rgb(theme, kwil_core_commands::theme::UiRole::Selection),
            SELECTION_BLEND,
        );
        let gutter_cols = 7;
        let pad_left = 8;
        let text_x = gutter_cols * font.cw + pad_left;
        let w = text_x + 10 * font.cw + BAR;
        let h = font.ch * 3;
        let mut buf = vec![0u32; w * h];
        let rp = RowPaint {
            gutter_cols,
            pad_left,
            caret_w: 2,
            caret_ins: 1,
            show_whitespace: false,
            active_cursor_row: Some(0),
            bracket_pair: None,
            search_panel: None,
            workspace: None,
            aid: aids_ui::Aid { row: None, tab: 4, metrics: &chrome::Metrics::default() },
        };
        draw_row_polished(&mut buf, w, &mut font, &view, 0, 0, &[], &rp);
        draw_row_polished(&mut buf, w, &mut font, &view, 1, 0, &[], &rp);
        draw_row_polished(&mut buf, w, &mut font, &view, 2, 0, &[], &rp);
        let expected_tile = font.tile(b'X', fg(), sel_bg).to_vec();
        for y in 0..font.ch {
            let start = y * w + text_x;
            assert_eq!(&buf[start..start + font.cw], &expected_tile[y * font.cw..(y + 1) * font.cw]);
        }
        // Row past EOF (row 2; "X\n" has logical lines 0 and 1) continues the gutter without a number.
        assert_eq!(buf[2 * font.ch * w], gutter_bg());
        assert_eq!(buf[2 * font.ch * w + text_x], bg());
    }

    #[test]
    fn horizontal_extent_cache_tracks_source_epoch_and_two_slot_mru() {
        let key_a = HorizontalExtentKey {
            active_id: kwil_view_model::SessionDocumentId(1),
            source_epoch: 1,
            revision: 0,
            doc_len: 100,
            line_count: Some(2),
            top: 0,
            rows: 3,
            columns: 10,
            tab_size: 4,
        };
        let mut key_b = key_a;
        key_b.source_epoch = 2;
        assert_ne!(key_a, key_b);

        let (mut app, _rx) = search_ui::host_dispatch_tests::host("0123456789abcdef\n");
        assert_eq!(app.cached_horizontal_extent(10), (10, 16));
        assert_eq!(app.cached_horizontal_extent(9), (9, 16));
        let slots = app.horizontal_extent_cache.get();
        assert_eq!(slots[0].unwrap().0.columns, 9);
        assert_eq!(slots[1].unwrap().0.columns, 10);
        assert_eq!(app.cached_horizontal_extent(10), (10, 16));
        assert_eq!(app.horizontal_extent_cache.get()[0].unwrap().0.columns, 10);

        // Preview-only rows (line_source(0) == None) must bypass the cache cleanly.
        app.horizontal_extent_cache.set([None; 2]);
        let path = std::env::temp_dir().join("kwil-ui-gpu-preview-cache-test.txt");
        std::fs::write(&path, "0123456789abcdef\n").unwrap();
        let file = kwil_core_text::TextFile::open(&path).unwrap();
        let mut preview = View::from_preview(path.clone(), file, b"0123456789abcdef\n".to_vec());
        preview.set_rows(2);
        let active = app.view.active_id();
        *app.view.view_mut(active).unwrap() = preview;
        assert!(app.view.line(0).is_some());
        assert!(app.view.line_source(0).is_none());
        assert_eq!(app.cached_horizontal_extent(10), (10, 16));
        assert_eq!(app.horizontal_extent_cache.get(), [None; 2]);
        let _ = std::fs::remove_file(path);
    }
}

/// Logical key seam used by the real window host and its dispatch tests.
/// Settings capture stays ahead of this seam in `key`.
struct HostKey<'a> {
    logical_key: Key,
    text: Option<&'a str>,
    repeat: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HorizontalExtentKey {
    active_id: kwil_view_model::SessionDocumentId,
    source_epoch: u64,
    revision: u64,
    doc_len: u64,
    line_count: Option<u64>,
    top: u64,
    rows: usize,
    columns: usize,
    tab_size: usize,
}

type HorizontalExtentEntry = Option<(HorizontalExtentKey, (u64, u64))>;

#[derive(Default)]
struct StartupFonts {
    editor_ready: bool,
    chrome_ready: bool,
    finished: bool,
}

/// Tracks rapid left clicks in the editor body for word/line selection.
#[derive(Default)]
struct ClickCount {
    last: Option<(std::time::Instant, (usize, usize), u8)>,
}

impl ClickCount {
    const WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

    fn clear(&mut self) {
        self.last = None;
    }

    /// A drag is not a click: the next press starts counting again.
    fn drag(&mut self, pos: (usize, usize), slop: usize, selected: bool) {
        let still = |start: (usize, usize)| pos.0.abs_diff(start.0) <= slop && pos.1.abs_diff(start.1) <= slop;
        if selected || self.last.is_some_and(|(_, start, _)| !still(start)) {
            self.clear();
        }
    }

    fn register(&mut self, now: std::time::Instant, pos: (usize, usize), slop: usize) -> u8 {
        let count = match self.last {
            Some((at, prev, prev_count))
                if now.saturating_duration_since(at) <= Self::WINDOW
                    && pos.0.abs_diff(prev.0) <= slop
                    && pos.1.abs_diff(prev.1) <= slop =>
            {
                if prev_count >= 3 {
                    1
                } else {
                    prev_count + 1
                }
            }
            _ => 1,
        };
        self.last = Some((now, pos, count));
        count
    }
}

struct App {
    accessibility: Option<accessibility::Host>,
    accessibility_dirty: bool,
    themes: kwil_view_model::theme_session::ThemeHost,
    theme_hits: Vec<(Rect, usize)>,
    startup_fonts: StartupFonts,
    hex: hex_host::Host,
    wrap: wrap_ui::Host,
    about: about::About,
    markdown: markdown_ui::Host,
    context: context_menu::Context,
    context_area: Option<Rect>,
    logs: log_ui::Host,
    logs_ime: Option<log_ui::Composition>,
    search: Option<kwil_view_model::search_session::SearchSession>,
    search_panel: kwil_view_model::search_panel::SearchPanel,
    search_origin: Option<search_ui::Origin>,
    search_ime: Option<search_ui::Composition>,
    search_dirty: bool,
    search_unfocused: bool,
    search_area: Option<Rect>,
    compare_hover_row: Option<usize>,
    last_gutter_cols: usize,
    last_cursor_row: Option<u64>,
    last_bracket_rows: Option<[u64; 2]>,
    search_view: search_view::View,
    folder: folder_ui::Host,
    goto: Option<palette_ui::GoToPrompt>,
    goto_epoch: u64,
    goto_reveal: Option<(kwil_view_model::SessionDocumentId, u64)>,
    highlighting: Option<kwil_view_model::highlight_session::HighlightSession>,
    language_picker: language_ui::LanguagePickerUi,
    document: Box<shutdown::Failure>,
    palette: Option<kwil_view_model::palette_session::PaletteSession>,
    palette_dirty: bool,
    palette_area: Option<Rect>,
    settings_panel: Option<kwil_view_model::settings_session::SettingsSession>,
    settings_epoch: u64,
    settings_file_pending: bool,
    /// A command changed a setting and its save has not been confirmed yet.
    settings_toggle_pending: bool,
    settings_view: settings_ui::View,
    palette_view: palette_view::View,
    prompt_view: prompt_ui::View,
    welcome: welcome::Model,
    welcome_view: welcome_ui::WelcomeView,
    welcome_worker: Option<welcome::Worker>,
    file_types: Option<filetypes_ui::Page>,
    command_line: command_line_ui::State,
    registration_path: Option<std::path::PathBuf>,
    registration_starting: bool,
    registration_prep: Option<std::thread::JoinHandle<()>>,
    view: Workspace,
    frontend_document: kwil_view_model::SessionDocumentId,
    frontend_epoch: u64,
    opts: GuiOptions,
    proxy: HostProxy,
    on_first_frame: Option<Box<dyn FnOnce(Notify)>>,
    on_external_ready: Option<Box<dyn FnOnce(ExternalOpen)>>,
    external_open: Option<ExternalOpen>,
    external_inbox: kwil_view_model::document_worker::ExternalOpenInbox,
    external_activate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    external_wake_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    #[cfg(test)]
    external_activate_calls: std::cell::Cell<usize>,
    font_thread: Option<document_ui::StartupFont<Font>>,
    font_size: Option<std::sync::mpsc::SyncSender<f32>>,
    font: Option<Font>,
    gfx: Option<Gfx>,
    desktop_window: Option<desktop_window::Dialog>,
    desktop_dispatch: bool,
    pending_resize: Option<(usize, usize)>,
    resize_ready_at: Option<std::time::Instant>,
    window_placement: Option<window_placement::Service>,
    window_normal: Option<window_placement::Placement>,
    window_latest: Option<window_placement::Placement>,
    window_placement_loaded: bool,
    window_touched: bool,
    size: (usize, usize),
    mods: ModifiersState,
    pending: Damage,
    error: Option<GuiError>,
    horizontal: u64,
    wheel: wheel::Wheel,
    overlay_wheel: wheel::Wheel,
    pointer: (usize, usize),
    last_cursor: std::cell::Cell<Option<winit::window::CursorIcon>>,
    click_count: ClickCount,
    drag: Option<scrollbar::Drag>,
    started: std::time::Instant,
    composing: bool,
    ime_destination: Option<ime::Destination>,
    selecting: bool,
    aids: kwil_view_model::editing_aids::EditingAids,
    box_drag: Option<mouse_ui::BoxDrag>,
    text_drag: mouse_ui::TextDrag,
    edge_scroll_at: Option<std::time::Instant>,
    close_pending: bool,
    save_path: Option<String>,
    file_dialogs: file_dialog::Dialogs,
    close_dialog: Option<close_dialog::Ticket>,
    keys: Option<kwil_core_commands::keymap::KeymapEngine>,
    settings: Settings,
    zoom: zoom::Zoom,
    policy: RenderPolicy,
    smooth_scroll: remote::SmoothScroll,
    on_event: Box<dyn FnMut(GuiEvent)>,
    #[cfg(feature = "gpu")]
    gpu: Option<gpu::Gpu>,
    #[cfg(feature = "gpu")]
    gpu_started: bool,
    presenter_gpu: bool,
    font_loading: bool,
    font_reload_pending: bool,
    redraw_requested: bool,
    settings_loaded: bool,
    body_pixels: Vec<u32>,
    horizontal_extent_cache: std::cell::Cell<[HorizontalExtentEntry; 2]>,
    chrome_frame: Option<tabs::Frame>,
    chrome_dirty: bool,
    /// Chrome sizes for the window's monitor; independent of editor zoom.
    ui: chrome::Metrics,
    ui_font: Option<font::UiFont>,
    ui_font_thread: Option<document_ui::StartupFont<font::UiFont>>,
    ui_font_size: Option<std::sync::mpsc::SyncSender<f32>>,
    /// Bounded DPI reloads of the chrome face.
    ui_font_jobs: font::Coalesce,
    /// At most one fallback-face read per App, fenced to the asking face.
    ui_fallback: font::FallbackJobs,
    menu: menu::MenuBar,
    /// Last drawn menu list, restored from the body when the list changes.
    menu_area: Option<Rect>,
    menu_dirty: bool,
    hover: chrome::Hover,
    tab_drag: Option<tabs::Drag>,
    /// Clickable status fields as drawn: area, segment index, command.
    status_hits: Vec<(Rect, usize, &'static str)>,
    /// Header above the compare panes; painted only when its content changes.
    compare_header: compare_ui::Header,
    window_title: String,
    #[cfg(feature = "frame-harness")]
    metrics: harness::Metrics,
}

pub use kwil_view_model::document_worker::ExternalOpen;

/// Run with the original source owner and allocation counter. Pre-worker
/// refusal returns both unchanged; admitted failures retain their shutdown box.
#[must_use = "a refused startup returns the original Workspace and budget"]
pub fn run_workspace_with_external_open(
    workspace: Workspace,
    budget: kwil_view_model::visual_rows::AllocationBudget,
    opts: GuiOptions,
    on_first_frame: Box<dyn FnOnce(Notify)>,
    on_event: Box<dyn FnMut(GuiEvent)>,
    on_external_ready: Box<dyn FnOnce(ExternalOpen)>,
) -> std::ops::ControlFlow<GuiStartRefusal, Result<(), GuiError>> {
    let (mut document, event_loop, budget) = match document_ui::prepare_startup(workspace, budget, || {
        trace::mark("gui entry");
        EventLoop::<UserEvent>::with_user_event().build().map_err(GuiStartReason::EventLoop)
    }) {
        std::ops::ControlFlow::Break(refusal) => return std::ops::ControlFlow::Break(refusal),
        std::ops::ControlFlow::Continue(prepared) => prepared,
    };

    #[cfg(all(target_os = "macos", feature = "frame-harness"))]
    trace::mark("event loop built");
    let proxy = match HostProxy::admit(event_loop.create_proxy(), &budget) {
        Ok(proxy) => proxy,
        Err(error) => {
            // No callback/producer has ever escaped: this original loop is unstarted.
            document.frontend_error = Some(GuiError::Unavailable(error.to_string()));
            return std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(document)));
        }
    };
    document.notifications = Some(proxy.clone());
    let mut origin = match notification::OriginLoopOwner::<_, OriginUiOwners>::admit(event_loop, proxy.clone(), &budget)
    {
        Ok(origin) => origin,
        Err((unstarted_loop, error)) => {
            drop(unstarted_loop); // still no escaped callback or started producer
            document.frontend_error = Some(GuiError::Unavailable(error.to_string()));
            return std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(document)));
        }
    };
    // The retained original owner stays outside this guard too. Fallible font
    // spawns and source-free App initialization only borrow its preallocated box.
    let mut document = Some(document);
    let initialized =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<App, document_ui::FontSpawnFailure> {
            origin.receiver_mut().set_control_flow(ControlFlow::Wait);
            let proxy = proxy.clone();
            let open_proxy = proxy.clone();
            let external_activate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let external_wake_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let wake_activate = external_activate.clone();
            let wake_seq = external_wake_seq.clone();
            let (external_open, external_inbox) = kwil_view_model::document_worker::external_open_channel(move || {
                wake_activate.store(true, std::sync::atomic::Ordering::Release);
                wake_seq.fetch_add(1, std::sync::atomic::Ordering::Release);
                open_proxy
                    .send_event(UserEvent::OpenExternal)
                    .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "GUI closed"))
            });
            let failure = document.as_mut().unwrap();
            failure.external_producer = Some(external_open);
            failure.external_inbox = Some(external_inbox);
            let (font_size, font_size_rx) = std::sync::mpsc::sync_channel(1);
            failure.font_size = Some(font_size);
            let font_proxy = proxy.clone();
            failure.font.as_mut().unwrap().spawn_with_wake(
                move || Font::startup(font_size_rx),
                move || {
                    font_proxy
                        .send_owned_wake(UserEvent::StartupFontReady)
                        .map(|_| ())
                        .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
                },
            )?;
            let (ui_font_size, ui_font_size_rx) = std::sync::mpsc::sync_channel(1);
            failure.chrome_font_size = Some(ui_font_size);
            let font_proxy = proxy.clone();
            failure.chrome_font.as_mut().unwrap().spawn_with_wake(
                move || font::UiFont::startup(ui_font_size_rx),
                move || {
                    font_proxy
                        .send_owned_wake(UserEvent::StartupFontReady)
                        .map(|_| ())
                        .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
                },
            )?;
            let view = failure.workspace.as_ref().unwrap();
            let frontend_document = view.active_id();
            let frontend_epoch = view.input_epoch();
            let horizontal = view.horizontal_origin();
            Ok(App {
                accessibility: None,
                accessibility_dirty: true,
                themes: Default::default(),
                theme_hits: Vec::new(),
                startup_fonts: StartupFonts::default(),
                hex: Default::default(),
                wrap: wrap_ui::Host::with_budget(budget),
                search: None,
                search_panel: Default::default(),
                search_origin: None,
                search_ime: None,
                search_dirty: false,
                search_unfocused: false,
                search_area: None,
                compare_hover_row: None,
                last_gutter_cols: gutter_cols_for_lines(None),
                last_cursor_row: None,
                last_bracket_rows: None,
                search_view: Default::default(),
                folder: folder_ui::Host::new(&proxy),
                goto: None,
                goto_epoch: 0,
                goto_reveal: None,
                highlighting: None,
                language_picker: Default::default(),
                palette: None,
                palette_dirty: false,
                palette_area: None,
                settings_panel: None,
                settings_epoch: 0,
                settings_file_pending: false,
                settings_toggle_pending: false,
                settings_view: Default::default(),
                palette_view: Default::default(),
                prompt_view: Default::default(),
                welcome: Default::default(),
                welcome_view: Default::default(),
                welcome_worker: None,
                file_types: None,
                registration_path: None,
                registration_starting: false,
                registration_prep: None,
                command_line: Default::default(),
                frontend_document,
                frontend_epoch,
                opts,
                proxy,
                on_first_frame: Some(on_first_frame),
                on_external_ready: Some(on_external_ready),
                external_open: failure.external_producer.take(),
                about: Default::default(),
                markdown: failure.markdown.take().unwrap(),
                context: Default::default(),
                context_area: None,
                logs: Default::default(),
                logs_ime: None,
                external_inbox: failure.external_inbox.take().unwrap(),
                external_activate,
                external_wake_seq,
                #[cfg(test)]
                external_activate_calls: std::cell::Cell::new(0),
                font_thread: None,
                font_size: None,
                font: None,
                gfx: None,
                desktop_window: None,
                desktop_dispatch: false,
                pending_resize: None,
                resize_ready_at: None,
                window_placement: None,
                window_normal: None,
                window_latest: None,
                window_placement_loaded: false,
                window_touched: false,
                size: (0, 0),
                mods: ModifiersState::empty(),
                pending: Damage::default(),
                error: None,
                horizontal,
                wheel: Default::default(),
                overlay_wheel: Default::default(),
                pointer: (0, 0),
                last_cursor: std::cell::Cell::new(None),
                click_count: Default::default(),
                drag: None,
                started: std::time::Instant::now(),
                composing: false,
                ime_destination: None,
                selecting: false,
                aids: Default::default(),
                box_drag: None,
                text_drag: Default::default(),
                edge_scroll_at: None,
                close_pending: false,
                save_path: None,
                file_dialogs: file_dialog::Dialogs::default(),
                close_dialog: None,
                keys: None,
                settings: Settings::default(),
                zoom: zoom::Zoom::default(),
                policy: RenderPolicy::new(Default::default(), remote::detect()),
                smooth_scroll: Default::default(),
                on_event,
                #[cfg(feature = "gpu")]
                gpu: None,
                #[cfg(feature = "gpu")]
                gpu_started: false,
                presenter_gpu: false,
                font_loading: false,
                font_reload_pending: false,
                redraw_requested: false,
                settings_loaded: false,
                body_pixels: Vec::new(),
                horizontal_extent_cache: std::cell::Cell::new([None; 2]),
                chrome_frame: None,
                chrome_dirty: true,
                ui: chrome::Metrics::default(),
                ui_font: None,
                ui_font_thread: None,
                ui_font_size: None,
                ui_font_jobs: font::Coalesce::default(),
                ui_fallback: font::FallbackJobs::default(),
                menu: menu::MenuBar::default(),
                menu_area: None,
                menu_dirty: false,
                hover: chrome::Hover::None,
                tab_drag: None,
                status_hits: Vec::new(),
                compare_header: compare_ui::Header::default(),
                window_title: String::new(),
                #[cfg(feature = "frame-harness")]
                metrics: Default::default(),
                // All setup above is source-free. These final two moves cannot invoke
                // allocation, callbacks or I/O; no panic can strand a temporary source.
                view: document.as_mut().unwrap().workspace.take().unwrap(),
                document: document.take().unwrap(),
            })
        }));
    let mut app = match initialized {
        Ok(Ok(app)) => std::mem::ManuallyDrop::new(app),
        result => {
            let mut failure = document.take().unwrap();
            match result {
                Ok(Err(error)) => {
                    failure.font_spawn_error = Some(error);
                    failure.frontend_error = Some(GuiError::Unavailable("font startup refused".into()));
                }
                Err(payload) => failure.panic = Some(payload),
                Ok(Ok(_)) => unreachable!(),
            }
            let _ = failure.retry();
            return std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(failure)));
        }
    };
    app.font_thread = app.document.font.take();
    app.font_size = app.document.font_size.take();
    app.ui_font_thread = app.document.chrome_font.take();
    app.ui_font_size = app.document.chrome_font_size.take();
    // The complete App also stays outside catch_unwind during native setup and
    // dispatch. Every original source/worker owner survives an unexpected panic.
    let attempted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        app.window_placement = match window_placement::Service::start(app.opts.hidden, app.proxy.clone()) {
            Ok(worker) => Some(worker),
            Err(error) => {
                let _ =
                    app.proxy.send_event(UserEvent::Notice(format!("Window position won't be remembered: {error}")));
                None
            }
        };
        app.logs.admit_projection_disk(1 << 30); // Same aggregate disk admission as SearchWorker::new.
        origin.receiver_mut().run_app_on_demand(&mut *app)
    }));
    let result = match attempted {
        Ok(result) => result,
        Err(payload) => {
            app.document.panic = Some(payload);
            Ok(())
        }
    };
    // Seal notification/admission without waiting on this origin/UI thread.
    app.external_inbox.close();
    proxy.request_terminal();
    app.document.deadline.get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(35));
    if let Some(transport) = &app.document.live.transport {
        transport.request_off_ui_wakes();
    }
    let App {
        document: mut failure,
        view,
        wrap,
        markdown,
        logs,
        highlighting,
        search_panel,
        search,
        error,
        external_inbox,
        external_open,
        font_thread,
        font_size,
        ui_font_thread,
        ui_font_size,
        registration_prep,
        welcome_worker,
        file_types,
        settings_panel,
        window_placement,
        window_latest,
        about,
        palette,
        #[cfg(feature = "gpu")]
        gpu,
        accessibility,
        gfx,
        desktop_window,
        file_dialogs,
        close_dialog,
        ..
    } = std::mem::ManuallyDrop::into_inner(app);
    origin.retain_owners((accessibility, gfx, desktop_window, file_dialogs, close_dialog));
    failure.auxiliary = shutdown::AuxiliaryOwners {
        prep: registration_prep,
        welcome: welcome_worker,
        registration: file_types,
        settings: settings_panel,
        placement: window_placement.map(|service| (service, window_latest)),
        diagnostics: Some(about),
        palette,
        #[cfg(feature = "gpu")]
        gpu,
    };
    failure.frontend_error = error;
    failure.event_loop_error = result.err();
    failure.font = font_thread;
    failure.font_size = font_size;
    failure.chrome_font = ui_font_thread;
    failure.chrome_font_size = ui_font_size;
    failure.attach(shutdown::Owners {
        view,
        wrap,
        markdown,
        logs,
        highlighting,
        search_panel,
        search,
        external_inbox,
        external_open,
    });
    let cleanup = failure.retry();
    if cleanup.is_err()
        || failure.auxiliary_error.is_some()
        || failure.frontend_error.is_some()
        || failure.event_loop_error.is_some()
        || failure.live.start_failure.is_some()
        || failure.live.prepare_refusal.is_some()
    {
        return std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(failure)));
    }
    let success = match failure.take_final_success() {
        Ok(success) => success,
        Err(_) => return std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(failure))),
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| origin.release(success))) {
        Ok(Ok(())) => std::ops::ControlFlow::Continue(Ok(())),
        Ok(Err(reason)) => {
            failure.notification_refused(reason);
            std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(failure)))
        }
        Err(payload) => {
            failure.panic = Some(payload);
            failure.notification_refused(notification::Reason::NativePanicked);
            std::ops::ControlFlow::Continue(Err(GuiError::Shutdown(failure)))
        }
    }
}

impl App {
    fn start_startup_fonts(&mut self, window: &Window) {
        if let Some(font_size) = self.font_size.take() {
            let _ =
                zoom::start_font_rasterization(font_size, self.settings.font.size, window.scale_factor(), self.zoom);
        }
        self.ui = chrome::Metrics::new(window.scale_factor());
        self.ui.caption = platform::caption(&self.ui, window.fullscreen().is_some());
        if let Some(ui_font_size) = self.ui_font_size.take() {
            let _ = ui_font_size.try_send(self.ui.text_px());
        }
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("font scale sent");
    }

    #[cfg(feature = "frame-harness")]
    fn content_trace_paint_allowed(&self) -> bool {
        // A checked preview is paint authority while binary/open ownership is
        // still pending. Follow the renderer's paint fence, never its input fence.
        !(self.binary_blocks_paint()
            || self.document_input_blocked()
            || self.view.hex_active()
            || self.view.compare.open
            || self.wrap_owns_text()
            || self.view.wrap_input_blocked()
            || self.welcome.visible()
            || self.language_open()
            || self.palette_open()
            || self.settings_open()
            || self.search_panel.is_open()
            || self.logs.is_open()
            || self.save_path.is_some()
            || self.menu.dropdown.is_some()
            || self.menu_area.is_some()
            || self.context.is_open())
    }

    #[cfg(all(windows, feature = "gpu"))]
    fn paint_pending(&self) -> bool {
        self.pending != Damage::default()
            || self.document.live.update.is_some()
            || self.language_picker.dirty
            || self.chrome_dirty
            || self.palette_dirty
            || self.menu_dirty
            || self.overlay_paint_pending()
    }

    fn try_finish_startup(&mut self, el: &ActiveEventLoop) {
        use document_ui::FontProduct;
        if self.startup_fonts.finished || self.gfx.is_none() {
            return;
        }
        if !self.startup_fonts.editor_ready {
            match self.font_thread.as_mut().map(|worker| worker.try_take_product()) {
                Some(FontProduct::Ready(Some(mut font))) => {
                    font.apply_preferences(&self.settings.font);
                    font.tab_size = self.settings.editor.tab_size as usize;
                    self.font = Some(font);
                    self.startup_fonts.editor_ready = true;
                }
                Some(FontProduct::Pending) => return,
                Some(FontProduct::Failed(reason)) => {
                    self.error = Some(GuiError::Unavailable(format!("font startup retained: {reason:?}")));
                    el.exit();
                    return;
                }
                Some(FontProduct::Ready(None)) | None => {
                    self.error = Some(GuiError::NoFont);
                    el.exit();
                    return;
                }
            }
        }
        if !self.startup_fonts.chrome_ready {
            match self.ui_font_thread.as_mut().map(|worker| worker.try_take_product()) {
                Some(FontProduct::Ready(font)) => {
                    self.ui_font = font;
                    self.startup_fonts.chrome_ready = true;
                }
                Some(FontProduct::Pending) => return,
                Some(FontProduct::Failed(reason)) => {
                    self.error = Some(GuiError::Unavailable(format!("chrome font startup retained: {reason:?}")));
                    el.exit();
                    return;
                }
                None => self.startup_fonts.chrome_ready = true,
            }
        }
        self.startup_fonts.finished = true;
        let size = self.gfx.as_ref().unwrap().window.inner_size();
        self.size = (size.width as usize, size.height as usize);
        let scale = self.gfx.as_ref().unwrap().window.scale_factor();
        if self.ui.scale != scale {
            self.monitor_scale_changed(scale);
        }
        self.finish_startup(el);
    }

    fn finish_startup(&mut self, el: &ActiveEventLoop) {
        self.resize_surface();
        let rows = self.content_rows();
        let d = self.view.set_rows(rows);
        self.apply(d);
        if !self.render() && self.force_exit() {
            el.exit();
            return;
        }
        trace::mark("first frame presented");
        self.start_search();
        let highlight_proxy = self.proxy.clone();
        self.highlighting = kwil_view_model::highlight_session::HighlightSession::new(move || {
            let _ = highlight_proxy.send_event(UserEvent::HighlightsReady);
        })
        .ok();
        if !self.wrap_owns_text()
            && !self.view.wrap_input_blocked()
            && !self.view.hex_active()
            && let Some(highlighting) = &mut self.highlighting
        {
            highlighting.update(&self.view);
        }
        if self.wrap_owns_text() {
            self.wrap_update_highlights();
        }
        let root = if self.opts.hidden {
            match std::env::var_os("KWIL_WORKSPACE_ROOT")
                .map(std::path::PathBuf::from)
                .filter(|root| root.is_absolute())
            {
                Some(root) => Some(root),
                None => {
                    self.error = Some(GuiError::Settings(
                        "Hidden document worker requires an absolute isolated workspace root".into(),
                    ));
                    el.exit();
                    return;
                }
            }
        } else {
            None
        };
        self.start_document_at(root);
        if let Some(native) = self.gfx.as_mut().and_then(|gfx| gfx.native.as_mut()) {
            native.connect();
        }
        self.apply_native_theme();
        (self.on_event)(GuiEvent::RenderPolicyChanged(self.policy.clone()));
        let proxy = self.proxy.clone();
        let hidden = self.opts.hidden;
        std::thread::spawn(move || {
            let root = if hidden {
                std::env::var_os("KWIL_WORKSPACE_ROOT")
                    .map(std::path::PathBuf::from)
                    .filter(|root| root.is_absolute())
                    .ok_or_else(|| "Hidden palette requires an absolute isolated workspace root".to_string())
            } else {
                std::env::current_dir().map_err(|error| error.to_string())
            };
            let _ = proxy.send_event(UserEvent::PaletteRoot(root));
            let result = std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| Settings::path(&exe).map_err(|e| e.to_string()));
            let _ = proxy.send_event(UserEvent::SettingsPath(result));
        });
        #[cfg(feature = "frame-harness")]
        if self.opts.hidden && std::env::var_os("KWIL_FRAME_SCRIPT").is_some() {
            harness::start(self.proxy.clone());
        }
        if let Some(cb) = self.on_first_frame.take() {
            let p = self.proxy.clone();
            cb(Box::new(move |msg| {
                let _ = p.send_event(UserEvent::Notice(msg));
            }));
        }
        if let Some(callback) = self.on_external_ready.take() {
            let inner = self.external_open.take().unwrap();
            let activate = self.external_activate.clone();
            let wake_seq = self.external_wake_seq.clone();
            let proxy = self.proxy.clone();
            callback(Box::new(move |request| {
                let before = wake_seq.load(std::sync::atomic::Ordering::Acquire);
                inner(request)?;
                let after = wake_seq.load(std::sync::atomic::Ordering::Acquire);
                if after == before {
                    // The inbox already had pending=true (e.g. deferred behind
                    // a modal), so `wake()` did not fire. Still mark this fresh
                    // arrival so the window/modal activates on the UI thread.
                    activate.store(true, std::sync::atomic::Ordering::Release);
                    let _ = proxy.send_event(UserEvent::OpenExternal);
                }
                Ok(())
            }));
        }
    }

    fn ch(&self) -> usize {
        self.font.as_ref().map_or(16, |f| f.ch)
    }

    fn text_rows(&self) -> usize {
        self.body_area().height.saturating_sub(self.ui.bar) / self.ch()
    }

    fn content_rows(&self) -> usize {
        let rows = self.text_rows();
        if self.view.hex_active() { rows.saturating_sub(1) } else { rows }
    }

    /// Chrome comes from DPI metrics; only the text grid uses the editor font.
    fn body_area(&self) -> kwil_view_model::TabArea {
        compare_ui::layout(self.reserved_body_area(), &self.ui, self.view.compare.open).1
    }

    /// The compare header, reserved above the compare body while it is open.
    fn compare_bar(&self) -> Option<Rect> {
        compare_ui::layout(self.reserved_body_area(), &self.ui, self.view.compare.open).0
    }

    fn reserved_body_area(&self) -> kwil_view_model::TabArea {
        let mut area = self.layout().body;
        if !self.view.hex_active() && self.markdown_mode() == markdown_ui::Mode::Split {
            area.width /= 2;
        }
        log_ui::layout(area, &self.ui, !self.view.hex_active() && self.logs.is_open()).body
    }

    fn gutter_cols(&self) -> usize {
        gutter_cols_for_lines(self.view.line_count())
    }

    fn text_start_px(&self, cw: usize) -> usize {
        self.gutter_cols() * cw + text_pad_left(&self.ui)
    }

    fn columns(&self) -> u64 {
        let cw = self.font.as_ref().map_or(8, |f| f.cw);
        (self.body_area().width.saturating_sub(self.ui.bar + self.text_start_px(cw)) / cw) as u64
    }

    fn cached_horizontal_extent(&self, columns: usize) -> (u64, u64) {
        let columns = columns.clamp(1, 4096);
        let tab_size = self.settings.editor.tab_size as usize;
        if let Some(editor) = self.view.editor()
            && self.view.line(0).is_some()
            && self.view.line_source(0).is_some()
        {
            let active_id = self.view.active_id();
            let key = HorizontalExtentKey {
                active_id,
                source_epoch: editor.document().hex_source(active_id.0).epoch,
                revision: editor.document().revision(),
                doc_len: editor.document().snapshot().len(),
                line_count: self.view.line_count(),
                top: self.view.top(),
                rows: self.view.rows(),
                columns,
                tab_size,
            };
            let slots = self.horizontal_extent_cache.get();
            if let Some((cached_key, cached)) = slots[0]
                && cached_key == key
            {
                return cached;
            }
            if let Some((cached_key, cached)) = slots[1]
                && cached_key == key
            {
                self.horizontal_extent_cache.set([Some((cached_key, cached)), slots[0]]);
                return cached;
            }
            let extent = horizontal_extent(&self.view, columns, tab_size);
            self.horizontal_extent_cache.set([Some((key, extent)), slots[0]]);
            return extent;
        }
        horizontal_extent(&self.view, columns, tab_size)
    }

    fn bars(&self) -> (scrollbar::Bar, scrollbar::Bar) {
        if self.view.hex_active() {
            return self.hex_bars();
        }
        let body = self.body_area();
        let height = body.height.saturating_sub(self.ui.bar);
        if self.logs.owns_body() {
            let (top, horizontal) = self.logs.viewport_position();
            let (total, exact, max_bytes) = self.logs.viewport_extent();
            let visible = (height / self.ch().max(1)).min(4096) as u64;
            let total = if exact { total } else { total.max(top.saturating_add(visible + 1)) };
            return (
                scrollbar::Bar::sized(0, height, visible, total, top, self.ui.min_thumb),
                scrollbar::Bar::sized(
                    0,
                    body.width.saturating_sub(self.ui.bar),
                    self.columns(),
                    max_bytes,
                    horizontal,
                    self.ui.min_thumb,
                ),
            );
        }
        if self.wrap_owns_text() {
            return (
                self.wrap_source_scrollbar()
                    .unwrap_or_else(|| scrollbar::Bar::sized(0, height, 0, 0, 0, self.ui.min_thumb)),
                scrollbar::Bar::sized(0, body.width.saturating_sub(self.ui.bar), 0, 0, 0, self.ui.min_thumb),
            );
        }
        // Keep a cell for the caret after the final glyph, including at EOF.
        let (page, total) = self.cached_horizontal_extent(self.columns().saturating_sub(1) as usize);
        (
            scrollbar::Bar::sized(
                0,
                height,
                self.view.rows() as u64,
                self.view.line_count().unwrap_or(self.view.rows() as u64),
                self.view.top(),
                self.ui.min_thumb,
            ),
            scrollbar::Bar::sized(
                0,
                body.width.saturating_sub(self.ui.bar),
                page,
                total,
                self.horizontal,
                self.ui.min_thumb,
            ),
        )
    }

    /// Hover, press, focus and maximised state of the client-drawn title row.
    fn title_state(&self) -> titlebar::State {
        self.gfx.as_ref().and_then(|gfx| gfx.native.as_ref()).map_or_else(Default::default, |n| n.title_state())
    }

    /// Runs a window button for assistive technology; pointer clicks on it
    /// arrive as native system commands instead.
    fn window_button(&mut self, el: &ActiveEventLoop, button: titlebar::Button) {
        let Some(gfx) = &self.gfx else { return };
        match button {
            titlebar::Button::Minimize => gfx.window.set_minimized(true),
            titlebar::Button::Maximize => gfx.window.set_maximized(!gfx.window.is_maximized()),
            titlebar::Button::Close => self.request_close(Some(el), false),
        }
    }

    /// Current tab strip, built exactly as it is drawn.
    fn tab_frame(&mut self) -> tabs::Frame {
        let title = self.title_state();
        let mut frame = tabs::frame(
            &self.view,
            self.layout(),
            &self.ui,
            self.ch(),
            self.settings.tabs.layout,
            self.ui_font.as_mut(),
            self.hover,
            title,
        );
        frame.drag = self.tab_drag.filter(|drag| drag.drop.is_some());
        let body = self.body_area();
        frame.geometry.body = body;
        frame.geometry.text = kwil_view_model::TabArea {
            x: body.x,
            y: body.y,
            width: body.width.saturating_sub(self.ui.bar),
            height: body.height.saturating_sub(self.ui.bar) / self.ch() * self.ch(),
        };
        frame
    }

    /// Scrollbar thumb under the pointer, for hover feedback.
    fn thumb_hover(&self) -> Option<chrome::Hover> {
        let body = self.body_area();
        if !body.contains(self.pointer.0, self.pointer.1) {
            return None;
        }
        let (x, y) = (self.pointer.0 - body.x, self.pointer.1 - body.y);
        let track = body.height.saturating_sub(self.ui.bar);
        // Text-area moves stay cheap: the horizontal extent reads row tails,
        // so it is measured only while the pointer is over that track.
        if x >= body.width.saturating_sub(self.ui.bar) && y < track {
            let v = self.bars().0;
            return (v.maximum > 0 && v.contains_thumb(y)).then_some(chrome::Hover::VerticalThumb);
        }
        if y >= track && y < track + self.ui.bar {
            let h = self.bars().1;
            return (x < h.length && h.maximum > 0 && h.contains_thumb(x)).then_some(chrome::Hover::HorizontalThumb);
        }
        None
    }

    /// Recomputes the hover target; a change damages only chrome and status.
    fn sync_presenter(&mut self) -> bool {
        let active = self.gpu_active();
        if active == self.presenter_gpu {
            return false;
        }
        self.presenter_gpu = active;
        #[cfg(feature = "gpu")]
        if let Some(gpu) = &mut self.gpu {
            gpu.invalidate();
        }
        #[cfg(all(windows, feature = "gpu"))]
        if !active && let Some(canvas) = self.gfx.as_ref().and_then(|gfx| gfx.gpu_canvas.as_ref()) {
            canvas.hide();
        }
        self.pending.full = true;
        self.chrome_dirty = true;
        self.request_frame();
        true
    }
    fn gpu_active(&self) -> bool {
        #[cfg(feature = "gpu")]
        {
            self.gpu.is_some()
                // Metal/wgpu exposes no damage present API. AppKit owns macOS
                // presentation, including when the GPU preference is selected.
                && !cfg!(target_os = "macos")
                && !self.policy.remote()
                // DXGI resize can stall even after retirement. CPU owns drag
                // frames; GPU resumes once at the final native geometry.
                && !self.gfx.as_ref().and_then(|gfx| gfx.native.as_ref()).is_some_and(|n| n.in_size_move())
                && self.opts.renderer.unwrap_or(self.settings.render.backend)
                    != kwil_core_commands::settings::RenderBackend::Cpu
        }
        #[cfg(not(feature = "gpu"))]
        {
            false
        }
    }
    fn update_pointer_cursor(&self) {
        let Some(gfx) = &self.gfx else {
            return;
        };
        let icon = self.pointer_cursor();
        if self.last_cursor.get() == Some(icon) {
            return;
        }
        self.last_cursor.set(Some(icon));
        gfx.window.set_cursor(icon);
    }
    fn pointer_cursor(&self) -> winit::window::CursorIcon {
        use winit::window::CursorIcon;
        let pointer = self.pointer;
        if let Some(drag) = self.drag {
            return if drag.vertical { CursorIcon::NsResize } else { CursorIcon::EwResize };
        }
        if self.search_view.dock.drag.is_some() {
            return CursorIcon::NsResize;
        }
        if self.folder.drag.is_some() {
            return CursorIcon::EwResize;
        }
        if self.tab_drag.is_some_and(|drag| drag.drop.is_some()) {
            return CursorIcon::Grabbing;
        }
        if self.selecting && !self.view.hex_active() && self.surface_at(pointer) == Layer::Page {
            return CursorIcon::Text;
        }
        if self.context.is_open() {
            return if self.context.interactive_at(pointer) { CursorIcon::Pointer } else { CursorIcon::Default };
        }
        if self.menu.state.is_open() {
            let over_menu_control = self.menu.titles.iter().any(|area| area.contains(pointer.0, pointer.1))
                || self.menu.toolbar.iter().any(|tool| tool.enabled && tool.rect.contains(pointer))
                || self.menu.dropdown.as_ref().is_some_and(|list| {
                    list.up.is_some_and(|s| s.contains(pointer.0, pointer.1))
                        || list.down.is_some_and(|s| s.contains(pointer.0, pointer.1))
                        || list
                            .row_at(self.menu.state, pointer)
                            .is_some_and(|(_, cmd)| menu::enabled(&self.menu_available(), cmd))
                });
            return if over_menu_control { CursorIcon::Pointer } else { CursorIcon::Default };
        }
        if self.surface_at(pointer) == Layer::Search {
            if self.search_view.hover == Some(search_view::Target::Resize) {
                return CursorIcon::NsResize;
            }
            if self.search_view.is_text_field(pointer) {
                return CursorIcon::Text;
            }
            if self.search_view.is_interactive(pointer) {
                return CursorIcon::Pointer;
            }
            return CursorIcon::Default;
        }
        if self.settings_open() {
            if let Some(target) = self.settings_view.hover {
                return if matches!(
                    target,
                    settings_ui::Target::Search
                        | settings_ui::Target::Edit { .. }
                        | settings_ui::Target::EntryColumn(_)
                ) {
                    CursorIcon::Text
                } else {
                    CursorIcon::Pointer
                };
            }
            return CursorIcon::Default;
        }
        if self.palette_open() {
            if self.palette_view.hover.is_some() {
                return CursorIcon::Pointer;
            }
            if let Some(area) = self.palette_area.filter(|a| a.contains(pointer)) {
                let sizes = desktop::Sizes::new(&self.ui);
                if pointer.1 < area.y + sizes.gap + sizes.control {
                    return CursorIcon::Text;
                }
            }
            return CursorIcon::Default;
        }
        if self.save_path.is_some() {
            return if self.prompt_view.hover.is_some() {
                CursorIcon::Pointer
            } else if self.prompt_view.input_rect.is_some_and(|a| a.contains(pointer)) {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            };
        }
        if self.surface_at(pointer) == Layer::Folder {
            return match self.folder.hover {
                Some(folder_ui::Target::Edge) => CursorIcon::EwResize,
                Some(folder_ui::Target::Row(_)) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            };
        }
        let modal = self.file_modal() || self.language_owns_input() || self.logs.is_open();
        let over_button = matches!(
            self.hover,
            chrome::Hover::Title(_)
                | chrome::Hover::Tab(_)
                | chrome::Hover::Close(_)
                | chrome::Hover::Previous
                | chrome::Hover::Next
                | chrome::Hover::NewTab
                | chrome::Hover::Status(_)
                | chrome::Hover::CompareToggle(_)
                | chrome::Hover::VerticalThumb
                | chrome::Hover::HorizontalThumb
        ) || self.menu.toolbar.iter().any(|tool| tool.enabled && tool.rect.contains(pointer))
            || self.menu.titles.iter().any(|area| area.contains(pointer.0, pointer.1))
            || self.status_hits.iter().any(|(area, _, _)| area.contains(pointer))
            || self.compare_toggle_at(pointer).is_some();
        if over_button {
            return CursorIcon::Pointer;
        }
        let text = !modal
            && self.markdown_mode() != markdown_ui::Mode::Preview
            && self.chrome_frame.as_ref().is_some_and(|frame| frame.geometry.text.contains(pointer.0, pointer.1))
            && !markdown_ui::preview_area(self).is_some_and(|area| area.contains(pointer));
        if text { CursorIcon::Text } else { CursorIcon::Default }
    }
    fn update_hover(&mut self) {
        let (x, y) = self.pointer;
        let lay = self.layout();
        let hover = if let Some(index) = self.menu.titles.iter().position(|title| title.contains(x, y)) {
            chrome::Hover::Title(index)
        } else if lay.strip.contains(x, y) {
            let frame = self.tab_frame();
            tabs::hover(&frame, x, y)
        } else if lay.status.contains(x, y) {
            self.status_hits
                .iter()
                .find(|(rect, _, _)| rect.contains((x, y)))
                .map_or(chrome::Hover::None, |(_, index, _)| chrome::Hover::Status(*index))
        } else if let Some(toggle) = self.compare_toggle_at((x, y)) {
            chrome::Hover::CompareToggle(toggle)
        } else {
            self.thumb_hover().unwrap_or_default()
        };
        if hover != self.hover {
            self.hover = hover;
            self.chrome_dirty = true;
            self.apply(Damage { status: true, ..Default::default() });
        }
    }

    fn page_bytes(&self) -> u64 {
        if self.wrap_owns_text() {
            return self.wrap_page().map_or(1, |page| {
                page.rows()
                    .last()
                    .map_or(1, |row| row.source_coverage.end.saturating_sub(page.anchor.source_byte).max(1))
            });
        }
        self.cached_horizontal_extent(self.columns() as usize).0
    }

    fn scroll_bar(&mut self, vertical: bool, offset: u64) {
        if self.hex_scroll_bar(vertical, offset) {
            return;
        }
        if self.logs.owns_body() {
            let (top, horizontal) = self.logs.viewport_position();
            self.logs_scroll_to(if vertical { offset } else { top }, if vertical { horizontal } else { offset });
            return;
        }
        self.wrap_sync_live();
        if self.wrap_owns_text() {
            if vertical
                && let Err(error) = self
                    .wrap_fill(kwil_view_model::visual_rows::TopAnchor { source_byte: offset, ..Default::default() })
            {
                let damage = self.view.set_notice(error.to_string());
                self.apply(damage);
            }
            return;
        }
        if vertical {
            let delta = (offset as i128 - self.view.top() as i128).clamp(i64::MIN as i128, i64::MAX as i128);
            let damage = self.view.scroll(delta as i64);
            self.apply(damage);
        } else if self.horizontal != offset {
            self.horizontal = offset;
            let damage = self.view.set_horizontal_window(offset, 64 << 10);
            self.apply(damage);
        }
    }

    fn pointer_down(&mut self) {
        let body = self.body_area();
        if !body.contains(self.pointer.0, self.pointer.1) {
            return;
        }
        let (x, y) = (self.pointer.0 - body.x, self.pointer.1 - body.y);
        let (v, h) = self.bars();
        let vertical = x >= body.width.saturating_sub(self.ui.bar) && y < v.length;
        let horizontal = y >= v.length && y < v.length + self.ui.bar && x < h.length;
        if !vertical && !horizontal {
            return;
        }
        let (bar, pixel, offset, page) = if vertical {
            (
                v,
                y,
                if self.view.hex_active() {
                    self.view.hex_session().map_or(0, |s| s.view().top())
                } else if self.logs.owns_body() {
                    self.logs.viewport_position().0
                } else if self.wrap_owns_text() {
                    self.wrap_page().map_or(0, |page| page.anchor.source_byte)
                } else {
                    self.view.top()
                },
                if self.wrap_owns_text() { self.page_bytes() } else { self.text_rows() as u64 },
            )
        } else {
            (
                h,
                x,
                if self.view.hex_active() {
                    self.hex.horizontal
                } else if self.logs.owns_body() {
                    self.logs.viewport_position().1
                } else {
                    self.horizontal
                },
                if self.view.hex_active() {
                    (body.width.saturating_sub(self.ui.bar) / self.font.as_ref().map_or(8, |f| f.cw).max(1)) as u64
                } else if self.logs.owns_body() {
                    self.columns()
                } else {
                    self.page_bytes()
                },
            )
        };
        if bar.contains_thumb(pixel) {
            self.drag = Some(scrollbar::Drag::new(vertical, bar, pixel, offset));
        } else {
            self.scroll_bar(vertical, bar.page(pixel, offset, page));
        }
    }

    fn monitor_scale_changed(&mut self, scale_factor: f64) {
        self.close_language();
        self.drag = None;
        self.selecting = false;
        let fullscreen = self.gfx.as_ref().is_some_and(|gfx| gfx.window.fullscreen().is_some());
        self.ui = chrome::Metrics::new(scale_factor);
        self.ui.caption = platform::caption(&self.ui, fullscreen);
        self.reload_ui_font();
        self.chrome_dirty = true;
        let rows = self.content_rows();
        let damage = self.view.set_rows(rows);
        self.apply(Damage { full: true, status: true, ..Default::default() });
        self.apply(damage);
        self.reload_font();
    }

    fn apply(&mut self, mut d: Damage) {
        self.accessibility_dirty |= d != Damage::default();
        if self.document_input_blocked() {
            d.rows.extend(self.sync_aids(d.scroll));
            let rows = self.text_rows();
            if self.document.live.update.is_some() {
                self.document.live.row_shift = self.document.live.row_shift.saturating_sub(d.scroll);
            }
            queue_damage(&mut self.pending, d, rows, self.font.as_mut());
            self.request_frame();
            return;
        }
        let hex_damage = self.sync_hex_host();
        d.full |= hex_damage.full;
        d.status |= hex_damage.status;
        d.rows.extend(hex_damage.rows);
        if self.sync_presenter() {
            d.full = true;
        }
        if !self.view.hex_active() {
            self.sync_markdown();
            self.sync_logs();
        }
        self.wrap_sync_live();
        self.wrap_lend_source();
        // Addressed events/edits invalidate search by document + revision.
        // This only captures an existing typed Editor snapshot, never decodes.
        // Find in Files does not need the text: a replacement goes on.
        let files = self.search_panel.mode() == kwil_view_model::search_panel::SearchMode::Files;
        if (files || !self.view.hex_active())
            && let Some(session) = &mut self.search
        {
            match self.search_panel.sync_document(session, &self.view) {
                Ok(outcome) => {
                    let panel = outcome.damage.panel || outcome.damage.signal;
                    if !panel || self.search_paint_admitted() {
                        self.search_dirty |= panel;
                        d.status |= outcome.damage.status;
                    }
                    // The open card shows its own state (see search_outcome).
                    if outcome.damage.status && !self.search_panel.is_open() {
                        self.view.set_notice(self.search_panel.status().to_owned());
                    }
                    if !self.wrap_owns_text() {
                        d.rows.extend(outcome.damage.hit_rows);
                    } else if outcome.damage.changed() {
                        // The rows of the hits are counted in whole lines.
                        d.rows.extend(0..self.text_rows());
                    }
                }
                Err(error) => {
                    self.search_panel.set_error(error);
                    self.search_dirty = true;
                }
            }
        }
        self.sync_goto_identity();
        self.sync_language_identity();

        if !self.wrap_owns_text()
            && !self.view.wrap_input_blocked()
            && !self.view.hex_active()
            && let Some(highlighting) = &mut self.highlighting
        {
            highlighting.invalidate_painted(&self.view, &d);
            highlighting.update(&self.view);
        }
        if self.wrap_owns_text() || self.view.wrap_input_blocked() {
            self.wrap_update_highlights();
        }
        // Damage only changed cue rows (active line, bracket match, gutter width digit transition).
        if !self.view.hex_active() && !self.wrap_owns_text() && !self.view.compare.open {
            let gutter_cols = self.gutter_cols();
            if gutter_cols != self.last_gutter_cols {
                self.last_gutter_cols = gutter_cols;
                d.full = true;
            }
            let top = self.view.top();
            let vis_rows = self.text_rows();
            let push_abs = |d: &mut Damage, abs: u64| {
                if let Some(rel) = abs.checked_sub(top)
                    && (rel as usize) < vis_rows
                {
                    d.rows.push(rel as usize);
                }
            };
            let active_row =
                self.view.editor().and_then(|e| e.byte_position(e.primary_cursor().head).ok().map(|p| p.0));
            if active_row != self.last_cursor_row {
                if let Some(old) = self.last_cursor_row {
                    push_abs(&mut d, old);
                }
                if let Some(new) = active_row {
                    push_abs(&mut d, new);
                }
                self.last_cursor_row = active_row;
            }
            let bracket_rows = self.view.editor().and_then(|e| {
                let tab = self.settings.editor.tab_size as usize;
                let pair = find_matching_bracket(&self.view, e, tab)?;
                Some([pair[0].0, pair[1].0])
            });
            if bracket_rows != self.last_bracket_rows {
                if let Some([a, b]) = self.last_bracket_rows {
                    push_abs(&mut d, a);
                    if b != a {
                        push_abs(&mut d, b);
                    }
                }
                if let Some([a, b]) = bracket_rows {
                    push_abs(&mut d, a);
                    if b != a {
                        push_abs(&mut d, b);
                    }
                }
                self.last_bracket_rows = bracket_rows;
            }
        }
        let changed = self.sync_aids(d.scroll);
        if !d.full {
            d.rows.extend(changed);
        }
        if d == Damage::default()
            && !self.chrome_dirty
            && !self.palette_dirty
            && !self.menu_dirty
            && !self.search_dirty
            && !self.language_picker.dirty
        {
            return;
        }
        let rows = self.text_rows();
        if self.document.live.update.is_some() {
            self.document.live.row_shift = self.document.live.row_shift.saturating_sub(d.scroll);
        }
        queue_damage(&mut self.pending, d, rows, self.font.as_mut());
        if let Some(dialog) = &self.desktop_window {
            dialog.gfx.window.request_redraw();
        }
        if let Some(g) = &self.gfx {
            self.redraw_requested = true;
            g.window.request_redraw();
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, ev: &KeyEvent) {
        if ev.state != ElementState::Pressed {
            return;
        }
        if self.binary_key(&HostKey {
            logical_key: ev.logical_key.clone(),
            text: ev.text.as_deref(),
            repeat: ev.repeat,
        }) {
            return;
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            self.ime_destination = Some(ime::Destination::Cancelled);
            self.composing = false;
        }
        if self.composing && !matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            return;
        }
        // A file prompt owns input ahead of every overlay, including settings.
        if self.save_path.is_none() && self.settings_key(ev) {
            return;
        }
        self.key_after_settings(
            Some(el),
            &HostKey { logical_key: ev.logical_key.clone(), text: ev.text.as_deref(), repeat: ev.repeat },
        );
    }

    fn key_after_settings(&mut self, el: Option<&ActiveEventLoop>, ev: &HostKey<'_>) {
        if self.document_input_blocked() && self.document.live.wrap_retry.is_none() {
            self.wrap_shutdown_key(ev);
            return;
        }
        if self.wrap_shutdown_key(ev) {
            return;
        }
        self.wrap_sync_live();
        if self.wrap_takes_key(el, ev) {
            return;
        }
        if self.binary_key(ev) {
            return;
        }
        if self.language_key(ev) {
            return;
        }
        if self.file_modal() {
            if self.close_dialog.is_none() && matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
                self.view.cancel_file_prompt();
                self.sync_file_ui();
                self.apply(Damage { status: true, ..Default::default() });
            }
            return;
        }
        if self.composing && !matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            return;
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            self.ime_destination = Some(ime::Destination::Cancelled);
            self.search_ime = None;
            self.composing = false;
        }
        if self.save_path.is_some() {
            if matches!(ev.logical_key, Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown)) {
                self.prompt_step(matches!(ev.logical_key, Key::Named(NamedKey::ArrowUp)));
                return;
            }
            let clip = input::clip_shortcut(&ev.logical_key, self.mods);
            match &ev.logical_key {
                _ if clip.is_some() => self.save_path_clipboard(clip),
                Key::Named(NamedKey::Escape) => {
                    file_prompt::cancel(&mut self.view);
                    self.sync_file_ui();
                }
                Key::Named(NamedKey::Enter) => {
                    self.update_file_prompt();
                    let damage = file_prompt::submit(&mut self.view);
                    self.sync_file_ui();
                    self.apply(damage);
                    return;
                }
                Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Home | NamedKey::End) => {
                    self.save_path_move_cursor(&ev.logical_key);
                }
                Key::Named(NamedKey::Backspace) => {
                    self.save_path_delete(false);
                }
                Key::Named(NamedKey::Delete) => {
                    self.save_path_delete(true);
                }
                _ => {
                    if let Some(text) = ev.text.filter(|text| !text.chars().any(char::is_control)) {
                        self.save_path_insert(text);
                    }
                }
            }
            self.update_file_prompt();
            return;
        }
        // Before everything that is shown in place of the text.
        if self.folder_key(ev) {
            return;
        }
        if self.compare_key(ev) {
            return;
        }
        if self.markdown_mode() == markdown_ui::Mode::Preview
            && !self.palette_open()
            && !self.search_focused()
            && !self.menu.state.is_open()
            && !self.mods.control_key()
            && !self.mods.alt_key()
            && !self.mods.super_key()
        {
            match ev.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.dispatch_markdown("view.markdownText");
                }
                Key::Named(NamedKey::ArrowDown | NamedKey::PageDown) => {
                    self.markdown_scroll_key(3);
                }
                Key::Named(NamedKey::ArrowUp | NamedKey::PageUp) => {
                    self.markdown_scroll_key(-3);
                }
                _ => {}
            }
            return;
        }
        // A scoped native-window probe can exercise the actual asynchronous
        // save callback without injecting global Ctrl state or taking focus.
        #[cfg(feature = "frame-harness")]
        if self.opts.hidden && matches!(ev.logical_key, Key::Named(NamedKey::F12)) {
            self.save();
            return;
        }
        #[cfg(all(feature = "frame-harness", debug_assertions))]
        if self.opts.hidden {
            let command = match ev.logical_key {
                Key::Named(NamedKey::F11) => Some("file.new"),
                Key::Named(NamedKey::F10) => Some("file.nextTab"),
                Key::Named(NamedKey::F9) => Some("file.previousTab"),
                Key::Named(NamedKey::F8) => Some("file.close"),
                Key::Named(NamedKey::F6) => Some("view.commandPalette"),
                Key::Named(NamedKey::F2) => Some("view.zoomIn"),
                _ => None,
            };

            if let Some(command) = command {
                if self.dispatch_search(command)
                    || self.dispatch_settings(command)
                    || self.dispatch_theme(command)
                    || self.dispatch_palette(command)
                    || self.dispatch_zoom(command)
                {
                    return;
                }
                self.dispatch_file(command);
                return;
            }
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::ContextMenu))
            || (self.mods.shift_key() && matches!(ev.logical_key, Key::Named(NamedKey::F10)))
        {
            if self.view.hex_active() {
                self.hex_cancel_input();
                return;
            }
            self.open_context();
            self.context_select_first();
            return;
        }
        if self.context_key(ev) {
            return;
        }
        if self.logs_key(ev) {
            return;
        }
        if self.search_key(ev) {
            return;
        }
        if self.palette_key(ev) {
            return;
        }
        if self.menu_key(el, ev) {
            return;
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) && self.wrap_cancel() {
            return;
        }
        if self.close_pending && matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            self.view.cancel_file_prompt();
            self.hex_cancel_input();
            if let Some(keys) = &mut self.keys {
                keys.cancel_pending();
            }
            self.sync_file_ui();
            let damage = self.view.set_notice(String::new());
            self.apply(damage);
            return;
        }
        if self.view.hex_session().is_some_and(|s| s.prompt_open()) && !self.hex_body_blocked() && self.hex_key(ev) {
            return;
        }
        if !self.composing
            && let Some(chord) = input::chord(&ev.logical_key, self.mods)
        {
            if self.keys.is_none() {
                self.keys =
                    kwil_core_commands::keymap::KeymapEngine::new(self.settings.keymap, &self.settings.bindings).ok();
            }
            if let Some(keys) = &mut self.keys {
                // Resolve configured commands, tombstones and chord prefixes
                // in the actual body context before any hex key fallback.
                keys.set_context(if self.view.hex_active() {
                    kwil_core_commands::Context::Hex
                } else {
                    kwil_core_commands::Context::Editor
                });
                use kwil_core_commands::vim::VimResult;
                let chord_begun = keys.is_pending();
                let mode = keys.mode();
                match keys.feed_with_selection(chord) {
                    VimResult::Pending => return,
                    VimResult::Command(call) => {
                        if !self.folder_admits(call.id, true) {
                            return;
                        }
                        if call.id == "mode.normal" && mode == kwil_core_commands::Mode::Normal && self.search_escape()
                        {
                            return;
                        }
                        if self.dispatch_hex(call.id) {
                            return;
                        }
                        if self.logs.owns_body() && call.id.starts_with("edit.") {
                            return;
                        }
                        if self.dispatch_logs(call.id)
                            || self.dispatch_folder(call.id)
                            || self.dispatch_language(call.id)
                            || self.dispatch_search_call(&call)
                            || self.dispatch_settings(call.id)
                            || self.dispatch_theme(call.id)
                            || self.dispatch_palette(call.id)
                        {
                            return;
                        }
                        if self.dispatch_format(call.id) || self.dispatch_zoom(call.id) {
                            return;
                        }
                        if self.dispatch_file(call.id) {
                            if self.may_exit()
                                && let Some(el) = el
                            {
                                el.exit();
                            }
                            return;
                        }
                        if self.settings.keymap == kwil_core_commands::Preset::Vim {
                            if call.id == "file.save" {
                                self.save();
                                return;
                            }
                            if call.id == "file.quit" {
                                self.request_close(el, false);
                                return;
                            }
                            if call.id == "file.saveAndQuit" {
                                self.close_pending = true;
                                self.save();
                                return;
                            }
                            if self.preview_blocks_command(call.id) {
                                return;
                            }
                            if self.wrap_vim_command(&call) {
                                return;
                            }
                            if let Some(editor) = self.view.editor_mut() {
                                match editor.execute_vim(&call) {
                                    Ok(result) => {
                                        let damage = self.view.refresh_after_edit(result.damage);
                                        let damage = self.wrap_model_damage(damage);
                                        self.apply(damage);
                                        self.keep_caret_visible();
                                        self.command_status(result.status);
                                    }
                                    Err(error) => {
                                        let damage = self.view.set_notice(error.to_string());
                                        self.apply(damage);
                                    }
                                }
                            }
                        } else {
                            self.edit(input::Action::Command(call.id));
                        }
                        return;
                    }
                    VimResult::Error(error) => {
                        let damage = self.view.set_notice(error);
                        self.apply(damage);
                        return;
                    }
                    VimResult::Unbound => {
                        let suppressed = keys.suppresses_fallback();
                        let fallback = Self::unbound_key(keys, &ev.logical_key, ev.text, self.mods);
                        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) && !suppressed && !chord_begun {
                            if self.search_escape() {
                                return;
                            }
                            if self.several_cursors() {
                                self.edit(input::Action::Command("edit.singleCursor"));
                                return;
                            }
                        }
                        if self.view.hex_active() {
                            if suppressed {
                                return;
                            }
                            if self.hex_key(ev) {
                                return;
                            }
                        }
                        match fallback {
                            UnboundKey::Quit => {
                                if !ev.repeat {
                                    self.request_close(el, self.close_pending && self.mods.shift_key());
                                }
                            }
                            UnboundKey::Edit(action) => self.edit(action),
                            UnboundKey::Ignore => {}
                        }
                        return;
                    }
                }
            }
        }
        if self.hex_key(ev) {
            return;
        }
        if let Some(action) = input::translate(&ev.logical_key, ev.text, self.mods, self.composing) {
            self.edit(action);
        }
    }

    fn unbound_key(
        keys: &kwil_core_commands::keymap::KeymapEngine,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> UnboundKey {
        if keys.suppresses_fallback() {
            return UnboundKey::Ignore;
        }
        if mods.control_key() && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("q")) {
            return UnboundKey::Quit;
        }
        if keys.mode() != kwil_core_commands::Mode::Insert || mods.control_key() || mods.super_key() || mods.alt_key() {
            return UnboundKey::Ignore;
        }
        input::translate(key, text, mods, false).map_or(UnboundKey::Ignore, UnboundKey::Edit)
    }

    /// Large sorts, case changes and match searches go to the worker.
    fn dispatch_text_command(&mut self, id: &str) -> bool {
        let other_body = self.view.hex_active() || self.view.compare.open || self.logs.owns_body();
        if other_body || kwil_view_model::TextCommand::from_id(id).is_none() {
            return false;
        }
        if self.preview_blocks_command(id) || self.wrap_command(id, 1, false) {
            return true;
        }
        match self.view.start_text_command(id) {
            Ok(false) => return false,
            Ok(true) => self.apply(Damage { status: true, ..Default::default() }),
            Err(error) => {
                let damage = self.view.set_notice(error.to_string());
                self.apply(damage);
            }
        }
        true
    }

    fn dispatch_format(&mut self, id: &str) -> bool {
        if !matches!(id, "edit.formatDocument" | "edit.formatSelection") {
            return self.dispatch_text_command(id);
        }
        if self.preview_blocks_command(id) || self.wrap_command(id, 1, false) {
            return true;
        }
        if self.logs.owns_body() {
            self.view.set_notice("Close the log view to format".into());
            self.apply(Damage { status: true, ..Default::default() });
            return true;
        }
        let language = self
            .highlighting
            .as_ref()
            .map(|host| host.language_status(&self.view).label())
            .filter(|language| *language != "Automatic")
            .map(str::to_owned);
        if let Err(error) = self.view.format_command(id == "edit.formatSelection", language) {
            self.view.set_notice(format!("Format: {error}"));
        }
        self.apply(Damage { status: true, ..Default::default() });
        true
    }

    fn edit(&mut self, action: input::Action) {
        if self.wrap_input_waits() {
            return self.wrap_wait(wrap_input::Input::Action(action));
        }
        if self.file_modal() || self.language_owns_input() {
            return;
        }
        let id = if let input::Action::Command(id) = action { id } else { "edit.insert" };
        if !self.folder_admits(id, true) || self.hex_edit(&action) {
            return;
        }
        let typed = matches!(action, input::Action::Text(_));
        if typed && let Some(host) = &self.highlighting {
            host.share_language(&mut self.view);
        }
        let (id, text) = match action {
            input::Action::Command(id) => (id, None),
            input::Action::Text(text) => ("edit.insert", Some(text)),
        };
        if self.logs.owns_body() && (id.starts_with("edit.") || id.starts_with("search.replace")) {
            return;
        }
        if self.dispatch_format(id)
            || self.dispatch_language(id)
            || self.dispatch_compare(id)
            || self.dispatch_folder(id)
            || self.dispatch_logs(id)
            || self.dispatch_markdown(id)
            || self.dispatch_search(id)
            || self.dispatch_settings(id)
            || self.dispatch_theme(id)
            || self.dispatch_palette(id)
            || self.dispatch_zoom(id)
            || self.dispatch_file(id)
        {
            return;
        }
        if self.view.compare.open {
            return;
        }
        if self.markdown_mode() == markdown_ui::Mode::Preview && id.starts_with("edit.") && id != "edit.copy" {
            return;
        }
        let action = match text {
            Some(text) => input::Action::Text(text),
            None => input::Action::Command(id),
        };
        if self.wrap_command(id, 1, self.mods.shift_key()) {
            return;
        }
        let text = match action {
            input::Action::Text(text) => Some(text),
            input::Action::Command(_) => None,
        };
        let args = CommandArgs {
            text,
            typed,
            at: self.started.elapsed(),
            extend: self.mods.shift_key(),
            ..Default::default()
        };
        let result = if matches!(id, "edit.copy" | "edit.cut" | "edit.paste") {
            let hwnd = self.gfx.as_ref().map_or(0, |gfx| gfx.hwnd);
            self.view
                .editor_mut()
                .map(|editor| editor.execute_with_clipboard(id, &args, 1, Some(&mut clipboard::SystemClipboard(hwnd))))
                .unwrap_or_else(|| self.view.execute(id, &args, 1))
                .map(|mut result| {
                    result.damage = self.view.refresh_after_edit(result.damage);
                    result
                })
        } else {
            self.view.execute(id, &args, 1)
        };
        match result {
            Ok(result) => {
                let damage = self.wrap_model_damage(result.damage);
                self.apply(damage);
                self.keep_caret_visible();
                self.command_status(result.status);
            }
            Err(error) => {
                let damage = self.view.set_notice(error.to_string());
                self.apply(damage);
            }
        }
    }

    fn command_status(&mut self, status: CommandStatus) {
        if status == CommandStatus::SaveRequested {
            self.save();
        } else if let Some(notice) = command_notice(status) {
            let damage = self.view.set_notice(notice);
            self.apply(damage);
        }
    }

    fn keep_caret_visible(&mut self) {
        if self.view.hex_active() {
            return;
        }
        self.wrap_sync_live();
        if self.wrap_owns_text() {
            self.wrap_reveal_cursor();
            return;
        }
        let Some(editor) = self.view.editor() else {
            return;
        };
        let Ok((row, byte)) = editor.byte_position(editor.primary_cursor().head) else {
            return;
        };
        if row < self.view.top() || row - self.view.top() >= self.view.rows() as u64 {
            return;
        }
        let line = self.view.line((row - self.view.top()) as usize).unwrap_or_default();
        let (last_byte, last_column) =
            kwil_view_model::grid::visible_end(line, self.columns() as usize, self.settings.editor.tab_size as usize);
        let last_byte = last_byte as u64;
        let start = self.view.line_offset((row - self.view.top()) as usize);
        if byte < start
            || byte > start + last_byte
            || (byte == start + last_byte && last_column >= self.columns() as usize)
        {
            self.scroll_bar(false, byte.min(self.bars().1.maximum));
        }
    }

    fn may_exit(&mut self) -> bool {
        if self.file_dialogs.exiting() || self.view.wants_exit() {
            self.document
                .deadline
                .get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(35));
            self.external_inbox.close();
        }
        if self.confirmation_worker_busy() {
            return false;
        }
        if self.document_input_blocked() && (self.file_dialogs.exiting() || self.view.wants_exit()) {
            return self.file_dialogs.document_shutdown(&mut self.view);
        }
        self.file_dialogs.may_exit(&mut self.view)
            && (self.document_input_blocked() || (self.wrap_shutdown_ready() && self.view.prepare_hex_shutdown()))
    }
    fn force_exit(&mut self) -> bool {
        if self.confirmation_worker_busy() {
            return false;
        }
        self.external_inbox.close();
        self.document.deadline.get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(35));
        if self.document_input_blocked() {
            return self.file_dialogs.document_shutdown(&mut self.view);
        }
        self.file_dialogs.force_exit(&mut self.view)
            && (self.document_input_blocked() || (self.wrap_shutdown_ready() && self.view.prepare_hex_shutdown()))
    }
    fn request_close(&mut self, el: Option<&ActiveEventLoop>, discard: bool) {
        if self.wrap_takes_close(el, discard) {
            return;
        }
        if self.document_input_blocked() {
            self.external_inbox.close();
            self.document
                .deadline
                .get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(35));
            if !self.confirmation_worker_busy() && self.file_dialogs.document_shutdown(&mut self.view) {
                exit(el);
            }
            return;
        }
        if self.wrap_retry_shutdown() {
            return;
        }
        if self.file_dialogs.exiting() {
            if self.may_exit() {
                exit(el);
            }
            return;
        }

        let result = self.view.request_window_close(discard);
        if let Err(error) = result {
            self.view.set_notice(error.to_string());
        }
        self.sync_file_ui();
        self.apply(Damage { full: true, status: true, ..Default::default() });
        if self.may_exit() {
            exit(el);
        }
    }

    /// A mouse button goes down or up at the pointer.
    fn mouse_button(&mut self, el: Option<&ActiveEventLoop>, state: ElementState, button: MouseButton) {
        if self.wrap_takes_button(state, button) {
            return;
        }
        match (state, button) {
            _ if self.language_owns_input() => {
                if state == ElementState::Pressed && button == MouseButton::Left {
                    self.language_mouse();
                }
                self.update_pointer_cursor();
            }
            (ElementState::Pressed, MouseButton::Right) => {
                if self.view.hex_active() && self.body_area().contains(self.pointer.0, self.pointer.1) {
                    self.hex_cancel_input();
                    return;
                }
                if self.folder_contains(self.pointer) {
                    return;
                }
                self.open_context();
                self.update_pointer_cursor();
            }
            _ if button != MouseButton::Left && self.logs.owns_point(self.pointer) && !self.logs_blocked() => {}
            (state, MouseButton::Left) => {
                if self.file_modal() {
                    return;
                }
                if self.context.is_open() {
                    if state == ElementState::Pressed {
                        self.context_mouse();
                    }
                    return;
                }
                if state == ElementState::Pressed && self.menu.state.is_open() && self.menu_mouse(el) {
                    return;
                }
                if state == ElementState::Released && (self.search_dock_release() || self.folder_release()) {
                    return;
                }
                if self.panels_button(state == ElementState::Pressed) {
                    return;
                }
                if self.settings_open() {
                    if state == ElementState::Pressed {
                        self.settings_mouse();
                    }
                    return;
                }
                if self.palette_open() {
                    if state == ElementState::Pressed {
                        self.palette_mouse();
                    }
                    if self.may_exit() {
                        exit(el);
                    }
                    return;
                }
                if state == ElementState::Pressed {
                    self.menu.alt_tap = false;
                    // A file prompt card is modal: its clicks never reach menus or text.
                    if self.save_path.is_some() && self.prompt_mouse() {
                        return;
                    }
                    if self.menu_mouse(el) {
                        return;
                    }
                    if self.folder_mouse() {
                        self.click_count.clear();
                        return;
                    }
                    let frame = self.tab_frame();
                    if let Some(action) = frame.geometry.hit(self.pointer.0, self.pointer.1) {
                        self.click_count.clear();
                        if let kwil_view_model::TabAction::Activate(document) = action {
                            self.tab_drag = Some(tabs::Drag::new(document, self.pointer));
                        }
                        let ids = tabs::ids(&self.view);
                        if let Some(action) = chrome::resolve_page(&frame.geometry, action, &ids)
                            && let Err(error) = self.view.tab_action(action, &frame.geometry)
                        {
                            self.view.set_notice(error.to_string());
                        }
                        self.sync_file_ui();
                        self.apply(Damage { full: true, status: true, ..Default::default() });
                        return;
                    }
                    if frame.plus.contains(self.pointer.0, self.pointer.1) {
                        self.click_count.clear();
                        self.run_menu_command(el, "file.new");
                        return;
                    }
                    if let Some(&(_, _, command)) =
                        self.status_hits.iter().find(|(rect, _, _)| rect.contains(self.pointer))
                    {
                        self.click_count.clear();
                        self.run_menu_command(el, command);
                        return;
                    }
                    if self.markdown_pointer() {
                        self.click_count.clear();
                        return;
                    }
                    self.text_press();
                    self.view.checkpoint_session();
                } else {
                    let dragged = self.drag.take().is_some();
                    self.text_release();
                    if dragged {
                        // Repaint the thumb in its resting colour.
                        self.apply(Damage { status: true, ..Default::default() });
                    }
                    self.update_hover();
                }
            }
            (ElementState::Pressed, MouseButton::Middle) => {
                if self.file_modal() {
                    return;
                }
                // Middle click closes a tab, as in browsers and other editors.
                if self.settings_open() || self.palette_open() || self.menu.state.is_open() || self.save_path.is_some()
                {
                    return;
                }
                let frame = self.tab_frame();
                if let Some(slot) =
                    frame.geometry.slots.iter().find(|slot| slot.area.contains(self.pointer.0, self.pointer.1))
                {
                    if let Err(error) =
                        self.view.tab_action(kwil_view_model::TabAction::Close(slot.document), &frame.geometry)
                    {
                        self.view.set_notice(error.to_string());
                    }
                    self.sync_file_ui();
                    self.apply(Damage { full: true, status: true, ..Default::default() });
                    if self.may_exit() {
                        exit(el);
                    }
                }
            }
            _ => {}
        }
    }

    /// An input method finished a text.
    fn composed(&mut self, text: String) {
        let elsewhere = self.logs_ime.is_some() || self.logs.is_open() || self.search_ime.is_some();
        let here = matches!(self.ime_destination, None | Some(ime::Destination::Editor { .. }));
        if here && !elsewhere && self.wrap_input_waits() {
            self.composing = false;
            self.ime_destination = None;
            return self.wrap_wait(wrap_input::Input::Composed(text));
        }
        if let Some(token) = self.logs_ime.take() {
            self.composing = false;
            self.ime_destination = None;
            self.logs_commit(token, &text);
            return;
        }
        if self.logs.is_open() {
            self.composing = false;
            self.ime_destination = Some(ime::Destination::Cancelled);
            return;
        }
        if let Some(destination) = self
            .search_ime
            .take()
            .or_else(|| if self.ime_destination.is_none() { self.capture_search_composition() } else { None })
        {
            self.composing = false;
            self.ime_destination = None;
            self.search_commit(destination, &text);
            return;
        }

        self.composing = false;
        let destination = self.ime_destination.take().unwrap_or_else(|| self.ime_capture());
        let (damage, follow_active) = match destination {
            ime::Destination::Settings { epoch } => {
                if self.settings_open() && self.settings_epoch == epoch {
                    self.settings_input(kwil_view_model::settings_session::SettingsInput::Text(&text));
                } else {
                    self.view.set_notice("Typing cancelled: the setting changed".into());
                }
                (Damage::default(), false)
            }
            ime::Destination::Palette { epoch } if self.themes.is_open() => {
                if epoch == self.goto_epoch {
                    self.palette_input(kwil_view_model::palette_session::PaletteInput::Text(&text));
                }
                (Damage::default(), false)
            }
            ime::Destination::Palette { epoch } if self.goto.is_some() => {
                if self.goto_epoch == epoch {
                    self.palette_input(kwil_view_model::palette_session::PaletteInput::Text(&text));
                } else {
                    self.view.set_notice("Typing cancelled: Go to Line changed".into());
                }
                (Damage { status: true, ..Default::default() }, false)
            }
            ime::Destination::Palette { epoch } => {
                if self
                    .palette
                    .as_ref()
                    .is_some_and(|palette| palette.model().is_open() && palette.input_epoch() == epoch)
                {
                    self.palette_input(kwil_view_model::palette_session::PaletteInput::Text(&text));
                    (Damage::default(), false)
                } else {
                    (self.view.set_notice("Typing cancelled: the palette changed".into()), false)
                }
            }
            destination => {
                self.wrap_sync_live();
                if matches!(&destination, ime::Destination::Editor { .. }) && !self.wrap_mutation_allowed() {
                    (Damage { status: true, ..Default::default() }, false)
                } else {
                    ime::commit(&mut self.view, destination, text, self.started.elapsed())
                }
            }
        };
        self.sync_file_ui();
        let damage = self.wrap_model_damage(damage);
        self.apply(damage);
        if follow_active {
            self.keep_caret_visible();
        }
        self.view.checkpoint_session();
    }

    fn save(&mut self) {
        self.dispatch_file("file.save");
    }

    /// Pointer travel that still counts as staying in place.
    fn click_slop(&self) -> usize {
        (4.0 * self.ui.scale).round().max(1.0) as usize
    }

    fn place_caret(&mut self, extend: bool) {
        if self.hex_pointer(extend) {
            return;
        }
        self.wrap_sync_live();
        if self.wrap_pointer(extend) {
            return;
        }
        let body = self.body_area();
        let (cw, ch) = self.grid();
        let row = self.view.top()
            + (self.pointer.1.saturating_sub(body.y) / ch).min(self.view.rows().saturating_sub(1)) as u64;
        let screen_row = row.saturating_sub(self.view.top()) as usize;
        let column = self.pointer.0.saturating_sub(body.x + self.text_start_px(cw)) / cw;
        let columns = self.columns() as usize;
        let bytes = self.view.line(screen_row).unwrap_or_default();
        let cells = text::cells(bytes, columns, self.settings.editor.tab_size as usize);
        let byte = hit::byte_at(&cells, column);
        let first = self.view.line_offset(screen_row);
        // Anchor the window to the bytes actually displayed on the clicked
        // row. A requested offset inside a scalar was aligned down by View;
        // retaining that request would hide the first inserted ASCII byte.
        let aligned_window = if first != self.horizontal {
            self.horizontal = first;
            Some(self.view.set_horizontal_window(first, 64 << 10))
        } else {
            None
        };
        let Some(editor) = self.view.editor_mut() else {
            return;
        };
        let result = editor.line_range(row).and_then(|range| {
            let offset = (range.start + first + byte as u64).min(range.end);
            let anchor = if extend { editor.primary_cursor().anchor } else { offset };
            if editor.cursors().len() == 1
                && editor.primary_cursor().head == offset
                && editor.primary_cursor().anchor == anchor
            {
                return Ok(Damage::default());
            }
            editor.set_cursors(vec![kwil_view_model::Cursor { anchor, head: offset, desired_column: None }], 0)
        });
        match result {
            Ok(damage) => {
                let damage = self.view.refresh_after_cursor(damage);
                self.apply(damage);
                if let Some(damage) = aligned_window {
                    self.apply(damage);
                }
            }
            Err(error) => {
                let damage = self.view.set_notice(error.to_string());
                self.apply(damage);
            }
        }
    }

    /// Paints what changed and tells the native frame what is on screen now.
    fn render(&mut self) -> bool {
        let painted = self.paint();
        if let Some(native) = self.gfx.as_ref().and_then(|gfx| gfx.native.as_ref())
            && let Some(map) = self.title_map()
        {
            native.set_title_map(map);
        }
        painted
    }

    fn paint(&mut self) -> bool {
        self.compare_ready();
        // WM_PAINT can arrive between every pair of WM_SIZE messages. Retain
        // damage until this one-shot deadline instead of allocating/rasterizing
        // and recreating the swapchain for every intermediate geometry.
        if self.pending_resize.is_some() && self.resize_ready_at.is_some_and(|at| std::time::Instant::now() < at) {
            return true;
        }
        // Disarm before an asynchronous presenter can defer this frame. An
        // expired WaitUntil must not spin while we wait for the worker's wake.
        if self.resize_ready_at.take().is_some() {
            #[cfg(windows)]
            if let Some(native) = self.gfx.as_ref().and_then(|gfx| gfx.native.as_ref()) {
                native.cancel_resize_wake();
            }
        }
        self.sync_presenter();
        // A native present already in flight keeps ownership until its worker
        // acknowledges the pause. Preserve all damage and wait for that wake.
        #[cfg(all(feature = "gpu", not(windows)))]
        {
            let active = self.gpu_active();
            if let Some(gpu) = &mut self.gpu
                && !gpu.set_active(active)
            {
                self.pending.full = true;
                return true;
            }
        }
        if let Some(size) = self.pending_resize.take() {
            self.accessibility_dirty = true;
            self.size = size;
            self.resize_surface();
            let rows = self.content_rows();
            let damage = self.view.set_rows(rows);
            queue_damage(&mut self.pending, damage, rows, self.font.as_mut());
            self.pending.full = true;
        }
        self.wrap_sync_live();
        self.wrap_lend_source();
        if self.wrap_hold_frame() {
            // The frame that brings the page is drawn when it arrives.
            if self.wrap_frame_painted() {
                self.wrap_ready();
            }
            return true;
        }
        if self.pending == Damage::default()
            && self.document.live.update.is_none()
            && !self.language_picker.dirty
            && !self.chrome_dirty
            && !self.palette_dirty
            && !self.menu_dirty
            && !self.overlay_paint_pending()
        {
            return true;
        }
        // Ordinary frame-credit waits must preserve the host's damage and
        // retained pixels. Painting first would consume them, forcing a full
        // repair when present() defers on a slower (for example WARP) device.
        #[cfg(all(windows, feature = "gpu"))]
        if self.gpu_active()
            && self.gfx.as_ref().and_then(|gfx| gfx.gpu_canvas.as_ref()).is_some_and(|canvas| canvas.visible())
            && let Some(gpu) = &self.gpu
            && !gpu.frame_ready(self.size)
        {
            return true;
        }
        // Card-only repaints (hover, wheel) are admitted once; open cards then
        // repaint in place and damage only their own rectangles.
        let projection_body_dirty = self.logs.body_paint.pending();
        self.take_overlay_paint();
        // The docked panel shares the body with the text: when its rectangle
        // changes, both sides of the edge do.
        let dock = self.search_dock_area();
        if self.search_view.dock.painted != dock {
            self.search_view.dock.painted = dock;
            self.search_area = None;
            self.pending.full = true;
        }
        let folder = self.folder_frame();
        let rows = self.text_rows();
        let view_rows = self.content_rows();
        if view_rows != self.view.rows() {
            self.accessibility_dirty = true;
            self.drag = None;
            self.selecting = false;
            let damage = self.view.set_rows(view_rows);
            queue_damage(&mut self.pending, damage, rows, self.font.as_mut());
            self.pending.full = true;
        }
        let changed = self.sync_aids(0);
        self.pending.rows.extend(changed);
        let (w, h) = self.size;
        let ch = self.ch();
        if w == 0 || h < ch {
            return true;
        }
        // Chrome geometry and text measurement need the UI font mutably.
        let frame = self.tab_frame();
        let lay = frame.layout;
        let geometry = frame.geometry.clone();
        let mut chrome_changed = self.chrome_dirty || self.chrome_frame.as_ref() != Some(&frame);
        self.chrome_frame = Some(frame);
        self.chrome_dirty = false;
        self.menu.titles = menu::title_areas(lay.menu, &self.ui, self.ui_font.as_mut());
        if let menu::State::Open { menu: index, item: Some(item), .. } = self.menu.state
            && std::mem::take(&mut self.menu.reveal)
            && let Some(title) = self.menu.titles.get(index)
        {
            let top = title.y + title.height;
            self.menu.scroll = menu::reveal(index, item, self.menu.scroll, top, h, &self.ui);
        }
        self.menu.dropdown = match (self.menu.state, self.ui_font.as_mut()) {
            (menu::State::Open { menu: index, .. }, Some(font)) => self.menu.titles.get(index).map(|title| {
                menu::dropdown(index, *title, (w, h), &self.ui, font, &self.menu.labels, self.menu.scroll)
            }),
            _ => None,
        };
        if let Some(dropdown) = &self.menu.dropdown {
            self.menu.scroll = dropdown.scroll;
        }
        let available = self.menu_available();
        let painted_tools = std::mem::take(&mut self.menu.toolbar);
        self.menu.toolbar = menu::toolbar(lay.menu, &self.menu.titles, &self.ui, &available);
        if self.view.editor().is_some_and(|editor| editor.is_markdown())
            || self.markdown_mode() != markdown_ui::Mode::Text
        {
            let mode = self.markdown_mode();
            menu::markdown_tools(&mut self.menu.toolbar, lay.menu, &self.menu.titles, &self.ui, mode);
        }
        // An edit or undo can enable a button without touching the tabs.
        chrome_changed |= painted_tools != self.menu.toolbar;
        let search_covered = self.search_cover();
        self.menu.toolbar_surface = Some((self.size.0, self.size.1, self.ui.scale.to_bits()));
        if let Some(native) = self.gfx.as_mut().and_then(|gfx| gfx.native.as_mut()) {
            let plus = self.chrome_frame.as_ref().and_then(|frame| menu::new_tab_tool(frame.plus));
            if self.search_panel.is_open() && !search_covered {
                let tools: Vec<_> = self.menu.toolbar.iter().copied().chain(self.search_view.tooltips()).collect();
                native.toolbar_tooltips(&tools, plus.as_ref(), &self.menu.labels);
            } else {
                native.toolbar_tooltips(&self.menu.toolbar, plus.as_ref(), &self.menu.labels);
            }
        }
        let hex_active = self.view.hex_active();
        let binary_pending = self.binary_pending();
        let binary_blocks_paint = self.binary_blocks_paint() || self.document_input_blocked();
        let (notice, mut segments) = if hex_active {
            (
                self.hex_status(),
                vec![chrome::Segment { text: "Hex".into(), command: Some("view.toggleHex"), warn: false }],
            )
        } else if self.wrap_owns_text() || self.view.wrap_input_blocked() {
            self.wrap_status()
        } else {
            chrome::status(&self.view, self.zoom.percent())
        };
        if !hex_active && let Some(host) = &self.highlighting {
            segments.push(chrome::language_segment(host.language_status(&self.view)));
        }
        let title = chrome::window_title(&self.view);
        let compare_bar = self.compare_bar();
        let compare_left = if compare_bar.is_some() { self.compare_left_title() } else { String::new() };
        let dragging = self.drag.map(|drag| drag.vertical);
        let hover = self.hover;
        let theme = &theme_ui::chrome();
        let markdown_mode = if hex_active { markdown_ui::Mode::Text } else { self.markdown_mode() };
        let markdown_eligible = !hex_active && self.view.editor().is_some_and(|editor| editor.is_markdown());
        let markdown_area = tabs::rect(lay.body);
        let body = geometry.body;
        let (bw, bh) = (body.width, body.height);
        self.body_pixels.resize(bw.saturating_mul(bh), bg());
        let will_draw_bars = self.pending.full
            || self.pending.scroll != 0
            || !self.pending.rows.is_empty()
            || self.document.live.update.is_some()
            || projection_body_dirty
            || self.pending.status
            || self.search_dirty
            || (self.palette_dirty && self.palette_area.is_some())
            || (self.menu_dirty && (self.menu_area.is_some() || self.context_area.is_some()))
            || (self.language_picker.dirty && !self.language_picker.is_open() && self.language_picker.area.is_some())
            || self.logs.blocks_copy();
        // A slow page: the rows and the scrollbar of the one before stay.
        let keeps_rows = self.wrap_keeps_rows();
        let bars = (will_draw_bars && !keeps_rows).then(|| self.bars());
        let rows = geometry.text.height / ch;
        let palette_open = binary_pending
            || self.welcome.visible()
            || self.language_open()
            || self.palette_open()
            || self.settings_open()
            || self.search_covers_text()
            || self.logs.is_open()
            || self.save_path.is_some();
        let search_card = self.search_covers_text().then(|| self.search_panel.counter(&self.view).label());
        let menu_list = self.menu.dropdown.is_some() || self.menu_area.is_some();
        let gpu_active = self.gpu_active();
        let projection_owns_body = !binary_pending && !hex_active && self.logs.owns_body();
        // Rows, gutter and marks belong to the text and to nothing else.
        let text_body = !binary_blocks_paint && !projection_owns_body && !hex_active && !self.view.compare.open;
        let projection_source = log_ui::Source::capture(&self.view);
        let wrap_active = self.wrap_owns_text() || self.view.wrap_input_blocked();
        self.wrap_prepare_font();
        let wrap_identity = self.wrap_paint_identity();
        let wrap_context = self.wrap.context_for_paint();
        let markdown_source_top =
            self.wrap_page().and_then(|page| page.rows().first()).map_or(self.view.top(), |row| row.logical_line);
        let will_draw_editor = !hex_active
            && !binary_blocks_paint
            && !projection_owns_body
            && !self.view.compare.open
            && (self.pending.full
                || self.pending.scroll != 0
                || !self.pending.rows.is_empty()
                || self.document.live.update.is_some());
        let kept_rows: Vec<usize> = if self.pending.full {
            (0..rows).collect()
        } else {
            let shift = self.document.live.row_shift;
            let update = self.document.live.update.iter().flat_map(|update| update.damage().rows.iter());
            let update = update.filter_map(|row| usize::try_from(i64::try_from(*row).ok()?.checked_add(shift)?).ok());
            self.pending.rows.iter().copied().chain(update.filter(|row| *row < rows)).collect()
        };
        if !keeps_rows {
            let key = wrap_identity.filter(|_| wrap_active && text_body).map(|(key, _)| key);
            self.wrap_rows_painted(key, &kept_rows);
        }
        let mut spans: Vec<_> = Vec::new();
        if will_draw_editor && let Some(host) = self.highlighting.as_ref() {
            if wrap_active {
                if let (Some(page), Some(context)) = (self.wrap_page(), wrap_context) {
                    spans.extend(host.spans_prepared(&self.view, page, context));
                }
            } else if markdown_mode != markdown_ui::Mode::Preview {
                spans.extend(host.spans(&self.view));
            }
        }
        if spans.len() > 1 && !spans.is_sorted_by_key(|span| span.range.start) {
            spans.sort_unstable_by_key(|span| span.range.start);
        }
        let wrapped_hits = self
            .search_panel
            .visible_hits(self.view.active_id(), wrap_context.map_or(0, |context| context.key.source.revision));
        #[cfg(feature = "frame-harness")]
        let trace_paint_allowed = self.content_trace_paint_allowed();
        let gutter_cols = self.gutter_cols();
        let pad_left = text_pad_left(&self.ui);
        let cw_carets = caret_width(&self.ui);
        let show_ws = self.settings.editor.show_whitespace;
        let active_cursor_row = (!hex_active && !projection_owns_body && !self.view.compare.open)
            .then(|| {
                if wrap_active {
                    return self.wrap_active_line();
                }
                self.view.editor().and_then(|e| e.byte_position(e.primary_cursor().head).ok().map(|p| p.0))
            })
            .flatten();
        let bracket_pair = (!hex_active && !wrap_active && !projection_owns_body && !self.view.compare.open)
            .then(|| {
                self.view
                    .editor()
                    .and_then(|e| find_matching_bracket(&self.view, e, self.settings.editor.tab_size as usize))
            })
            .flatten();
        let mut wrapped_paint = self.wrap.paint(wrap_identity.map(|(key, _)| key));
        let hex_source = self.view.hex_source();
        let hex_read_only = hex_active && self.view.document_busy(self.view.active_id());
        let hex_horizontal = self.hex.horizontal as usize;
        let (Some(gfx), Some(font)) = (self.gfx.as_mut(), self.font.as_mut()) else {
            return false;
        };
        if self.window_title != title {
            gfx.window.set_title(&title);
            self.window_title = title;
        }
        #[cfg(all(windows, feature = "gpu"))]
        if !gpu_active && let Some(canvas) = &gfx.gpu_canvas {
            canvas.hide();
        }
        let pixels = &mut gfx.pixels;
        let body_pixels = &mut self.body_pixels;
        let mut p = std::mem::take(&mut self.pending);
        if keeps_rows {
            self.pending.rows = kept_rows;
        }
        let text_rows = text_body && !keeps_rows;
        // Only fixed paint metadata moves here. Keep its original charge alive
        // throughout rasterization/presentation; never clone its row vector.
        let document_update = self.document.live.update.take();
        let document_shift = self.document.live.row_shift;
        let document_rows = || {
            document_update
                .iter()
                .flat_map(|update| update.damage().rows.iter())
                .filter_map(|row| i64::try_from(*row).ok()?.checked_add(document_shift))
                .filter(|row| (0..rows as i64).contains(row))
                .map(|row| row as usize)
        };
        let palette_dirty = std::mem::take(&mut self.palette_dirty);
        let menu_dirty = std::mem::take(&mut self.menu_dirty);
        let search_dirty = std::mem::take(&mut self.search_dirty);
        let language_dirty = std::mem::take(&mut self.language_picker.dirty);
        let language_restore = language_dirty && !self.language_picker.is_open();
        if (palette_ui::palette_blocks_copy(palette_open, self.palette_area.is_some())
            || search_ui::blocks_copy(search_card.is_some(), dock.is_none() && self.search_area.is_some())
            || self.context.is_open()
            || self.context_area.is_some()
            || self.language_picker.area.is_some()
            || self.logs.blocks_copy()
            || menu_list)
            && p.scroll != 0
        {
            // A pending document scroll predates opening the overlay. Avoid
            // copying overlay pixels through the native scroll seam.
            p.full = true;
            p.scroll = 0;
        }
        let mut damage = Vec::new();
        let mut scrolled_body: Option<Rect> = None;
        #[cfg(feature = "frame-harness")]
        let mut copied = 0u64;
        let body_changed =
            p.full || p.scroll != 0 || !p.rows.is_empty() || document_rows().next().is_some() || projection_body_dirty;
        #[cfg(feature = "frame-harness")]
        let content_mark = trace::content_mark(
            self.view.line(0),
            p.full || p.rows.contains(&0) || document_rows().any(|row| row == 0),
            !trace_paint_allowed || projection_owns_body,
        );
        let ins_carets = caret_inset(&self.ui, ch);
        let tab_size = usize::from(self.settings.editor.tab_size);
        let aid = |row: usize| aids_ui::Aid { row: self.aids.row(row), tab: tab_size, metrics: &self.ui };
        let row_paint = |row: usize| RowPaint {
            gutter_cols,
            pad_left,
            caret_w: cw_carets,
            caret_ins: ins_carets,
            show_whitespace: show_ws,
            active_cursor_row,
            bracket_pair,
            search_panel: Some(&self.search_panel),
            workspace: Some(&self.view),
            aid: aid(row),
        };
        if p.full {
            font.invalidate_rows();
            pixels.fill(bg());
            if !keeps_rows {
                body_pixels.fill(bg());
            }
            for row in (0..rows).filter(|_| text_rows) {
                if wrap_active {
                    wrapped_paint.row(
                        body_pixels,
                        bw,
                        row,
                        font,
                        theme,
                        &spans,
                        wrapped_hits.iter().map(|hit| hit.offset..hit.offset.saturating_add(hit.len)),
                        gutter_cols,
                        pad_left,
                        cw_carets,
                        ins_carets,
                        active_cursor_row,
                        show_ws,
                        aid(row),
                    );
                } else {
                    draw_row_polished(body_pixels, bw, font, &self.view, row, self.horizontal, &spans, &row_paint(row));
                }
            }
            if text_rows {
                // Less than one row is left above the horizontal scrollbar.
                let (y, end) = (rows * ch, bh.saturating_sub(self.ui.bar));
                let area = Rect { x: 0, y, w: (gutter_cols * font.cw).min(bw), h: end.saturating_sub(y) };
                let aid = aids_ui::Aid { row: None, ..aid(0) };
                aids_ui::gutter(&mut Canvas::new(body_pixels, bw), theme, area, aid);
            }
            tabs::composite(body_pixels, bw, pixels, w, body, Rect { x: 0, y: 0, w: bw, h: bh });
            p.status = true;
            damage.push(Rect { x: 0, y: 0, w, h });
        } else {
            if let Some((source, target)) = geometry.scroll_copy(p.scroll)
                && let Some((source, target, from, to, keep)) =
                    adjust_scroll_copy_for_hex(source, target, p.scroll, ch, hex_active)
            {
                body_pixels.copy_within(from * bw..(from + keep) * bw, to * bw);
                let moved = Rect { x: 0, y: to, w: bw, h: keep };
                tabs::composite(body_pixels, bw, pixels, w, body, moved);
                scrolled_body = Some(tabs::translated(moved, body));
                #[cfg(feature = "gpu")]
                let cpu_scroll = !gpu_active;
                #[cfg(not(feature = "gpu"))]
                let cpu_scroll = true;
                if cpu_scroll && !screen_copy_region(&gfx.window, gfx.hwnd, source, target) {
                    damage.push(tabs::rect(target));
                }
                #[cfg(feature = "frame-harness")]
                {
                    copied = (source.width * source.height) as u64;
                }
            }
            p.rows.sort_unstable();
            p.rows.dedup();
            for row in p.rows.iter().copied().chain(document_rows()).filter(|&r| r < rows && text_rows) {
                if wrap_active {
                    wrapped_paint.row(
                        body_pixels,
                        bw,
                        row,
                        font,
                        theme,
                        &spans,
                        wrapped_hits.iter().map(|hit| hit.offset..hit.offset.saturating_add(hit.len)),
                        gutter_cols,
                        pad_left,
                        cw_carets,
                        ins_carets,
                        active_cursor_row,
                        show_ws,
                        aid(row),
                    );
                } else {
                    draw_row_polished(body_pixels, bw, font, &self.view, row, self.horizontal, &spans, &row_paint(row));
                }
                let area = Rect { x: 0, y: row * ch, w: bw, h: ch };
                tabs::composite(body_pixels, bw, pixels, w, body, area);
                damage.push(tabs::translated(area, body));
            }
        }
        if hex_active && !binary_blocks_paint && body_changed {
            if let Some(session) = self.view.hex_session() {
                // The common path already copied the scroll. The predicate
                // borrows both original row owners until publication completes.
                let scalar = Damage { full: p.full, status: p.status, ..Default::default() };
                hex_ui::draw_borrowed(
                    session,
                    body_pixels,
                    bw,
                    font,
                    hex_ui::Paint {
                        current: hex_source,
                        horizontal: hex_horizontal,
                        read_only: hex_read_only,
                        damage: &scalar,
                    },
                    |row| p.rows.contains(&row) || document_rows().any(|dirty| dirty == row),
                );
            } else {
                // Opening/reopen is still hex-owned even before its first page.
                body_pixels.fill(bg());
            }
            if p.full {
                tabs::composite(body_pixels, bw, pixels, w, body, Rect { x: 0, y: 0, w: bw, h: bh });
            } else {
                // Row 0 in body_pixels is the fixed hex header; data row r lives at (r + 1) * ch.
                let hex_data_rows = rows.saturating_sub(1);
                for row in p.rows.iter().copied().chain(document_rows()).filter(|&r| r < hex_data_rows) {
                    let area = hex_data_row_rect(row, bw, ch);
                    tabs::composite(body_pixels, bw, pixels, w, body, area);
                    damage.push(tabs::translated(area, body));
                }
            }
        }
        if projection_owns_body && body_changed {
            log_ui::draw_body(&self.logs, body_pixels, bw, font, projection_source, &self.view, &self.ui);
            tabs::composite(body_pixels, bw, pixels, w, body, Rect { x: 0, y: 0, w: bw, h: bh });
            damage.push(tabs::rect(body));
        }
        if self.view.compare.open && body_changed {
            let hover_row = self.compare_hover_row;
            compare_ui::draw_with_hover(
                &self.view.compare,
                body_pixels,
                bw,
                font,
                self.ui_font.as_mut(),
                hover_row,
                |row| p.full || p.rows.contains(&row) || document_rows().any(|dirty| dirty == row),
            );
            for row in
                (0..rows).filter(|row| p.full || p.rows.contains(row) || document_rows().any(|dirty| dirty == *row))
            {
                let area = Rect { x: 0, y: row * ch, w: bw, h: ch };
                tabs::composite(body_pixels, bw, pixels, w, body, area);
                damage.push(tabs::translated(area, body));
            }
        }
        let chrome_frame = self.chrome_frame.as_ref().unwrap();
        if p.full || chrome_changed {
            draw_chrome(chrome_frame, &self.menu, pixels, w, self.ui_font.as_mut(), theme, &self.ui, hover);
            if !p.full {
                damage.extend([lay.title, lay.menu, geometry.chrome].map(tabs::rect));
            }
        }
        // Overlays leave by restoring body and chrome pixels underneath them.
        let mut logs_restore_area = self.logs.take_restore();
        let mut content_restored = false;
        for (dirty, area) in [
            (palette_dirty, &mut self.palette_area),
            (menu_dirty, &mut self.menu_area),
            (menu_dirty, &mut self.context_area),
            (search_dirty && dock.is_none(), &mut self.search_area),
            (language_restore, &mut self.language_picker.area),
            (logs_restore_area.is_some(), &mut logs_restore_area),
        ] {
            if dirty && let Some(area) = area.take() {
                content_restored = true;
                damage.push(area);
            }
        }
        if content_restored {
            tabs::composite(body_pixels, bw, pixels, w, body, Rect { x: 0, y: 0, w: bw, h: bh });
            draw_chrome(chrome_frame, &self.menu, pixels, w, self.ui_font.as_mut(), theme, &self.ui, hover);
            p.status = true;
        }
        if p.status {
            self.status_hits = chrome::draw_status(
                pixels,
                w,
                lay.status,
                self.ui_font.as_mut(),
                theme,
                &self.ui,
                &notice,
                &segments,
                hover,
            );
            if !p.full {
                damage.push(tabs::rect(lay.status));
            }
        }
        if let (Some(bar), Some(ui_font)) = (compare_bar, self.ui_font.as_mut()) {
            let hover = match hover {
                chrome::Hover::CompareToggle(toggle) => Some(toggle),
                _ => None,
            };
            // Its own content key covers hover and page changes; only a full
            // paint or an overlay restore wipes its pixels from outside.
            let force = p.full || content_restored;
            let header = &mut self.compare_header;
            if let Some(area) = compare_ui::draw_header(
                header,
                &self.view.compare,
                &compare_left,
                pixels,
                w,
                bar,
                ui_font,
                theme,
                &self.ui,
                hover,
                force,
            ) && !p.full
            {
                damage.push(area);
            }
        }
        if (body_changed || p.status || search_dirty)
            && let Some((vertical, horizontal)) = bars
        {
            let (bar, line, inset) = (self.ui.bar, self.ui.line, self.ui.inset);
            let vr = Rect { x: bw.saturating_sub(bar), y: 0, w: bar.min(bw), h: vertical.length };
            let hr = Rect { x: 0, y: vertical.length, w: bw, h: bar.min(bh.saturating_sub(vertical.length)) };
            let track = chrome::mix(bg(), fg(), 0x0a);
            let edge = chrome::mix(bg(), fg(), 0x1c);
            let v_active = vertical.maximum > 0;
            let h_active = horizontal.maximum > 0;
            // Empty scrollbar tracks match editor background with no hairline (zero jitter).
            Canvas::new(body_pixels, bw).fill(vr, if v_active { track } else { bg() });
            Canvas::new(body_pixels, bw).fill(hr, if h_active { track } else { bg() });
            if v_active {
                Canvas::new(body_pixels, bw).fill(Rect { w: line.min(vr.w), ..vr }, edge);
            }
            if h_active {
                Canvas::new(body_pixels, bw).fill(Rect { h: line.min(hr.h), ..hr }, edge);
            } else if text_body {
                // Without a scrollbar the gutter runs on over its empty track.
                let area = Rect { w: (gutter_cols * font.cw).min(bw), ..hr };
                let aid = aids_ui::Aid { row: None, ..aid(0) };
                aids_ui::gutter(&mut Canvas::new(body_pixels, bw), theme, area, aid);
            }
            let thumb = |active: bool, hovered: bool| {
                let amount = if active {
                    0xa0
                } else if hovered {
                    0x7c
                } else {
                    0x52
                };
                chrome::mix(bg(), fg(), amount)
            };
            if vertical.maximum > 0 && vr.w > 2 * inset {
                let r =
                    Rect { x: vr.x + inset, y: vertical.thumb_start, w: vr.w - 2 * inset, h: vertical.thumb_length };
                let color = thumb(dragging == Some(true), hover == chrome::Hover::VerticalThumb);
                Canvas::new(body_pixels, bw).round_rect(r, r.w / 2, color);
            }
            if horizontal.maximum > 0 && hr.h > 2 * inset {
                let r = Rect {
                    x: horizontal.thumb_start,
                    y: hr.y + inset,
                    w: horizontal.thumb_length,
                    h: hr.h - 2 * inset,
                };
                let color = thumb(dragging == Some(false), hover == chrome::Hover::HorizontalThumb);
                Canvas::new(body_pixels, bw).round_rect(r, r.h / 2, color);
            }
            let signal =
                Rect { x: vr.x.saturating_sub(self.ui.inset.max(2)), y: 0, w: self.ui.inset.max(2).min(vr.x), h: vr.h };
            if !hex_active {
                Canvas::new(body_pixels, bw).fill(signal, bg());
                if text_body {
                    let active = |row: &usize| match wrapped_paint.line(*row) {
                        Some(line) => active_cursor_row == Some(line),
                        None => {
                            !wrap_active && active_cursor_row.is_some_and(|line| line == self.view.top() + *row as u64)
                        }
                    };
                    let band = theme_ui::rgb(theme, kwil_core_commands::theme::UiRole::LineHighlight);
                    // Without a scrollbar the line runs on over its empty track.
                    let width = if v_active { signal.w } else { signal.w + vr.w };
                    for row in (0..rows).filter(active) {
                        Canvas::new(body_pixels, bw).fill(Rect { y: row * ch, w: width, h: ch, ..signal }, band);
                    }
                    if let Some(editor) = self.view.editor() {
                        let lines = editor.document().buffer().line_count();
                        let canvas = &mut Canvas::new(body_pixels, bw);
                        let changes = editor.changed_lines().iter().map(|run| &run.new);
                        aids_ui::signal(canvas, theme, signal, changes, lines);
                    }
                }
                search_ui::draw_signal(&self.search_panel, body_pixels, bw, signal, theme);
            }
            for area in [signal, vr, hr] {
                tabs::composite(body_pixels, bw, pixels, w, body, area);
                if !p.full {
                    damage.push(tabs::translated(area, body));
                }
            }
        }
        if (body_changed || chrome_changed || content_restored)
            && let Some(ui_font) = self.ui_font.as_mut()
            && let Some(area) = markdown_ui::draw(
                &mut self.markdown,
                markdown_mode,
                markdown_eligible,
                markdown_source_top,
                pixels,
                (w, h),
                markdown_area,
                ui_font,
                &self.ui,
                theme,
            )
        {
            damage.push(area);
        }
        if let Some(font) = self.ui_font.as_mut()
            && let Some(area) = log_ui::draw(&mut self.logs, pixels, (w, h), font, theme, &self.ui)
        {
            damage.push(area);
        }
        if let Some(caret) = self.logs.caret() {
            gfx.window.set_ime_cursor_area(
                winit::dpi::PhysicalPosition::new(caret.x as i32, caret.y as i32),
                winit::dpi::PhysicalSize::new(caret.w as u32, caret.h as u32),
            );
        }
        // The side and bottom panels come before the menus, which open above.
        if let (Some(area), Some(ui_font)) = (folder, self.ui_font.as_mut())
            && (p.full || self.folder.dirty || content_restored)
        {
            let below_tabs = self.settings.tabs.layout == kwil_core_commands::settings::TabLayout::Vertical;
            folder_ui::draw(&mut self.folder, pixels, w, ui_font, theme, &self.ui, area, below_tabs);
            damage.push(area);
        }
        if let Some(ui_font) = self.ui_font.as_mut() {
            self.search_view.unfocused = self.search_unfocused;
            let session = self.search.as_ref();
            if let Some(area) = dock {
                if p.full || search_dirty || content_restored {
                    let view = &mut self.search_view;
                    search_dock::draw(&self.search_panel, session, pixels, w, ui_font, theme, &self.ui, area, view);
                    self.search_panel.set_page_rows(self.search_view.dock.visible);
                    self.search_area = Some(area);
                    damage.push(area);
                }
            } else if let Some(counter) = &search_card {
                let (panel, view) = (&self.search_panel, &mut self.search_view);
                self.search_area =
                    search_view::draw(panel, counter, pixels, w, ui_font, theme, &self.ui, geometry.body, view);
                damage.extend(self.search_area);
            }
        }
        if let (Some(dropdown), Some(ui_font)) = (self.menu.dropdown.as_ref(), self.ui_font.as_mut()) {
            menu::draw_dropdown(&self.menu, dropdown, &available, pixels, w, ui_font, theme, &self.ui);
            self.menu_area = Some(dropdown.area);
            damage.push(dropdown.area);
        }
        // Overlays are desktop cards in the DPI chrome face; the editor font
        // and zoom never reach them. Each card repaints itself idempotently and
        // damages only its own rectangle, hover included.
        if let (Some(text), Some(ui_font)) = (self.save_path.as_deref(), self.ui_font.as_mut())
            && !self.palette.as_ref().is_some_and(|palette| palette.model().is_open())
            && !self.settings_panel.as_ref().is_some_and(|panel| panel.is_open())
        {
            self.palette_area = prompt_ui::draw(
                &self.view,
                text,
                pixels,
                (w, h),
                ui_font,
                theme,
                &self.ui,
                false,
                &mut self.prompt_view,
            );
            if let Some(area) = self.palette_area {
                damage.push(area);
            }
        }
        if let (Some(palette), Some(ui_font)) =
            (self.palette.as_ref().filter(|palette| palette.model().is_open()), self.ui_font.as_mut())
        {
            self.palette_view.scanning = palette.is_scanning();
            self.palette_area = palette_view::draw(
                palette.model(),
                pixels,
                (w, h),
                ui_font,
                theme,
                &self.ui,
                &self.menu.labels,
                &mut self.palette_view,
            );
            if let Some(area) = self.palette_area {
                damage.push(area);
            }
        }
        if let (Some(panel), Some(ui_font)) = (
            self.settings_panel.as_ref().filter(|panel| panel.is_open() && self.desktop_dispatch),
            self.ui_font.as_mut(),
        ) {
            // After adoption: self.file_types.as_mut().map(|page| page as &mut dyn settings_ui::HostedPage)
            if let Some(page) = &mut self.file_types {
                page.ui.setup = false;
            }
            let hosted = self.file_types.as_mut().map(|page| page as &mut dyn settings_ui::HostedPage);
            self.settings_view.command_line = self.command_line.row(false);
            self.palette_area = settings_ui::draw(
                panel,
                pixels,
                (w, h),
                ui_font,
                theme,
                &self.ui,
                self.settings_epoch,
                &mut self.settings_view,
                hosted,
            );
            if let Some(area) = self.palette_area {
                damage.push(area);
            }
        }
        self.welcome_view.command_line = self.command_line.row(true);
        if self.desktop_dispatch
            && let Some(ui_font) = self.ui_font.as_mut()
            && let Some(area) = welcome_ui::draw(
                &self.welcome,
                &mut self.welcome_view,
                self.file_types.as_mut(),
                pixels,
                (w, h),
                ui_font,
                theme,
                &self.ui,
            )
        {
            damage.push(area);
        }
        // A glyph miss asks for the wide-coverage face: one read at a time per
        // App, fenced to the face that asked (see `font::FallbackJobs`). Checked
        // after the overlays so their misses are requested in this frame too.
        if let Some(ui_font) = self.ui_font.as_mut()
            && ui_font.take_fallback_request()
            && let Some(id) = self.ui_fallback.request(ui_font.id())
        {
            spawn_ui_fallback(&self.proxy, id, ui_font.needs_symbols());
        }
        if let (Some(prompt), Some(ui_font)) = (self.goto.as_ref(), self.ui_font.as_mut()) {
            self.palette_view.scanning = false;
            self.palette_area = palette_view::draw(
                &prompt.model,
                pixels,
                (w, h),
                ui_font,
                theme,
                &self.ui,
                &self.menu.labels,
                &mut self.palette_view,
            );
            if let Some(area) = self.palette_area {
                damage.push(area);
            }
        }
        if let Some(font) = self.ui_font.as_mut() {
            if self.themes.is_open() {
                self.palette_area =
                    theme_ui::draw(&self.themes, &mut self.theme_hits, pixels, (w, h), font, &self.ui, self.pointer);
                if let Some(area) = self.palette_area {
                    damage.push(area);
                }
            }
            let anchor = self
                .status_hits
                .iter()
                .find(|(_, _, command)| *command == "file.setType")
                .map_or(tabs::rect(lay.status), |(area, _, _)| *area);
            if let Some(area) = language_ui::draw(&mut self.language_picker, pixels, (w, h), anchor, font, &self.ui) {
                damage.push(area);
            }
            let labels = &self.menu.labels;
            self.context_area = context_menu::draw(&mut self.context, labels, pixels, (w, h), font, &self.ui, theme);
            if let Some(area) = self.context_area {
                damage.push(area);
            }
        }
        if let Some(font) = self.ui_font.as_mut()
            && let Some(area) = binary_offer::draw(
                &mut self.close_dialog,
                binary_pending,
                self.view.binary_offer(),
                pixels,
                (w, h),
                font,
                theme,
                &self.ui,
            )
        {
            damage.push(area);
        }
        let mut rects: Vec<_> = damage.iter().filter_map(|area| area.to_softbuffer()).collect();
        #[cfg(feature = "gpu")]
        if !rects.is_empty()
            && gpu_active
            && let Some(gpu) = &mut self.gpu
        {
            let present_body = hex_scroll_body(tabs::rect(geometry.text), ch, hex_active);
            #[cfg(windows)]
            let presented = {
                if gfx.gpu_canvas.is_none() {
                    match gpu_surface::Canvas::create(gfx.hwnd) {
                        Ok(canvas) => gfx.gpu_canvas = Some(canvas),
                        Err(error) => {
                            eprintln!("GPU canvas unavailable: {error}");
                        }
                    }
                }
                match &gfx.gpu_canvas {
                    Some(canvas) => {
                        let hwnd = canvas.prepare((w, h));
                        let reveal = !canvas.visible();
                        if reveal {
                            damage.clear();
                            damage.push(Rect { x: 0, y: 0, w, h });
                        }
                        gpu.present(hwnd, pixels, (w, h), &damage, if reveal { 0 } else { p.scroll }, ch, present_body)
                    }
                    None => gpu::Presented::Failed("GPU child surface unavailable".into()),
                }
            };
            #[cfg(not(windows))]
            let presented = gpu.present(gfx.window.clone(), pixels, (w, h), &damage, p.scroll, ch, present_body);
            match presented {
                gpu::Presented::Yes => {
                    gfx.cpu_target_synced = false;
                    #[cfg(feature = "frame-harness")]
                    trace::presented(content_mark);
                    // Retrying an older pending DX12 frame returns Deferred;
                    // only a current full, final-size success reveals the child.
                    #[cfg(windows)]
                    if let Some(canvas) = &gfx.gpu_canvas {
                        canvas.show();
                    }
                    #[cfg(feature = "frame-harness")]
                    {
                        #[cfg(windows)]
                        let (full, damage_px, copy_px) = gpu.last_present();
                        #[cfg(not(windows))]
                        let (full, damage_px, copy_px) =
                            (p.full, damage.iter().map(|area| (area.w * area.h) as u64).sum(), copied);
                        self.metrics.present(
                            full,
                            damage_px,
                            copy_px,
                            self.view.editor().is_some() && self.view.line(0).is_some_and(|line| !line.is_empty()),
                        );
                    }
                    drop(document_update);
                    self.document_frame_painted();
                    if self.wrap_frame_painted() {
                        self.wrap_ready();
                    }
                    return true;
                }
                gpu::Presented::Deferred => {
                    gfx.cpu_target_synced = false;
                    self.pending.full = true;
                    #[cfg(windows)]
                    let cpu_visible = gfx.gpu_canvas.as_ref().is_some_and(|canvas| !canvas.visible());
                    #[cfg(not(windows))]
                    let cpu_visible = false;
                    if !cpu_visible {
                        self.document.live.update = document_update;
                        return true;
                    }
                    // The CPU remains the visible presenter during handback.
                    // Keep it current even if geometry/edits changed while GPU
                    // readiness or an older pending submission was deferred.
                    damage.clear();
                    damage.push(Rect { x: 0, y: 0, w, h });
                    rects.clear();
                    if let Some(full) = (Rect { x: 0, y: 0, w, h }).to_softbuffer() {
                        rects.push(full);
                    }
                }
                gpu::Presented::Failed(error) => {
                    // Transient stalls return Presented::Deferred instead; only
                    // unrecoverable failures drop the GPU presenter (never
                    // spin-loop re-init because gpu_started stays true).
                    eprintln!("kwil GPU presentation failed; using CPU: {error}");
                    self.gpu = None;
                    self.presenter_gpu = false;
                    #[cfg(windows)]
                    if let Some(canvas) = &gfx.gpu_canvas {
                        canvas.hide();
                    }
                    // CPU owns the untouched parent HWND. Repair the entire
                    // displayed image immediately, never wait for a later input.
                    gfx.cpu_target_synced = false;
                    damage.clear();
                    damage.push(Rect { x: 0, y: 0, w, h });
                    rects.clear();
                    if let Some(full) = (Rect { x: 0, y: 0, w, h }).to_softbuffer() {
                        rects.push(full);
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        let macos_presented = if !rects.is_empty() {
            match gfx.macos_presenter.present(&gfx.window, pixels, (w, h), &damage) {
                Ok(true) => {
                    gfx.cpu_target_synced = false;
                    #[cfg(feature = "frame-harness")]
                    trace::presented(content_mark);
                    #[cfg(feature = "frame-harness")]
                    self.metrics.present(
                        p.full,
                        damage.iter().map(|area| (area.w * area.h) as u64).sum(),
                        copied,
                        self.view.editor().is_some() && self.view.line(0).is_some_and(|line| !line.is_empty()),
                    );
                    true
                }
                result => {
                    if let Err(error) = result {
                        eprintln!("kwil AppKit presentation failed; using full CPU present: {error}");
                    }
                    // Retiring the native child exposes softbuffer's old image.
                    // Repair it immediately, and keep full presents thereafter.
                    gfx.cpu_target_synced = false;
                    rects.clear();
                    if let Some(full) = (Rect { x: 0, y: 0, w, h }).to_softbuffer() {
                        rects.push(full);
                    }
                    false
                }
            }
        } else {
            false
        };
        #[cfg(not(target_os = "macos"))]
        let macos_presented = false;
        if !rects.is_empty() && !macos_presented {
            let mut target = match gfx.surface.buffer_mut() {
                Ok(target) => target,
                Err(error) => {
                    gfx.cpu_target_synced = false;
                    self.error = Some(GuiError::Unavailable(error.to_string()));
                    self.pending.full = true;
                    self.document.live.update = document_update;
                    return false;
                }
            };
            if target.len() != pixels.len() {
                gfx.cpu_target_synced = false;
                self.error = Some(GuiError::Unavailable("CPU surface resize failed".into()));
                self.pending.full = true;
                self.document.live.update = document_update;
                return false;
            }
            if !p.full && target.age() == 1 && gfx.cpu_target_synced {
                if let Some(moved) = scrolled_body {
                    copy_rect_slice(&mut target, pixels, w, moved);
                }
                for rect in &rects {
                    copy_rect_slice(
                        &mut target,
                        pixels,
                        w,
                        Rect {
                            x: rect.x as usize,
                            y: rect.y as usize,
                            w: rect.width.get() as usize,
                            h: rect.height.get() as usize,
                        },
                    );
                }
            } else {
                target.copy_from_slice(pixels);
            }
            match target.present_with_damage(&rects) {
                Ok(()) => {
                    gfx.cpu_target_synced = true;
                    #[cfg(feature = "frame-harness")]
                    trace::presented(content_mark);
                    #[cfg(all(feature = "frame-harness", not(target_os = "macos")))]
                    self.metrics.present(
                        p.full,
                        damage.iter().map(|area| (area.w * area.h) as u64).sum(),
                        copied,
                        self.view.editor().is_some() && self.view.line(0).is_some_and(|line| !line.is_empty()),
                    );
                    #[cfg(all(feature = "frame-harness", target_os = "macos"))]
                    self.metrics.present(
                        true,
                        rects.iter().map(|area| u64::from(area.width.get()) * u64::from(area.height.get())).sum(),
                        copied,
                        self.view.editor().is_some() && self.view.line(0).is_some_and(|line| !line.is_empty()),
                    );
                }
                Err(error) => {
                    gfx.cpu_target_synced = false;
                    self.error = Some(GuiError::Unavailable(error.to_string()));
                    self.pending.full = true;
                    self.document.live.update = document_update;
                    return false;
                }
            }
        } else if scrolled_body.is_some() {
            gfx.cpu_target_synced = false;
        }
        drop(document_update);
        self.document_frame_painted();
        if self.wrap_frame_painted() {
            self.wrap_ready();
        }
        true
    }
}

/// Reads the wide-coverage chrome face off the UI thread for face `id`.
fn spawn_ui_fallback(proxy: &HostProxy, id: u64, include_symbols: bool) {
    let proxy = proxy.clone();
    std::thread::spawn(move || {
        let _ = proxy.send_event(UserEvent::UiFallbackReady(id, font::UiFont::read_fallback(include_symbols)));
    });
}

/// Title row, tab strip and menu bar; all depend only on chrome metrics, the
/// window state and UI text.
#[allow(clippy::too_many_arguments)]
fn draw_chrome(
    frame: &tabs::Frame,
    bar: &menu::MenuBar,
    pixels: &mut [u32],
    stride: usize,
    mut font: Option<&mut font::UiFont>,
    theme: &kwil_core_commands::theme::Theme,
    ui: &chrome::Metrics,
    hover: chrome::Hover,
) {
    tabs::draw(frame, pixels, stride, font.as_deref_mut(), theme, ui);
    let surface = tabs::menu_surface(theme, frame.kind);
    menu::draw_bar(bar, frame.layout.menu, pixels, stride, font, theme, ui, hover, surface);
}

fn horizontal_extent(view: &View, columns: usize, tab_size: usize) -> (u64, u64) {
    // The scroll offset is a source-byte column, not a display column. Find
    // each visible row's last screen in those same units, even if a shorter
    // byte row occupies more grid columns (tabs, escapes and wide glyphs).
    // Use the row that needs the greatest byte offset for both range and page.
    // Reading its suffix independently of the current window keeps the thumb
    // and right endpoint stable as the window approaches EOF.
    let columns = columns.clamp(1, 4096);
    let limit = columns.saturating_mul(256).min(64 * 1024);
    let snapshot = view.editor().map(|editor| editor.document().snapshot());
    let (mut maximum, mut page) = (0, columns as u64);
    let mut tail_buf = Vec::new();
    for row in 0..view.rows() {
        let Some(line) = view.line(row) else { continue };
        let (end, visible) = if let Some((snapshot, range)) =
            snapshot.as_ref().zip(view.editor().and_then(|editor| editor.line_range(view.top() + row as u64).ok()))
        {
            let length = range.end - range.start;
            let fast_len = length.min(columns as u64 + 1) as usize;
            let fast_start = range.end - fast_len as u64;
            tail_buf.clear();
            let fast_ok = (|| -> std::io::Result<()> {
                for chunk in snapshot.chunks(fast_start..range.end)? {
                    tail_buf.extend_from_slice(&chunk.map_err(std::io::Error::other)?);
                }
                Ok(())
            })()
            .is_ok();
            let tail_offset = tail_buf.len().saturating_sub(columns);
            if fast_ok
                && tail_buf.len() == fast_len
                && (tail_offset == 0 || tail_buf[tail_offset - 1] < 0x80)
                && tail_buf[tail_offset..].iter().all(|&b| (32..127).contains(&b))
            {
                let end = length.saturating_sub(columns as u64);
                (end, length.saturating_sub(end).max(1))
            } else {
                let wanted = range.end.saturating_sub(limit as u64).max(range.start);
                let context = wanted.saturating_sub(3).max(range.start);
                tail_buf.clear();
                let tail_ok = (|| -> std::io::Result<()> {
                    for chunk in snapshot.chunks(context..range.end)? {
                        tail_buf.extend_from_slice(&chunk.map_err(std::io::Error::other)?);
                    }
                    Ok(())
                })();
                match tail_ok {
                    Ok(()) => {
                        let mut first = (wanted - context) as usize;
                        while kwil_view_model::grid::boundary(&tail_buf, first) != first {
                            first += 1;
                        }
                        let end = context - range.start
                            + first as u64
                            + kwil_view_model::grid::suffix_start(&tail_buf[first..], columns, tab_size) as u64;
                        (end, length.saturating_sub(end).max(1))
                    }
                    // A failed source read must not hide an already known range.
                    Err(_) => (length.saturating_sub(1), 1),
                }
            }
        } else {
            // Before the index is ready only the bounded loaded rows are known.
            let end = kwil_view_model::grid::suffix_start(line, columns, tab_size) as u64;
            (view.line_offset(row) + end, (line.len() as u64 - end).max(1))
        };
        if end > maximum || (end == maximum && visible < page) {
            maximum = end;
            page = visible;
        }
    }
    (page, maximum.saturating_add(page))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BgSpan {
    start: usize,
    end: usize,
    color: u32,
}

fn bg_at(col: usize, base: u32, spans: &[BgSpan]) -> u32 {
    if spans.is_empty() {
        return base;
    }
    let mut color = base;
    for span in spans {
        if col >= span.start && col < span.end {
            color = span.color;
        }
    }
    color
}

struct RowPaint<'a> {
    gutter_cols: usize,
    pad_left: usize,
    caret_w: usize,
    caret_ins: usize,
    show_whitespace: bool,
    active_cursor_row: Option<u64>,
    bracket_pair: Option<[(u64, usize); 2]>,
    search_panel: Option<&'a kwil_view_model::search_panel::SearchPanel>,
    workspace: Option<&'a Workspace>,
    aid: aids_ui::Aid<'a>,
}

fn bracket_info(b: u8) -> Option<(u8, bool)> {
    match b {
        b'(' => Some((b')', true)),
        b'[' => Some((b']', true)),
        b'{' => Some((b'}', true)),
        b')' => Some((b'(', false)),
        b']' => Some((b'[', false)),
        b'}' => Some((b'{', false)),
        _ => None,
    }
}

/// Strictly in-memory bracket matcher over the currently loaded viewport rows
/// (bounded to 64 KiB, zero disk I/O). Returns `[(abs_row, visual_col); 2]`.
fn find_matching_bracket(view: &View, editor: &kwil_view_model::Editor, tab_size: usize) -> Option<[(u64, usize); 2]> {
    const MAX_SCAN_BYTES: usize = 64 * 1024;
    let head = editor.primary_cursor().head;
    let (abs_row, abs_byte) = editor.byte_position(head).ok()?;
    let top = view.top();
    let vis_rows = view.rows();
    let rel_row = abs_row.checked_sub(top)? as usize;
    if rel_row >= vis_rows {
        return None;
    }
    let line_off = view.line_offset(rel_row);
    let line = view.line(rel_row)?;
    let local = abs_byte.checked_sub(line_off)? as usize;
    let (start_byte, open_b, match_b, forward) = if let Some(&b) = line.get(local)
        && let Some((m, fwd)) = bracket_info(b)
    {
        (local, b, m, fwd)
    } else if local > 0
        && let Some(&b) = line.get(local - 1)
        && let Some((m, fwd)) = bracket_info(b)
    {
        (local - 1, b, m, fwd)
    } else {
        return None;
    };
    let mut depth = 0i32;
    let mut scanned = 0usize;
    let mut found: Option<(usize, usize)> = None;
    if forward {
        'outer: for r in rel_row..vis_rows {
            let Some(bytes) = view.line(r) else { break };
            let from = if r == rel_row { start_byte } else { 0 };
            for (i, &b) in bytes.iter().enumerate().skip(from) {
                scanned += 1;
                if scanned > MAX_SCAN_BYTES {
                    break 'outer;
                }
                if b == open_b {
                    depth += 1;
                } else if b == match_b {
                    depth -= 1;
                    if depth == 0 {
                        found = Some((r, i));
                        break 'outer;
                    }
                }
            }
        }
    } else {
        'outer: for r in (0..=rel_row).rev() {
            let Some(bytes) = view.line(r) else { break };
            // An empty line has no last byte: count bytes, not an inclusive index.
            let count = if r == rel_row { start_byte + 1 } else { bytes.len() };
            for (i, &b) in bytes.iter().enumerate().take(count).rev() {
                scanned += 1;
                if scanned > MAX_SCAN_BYTES {
                    break 'outer;
                }
                if b == open_b {
                    depth += 1;
                } else if b == match_b {
                    depth -= 1;
                    if depth == 0 {
                        found = Some((r, i));
                        break 'outer;
                    }
                }
            }
        }
    }
    let (end_rel, end_byte) = found?;
    let c0 = kwil_view_model::grid::column_of_byte(line, start_byte, usize::MAX / 2, tab_size);
    let c1 = kwil_view_model::grid::column_of_byte(view.line(end_rel)?, end_byte, usize::MAX / 2, tab_size);
    Some([(top + rel_row as u64, c0), (top + end_rel as u64, c1)])
}

#[allow(clippy::too_many_arguments)]
fn draw_whitespace_space(buf: &mut [u32], stride: usize, x: usize, y: usize, cw: usize, ch: usize, color: u32) {
    let d = (cw / 4).clamp(2, 3);
    let dx = x + cw.saturating_sub(d) / 2;
    let dy = y + ch.saturating_sub(d) / 2;
    Canvas::new(buf, stride).fill(Rect { x: dx, y: dy, w: d, h: d }, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_whitespace_tab(buf: &mut [u32], stride: usize, x: usize, y: usize, w: usize, ch: usize, color: u32) {
    if w < 6 || ch < 6 {
        return;
    }
    let mid_y = y + ch / 2;
    let pad = 2.min(w / 4);
    let x0 = x + pad;
    let x1 = (x + w).saturating_sub(pad);
    if x1 <= x0 + 2 {
        return;
    }
    let mut canvas = Canvas::new(buf, stride);
    canvas.fill(Rect { x: x0, y: mid_y, w: x1 - x0, h: 1 }, color);
    let head = 2.min((x1 - x0) / 2).min(ch / 4);
    for step in 1..=head {
        canvas.pixel((x1 - 1 - step) as i64, (mid_y as i64) - step as i64, color);
        canvas.pixel((x1 - 1 - step) as i64, (mid_y as i64) + step as i64, color);
    }
}

struct AsciiRow<'a> {
    buf: &'a mut [u32],
    stride: usize,
    gutter: usize,
    y: usize,
    col: usize,
    columns: usize,
    bg: u32,
    bg_spans: &'a [BgSpan],
    show_whitespace: bool,
    ws_color: u32,
}

impl AsciiRow<'_> {
    fn draw_plain(&mut self, font: &mut Font, slice: &[u8], fg: u32) {
        let (cw, ch, tab) = (font.cw, font.ch, font.tab_size().max(1));
        for &b in slice {
            if self.col >= self.columns {
                break;
            }
            if b == b'\t' {
                let advance = (tab - (self.col % tab)).min(self.columns - self.col);
                if self.show_whitespace {
                    draw_whitespace_tab(
                        self.buf,
                        self.stride,
                        self.gutter + self.col * cw,
                        self.y,
                        advance * cw,
                        ch,
                        self.ws_color,
                    );
                }
                self.col += advance;
                continue;
            }
            if b == b' ' {
                if self.show_whitespace {
                    draw_whitespace_space(
                        self.buf,
                        self.stride,
                        self.gutter + self.col * cw,
                        self.y,
                        cw,
                        ch,
                        self.ws_color,
                    );
                }
            } else {
                let cell_bg = bg_at(self.col, self.bg, self.bg_spans);
                copy_tile(
                    self.buf,
                    self.stride,
                    self.gutter + self.col * cw,
                    self.y,
                    cw,
                    ch,
                    font.tile(b, fg, cell_bg),
                );
            }
            self.col += 1;
        }
    }

    fn draw(&mut self, font: &mut Font, slice: &[u8], fg: u32) {
        let remaining = self.columns.saturating_sub(self.col);
        if remaining == 0 || slice.is_empty() {
            return;
        }
        if !font.shapes_ligatures(&slice[..slice.len().min(remaining)]) {
            self.draw_plain(font, slice, fg);
            return;
        }
        let (cw, ch, tab) = (font.cw, font.ch, font.tab_size().max(1));
        for (idx, chunk) in slice.split(|&b| b == b'\t').enumerate() {
            if idx > 0 {
                let advance = (tab - (self.col % tab)).min(self.columns.saturating_sub(self.col));
                if self.show_whitespace && advance > 0 {
                    draw_whitespace_tab(
                        self.buf,
                        self.stride,
                        self.gutter + self.col * cw,
                        self.y,
                        advance * cw,
                        ch,
                        self.ws_color,
                    );
                }
                self.col += advance;
                if self.col >= self.columns {
                    break;
                }
            }
            let draw_len = chunk.len().min(self.columns - self.col);
            if draw_len == 0 {
                continue;
            }
            // Split ligature chunks only when background span color changes so
            // highlighted glyphs never get mismatched edge backgrounds.
            let mut off = 0usize;
            while off < draw_len {
                let cur_bg = bg_at(self.col, self.bg, self.bg_spans);
                let mut end = off + 1;
                while end < draw_len && bg_at(self.col + (end - off), self.bg, self.bg_spans) == cur_bg {
                    end += 1;
                }
                let run = &chunk[off..end];
                if font.shapes_ligatures(run) {
                    draw_text(
                        self.buf,
                        self.stride,
                        font,
                        self.gutter + self.col * cw,
                        self.y,
                        run,
                        run.len(),
                        fg,
                        cur_bg,
                    );
                    if self.show_whitespace {
                        for (j, &b) in run.iter().enumerate() {
                            if b == b' ' {
                                draw_whitespace_space(
                                    self.buf,
                                    self.stride,
                                    self.gutter + (self.col + j) * cw,
                                    self.y,
                                    cw,
                                    ch,
                                    self.ws_color,
                                );
                            }
                        }
                    }
                    self.col += run.len();
                } else {
                    self.draw_plain(font, run, fg);
                }
                off = end;
            }
        }
    }
}

#[cfg(test)]
fn draw_row(
    buf: &mut [u32],
    w: usize,
    font: &mut Font,
    view: &View,
    r: usize,
    horizontal: u64,
    spans: &[&kwil_view_model::highlighting::Span],
) {
    let rp = RowPaint {
        gutter_cols: GUTTER_COLS,
        pad_left: 0,
        caret_w: 2,
        caret_ins: 0,
        show_whitespace: false,
        active_cursor_row: None,
        bracket_pair: None,
        search_panel: None,
        workspace: None,
        aid: aids_ui::Aid { row: None, tab: font.tab_size(), metrics: &chrome::Metrics::default() },
    };
    draw_row_polished(buf, w, font, view, r, horizontal, spans, &rp);
}

#[allow(clippy::too_many_arguments)]
fn draw_row_polished(
    buf: &mut [u32],
    w: usize,
    font: &mut Font,
    view: &View,
    r: usize,
    _horizontal: u64,
    spans: &[&kwil_view_model::highlighting::Span],
    rp: &RowPaint<'_>,
) {
    use kwil_core_commands::theme::UiRole;
    let theme = &theme_ui::chrome();
    let (cw, ch) = (font.cw, font.ch);
    let y = r * ch;
    let gutter_px = (rp.gutter_cols * cw).min(w);
    let text_x = (gutter_px + rp.pad_left).min(w);
    let editor_bg = theme_ui::rgb(theme, UiRole::Background);
    let has_line = view.line(r).is_some();
    let abs_row = view.top() + r as u64;
    let is_active_row = has_line && rp.active_cursor_row == Some(abs_row);
    let base_bg = if is_active_row { theme_ui::rgb(theme, UiRole::LineHighlight) } else { editor_bg };
    Canvas::new(buf, w).fill(Rect { x: gutter_px, y, w: w.saturating_sub(gutter_px), h: ch }, base_bg);
    // The gutter runs on past the end of the text, without line numbers.
    aids_ui::gutter(&mut Canvas::new(buf, w), theme, Rect { x: 0, y, w: gutter_px, h: ch }, rp.aid);
    let Some(text) = view.line(r) else { return };
    let line_num = view.line_number(r);
    let num_width = rp.gutter_cols.saturating_sub(2);
    let num = format!("{:>width$}{}", line_num, if view.log_marked(line_num) { '*' } else { ' ' }, width = num_width);
    let num_fg = if is_active_row {
        theme_ui::rgb(theme, UiRole::Foreground)
    } else {
        theme_ui::rgb(theme, UiRole::GutterForeground)
    };
    let gbg = theme_ui::rgb(theme, UiRole::GutterBackground);
    draw_text(buf, w, font, 0, y, num.as_bytes(), rp.gutter_cols.saturating_sub(1), num_fg, gbg);

    let columns = w.saturating_sub(text_x + BAR) / cw.max(1);
    let mut bg_spans: Vec<BgSpan> = Vec::new();
    let mut hits = aids_ui::HitSpans::new(theme, rp.aid);
    if !hits.is_done() {
        let end = kwil_view_model::grid::visible_end(text, columns, font.tab_size()).0;
        // One more cluster, for a wide character cut off at the edge.
        let end = kwil_view_model::grid::boundary(text, (end + 4).min(text.len()));
        kwil_view_model::grid::visit(&text[..end], font.tab_size(), |_, bytes, column, width| {
            hits.cell(bytes.start as u64..bytes.end as u64, column.min(columns)..(column + width).min(columns));
            column + width < columns && !hits.is_done()
        });
    }
    bg_spans.append(&mut hits.spans);
    // Paint highlight backgrounds BEFORE text glyphs so glyphs keep full contrast.
    if let (Some(panel), Some(ws)) = (rp.search_panel, rp.workspace) {
        let search_col = crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::SearchMatch), SEARCH_BLEND);
        for range in panel.highlight_columns(ws, r, columns) {
            let a = (range.start as usize).min(columns);
            let b = (range.end as usize).min(columns);
            if b > a {
                bg_spans.push(BgSpan { start: a, end: b, color: search_col });
            }
        }
    }
    let horizontal = view.line_offset(r);
    let mut current_match = None;
    if let Some(editor) = view.editor()
        && let (Ok(range), Ok(selections)) = (editor.line_range(abs_row), editor.selection_ranges(abs_row))
        && !selections.is_empty()
    {
        let selected_match = rp.search_panel.zip(rp.workspace).is_some_and(|(panel, ws)| panel.match_selected(ws));
        let sel_col = if selected_match {
            crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::SearchMatch), CURRENT_BLEND)
        } else {
            crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::Selection), SELECTION_BLEND)
        };
        let max_cols = columns.min(4096);
        let limit = text.len().min(max_cols.saturating_mul(256).min(64 * 1024));
        let slice = &text[..kwil_view_model::grid::boundary(text, limit)];
        kwil_view_model::grid::visit(slice, font.tab_size(), |_, cell_bytes, cell_col, cell_width| {
            if cell_col + cell_width > max_cols {
                return false;
            }
            let source =
                range.start + horizontal + cell_bytes.start as u64..range.start + horizontal + cell_bytes.end as u64;
            if selections.iter().any(|selection| selection.start < source.end && source.start < selection.end) {
                let start = cell_col;
                let end = (cell_col + cell_width).min(columns);
                if end > start {
                    if let Some(last) = bg_spans.last_mut()
                        && last.color == sel_col
                        && last.end == start
                    {
                        last.end = end;
                    } else {
                        bg_spans.push(BgSpan { start, end, color: sel_col });
                    }
                }
            }
            cell_col + cell_width < max_cols
        });
        current_match = bg_spans.last().copied().filter(|span| selected_match && span.color == sel_col);
    }
    for span in &bg_spans {
        let x0 = (text_x + span.start * cw).min(w);
        let x1 = (text_x + span.end * cw).min(w);
        if x1 > x0 {
            Canvas::new(buf, w).fill(Rect { x: x0, y, w: x1 - x0, h: ch }, span.color);
        }
    }

    let ws_color = theme_ui::rgb(theme, UiRole::Whitespace);
    let source = view.line_source(r);
    let row_spans = source.as_ref().map_or(&[][..], |source| {
        let first = spans.partition_point(|span| span.range.end <= source.start as usize);
        let last = spans.partition_point(|span| span.range.start < source.end as usize);
        &spans[first..last.max(first)]
    });
    if text.iter().take(columns).all(|&b| b == b'\t' || (32..127).contains(&b)) {
        let normal_fg = theme_ui::rgb(theme, UiRole::Foreground);
        let mut ascii = AsciiRow {
            buf,
            stride: w,
            gutter: text_x,
            y,
            col: 0,
            columns,
            bg: base_bg,
            bg_spans: &bg_spans,
            show_whitespace: rp.show_whitespace,
            ws_color,
        };
        if row_spans.is_empty() {
            ascii.draw(font, text, normal_fg);
        } else {
            let base = source.unwrap().start as usize;
            let mut pos = 0usize;
            for span in row_spans {
                let start = span.range.start.saturating_sub(base).min(text.len()).max(pos);
                let end = span.range.end.saturating_sub(base).min(text.len());
                if start > pos {
                    ascii.draw(font, &text[pos..start], normal_fg);
                    pos = start;
                }
                if end > pos && ascii.col < columns {
                    ascii.draw(font, &text[pos..end], theme_ui::syntax_rgb(span.class));
                    pos = end;
                }
                if ascii.col >= columns || pos >= text.len() {
                    break;
                }
            }
            if pos < text.len() && ascii.col < columns {
                ascii.draw(font, &text[pos..], normal_fg);
            }
        }
    } else {
        let normal_fg = theme_ui::rgb(theme, UiRole::Foreground);
        if bg_spans.is_empty() {
            draw_text(buf, w, font, text_x, y, text, columns, normal_fg, base_bg);
            if let Some(source) = source
                && !row_spans.is_empty()
            {
                let cells = text::cells(text, columns, font.tab_size());
                if !cells.iter().any(|cell| shaping::needs_bidi(&cell.text)) {
                    for cell in cells {
                        let offset = source.start as usize + cell.bytes.start;
                        let index = spans.partition_point(|span| span.range.end <= offset);
                        if let Some(span) = spans.get(index).filter(|span| span.range.start <= offset)
                            && cell.text != "\t"
                        {
                            let color = theme_ui::syntax_rgb(span.class);
                            let x = text_x + cell.column * cw;
                            Canvas::new(buf, w).fill(Rect { x, y, w: cell.width * cw, h: ch }, base_bg);
                            draw_text(buf, w, font, x, y, cell.text.as_bytes(), cell.width, color, base_bg);
                        }
                    }
                }
            }
        } else {
            let cells = text::cells(text, columns, font.tab_size());
            if !cells.iter().any(|cell| shaping::needs_bidi(&cell.text)) {
                for cell in cells {
                    let cbg = bg_at(cell.column, base_bg, &bg_spans);
                    let x = text_x + cell.column * cw;
                    if cell.text == "\t" {
                        if rp.show_whitespace {
                            draw_whitespace_tab(buf, w, x, y, cell.width * cw, ch, ws_color);
                        }
                        continue;
                    }
                    if cell.text == " " {
                        if rp.show_whitespace {
                            draw_whitespace_space(buf, w, x, y, cw, ch, ws_color);
                        }
                        continue;
                    }
                    let color = source
                        .as_ref()
                        .and_then(|source| {
                            let offset = source.start as usize + cell.bytes.start;
                            let index = spans.partition_point(|span| span.range.end <= offset);
                            spans.get(index).filter(|span| span.range.start <= offset)
                        })
                        .map_or(normal_fg, |span| theme_ui::syntax_rgb(span.class));
                    draw_text(buf, w, font, x, y, cell.text.as_bytes(), cell.width, color, cbg);
                }
            } else {
                draw_text(buf, w, font, text_x, y, text, columns, normal_fg, base_bg);
            }
        }
    }

    let area = Rect { x: text_x, y, w: w.saturating_sub(text_x + BAR), h: ch };
    aids_ui::guides(&mut Canvas::new(buf, w), theme, area, cw, rp.aid);

    if let Some(span) = current_match {
        frame_match(buf, w, Rect { x: text_x + span.start * cw, y, w: (span.end - span.start) * cw, h: ch }, theme);
    }
    // Subtle bracket-match highlight ring around matched `()[]{}` cells.
    if let Some(pair) = rp.bracket_pair {
        let ring = chrome::mix(base_bg, theme_ui::rgb(theme, UiRole::Accent), 0x90);
        let mut drawn_first = None;
        for (br_row, br_col) in pair {
            if br_row == abs_row && br_col < columns && drawn_first != Some(br_col) {
                drawn_first = Some(br_col);
                let x = text_x + br_col * cw;
                let mut canvas = Canvas::new(buf, w);
                canvas.fill(Rect { x, y, w: cw, h: 1 }, ring);
                canvas.fill(Rect { x, y: y + ch.saturating_sub(1), w: cw, h: 1 }, ring);
                canvas.fill(Rect { x, y, w: 1, h: ch }, ring);
                canvas.fill(Rect { x: x + cw.saturating_sub(1), y, w: 1, h: ch }, ring);
            }
        }
    }

    // Draw carets using UiRole::Cursor with DPI-scaled width and vertical inset.
    if let Some(editor) = view.editor() {
        let cursor_color = theme_ui::rgb(theme, UiRole::Cursor);
        let caret_h = ch.saturating_sub(2 * rp.caret_ins).max(1);
        for cursor in editor.cursors() {
            if let Ok((cursor_row, byte)) = editor.byte_position(cursor.head)
                && cursor_row == abs_row
                && byte >= horizontal
            {
                let local = byte - horizontal;
                let column = kwil_view_model::grid::column_of_byte(
                    text,
                    local.min(usize::MAX as u64) as usize,
                    columns,
                    font.tab_size(),
                );
                if column >= columns {
                    continue;
                }
                Canvas::new(buf, w).fill(
                    Rect { x: text_x + column * cw, y: y + rp.caret_ins, w: rp.caret_w, h: caret_h },
                    cursor_color,
                );
            }
        }
    }
}

/// Accent frame around the selected search match, over the glyphs' cells.
fn frame_match(buf: &mut [u32], stride: usize, rect: Rect, theme: &kwil_core_commands::theme::Theme) {
    let rect = Rect { w: rect.w.min(stride.saturating_sub(rect.x)), ..rect };
    let color = theme_ui::rgb(theme, kwil_core_commands::theme::UiRole::Accent);
    // Scales with the cell, so it stays visible at high DPI and zoom.
    Canvas::new(buf, stride).ring(rect, 0, (rect.h / 16).max(1), color);
}

fn copy_rect_slice(dst: &mut [u32], src: &[u32], stride: usize, area: Rect) {
    if stride == 0 || area.w == 0 || area.h == 0 {
        return;
    }
    let height = dst.len().min(src.len()) / stride;
    let x0 = area.x.min(stride);
    let x1 = area.x.saturating_add(area.w).min(stride);
    let y0 = area.y.min(height);
    let y1 = area.y.saturating_add(area.h).min(height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let row = y * stride;
        dst[row + x0..row + x1].copy_from_slice(&src[row + x0..row + x1]);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn contains(self, (x, y): (usize, usize)) -> bool {
        x >= self.x && y >= self.y && x - self.x < self.w && y - self.y < self.h
    }
    fn to_softbuffer(self) -> Option<softbuffer::Rect> {
        Some(softbuffer::Rect {
            x: self.x as u32,
            y: self.y as u32,
            width: NonZeroU32::new(self.w as u32)?,
            height: NonZeroU32::new(self.h as u32)?,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    buf: &mut [u32],
    stride: usize,
    font: &mut Font,
    x: usize,
    y: usize,
    text: &[u8],
    max_cols: usize,
    fg: u32,
    bg: u32,
) {
    let (cw, ch) = (font.cw, font.ch);
    let ligatures = font.shapes_ligatures(&text[..text.len().min(max_cols)]);
    // Pure ASCII avoids grapheme allocation and shaping entirely.
    if !ligatures && text.iter().take(max_cols).all(|b| (32..127).contains(b)) {
        for (i, &b) in text.iter().take(max_cols).enumerate() {
            if b != b' ' {
                copy_tile(buf, stride, x + i * cw, y, cw, ch, font.tile(b, fg, bg));
            }
        }
        return;
    }
    let cells = text::cells(text, max_cols.min(4096), font.tab_size());
    // Digits and neutral spaces belong to the same directional paragraph as
    // surrounding RTL text. Splitting them through the ASCII path loses UAX9
    // ordering. Keep all-ASCII and LTR-only mixed text on their existing paths.
    if ligatures || cells.iter().any(|c| shaping::needs_bidi(&c.text)) {
        let mut paragraph = String::new();
        for c in &cells {
            if c.text == "\t" {
                paragraph.extend(std::iter::repeat_n(' ', c.width));
            } else {
                paragraph.push_str(&c.text);
            }
        }
        let columns = cells.iter().map(|c| c.width).sum();
        let key = shaping::TileKey { text: paragraph, columns, fg, bg };
        if let Some(tile) = font.unicode_tile(key, y) {
            copy_tile(buf, stride, x, y, columns * cw, ch, tile);
            return;
        }
        // The first CPU frame still shows ASCII while the lazy font worker is
        // unavailable; the resolved mixed paragraph replaces these placeholders.
        for c in &cells {
            if c.text == "\t" {
                continue;
            }
            if c.text.is_ascii() {
                for (j, b) in c.text.bytes().enumerate() {
                    if b != b' ' {
                        copy_tile(buf, stride, x + (c.column + j) * cw, y, cw, ch, font.tile(b, fg, bg));
                    }
                }
            } else {
                copy_tile(buf, stride, x + c.column * cw, y, cw, ch, font.tile(b'?', fg, bg));
            }
        }
        return;
    }
    let mut i = 0;
    while i < cells.len() {
        let c = &cells[i];
        let x0 = x + c.column * cw;
        if c.text == "\t" {
            i += 1;
            continue;
        }
        if c.text.is_ascii() {
            for (j, b) in c.text.bytes().enumerate() {
                if b != b' ' {
                    copy_tile(buf, stride, x0 + j * cw, y, cw, ch, font.tile(b, fg, bg));
                }
            }
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < cells.len() && !cells[end].text.is_ascii() {
            end += 1;
        }
        let text = cells[i..end].iter().map(|c| c.text.as_str()).collect::<String>();
        let columns = cells[i..end].iter().map(|c| c.width).sum();
        let key = shaping::TileKey { text, columns, fg, bg };
        if let Some(tile) = font.unicode_tile(key, y) {
            copy_tile(buf, stride, x0, y, columns * cw, ch, tile);
        } else {
            copy_tile(buf, stride, x0, y, cw, ch, font.tile(b'?', fg, bg));
        }
        i = end;
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_tile(buf: &mut [u32], stride: usize, x: usize, y: usize, w: usize, h: usize, tile: &[u32]) {
    if x + w > stride {
        return;
    }
    for ty in 0..h {
        let offset = (y + ty) * stride + x;
        if offset + w > buf.len() {
            break;
        }
        buf[offset..offset + w].copy_from_slice(&tile[ty * w..(ty + 1) * w]);
    }
}
/// Moves window pixels with a screen-to-screen copy so the OS (and RDP) sees
/// a copy instead of new pixels. Returns false where unsupported; the caller
/// then presents the moved area as damage.
#[cfg(windows)]
fn screen_copy_region(
    _window: &Window,
    hwnd: isize,
    source: kwil_view_model::TabArea,
    target: kwil_view_model::TabArea,
) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{BitBlt, GetDC, ReleaseDC, SRCCOPY};
    unsafe {
        let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
        let dc = GetDC(hwnd);
        let ok = BitBlt(
            dc,
            target.x as i32,
            target.y as i32,
            source.width as i32,
            source.height as i32,
            dc,
            source.x as i32,
            source.y as i32,
            SRCCOPY,
        ) != 0;
        ReleaseDC(hwnd, dc);
        ok
    }
}

#[cfg(not(windows))]
fn screen_copy_region(
    window: &Window,
    _hwnd: isize,
    source: kwil_view_model::TabArea,
    target: kwil_view_model::TabArea,
) -> bool {
    #[cfg(target_os = "linux")]
    {
        platform::x11_copy(window, source.x, source.width, source.height, source.y, target.y)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, source, target);
        false
    }
}

#[cfg(windows)]
fn cloak_and_show(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
    let on: i32 = 1;
    unsafe {
        let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
        let hr = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK as u32, (&on as *const i32).cast(), 4);
        assert!(hr >= 0, "DWM cloak failed: {hr:#x}; refusing to show a hidden-mode window");
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn new_events(&mut self, _el: &ActiveEventLoop, _cause: winit::event::StartCause) {
        if self.pending_resize.is_some()
            && self.resize_ready_at.is_some_and(|at| std::time::Instant::now() >= at)
            && let Some(gfx) = &self.gfx
        {
            self.redraw_requested = true;
            gfx.window.request_redraw();
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.wrap_run_waiting(Some(el));
        let allowed = self.policy.smooth_scrolling_allowed()
            && !self.settings_open()
            && !self.palette_open()
            && !self.logs.is_open()
            && !self.view.hex_active();
        let step = self.smooth_scroll.take(
            (self.view.active_id().0, self.view.input_epoch()),
            allowed,
            std::time::Instant::now(),
        );
        if step != 0 {
            self.wrap_sync_live();
            if !self.wrap_wheel(step, 0) {
                let damage = self.view.scroll(step);
                self.apply(damage);
            }
        }
        self.sync_desktop_window(el);
        self.accessibility_sync();
        // Leaving full screen on macOS ends after the last resize event.
        #[cfg(target_os = "macos")]
        self.sync_caption();
        self.sync_close_dialog();
        self.resume_external_open();
        self.edge_scroll(std::time::Instant::now());
        // No timer survives a consumed resize. This is a dirty-geometry wake,
        // never a recurring animation/idle frame source.
        self.search_pace_due(std::time::Instant::now());
        let paced = self.search_view.dock.pace.due;
        let timers = [self.resize_ready_at, self.smooth_scroll.next, self.edge_scroll_at, paced];
        let next = timers.into_iter().flatten().min();
        el.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
    fn resumed(&mut self, el: &ActiveEventLoop) {
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("window resume entered");
        if self.gfx.is_some() {
            return;
        }
        // Drag and drop starts OLE, which costs ~10 ms of window creation;
        // it is registered after the first frame (KW-11).
        let icon = winit::window::Icon::from_rgba(
            include_bytes!("icon.rgba").to_vec(),
            desktop::LOGO_SIZE as u32,
            desktop::LOGO_SIZE as u32,
        )
        .ok();
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Kwil")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 840.0))
            .with_decorations(true)
            .with_transparent(false)
            .with_window_icon(icon.clone())
            .with_visible(false);
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_drag_and_drop(false).with_taskbar_icon(icon);
            if self.opts.hidden {
                attrs = attrs.with_active(false).with_skip_taskbar(true);
            }
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            // The content reaches under a transparent title bar; the system keeps
            // drawing the window buttons over it.
            attrs = attrs.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true);
        }

        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("window creation entered");
        let window = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                self.error = Some(GuiError::Unavailable(e.to_string()));
                el.exit();
                return;
            }
        };

        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("window created");
        #[cfg(target_os = "macos")]
        platform::own_title_drags(&window);
        let hwnd = platform::hwnd(&window);
        let proxy = self.proxy.clone();
        let native = platform::Native::attach(hwnd, move |event| {
            let _ = proxy.send_event(event);
        });
        // Start font rasterization right after window creation on all platforms
        // so workers overlap with placement, accessibility, and surface setup.
        self.start_startup_fonts(&window);
        if let Some(monitor) = window.current_monitor().or_else(|| el.primary_monitor()) {
            let placement =
                window_placement::Placement::centered(window_placement::work(&monitor), None, (1280.0, 840.0));
            window_placement::fit_window(&window, placement);
            self.window_normal = Some(placement);
        }

        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("window placed");
        self.accessibility = Some(accessibility::Host::new(el, &window, &self.proxy));
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("accessibility attached");
        if !self.opts.hidden {
            window.set_visible(true);
        }
        window.set_ime_allowed(true);
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("IME enabled");
        let surface = Context::new(window.clone()).and_then(|c| Surface::new(&c, window.clone()));
        #[cfg(all(target_os = "macos", feature = "frame-harness"))]
        trace::mark("CPU surface created");
        let surface = match surface {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(GuiError::Unavailable(e.to_string()));
                el.exit();
                return;
            }
        };
        #[cfg(windows)]
        if self.opts.hidden {
            cloak_and_show(hwnd);
        }
        let sz = window.inner_size();
        self.size = (sz.width as usize, sz.height as usize);
        self.gfx = Some(Gfx {
            #[cfg(target_os = "macos")]
            macos_presenter: Default::default(),
            #[cfg(all(windows, feature = "gpu"))]
            gpu_canvas: None,
            native: Some(native),
            window,
            surface,
            hwnd,
            pixels: vec![bg(); self.size.0 * self.size.1],
            cpu_target_synced: false,
        });
        self.try_finish_startup(el);
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        if ev.is_input() && self.wrap_input_waits() {
            return self.wrap_wait(wrap_input::Input::Event(Box::new(ev)));
        }
        self.compare_ready();
        let d = match ev {
            UserEvent::Accessibility(event) => {
                self.accessibility_event(el, event);
                return;
            }
            UserEvent::StartupFontReady => {
                self.try_finish_startup(el);
                return;
            }
            UserEvent::WindowPlacementLoaded(result) => {
                self.placement_loaded(result);
                Damage::default()
            }
            UserEvent::WindowPlacementProgress => {
                self.placement_progress();
                Damage::default()
            }
            #[cfg(windows)]
            UserEvent::ResizeReady => {
                if self.pending_resize.is_some()
                    && let Some(gfx) = &self.gfx
                {
                    self.redraw_requested = true;
                    gfx.window.request_redraw();
                }
                return;
            }
            #[cfg(windows)]
            UserEvent::WindowPlacementTouched => {
                self.window_touched = true;
                Damage::default()
            }
            #[cfg(windows)]
            UserEvent::TitleChanged => {
                // The next frame compares the title state and repaints that row.
                // Ask the main window itself: behind an open dialog, which takes
                // `request_frame`, its title row turns inactive.
                self.chrome_dirty = true;
                self.accessibility_dirty = true;
                if let Some(gfx) = &self.gfx {
                    self.redraw_requested = true;
                    gfx.window.request_redraw();
                }
                return;
            }
            #[cfg(windows)]
            UserEvent::TitlePressed => {
                self.close_context();
                self.menu_set(menu::State::Closed, false);
                return;
            }
            UserEvent::SearchReady => {
                self.search_ready();
                Damage::default()
            }
            UserEvent::FolderReady => {
                self.folder_ready();
                return;
            }
            UserEvent::CloseDialog(reply) => {
                if !self.consume_close_dialog_notification(reply) {
                    return;
                }
                if self.may_exit() {
                    el.exit();
                }
                Damage { full: true, status: true, ..Default::default() }
            }

            UserEvent::FileDialog(event) => {
                if !self.consume_file_dialog_notification(event) {
                    return;
                }
                if self.may_exit() {
                    el.exit();
                }
                Damage { full: true, status: true, ..Default::default() }
            }
            UserEvent::HighlightsReady => self.language_highlights_ready(),
            UserEvent::WrapReady => {
                self.wrap_ready();
                self.wrap_run_waiting(Some(el));
                self.wrap_update_highlights();
                Damage::default()
            }
            UserEvent::PaletteRoot(root) => {
                if let Ok(root) = &root {
                    self.set_search_root(root.clone());
                }
                match root.and_then(|root| {
                    let proxy = self.proxy.clone();
                    let wake: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
                        let _ = proxy.send_event(UserEvent::PaletteReady);
                    });
                    if let Some(palette) = &mut self.palette {
                        palette.set_root(root, wake).map(|_| None)
                    } else {
                        kwil_view_model::palette_session::PaletteSession::new(root, wake).map(Some)
                    }
                    .map_err(|error| error.to_string())
                }) {
                    Ok(Some(palette)) => self.palette = Some(palette),
                    Ok(None) => {}
                    Err(error) => {
                        self.view.set_notice(format!("Command palette unavailable: {error}"));
                    }
                }
                Damage { status: true, ..Default::default() }
            }
            UserEvent::ThemeReady => {
                self.theme_hits.clear();
                self.themes.worker_ready();
                if !self.themes.status.is_empty() {
                    self.view.set_notice(self.themes.status.clone());
                }
                self.theme_redraw();
                return;
            }
            UserEvent::PaletteReady => {
                let mut notice = false;
                if let Some(palette) = &mut self.palette {
                    let mut changed = palette.worker_ready();
                    if let Some(report) = palette.take_discovery_report() {
                        // An empty list says "No matches" from now on.
                        changed |= palette.model().is_open();
                        if report.errors > 0 || report.end != kwil_core_workspace::catalogue::WalkEnd::Complete {
                            notice = true;
                            self.view.set_notice(format!(
                                "File catalogue: {} files, {} skipped; {:?}",
                                report.files, report.errors, report.end
                            ));
                        }
                    }
                    if changed {
                        self.palette_redraw();
                    }
                }
                Damage { status: notice, ..Default::default() }
            }
            UserEvent::LogReady => {
                self.logs_ready();
                return;
            }
            UserEvent::DocumentReady => {
                self.document_ready();
                // A cloaked/occluded native window may defer redraw requests.
                // Service this real completion's retained damage now; render
                // returns without presenting when there is nothing to paint.
                if !self.render() && self.force_exit() {
                    el.exit();
                    return;
                }
                if self.may_exit() {
                    el.exit();
                }
                return;
            }
            UserEvent::OpenExternal => self.external_open_event(),
            UserEvent::Notice(msg) if msg.is_empty() && self.view.compare.open => Damage::default(),
            UserEvent::Notice(msg) => self.view.set_notice(msg),
            UserEvent::GlyphReady(tile, generation) => {
                let Some(font) = self.font.as_mut().filter(|f| f.generation == generation) else {
                    return;
                };
                self.palette_dirty |= self.palette.as_ref().is_some_and(|palette| palette.model().is_open());
                self.palette_dirty |= self.settings_panel.as_ref().is_some_and(|panel| panel.is_open());
                // Chrome text uses the UI face; the editor face only draws body
                // rows, so a finished tile damages the rows that waited for it.
                glyph_damage(font, tile, self.view.rows())
            }
            UserEvent::SessionChanged(detected) => {
                #[cfg(feature = "gpu")]
                let previous = self.policy.remote();
                self.policy.session_changed(detected);
                #[cfg(feature = "gpu")]
                if previous != self.policy.remote()
                    && let Some(gpu) = self.gpu.as_mut()
                {
                    gpu.invalidate();
                }
                self.apply_native_theme();
                (self.on_event)(GuiEvent::RenderPolicyChanged(self.policy.clone()));
                self.start_gpu();
                if self.sync_presenter() {
                    self.apply(Damage { full: true, ..Default::default() });
                }
                #[cfg(feature = "frame-harness")]
                println!(
                    "kwil-frame session_detected={detected} remote={} blink={}",
                    self.policy.remote(),
                    self.policy.cursor_blink_allowed()
                );
                return;
            }
            UserEvent::WelcomeReady => {
                let was_visible = self.welcome.visible();
                if let Some(worker) = &self.welcome_worker {
                    while let Ok(report) = worker.take_report() {
                        match report {
                            welcome::Report::Ready { show, problem } => {
                                self.welcome.ready(show);
                                self.welcome_view.problem = problem;
                            }
                            welcome::Report::Completed(completion) => {
                                if let Err(error) = completion.result {
                                    self.view.set_notice(format!("Setup could not be remembered: {error}"));
                                }
                                if let Some(path) = completion.retained_temporary {
                                    self.view.set_notice(format!(
                                        "Couldn't remove setup file {}",
                                        path.file_name().unwrap_or_default().to_string_lossy()
                                    ));
                                }
                            }
                        }
                    }
                }
                if !was_visible && self.welcome.visible() {
                    self.ime_destination = Some(ime::Destination::Cancelled);
                    self.composing = false;
                    self.drag = None;
                    self.selecting = false;
                }
                Damage { full: true, status: true, ..Default::default() }
            }
            UserEvent::RegistrationReady => {
                self.welcome_view.hits = Default::default();
                self.settings_epoch = self.settings_epoch.wrapping_add(1);
                if let Some(page) = &mut self.file_types {
                    page.service.worker_ready();
                }
                self.welcome_registration_changed();
                Damage { full: true, status: true, ..Default::default() }
            }
            UserEvent::RegistrationStarted(result) => self.adopt_registration_notification(result),
            UserEvent::CommandLine(request, result) => self.command_line_done(request, result),
            UserEvent::SettingsPath(path) => {
                self.registration_path = path.as_ref().ok().cloned();
                if self.welcome_worker.is_none() {
                    let resolved = path.clone();
                    let hidden = self.opts.hidden;
                    let proxy = self.proxy.clone();
                    match welcome::Worker::start(
                        cfg!(debug_assertions),
                        move || {
                            let settings = resolved.map_err(std::io::Error::other)?;
                            let isolated = std::env::var_os("KWIL_WORKSPACE_ROOT");
                            if hidden && isolated.is_none() {
                                return Err(std::io::Error::other("Hidden setup requires an isolated workspace"));
                            }
                            welcome::marker_path(if hidden { isolated.as_deref() } else { None }, &settings)
                        },
                        move || {
                            let _ = proxy.send_event(UserEvent::WelcomeReady);
                        },
                    ) {
                        Ok(worker) => self.welcome_worker = Some(worker),
                        Err(error) => {
                            self.welcome.ready(true);
                            self.welcome_view.problem = Some(error.to_string());
                        }
                    }
                }
                let proxy = self.proxy.clone();
                match path.and_then(|path| {
                    kwil_view_model::settings_session::SettingsSession::start(
                        path,
                        std::sync::Arc::new(move || {
                            let _ = proxy.send_event(UserEvent::SettingsPanelReady);
                        }),
                    )
                    .map_err(|error| error.to_string())
                }) {
                    Ok(panel) => self.settings_panel = Some(panel),
                    Err(error) => {
                        let _ = self.proxy.send_event(UserEvent::SettingsReady(Box::default(), Default::default()));
                        let damage = self.view.set_notice(format!("Settings: {error}"));
                        self.apply(damage);
                    }
                }
                return;
            }
            UserEvent::SettingsPanelReady => {
                let mut open_path = None;
                let mut theme_error = false;
                // Drains the worker; an adopted external reload fences painted clicks.
                self.settings_worker_ready();
                if let Some(panel) = &mut self.settings_panel {
                    theme_error = self.themes.settings_progress(panel);
                    if let Some(applied) = panel.take_applied() {
                        let _ = self.proxy.send_event(UserEvent::SettingsReady(
                            Box::new(applied.settings),
                            applied.language_mappings,
                        ));
                    } else if !self.settings_loaded && panel.menu().is_none() && panel.last_error().is_some() {
                        let _ = self.proxy.send_event(UserEvent::SettingsReady(Box::default(), Default::default()));
                    }
                    if self.settings_file_pending && panel.source_exists() && !panel.is_saving() && !panel.is_dirty() {
                        open_path = Some(panel.path().to_path_buf());
                        panel.close();
                        self.settings_file_pending = false;
                    } else if panel.last_error().is_some() {
                        self.settings_file_pending = false;
                    }
                }
                if let Some(path) = open_path {
                    if let Err(error) = self.view.open_path(path) {
                        self.view.set_notice(format!("Couldn't open settings: {error}"));
                    }
                    self.sync_file_ui();
                    self.apply(Damage { full: true, status: true, ..Default::default() });
                }
                if self.settings_open() {
                    self.palette_redraw();
                }
                self.setting_toggle_saved();
                if theme_error {
                    self.view.set_notice(self.themes.status.clone());
                    self.theme_redraw();
                }
                return;
            }
            UserEvent::DiagnosticsReady(platform) => {
                self.about.platform = Some(platform);
                if let Some(d) = &self.desktop_window {
                    d.gfx.window.request_redraw();
                }
                return;
            }
            UserEvent::MarkdownReady(completion) => {
                self.markdown_ready(*completion);
                return;
            }
            UserEvent::SettingsReady(settings, language_mappings) => {
                self.settings_loaded = true;
                self.apply_language_mappings(language_mappings);
                let font_changed = settings.font != self.settings.font;
                let tabs_changed = settings.editor.tab_size != self.settings.editor.tab_size;
                let layout_changed =
                    settings.tabs.layout != self.settings.tabs.layout || settings.folder != self.settings.folder;
                let keymap_changed =
                    settings.keymap != self.settings.keymap || settings.bindings != self.settings.bindings;
                self.settings = *settings;
                self.logs.configure(&self.settings.log);
                if let Some(host) = self.highlighting.as_mut() {
                    host.configure(&self.settings.syntax);
                }
                self.themes.settings_ready(&self.settings.theme);
                self.theme_hits.clear();
                if !self.themes.is_started()
                    && let Some(panel) = &self.settings_panel
                {
                    let proxy = self.proxy.clone();
                    if let Err(error) = self.themes.start(panel.path(), move || {
                        let _ = proxy.send_event(UserEvent::ThemeReady);
                    }) {
                        self.view.set_notice(format!("Themes: {error}"));
                    }
                }
                self.search_settings_ready();
                self.folder_sync();
                self.view.set_editor_settings(&self.settings);
                self.view.set_session_restore(self.settings.files.restore_session);
                if layout_changed {
                    self.drag = None;
                    self.selecting = false;
                    self.chrome_dirty = true;
                    let rows = self.content_rows();
                    let damage = self.view.set_rows(rows);
                    self.apply(damage);
                    self.keep_caret_visible();
                }
                if keymap_changed || self.keys.is_none() {
                    self.keys =
                        kwil_core_commands::keymap::KeymapEngine::new(self.settings.keymap, &self.settings.bindings)
                            .ok();
                }
                if keymap_changed {
                    self.menu_settings_changed();
                }
                self.policy = RenderPolicy::new(self.settings.render.clone(), self.policy.detected());
                self.apply_native_theme();
                (self.on_event)(GuiEvent::RenderPolicyChanged(self.policy.clone()));
                if font_changed || self.font.as_ref().is_some_and(|f| (f.px - self.font_physical_px()).abs() > 0.01) {
                    self.reload_font();
                } else {
                    self.activate_unicode(tabs_changed);
                }
                self.start_gpu();
                if self.sync_presenter() {
                    self.apply(Damage { full: true, ..Default::default() });
                }
                return;
            }
            UserEvent::FontReady(Some(mut font)) => {
                self.wrap_font_changed();
                self.font_loading = false;
                if self.font_reload_pending {
                    self.font_reload_pending = false;
                    self.reload_font();
                    return;
                }
                font.apply_preferences(&self.settings.font);
                font.tab_size = self.settings.editor.tab_size as usize;
                let proxy = self.proxy.clone();
                font.enable_unicode(self.settings.font.family.clone(), move |tile, generation| {
                    let _ = proxy.send_event(UserEvent::GlyphReady(tile, generation));
                });
                self.font = Some(*font);
                self.chrome_dirty = true;
                let rows = self.content_rows();
                let damage = self.view.set_rows(rows);
                self.keep_caret_visible();
                damage
            }
            UserEvent::FontReady(None) => {
                self.font_loading = false;
                if self.font_reload_pending {
                    self.font_reload_pending = false;
                    self.reload_font();
                    return;
                }
                // Keep the already usable ASCII font, including its own primary
                // family, and enable deferred Unicode even if the requested font
                // never loaded. Repaint Unicode/tab rows using that surviving font.
                self.activate_unicode(true);
                self.view.set_notice("Configured font is unavailable".into())
            }
            UserEvent::UiFontReady(font) => {
                self.wrap_font_changed();
                // One job at a time; a scale change during it gets one rerun
                // with the latest scale. A failed load keeps the current face.
                if self.ui_font_jobs.finished() {
                    self.spawn_ui_font();
                }
                match font.filter(|font| (font.px - self.ui.text_px()).abs() < 0.01) {
                    Some(font) => self.ui_font = Some(*font),
                    None => return,
                }
                self.chrome_font_changed();
                Damage { status: true, ..Default::default() }
            }
            UserEvent::UiFallbackReady(id, face) => {
                self.wrap_font_changed();
                // Bind only to the face that asked; a newer face that missed
                // glyphs meanwhile gets exactly one retry, still one read at a time.
                let (bind, retry) = self.ui_fallback.finished(id, self.ui_font.as_ref().map(font::UiFont::id));
                if let Some(retry) = retry {
                    spawn_ui_fallback(
                        &self.proxy,
                        retry,
                        self.ui_font.as_ref().is_some_and(font::UiFont::needs_symbols),
                    );
                }
                let Some(font) = self.ui_font.as_mut().filter(|_| bind) else {
                    return;
                };
                font.install_fallback(face);
                if let Some(dialog) = &mut self.desktop_window {
                    if let Some(dialog_font) = &mut dialog.font {
                        dialog_font.copy_fallback_from(font);
                    }
                    dialog.gfx.window.request_redraw();
                }
                self.chrome_font_changed();
                Damage { status: true, ..Default::default() }
            }
            UserEvent::DroppedFile(path) => {
                if self.file_modal() {
                    return;
                }
                if self.welcome.visible() {
                    let damage = self.view.set_notice("Finish or skip setup before opening a dropped file".into());
                    self.apply(damage);
                    return;
                }
                (self.on_event)(GuiEvent::DroppedFile(path.clone()));
                if let Err(error) = self.view.open_path(path) {
                    self.view.set_notice(format!("Open failed: {error}"));
                }
                self.sync_file_ui();
                Damage { full: true, status: true, ..Default::default() }
            }
            #[cfg(feature = "gpu")]
            UserEvent::GpuReady(result, ms) => {
                self.adopt_gpu_notification(result, ms);
                return;
            }
            #[cfg(feature = "gpu")]
            UserEvent::GpuAvailable(result) => {
                #[cfg(windows)]
                {
                    let failed = result.is_err();
                    if let Some(gpu) = &mut self.gpu {
                        gpu.available(result);
                    }
                    if failed {
                        self.apply(Damage { full: true, ..Default::default() });
                    } else if self.paint_pending() {
                        // Credit makes retained damage drawable; it is not damage
                        // itself and must never manufacture a full or idle frame.
                        self.request_frame();
                    }
                }
                #[cfg(not(windows))]
                {
                    if let Err(error) = result {
                        eprintln!("kwil GPU worker failed; using CPU: {error}");
                        self.gpu = None;
                        self.pending.full = true;
                    }
                    // Successful asynchronous completion alone never produces an idle frame.
                    if self.pending != Damage::default() {
                        self.apply(Damage { full: true, ..Default::default() });
                    }
                }
                return;
            }
            #[cfg(feature = "frame-harness")]
            UserEvent::Harness(step) => {
                harness::step(self, el, step);
                return;
            }
        };
        self.apply(d);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        if !self.desktop_dispatch {
            if let Some(dialog) = self.desktop_window.as_mut().filter(|d| d.gfx.window.id() == _id) {
                dialog.accessibility.process(&dialog.gfx.window, &ev);
            } else if let (Some(host), Some(gfx)) = (&mut self.accessibility, &self.gfx)
                && gfx.window.id() == _id
            {
                host.process(&gfx.window, &ev);
            }
        }
        if matches!(
            ev,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::Ime(_)
                | WindowEvent::Focused(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::ThemeChanged(_)
                | WindowEvent::DroppedFile(_)
        ) {
            self.accessibility_dirty = true;
        }
        if !self.startup_fonts.finished {
            match ev {
                WindowEvent::ModifiersChanged(modifiers) => self.mods = modifiers.state(),
                WindowEvent::CloseRequested | WindowEvent::Destroyed => el.exit(),
                _ => {}
            }
            return;
        }
        if self.tab_drag.is_some() && self.tab_drag_event(&ev) {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.title_event(_id, &ev) {
            return;
        }
        if self.document_input_blocked() && desktop_window::owns_input(&ev) {
            if let WindowEvent::KeyboardInput { event, .. } = &ev
                && event.state == ElementState::Pressed
            {
                self.wrap_shutdown_key(&HostKey {
                    logical_key: event.logical_key.clone(),
                    text: event.text.as_deref(),
                    repeat: event.repeat,
                });
            }
            return;
        }
        if self.binary_window_input(&ev) {
            return;
        }
        // Native file/close dialogs and teardown own input ahead of every GUI
        // overlay, including the separate settings window. Worker receipts still drain.
        if self.file_modal() && desktop_window::owns_input(&ev) {
            if let WindowEvent::KeyboardInput { event, .. } = &ev
                && event.state == ElementState::Pressed
                && self.wrap_shutdown_key(&HostKey {
                    logical_key: event.logical_key.clone(),
                    text: event.text.as_deref(),
                    repeat: event.repeat,
                })
            {
                return;
            }
            if !self.file_dialogs.exiting()
                && self.close_dialog.is_none()
                && matches!(&ev,WindowEvent::KeyboardInput{event,..} if event.state==ElementState::Pressed && matches!(event.logical_key,Key::Named(NamedKey::Escape)))
            {
                self.view.cancel_file_prompt();
                self.sync_file_ui();
                self.apply(Damage { status: true, ..Default::default() });
            }
            return;
        }

        if !self.desktop_dispatch {
            if self.desktop_window.as_ref().is_some_and(|dialog| dialog.gfx.window.id() == _id) {
                self.desktop_window_event(el, _id, ev);
                return;
            }
            if self.desktop_window.is_some() && desktop_window::owns_input(&ev) {
                return;
            }
            if self.gfx.as_ref().is_some_and(|gfx| gfx.window.id() != _id) {
                return;
            }
        }
        if matches!(&ev,WindowEvent::KeyboardInput{event,..} if event.state==ElementState::Pressed)
            || matches!(&ev, WindowEvent::MouseInput { state: ElementState::Pressed, .. })
        {
            self.window_touched = true;
        }
        if self.welcome_input(&ev) {
            return;
        }
        // The comparison lies in the text area, below every other surface.
        let compared = matches!(self.surface_at(self.pointer), Layer::Page | Layer::Logs);
        if matches!(ev, WindowEvent::Ime(_)) && self.view.compare.open && compared && !self.search_focused() {
            return;
        }
        if self.view.compare.open && compared {
            match &ev {
                WindowEvent::MouseWheel { delta, .. } => {
                    let (line_y, pixel_y) = match delta {
                        MouseScrollDelta::LineDelta(_, y) => (Some(f64::from(*y)), None),
                        MouseScrollDelta::PixelDelta(p) => (None, Some(p.y)),
                    };
                    let steps = self.overlay_wheel.take_vertical(
                        [101, self.view.active_id().0, self.ch() as u64, 0, 0],
                        line_y,
                        pixel_y,
                        self.ch().max(1) as f64,
                        3.0,
                    );
                    if steps != 0 {
                        self.view
                            .compare
                            .action(kwil_view_model::compare_session::Action::Scroll(steps.clamp(-12, 12)));
                    }
                    return;
                }
                WindowEvent::MouseInput { state, button, .. }
                    if self.compare_bar().is_some_and(|bar| bar.contains(self.pointer)) =>
                {
                    if *state == ElementState::Pressed
                        && *button == MouseButton::Left
                        && let Some(toggle) = self.compare_toggle_at(self.pointer)
                    {
                        self.dispatch_compare(toggle.command());
                    }
                    return;
                }
                WindowEvent::MouseInput { state, button, .. }
                    if self.body_area().contains(self.pointer.0, self.pointer.1) =>
                {
                    if *state == ElementState::Pressed && *button == MouseButton::Left {
                        self.search_unfocus();
                        self.folder_focus(false);
                        self.compare_click();
                    }
                    return;
                }
                _ => {}
            }
        }
        match ev {
            WindowEvent::CloseRequested => self.request_close(Some(el), false),
            WindowEvent::Moved(_) => {
                self.remember_placement();
            }
            WindowEvent::Resized(sz) => {
                #[cfg(target_os = "macos")]
                self.sync_caption();
                self.theme_hits.clear();
                self.remember_placement();
                self.close_context();
                // The first Resized repeats the creation size.
                let latest = (sz.width as usize, sz.height as usize);
                if latest == self.pending_resize.unwrap_or(self.size) {
                    return;
                }
                self.close_language();
                self.status_hits.clear();
                self.compare_header.hits = Default::default();
                self.drag = None;
                self.selecting = false;
                self.pending_resize = Some(latest);
                if self.resize_ready_at.is_none() {
                    self.resize_ready_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(8));
                    // Native timers also run inside Windows' drag-size modal
                    // loop, where the outer winit WaitUntil cannot wake us.
                    #[cfg(windows)]
                    if let Some(native) = self.gfx.as_ref().and_then(|gfx| gfx.native.as_ref()) {
                        native.arm_resize_wake();
                    }
                }
                self.wrap_geometry_pending();
                self.pending.full = true;
                if let Some(gfx) = &self.gfx {
                    self.redraw_requested = true;
                    gfx.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                // Distinguish our already-serviced startup request from an OS
                // expose event (X11 needs the retained pixels restored).
                if !std::mem::take(&mut self.redraw_requested) && self.pending == Damage::default() {
                    self.pending.full = true;
                }
                if !self.render() && self.force_exit() {
                    el.exit();
                }
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = (position.x.max(0.0) as usize, position.y.max(0.0) as usize);
                if self.search_dock_drag() || self.folder_drag() {
                    self.update_pointer_cursor();
                    return;
                }
                if self.language_owns_input() {
                    self.language_track();
                    self.update_pointer_cursor();
                    return;
                }
                self.toolbar_track();
                self.context_track();
                self.logs_track();
                if self.menu.state.is_open() {
                    self.menu_track();
                }
                self.folder_track();
                self.search_hover();
                if self.settings_open() {
                    self.settings_track();
                } else if self.palette_open() {
                    self.palette_track();
                } else if self.save_path.is_some() {
                    self.prompt_track();
                }
                if self.drag.is_none() && !self.selecting && !self.settings_open() && !self.palette_open() {
                    self.update_hover();
                }
                if self.surface_at(self.pointer) == Layer::Page {
                    let next_compare_hover = (self.view.compare.open
                        && self.body_area().contains(self.pointer.0, self.pointer.1))
                    .then(|| self.pointer.1.saturating_sub(self.body_area().y) / self.ch().max(1));
                    if next_compare_hover != self.compare_hover_row {
                        let mut rows = Vec::new();
                        if let Some(old) = self.compare_hover_row {
                            rows.push(old);
                        }
                        if let Some(new) = next_compare_hover {
                            rows.push(new);
                        }
                        self.compare_hover_row = next_compare_hover;
                        self.apply(Damage { rows, ..Default::default() });
                    }
                }
                if let Some(drag) = self.drag {
                    let body = self.body_area();
                    let pixel = if drag.vertical {
                        self.pointer.1.saturating_sub(body.y)
                    } else {
                        self.pointer.0.saturating_sub(body.x)
                    };
                    self.scroll_bar(drag.vertical, drag.position(pixel));
                } else if self.selecting {
                    self.text_drag_to();
                }
                if self.drag.is_some() {
                    self.view.checkpoint_session();
                }
                self.update_pointer_cursor();
            }
            WindowEvent::MouseInput { state, button, .. } => self.mouse_button(Some(el), state, button),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                // Chrome follows the monitor; the editor font keeps its zoom.
                self.monitor_scale_changed(scale_factor);
            }
            WindowEvent::ThemeChanged(_) => self.apply_native_theme(),
            WindowEvent::DroppedFile(path) => {
                if self.file_modal() {
                    return;
                }
                self.user_event(el, UserEvent::DroppedFile(path));
            }
            WindowEvent::Focused(true) => {
                // Files may have changed while another program was in front.
                self.folder.list.refresh();
                self.user_event(el, UserEvent::SessionChanged(remote::detect()));
            }
            WindowEvent::Occluded(false) => self.apply(Damage { full: true, ..Default::default() }),
            WindowEvent::KeyboardInput { event, .. } => {
                if !self.language_owns_input() && self.save_path.is_none() && self.menu_alt(&event) {
                    return;
                }
                self.key(el, &event);
                self.view.checkpoint_session();
                if self.may_exit() {
                    el.exit();
                }
            }
            WindowEvent::Ime(_) if self.language_owns_input() => {
                self.hex_cancel_input();
                self.ime_destination = Some(ime::Destination::Cancelled);
                self.search_ime = None;
                self.logs_ime = None;
                self.composing = false;
            }
            WindowEvent::Ime(_) if self.file_modal() || self.context.is_open() => {}
            WindowEvent::Ime(Ime::Preedit(text, _)) if self.view.hex_active() && !self.hex_body_blocked() => {
                self.hex_preedit(&text);
            }
            WindowEvent::Ime(Ime::Commit(text))
                if self.hex_ime_pending() || (self.view.hex_active() && !self.hex_body_blocked()) =>
            {
                self.hex_commit(&text);
                self.view.checkpoint_session();
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                if ime::starts_composition(self.composing, &text) {
                    self.search_ime = self.capture_search_composition();
                    self.logs_ime = self.capture_logs_composition();
                }
                self.ime_preedit(&text);
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.composed(text);
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.hex_cancel_input();
                self.search_ime = None;
                self.logs_ime = None;
                self.cancel_logs_composition();
                self.close_context();
                self.composing = false;
                self.ime_destination = Some(ime::Destination::Cancelled);
            }
            WindowEvent::Ime(Ime::Enabled) => {
                self.hex_cancel_input();
                self.search_ime = None;
                self.logs_ime = None;
                self.cancel_logs_composition();
                self.close_context();
                ime::reset(&mut self.composing, &mut self.ime_destination);
            }
            WindowEvent::Focused(false) => {
                self.hex_cancel_input();
                self.close_language();
                self.search_ime = None;
                self.logs_ime = None;
                self.cancel_logs_composition();
                self.close_context();
                self.drag = None;
                self.search_dock_release();
                self.folder_release();
                self.selecting = false;
                self.click_count.clear();
                self.composing = false;
                self.ime_destination = Some(ime::Destination::Cancelled);
                if let Some(keys) = &mut self.keys {
                    keys.cancel_pending();
                }
                // Native menus close when the window loses focus.
                self.menu.alt_tap = false;
                if self.menu.state.is_open() {
                    self.menu_set(menu::State::Closed, false);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.hover != chrome::Hover::None || self.compare_hover_row.is_some() {
                    let mut rows = Vec::new();
                    if let Some(old) = self.compare_hover_row.take() {
                        rows.push(old);
                    }
                    self.hover = chrome::Hover::None;
                    self.chrome_dirty = true;
                    self.apply(Damage { rows, status: true, ..Default::default() });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.language_owns_input() {
                    self.wheel.clear();
                    self.language_wheel(delta);
                    return;
                }
                let (line_y, pixel_y) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => (Some(f64::from(y)), None),
                    MouseScrollDelta::PixelDelta(point) => (None, Some(point.y)),
                };
                let surface = self.surface_at(self.pointer);
                if let Some(kind) = surfaces::wheel_kind(surface) {
                    self.wheel.clear();
                    self.menu.alt_tap = false;
                    let steps = self.overlay_wheel.take_vertical(
                        [200, kind, self.ch() as u64, self.ui.row as u64, 0],
                        line_y,
                        pixel_y,
                        self.ui.row.max(1) as f64,
                        if surface == Layer::Palette { 1.0 } else { 3.0 },
                    );
                    match surface {
                        Layer::Prompt if steps != 0 => {
                            self.prompt_wheel(steps < 0);
                        }
                        Layer::Context => {
                            let _ = self.context_wheel(steps);
                        }
                        Layer::Menu => {
                            let _ = self.menu_wheel(steps);
                        }
                        Layer::Logs => {
                            let _ = self.logs_wheel_delta(delta);
                        }
                        // Scrolls the list; selection, drafts and reviews stay put.
                        Layer::Settings if steps != 0 => self.settings_wheel(steps < 0),
                        Layer::Search => self.search_wheel(steps),
                        Layer::Folder => self.folder_wheel(steps),
                        Layer::Palette => {
                            for _ in 0..steps.unsigned_abs().min(8) {
                                self.palette_input(if steps < 0 {
                                    kwil_view_model::palette_session::PaletteInput::Previous
                                } else {
                                    kwil_view_model::palette_session::PaletteInput::Next
                                });
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                self.menu.alt_tap = false;

                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-f64::from(x) * 3.0, -f64::from(y) * 3.0),
                    MouseScrollDelta::PixelDelta(p) => (
                        -p.x / self.font.as_ref().map_or(1, |font| font.cw).max(1) as f64,
                        -p.y / self.ch().max(1) as f64,
                    ),
                };
                let context = [
                    self.view.active_id().0,
                    self.view.input_epoch(),
                    self.ch() as u64,
                    self.font.as_ref().map_or(1, |font| font.cw) as u64,
                    u64::from(self.mods.shift_key()),
                ];
                let (horizontal, vertical) = self.wheel.take(context, x, y);
                if horizontal == 0 && vertical == 0 {
                    return;
                }
                if self.markdown_wheel(vertical) {
                    return;
                }
                if self.view.hex_active() {
                    if horizontal != 0 || self.mods.shift_key() {
                        let delta = if horizontal != 0 { horizontal } else { vertical };
                        self.hex_scroll_bar(false, self.hex.horizontal.saturating_add_signed(delta));
                    } else {
                        self.hex_wheel(vertical);
                    }
                    self.view.checkpoint_session();
                    return;
                }
                self.wrap_sync_live();
                if horizontal == 0 && !self.mods.shift_key() && self.policy.smooth_scrolling_allowed() {
                    self.smooth_scroll.push(
                        (self.view.active_id().0, self.view.input_epoch()),
                        vertical,
                        std::time::Instant::now(),
                    );
                    return;
                }
                if self.wrap_wheel(vertical, horizontal) {
                    return;
                }
                if horizontal != 0 || self.mods.shift_key() {
                    let delta = if horizontal != 0 { horizontal } else { vertical };
                    let maximum = self.bars().1.maximum;
                    self.scroll_bar(false, self.horizontal.saturating_add_signed(delta).min(maximum));
                } else {
                    let d = self.view.scroll(vertical);
                    self.apply(d);
                }
                self.view.checkpoint_session();
            }
            _ => {}
        }
    }
}

fn queue_damage(p: &mut Damage, d: Damage, rows: usize, font: Option<&mut Font>) {
    // Waiters must move when the scroll is queued, before a GlyphReady event
    // can consume them. Moving them only at paint loses that interleaving.
    if let Some(font) = font {
        if d.full {
            font.invalidate_rows();
        } else if d.scroll != 0 {
            font.scroll_rows(d.scroll, rows);
        }
    }
    p.full |= d.full;
    p.status |= d.status;
    if !p.full {
        if d.scroll != 0 {
            p.rows = p
                .rows
                .iter()
                .map(|&r| r as i64 - d.scroll)
                .filter(|r| (0..rows as i64).contains(r))
                .map(|r| r as usize)
                .collect();
        }
        p.scroll += d.scroll;
        p.rows.extend(d.rows);
        if p.scroll.unsigned_abs() as usize >= rows {
            p.full = true;
        }
    }
}
fn glyph_damage(font: &mut Font, tile: shaping::Tile, rows: usize) -> Damage {
    let ys = font.accept(tile);
    let ch = font.ch;
    Damage {
        status: ys.iter().any(|y| *y / ch >= rows),
        rows: ys.into_iter().map(|y| y / ch).filter(|r| *r < rows).collect(),
        ..Default::default()
    }
}

impl App {
    /// What each point of the title row on screen belongs to: controls, cards
    /// drawn over the row, or free space.
    fn title_map(&self) -> Option<titlebar::Map> {
        let cards = [self.palette_area, self.menu_area, self.context_area, self.search_area, self.language_picker.area];
        let tools = self.menu.toolbar.iter().map(|tool| tool.rect).chain(cards.into_iter().flatten());
        let tools: Vec<Rect> = tools.collect();
        self.chrome_frame.as_ref().map(|frame| frame.title_map(&self.menu.titles, &tools))
    }
    /// Applies what the system leaves to the title row; an unchanged value
    /// costs no frame.
    #[cfg(any(target_os = "macos", test))]
    fn set_caption(&mut self, caption: chrome::Caption) {
        if self.ui.caption != caption {
            self.ui.caption = caption;
            self.chrome_dirty = true;
            if let Some(gfx) = &self.gfx {
                self.redraw_requested = true;
                gfx.window.request_redraw();
            }
        }
    }
    /// Pointer and window events while a tab is pressed; true when the event
    /// belonged to the drag. A press that never moved stays an ordinary click.
    fn tab_drag_event(&mut self, ev: &WindowEvent) -> bool {
        match ev {
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = (position.x.max(0.0) as usize, position.y.max(0.0) as usize);
                let Some(mut drag) = self.tab_drag else { return false };
                let frame = self.tab_frame();
                if drag.follow(self.pointer, &frame, self.ui.xs) {
                    self.tab_drag = Some(drag);
                    self.hover = chrome::Hover::None;
                    self.chrome_dirty = true;
                    self.request_frame();
                }
                self.update_pointer_cursor();
                drag.drop.is_some()
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                let Some(tabs::Drag { document, drop: Some(drop), .. }) = self.tab_drag.take() else { return false };
                let (title, ch, kind) = (self.title_state(), self.ch(), self.settings.tabs.layout);
                let layout = self.layout();
                let (ui, font) = (&self.ui, &mut self.ui_font);
                let shown = |view: &Workspace| {
                    tabs::frame(view, layout, ui, ch, kind, font.as_mut(), chrome::Hover::None, title).geometry
                };
                if let Err(error) = tabs::drop_tab(&mut self.view, document, drop, shown) {
                    self.view.set_notice(error.to_string());
                }
                self.accessibility_dirty = true;
                self.chrome_dirty = true;
                self.update_hover();
                self.update_pointer_cursor();
                self.request_frame();
                true
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => self.cancel_tab_drag(),
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                self.cancel_tab_drag()
            }
            WindowEvent::Focused(false) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.cancel_tab_drag();
                false
            }
            _ => false,
        }
    }
    /// Leaves every tab where it was; true when a drag was under way.
    fn cancel_tab_drag(&mut self) -> bool {
        let dragging = self.tab_drag.take().is_some_and(|drag| drag.drop.is_some());
        if dragging {
            self.chrome_dirty = true;
            self.update_pointer_cursor();
            self.request_frame();
        }
        dragging
    }
    #[cfg(target_os = "macos")]
    fn sync_caption(&mut self) {
        if let Some(gfx) = &self.gfx {
            let fullscreen = gfx.window.fullscreen().is_some();
            self.set_caption(platform::caption(&self.ui, fullscreen));
        }
    }
    /// The title row moves the window whatever else is open, like a native
    /// title bar. Windows gets the same from hit codes, so this is for macOS.
    #[cfg(target_os = "macos")]
    fn title_event(&mut self, id: WindowId, ev: &WindowEvent) -> bool {
        if self.desktop_dispatch || self.gfx.as_ref().is_none_or(|gfx| gfx.window.id() != id) {
            return false;
        }
        match ev {
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = (position.x.max(0.0) as usize, position.y.max(0.0) as usize);
                false
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                self.title_pressed()
            }
            _ => false,
        }
    }
    /// Free space in the title row moves the window; a double click zooms it.
    #[cfg(target_os = "macos")]
    fn title_pressed(&mut self) -> bool {
        if !self.title_map().is_some_and(|map| map.free(self.pointer)) {
            return false;
        }
        self.close_context();
        self.menu_set(menu::State::Closed, false);
        const DOUBLE_CLICK: u8 = 2;
        let clicks = self.click_count.register(std::time::Instant::now(), self.pointer, self.ui.xs);
        if let Some(gfx) = &self.gfx {
            if clicks == DOUBLE_CLICK {
                gfx.window.set_maximized(!gfx.window.is_maximized());
            } else {
                let _ = gfx.window.drag_window();
            }
        }
        true
    }
    fn resize_surface(&mut self) {
        let (w, h) = self.size;
        if let (Some(g), Some(w), Some(h)) = (&mut self.gfx, NonZeroU32::new(w as u32), NonZeroU32::new(h as u32)) {
            let _ = g.surface.resize(w, h);
            g.pixels.resize(self.size.0 * self.size.1, bg());
            g.cpu_target_synced = false;
        }
    }
    #[cfg(feature = "gpu")]
    fn adopt_gpu_notification(&mut self, mut result: notification::Delivery<Result<Box<gpu::Gpu>, String>>, ms: f64) {
        if !result.matches(&self.proxy, notification::SlotKind::Gpu) {
            self.proxy.fail(notification::Reason::Identity);
            return;
        }
        if std::env::var_os("KWIL_TRACE_STARTUP").is_some() {
            eprintln!("kwil-gpu device_init_ms={ms:.3} native_dx12_damage_present={}", cfg!(windows));
        }
        match result.value_mut() {
            Ok(gpu) => {
                #[cfg(not(windows))]
                if let Some(gfx) = &self.gfx
                    && let gpu::Presented::Failed(error) = gpu.attach_window(gfx.window.clone())
                {
                    eprintln!("kwil GPU surface unavailable: {error}");
                    self.apply(Damage { full: true, ..Default::default() });
                    return;
                }
                #[cfg(windows)]
                let _ = gpu;
                if let Err(reason) = result.adopt_into(&mut self.gpu, |result| {
                    let Ok(gpu) = result else { unreachable!() };
                    *gpu
                }) {
                    self.proxy.fail(reason);
                }
            }
            Err(_) => {
                if let Err(reason) = result.consume_error(|result| {
                    let Err(error) = result else { unreachable!() };
                    eprintln!("kwil-gpu unavailable: {error}");
                }) {
                    self.proxy.fail(reason);
                }
            }
        }
        self.apply(Damage { full: true, ..Default::default() });
    }
    fn reload_font(&mut self) {
        if self.font_loading {
            self.font_reload_pending = true;
            return;
        }
        self.font_loading = true;
        let px = self.font_physical_px();
        let proxy = self.proxy.clone();
        let family = self.settings.font.family.clone();
        std::thread::spawn(move || {
            let _ = proxy.send_event(UserEvent::FontReady(Font::load_named(px, &family).map(Box::new)));
        });
    }
    /// Chrome face for a new monitor scale, coalesced like `reload_font`.
    fn reload_ui_font(&mut self) {
        if self.ui_font_jobs.request() {
            self.spawn_ui_font();
        }
    }
    fn spawn_ui_font(&self) {
        let px = self.ui.text_px();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let _ = proxy.send_event(UserEvent::UiFontReady(font::UiFont::load(px).map(Box::new)));
        });
    }
    fn activate_unicode(&mut self, tabs_changed: bool) {
        self.chrome_dirty = true;
        let proxy = self.proxy.clone();
        if let Some(font) = self.font.as_mut() {
            font.tab_size = self.settings.editor.tab_size as usize;
            font.enable_unicode(self.settings.font.family.clone(), move |tile, generation| {
                let _ = proxy.send_event(UserEvent::GlyphReady(tile, generation));
            });
        }
        if self.wrap_owns_text() {
            self.wrap_font_changed();
            self.apply(Damage { rows: (0..self.text_rows()).collect(), status: true, ..Default::default() });
            return;
        }
        self.apply(Damage {
            rows: (0..self.view.rows())
                .filter(|r| {
                    self.view.line(*r).is_some_and(|s| {
                        s.iter().take(64 * 1024).any(|b| !b.is_ascii() || (tabs_changed && *b == b'\t'))
                    })
                })
                .collect(),
            status: !self.view.status_text().is_ascii(),
            ..Default::default()
        });
    }
    fn apply_native_theme(&mut self) {
        let scheme = if self.gfx.as_ref().is_some_and(|g| g.window.theme() == Some(winit::window::Theme::Light)) {
            kwil_core_commands::theme::Scheme::Light
        } else {
            kwil_core_commands::theme::Scheme::Dark
        };
        self.themes.os_changed(scheme);
        let theme = self.themes.active(self.policy.remote());
        let dark = theme.scheme() == kwil_core_commands::theme::Scheme::Dark;
        if theme_ui::select(theme) {
            self.pending.full = true;
            self.chrome_dirty = true;
            if let Some(gfx) = &self.gfx {
                self.redraw_requested = true;
                gfx.window.request_redraw();
            }
            if let Some(dialog) = &self.desktop_window {
                dialog.gfx.window.request_redraw();
            }
        }
        if let Some(dialog) = &self.desktop_window {
            platform::decorate_window(dialog.gfx.hwnd, dark, self.policy.remote(), true);
        }
        if let Some(g) = &self.gfx
            && let Some(native) = &g.native
        {
            native.theme(dark, self.policy.remote() || !self.settings_loaded);
        }
    }
    fn save_path_move_cursor(&mut self, key: &Key) {
        use unicode_segmentation::UnicodeSegmentation;
        let Some(text) = self.save_path.as_deref() else { return };
        let cur = clamp_char_boundary(text, self.prompt_view.cursor.unwrap_or(text.len()));
        let next = match key {
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => text.len(),
            Key::Named(NamedKey::ArrowLeft) => text[..cur].grapheme_indices(true).next_back().map_or(0, |(idx, _)| idx),
            Key::Named(NamedKey::ArrowRight) => cur + text[cur..].graphemes(true).next().map_or(0, str::len),
            _ => return,
        };
        self.prompt_view.set_cursor(text, next);
    }
    fn save_path_delete(&mut self, forward: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let Some(text) = self.save_path.as_mut() else { return };
        let cur = clamp_char_boundary(text, self.prompt_view.cursor.unwrap_or(text.len()));
        if forward {
            if let Some(g) = text[cur..].graphemes(true).next() {
                let end = cur + g.len();
                text.replace_range(cur..end, "");
            }
            self.prompt_view.set_cursor(text, cur);
        } else if let Some((start, _)) = text[..cur].grapheme_indices(true).next_back() {
            text.replace_range(start..cur, "");
            self.prompt_view.set_cursor(text, start);
        }
    }
    fn save_path_insert(&mut self, insert: &str) {
        let Some(text) = self.save_path.as_mut() else { return };
        let cur = clamp_char_boundary(text, self.prompt_view.cursor.unwrap_or(text.len()));
        text.insert_str(cur, insert);
        self.prompt_view.set_cursor(text, cur + insert.len());
    }
    fn start_gpu(&mut self) {
        #[cfg(feature = "gpu")]
        if self.settings_loaded
            && !self.gpu_started
            // Avoid both a full-image Metal surface and unused GPU startup.
            // The native AppKit presenter preserves damage for all preferences.
            && !cfg!(target_os = "macos")
            && !self.policy.remote()
            && self.opts.renderer.unwrap_or(self.settings.render.backend)
                != kwil_core_commands::settings::RenderBackend::Cpu
        {
            self.gpu_started = true;
            let proxy = self.proxy.clone();
            let transfer = match proxy.reserve(
                notification::SlotKind::Gpu,
                2 * std::mem::size_of::<GpuNotificationProducer>()
                    + 2 * std::mem::size_of::<notification::Delivery<Result<Box<gpu::Gpu>, String>>>(),
            ) {
                Ok(transfer) => transfer,
                Err(reason) => {
                    proxy.fail(reason);
                    return;
                }
            };
            let capability = match proxy.reserve_callback(2 * std::mem::size_of::<GpuNotificationCallback>()) {
                Ok(capability) => capability,
                Err(reason) => {
                    proxy.fail(reason);
                    return;
                }
            };
            let capture = GpuNotificationProducer { proxy, transfer, callback: GpuNotificationCallback { capability } };
            std::thread::spawn(move || capture.run());
        }
    }
}

#[cfg(test)]
mod input_ux_tests {
    use super::*;

    #[test]
    fn a_press_where_a_drag_began_is_a_single_click() {
        let mut cc = ClickCount::default();
        let t0 = std::time::Instant::now();
        assert_eq!(cc.register(t0, (100, 100), 4), 1);
        cc.drag((102, 101), 4, false);
        assert_eq!(cc.register(t0, (100, 100), 4), 2, "a trembling hand still double-clicks");
        cc.clear();
        cc.register(t0, (100, 100), 4);
        cc.drag((160, 100), 4, false);
        cc.drag((100, 100), 4, false);
        assert_eq!(cc.register(t0, (100, 100), 4), 1, "back at the start after a drag");
        cc.drag((103, 100), 4, true);
        assert_eq!(cc.register(t0, (100, 100), 4), 1, "a drag inside the slop that selected text");
    }

    #[test]
    fn click_count_tracks_double_and_triple_clicks_with_timeout_and_slop() {
        let mut cc = ClickCount::default();
        let t0 = std::time::Instant::now();
        assert_eq!(cc.register(t0, (100, 100), 4), 1);
        assert_eq!(cc.register(t0 + std::time::Duration::from_millis(200), (102, 99), 4), 2);
        assert_eq!(cc.register(t0 + std::time::Duration::from_millis(400), (101, 101), 4), 3);
        assert_eq!(cc.register(t0 + std::time::Duration::from_millis(550), (101, 101), 4), 1);
        assert_eq!(cc.register(t0 + std::time::Duration::from_millis(650), (120, 101), 4), 1);
        assert_eq!(cc.register(t0 + std::time::Duration::from_millis(1300), (120, 101), 4), 1);
    }

    #[test]
    fn pointer_cursor_returns_hand_over_tabs_thumbs_and_text_over_editor() {
        use winit::window::CursorIcon;
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("hello world");
        app.chrome_frame = Some(app.tab_frame());
        app.hover = chrome::Hover::Tab(0);
        assert_eq!(app.pointer_cursor(), CursorIcon::Pointer);
        app.hover = chrome::Hover::Close(0);
        assert_eq!(app.pointer_cursor(), CursorIcon::Pointer);
        app.hover = chrome::Hover::Previous;
        assert_eq!(app.pointer_cursor(), CursorIcon::Pointer);
        app.hover = chrome::Hover::VerticalThumb;
        assert_eq!(app.pointer_cursor(), CursorIcon::Pointer);
        app.hover = chrome::Hover::None;
        let text = app.chrome_frame.as_ref().unwrap().geometry.text;
        app.pointer = (text.x + 10, text.y + 10);
        assert_eq!(app.pointer_cursor(), CursorIcon::Text);
    }

    #[test]
    fn every_open_card_over_the_title_row_takes_its_clicks() {
        use titlebar::Part;
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("x");
        app.size = (1200, 800);
        app.set_caption(chrome::Caption { client: true, lead: 38, button: 44 });
        app.chrome_frame = Some(app.tab_frame());
        let at = (800, 20);
        let part = |app: &App| app.title_map().unwrap().part(at, None);
        assert_eq!(part(&app), Part::Caption, "free space");
        let card = Some(Rect { x: 700, y: 10, w: 300, h: 200 });
        let slots: [fn(&mut App) -> &mut Option<Rect>; 5] = [
            |app| &mut app.palette_area,
            |app| &mut app.menu_area,
            |app| &mut app.context_area,
            |app| &mut app.search_area,
            |app| &mut app.language_picker.area,
        ];
        for (index, slot) in slots.into_iter().enumerate() {
            *slot(&mut app) = card;
            assert_eq!(part(&app), Part::Client, "card {index}");
            *slot(&mut app) = None;
            assert_eq!(part(&app), Part::Caption, "card {index} closed");
        }
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn a_new_title_inset_repaints_and_the_same_one_does_not() {
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("x");
        app.size = (1200, 800);
        let full_screen = chrome::Caption { client: true, lead: 0, button: 0 };
        app.set_caption(full_screen);
        app.chrome_dirty = false;
        app.set_caption(full_screen);
        assert!(!app.chrome_dirty, "nothing changed, no frame");
        let before = app.tab_frame().geometry.slots[0].area.x;
        app.set_caption(chrome::Caption { lead: 78, ..full_screen });
        assert!(app.chrome_dirty && !app.pending.full, "only the title row repaints");
        assert_eq!(app.tab_frame().geometry.slots[0].area.x, before + 78, "tabs make room for the window buttons");
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn dragging_a_tab_reorders_on_release_and_a_cancelled_drag_or_click_does_not() {
        use winit::{dpi::PhysicalPosition, event::DeviceId, window::CursorIcon};
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("one");
        app.size = (1200, 800);
        for _ in 0..2 {
            app.view.file_command("file.new").unwrap();
        }
        // The App repaints everything once for the tabs opened above.
        app.apply(Damage::default());
        app.pending = Damage::default();
        app.chrome_dirty = false;
        let ids = tabs::ids(&app.view);
        let slots: Vec<_> = app.tab_frame().geometry.slots.iter().map(|slot| slot.area).collect();
        let point = |area: kwil_view_model::TabArea, dx: usize| (area.x + dx, area.y + area.height / 2);
        let moved = |app: &mut App, to: (usize, usize)| {
            let position = PhysicalPosition::new(to.0 as f64, to.1 as f64);
            app.tab_drag_event(&WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position })
        };
        let button = |state, button| WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button };
        let release = button(ElementState::Released, MouseButton::Left);
        let press = |app: &mut App| {
            app.pointer = point(slots[0], 12);
            app.tab_drag = Some(tabs::Drag::new(ids[0], app.pointer));
        };
        // Below the threshold the press stays a click.
        press(&mut app);
        assert!(!moved(&mut app, point(slots[0], 14)));
        assert!(!app.tab_drag_event(&release) && app.tab_drag.is_none());
        assert_eq!(tabs::ids(&app.view), ids);
        // Another mouse button and losing the window both cancel.
        for cancel in [button(ElementState::Pressed, MouseButton::Right), WindowEvent::Focused(false)] {
            press(&mut app);
            assert!(moved(&mut app, point(slots[2], slots[2].width - 2)));
            assert_eq!(app.pointer_cursor(), CursorIcon::Grabbing);
            assert_eq!(app.tab_frame().drag.unwrap().drop, Some(3), "the strip shows the gap after the last tab");
            app.tab_drag_event(&cancel);
            assert!(app.tab_drag.is_none() && app.tab_frame().drag.is_none());
            assert_eq!(tabs::ids(&app.view), ids);
        }
        press(&mut app);
        assert!(moved(&mut app, point(slots[2], slots[2].width - 2)));
        assert!(app.tab_drag_event(&release), "the drop belongs to the drag");
        assert_eq!(tabs::ids(&app.view), [ids[1], ids[2], ids[0]]);
        assert!(app.chrome_dirty && !app.pending.full && app.pending.rows.is_empty(), "the text is not repainted");
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn save_path_cursor_keys_edit_and_delete_in_place() {
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("x");
        app.save_path = Some("abé.txt".into());
        app.prompt_view.set_cursor("abé.txt", "abé.txt".len());
        app.save_path_move_cursor(&Key::Named(NamedKey::Home));
        assert_eq!(app.prompt_view.cursor, Some(0));
        app.save_path_move_cursor(&Key::Named(NamedKey::ArrowRight));
        app.save_path_insert("_");
        assert_eq!(app.save_path.as_deref(), Some("a_bé.txt"));
        assert_eq!(app.prompt_view.cursor, Some(2));
        app.save_path_delete(true);
        assert_eq!(app.save_path.as_deref(), Some("a_é.txt"));
        app.save_path_move_cursor(&Key::Named(NamedKey::End));
        app.save_path_delete(false);
        assert_eq!(app.save_path.as_deref(), Some("a_é.tx"));
    }

    #[test]
    fn save_path_move_cursor_clamps_mid_codepoint_without_panicking() {
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("x");
        app.save_path = Some("héllo".into());
        app.prompt_view.cursor = Some(2); // inside 2-byte 'é' (bytes 1..3)
        app.save_path_move_cursor(&Key::Named(NamedKey::ArrowRight));
        assert_eq!(app.prompt_view.cursor, Some(3));
        app.prompt_view.cursor = Some(2);
        app.save_path_move_cursor(&Key::Named(NamedKey::ArrowLeft));
        assert_eq!(app.prompt_view.cursor, Some(0));
    }

    #[test]
    fn hex_scroll_copy_and_partial_composite_exclude_fixed_header() {
        let source = kwil_view_model::TabArea { x: 0, y: 80, width: 400, height: 180 };
        let target = kwil_view_model::TabArea { x: 0, y: 60, width: 400, height: 180 };
        let (s, t, from, to, keep) = adjust_scroll_copy_for_hex(source, target, 1, 20, true).unwrap();
        assert_eq!((s.y, t.y, s.height, t.height, from, to, keep), (100, 80, 160, 160, 40, 20, 160));
        let source_up = kwil_view_model::TabArea { x: 0, y: 60, width: 400, height: 180 };
        let target_up = kwil_view_model::TabArea { x: 0, y: 80, width: 400, height: 180 };
        let (s, t, from, to, keep) = adjust_scroll_copy_for_hex(source_up, target_up, -1, 20, true).unwrap();
        assert_eq!((s.y, t.y, s.height, t.height, from, to, keep), (80, 100, 160, 160, 20, 40, 160));
        let single = kwil_view_model::TabArea { x: 0, y: 80, width: 400, height: 20 };
        assert!(adjust_scroll_copy_for_hex(single, target, 9, 20, true).is_none());
        assert_eq!(hex_data_row_rect(0, 400, 20), Rect { x: 0, y: 20, w: 400, h: 20 });
        assert_eq!(
            hex_scroll_body(Rect { x: 0, y: 60, w: 400, h: 200 }, 20, true),
            Rect { x: 0, y: 80, w: 400, h: 180 }
        );
    }

    #[test]
    fn pointer_cursor_uses_input_rect_for_prompt_and_skips_cache_without_gfx() {
        use winit::window::CursorIcon;
        let (mut app, _rx) = search_ui::host_dispatch_tests::host("x");
        app.last_cursor.set(None);
        app.update_pointer_cursor();
        assert_eq!(app.last_cursor.get(), None, "must not cache cursor when gfx is absent");
        app.save_path = Some("file.txt".into());
        app.prompt_view.area = Some(Rect { x: 100, y: 100, w: 300, h: 200 });
        app.prompt_view.input_rect = Some(Rect { x: 120, y: 140, w: 200, h: 30 });
        app.pointer = (110, 110); // card padding, outside input rect
        assert_eq!(app.pointer_cursor(), CursorIcon::Default);
        app.pointer = (130, 150); // inside actual input rect
        assert_eq!(app.pointer_cursor(), CursorIcon::Text);
    }
}

fn clamp_char_boundary(text: &str, pos: usize) -> usize {
    let mut cur = pos.min(text.len());
    while cur > 0 && !text.is_char_boundary(cur) {
        cur -= 1;
    }
    cur
}

fn hex_data_row_rect(row: usize, width: usize, ch: usize) -> Rect {
    Rect { x: 0, y: (row + 1) * ch, w: width, h: ch }
}

fn hex_scroll_body(body: Rect, ch: usize, hex_active: bool) -> Rect {
    if hex_active {
        let header = ch.min(body.h);
        Rect { y: body.y + header, h: body.h - header, ..body }
    } else {
        body
    }
}

fn adjust_scroll_copy_for_hex(
    mut source: kwil_view_model::TabArea,
    mut target: kwil_view_model::TabArea,
    scroll: i64,
    ch: usize,
    hex_active: bool,
) -> Option<(kwil_view_model::TabArea, kwil_view_model::TabArea, usize, usize, usize)> {
    let dy = scroll.unsigned_abs() as usize * ch;
    let header = if hex_active { ch } else { 0 };
    let keep = source.height.checked_sub(header)?;
    if keep == 0 {
        return None;
    }
    if hex_active {
        source.y += header;
        target.y += header;
        source.height = keep;
        target.height = keep;
    }
    let (from, to) = if scroll > 0 { (header + dy, header) } else { (header, header + dy) };
    Some((source, target, from, to, keep))
}
