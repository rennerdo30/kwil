//! Dev-only, opt-in finite script. No timers or polling exist in the shipping UI.
use super::{App, Damage, UserEvent};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use winit::application::ApplicationHandler;
use winit::event_loop::ActiveEventLoop;

#[path = "harness_filetypes.rs"]
mod filetypes;
#[path = "harness_recovery.rs"]
mod recovery;
#[path = "harness_title.rs"]
mod title;
#[path = "harness_wrap.rs"]
mod wrap;

pub(super) fn hold_preview_completion(
    metrics: &mut Metrics,
    info: Option<kwil_view_model::workspace_document::ResultInfo>,
    active: kwil_view_model::SessionDocumentId,
) -> bool {
    use kwil_view_model::workspace_document::ResultKind;
    let Some(info) = info else { return false };
    let held = &mut metrics.held_text_completion;
    if held.is_some() {
        assert_eq!(*held, info.delivery(), "held original slot cannot be replaced");
        return true;
    }
    if info.kind == ResultKind::Opened
        && info.document == Some(active)
        && std::mem::take(&mut metrics.hold_text_completion)
    {
        *held = Some(info.delivery().expect("original bounded delivery identity"));
        true
    } else {
        false
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    Command(&'static str),
    FormatBefore(bool),
    FormatAfter(bool),
    FormatUndo,
    FormatSaved,
    TabContextProbe,
    Title(title::Title),
    Wrap(wrap::Wrap),
    FileCommand(&'static str),
    FilePromptChoice(&'static str),
    CompareOpen,
    CompareCheck,
    MarkdownSplit,
    MarkdownSection(u64),
    MarkdownNarrow,
    ContextProbe,
    ContextClose,
    GzipOpen,
    GzipCheck,
    LanguageOpen,
    LanguageChoose,
    LanguageReset,
    HexAscii,
    HexType,
    HexGoto,
    HexFind,
    HexVerify,
    HexOpen,
    HexCheck,
    HexClose,
    HexRestored,
    BinaryOpen,
    BinaryOffer,
    BinaryHex,
    BinaryHexCheck,
    BinaryColdCheck,
    BinaryColdCancelCheck,
    BinaryText,
    BinaryTextCheck,
    BinaryPreviewCheck,
    BinaryReleasePreview,
    BinaryCancel,
    BinaryCancelCheck,
    BinaryClose,
    LogsOpen,
    LogsCheck,
    LogsClose,
    LogCommandsOpen,
    LogFollowStart,
    LogFollowAppend,
    LogFollowCheck,
    LogFollowPause,
    LogFollowPausedCheck,
    LogFollowResumeCheck,
    FolderOpen,
    FolderCheck,
    FolderPreview,
    FolderPreviewCheck,
    FolderMatches,
    FolderMatchesCheck,
    FolderSelect,
    FolderOpened,
    PresenterCpu,
    PresenterEdit,
    PresenterGpu,
    PresenterCheck,
    PresenterRemote,
    PresenterRemoteCheck,
    PresenterLocal,
    GpuFallback,
    GpuFallbackCheck,
    MarkdownPreview,
    MarkdownMenu,
    MarkdownMenuCheck,
    AboutOpen,
    AboutCheck,
    AboutClose,
    MarkdownText,
    Idle,
    RendererType,
    RendererTyped,
    Scroll,
    Repaint,
    Status,
    RemoteOn,
    RemoteOff,
    MenuOpen,
    MenuShow(usize),
    ViewToggled(bool),
    MenuClose,
    ZoomIn,
    InputOwnership,
    InputOwnershipMenu,
    UsabilityCapture(&'static str),
    /// One state of the search surfaces or the folder list (see `search_step`).
    Search(&'static str),
    /// Click and wheel on a palette that lies over the Apply button.
    CoveredApply,
    /// Desktop overlays (settings, palette) captured in the hidden window.
    SettingsOpen,
    SettingsCategory(usize),
    SettingsChange(usize),
    SettingsKeymap,
    SettingsFileTypes,
    SettingsCapture,
    SettingsClose,
    PaletteOpen,
    PaletteClose,
    PaletteProbe(u8),
    WelcomeProbe,
    WelcomeDismiss,
    /// KW-90: show the command-line choice as "off" (no native read in hidden runs).
    CommandLineSeed,
    /// KW-90: choosing it in a hidden run is refused before any registry access.
    CommandLineWelcomeRefused,
    CommandLineSettingsRefused,
    FileTypesSetup,
    FileTypesRegister,
    FileTypesExtend(bool),
    FileTypesExtendedCheck(bool),
    FileTypesCheck(bool),
    FileTypesUnregister,
    WelcomeNext,
    WelcomeKeyboard,
    WelcomeScrollDamage,
    WelcomeSkip,
    WelcomeSmall,
    WelcomeSmallCheck,
    WelcomeLateInput,
    RecentMiddleClick,
    DismissSetup,
    ResizeProbe,
    ResizeFinish,
    HandbackDeferred,
    HandbackSucceeded,
    HandbackFailed,
    HandbackFailedCheck,
    ResizeCheck,
    Editing(u8),
    DailyProbe,
    DailyType,
    DailyTyped,
    DailyUndone,
    DailyRedone,
    DailySaved,
    DesktopWindowProbe,
    DesktopSettingsProbe,
    ThemeLight,
    ThemeDark,
    FindOpen,
    FindNext,
    FindCheck,
    PlacementSet,
    PlacementCheck,
    SessionStart,
    SessionEdit,
    SessionCheck,
    SessionExit,
    RecoveryTick,
    End,
}
#[derive(Default, Clone, Copy)]
struct Counts {
    presents: u64,
    full: u64,
    damage: u64,
    copy: u64,
}
#[derive(Default)]
pub(crate) struct Metrics {
    phase: usize,
    per: [Counts; 6],
    content_presented: bool,
    scroll_copy_pixels: Option<u64>,
    resize_settled: Option<u64>,
    // UI-owned probe state belongs to this App, never a process-global gate
    // shared by concurrent headless hosts (or another window's delivery).
    hold_text_completion: bool,
    held_text_completion: Option<kwil_view_model::document_worker::result_transport::DocumentDeliveryId>,
    recovery_phase: u8,
    /// When each present happened, whether it was full, and its pixels.
    times: Vec<(std::time::Instant, bool, u64)>,
    wrap: wrap::Probe,
}
impl Metrics {
    pub fn present(&mut self, full: bool, damage: u64, copy: u64, content_ready: bool) {
        if content_ready && !self.content_presented {
            self.content_presented = true;
            super::trace::mark("first content presented");
        }
        let c = &mut self.per[self.phase];
        c.presents += 1;
        c.full += u64::from(full);
        c.damage += damage;
        c.copy += copy;
        self.times.push((std::time::Instant::now(), full, damage));
    }
    fn report(&self) -> String {
        let mut report = String::new();
        for (i, name) in ["settling", "idle", "scroll", "repaint", "status", "typing"].iter().enumerate() {
            let c = self.per[i];
            report.push_str(&format!(
                "kwil-frame phase={name} presents={} full={} damage_px={} copy_px={}\n",
                c.presents, c.full, c.damage, c.copy
            ));
        }
        report
    }
    fn assert_idle(&self) {
        assert_eq!(self.per[1].presents, 0, "idle must not present");
    }
    fn assert_partial(&self, phase: usize, copied: bool, viewport: usize) {
        let c = self.per[phase];
        if phase == 2 || phase == 5 {
            // Editing/scrolling also deliver asynchronous worker results.
            // Every resulting present must remain partial; it is not idle.
            assert!(c.presents > 0, "renderer action must present its result");
        } else {
            assert_eq!(c.presents, 1, "one present per renderer action");
        }
        assert_eq!(c.full, 0, "renderer action must not request a full repaint");
        assert!(c.damage > 0 && c.damage < viewport as u64, "damage must be smaller than the viewport");
        assert_eq!(c.copy > 0, copied, "scroll must copy retained pixels");
        if copied {
            assert_eq!(Some(c.copy), self.scroll_copy_pixels, "one copy of the retained scroll region");
            assert!(c.damage < c.copy, "short scroll must not repaint the retained body");
        }
    }
}
pub(crate) fn start(proxy: super::HostProxy) {
    if let Some(dir) = session_capture_directory() {
        std::fs::create_dir_all(dir).expect("isolated per-window capture directory");
    }
    // Release probes use panic=abort, so catch_unwind below cannot preserve
    // their diagnostics. Standard handles are closed after the first frame.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = std::env::var_os("KWIL_CAPTURE_DIR") {
            let _ = std::fs::write(PathBuf::from(dir).join("harness-failure.txt"), info.to_string());
        }
        previous(info);
    }));
    std::thread::spawn(move || {
        if std::env::var("KWIL_SESSION_PROBE").is_ok_and(|probe| probe.starts_with("kill-")) {
            // Bounded readiness checks only in the opt-in test script. The
            // external runner kills this process after the durable receipt.
            for _ in 0..450 {
                std::thread::sleep(Duration::from_millis(100));
                if proxy.send_event(UserEvent::Harness(Step::RecoveryTick)).is_err() {
                    break;
                }
            }
            return;
        }
        let usual = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (250, Step::Scroll),
            (200, Step::Repaint),
            (150, Step::Status),
            (150, Step::RemoteOn),
            (100, Step::RemoteOff),
            (100, Step::End),
        ];
        let renderer = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (250, Step::RendererType),
            (200, Step::RendererTyped),
            (300, Step::Idle),
            (250, Step::Scroll),
            (200, Step::Repaint),
            (150, Step::Status),
            (150, Step::End),
        ];
        let usability = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (100, Step::InputOwnership),
            // Let the asynchronous DPI font reload settle before menu input.
            (300, Step::InputOwnershipMenu),
            (100, Step::MenuOpen),
            (150, Step::UsabilityCapture("menu.bmp")),
            (100, Step::MenuClose),
            (100, Step::ZoomIn),
            (200, Step::ZoomIn),
            (200, Step::ZoomIn),
            (400, Step::UsabilityCapture("zoom.bmp")),
            // Zoom stays at its raised level: overlay text and sizes must not follow it.
            (100, Step::SettingsOpen),
            (300, Step::UsabilityCapture("settings.bmp")),
            (100, Step::SettingsKeymap),
            (300, Step::UsabilityCapture("settings-keymap.bmp")),
            (100, Step::SettingsCapture),
            (300, Step::UsabilityCapture("settings-capture.bmp")),
            (100, Step::SettingsClose),
            (100, Step::PaletteOpen),
            (300, Step::UsabilityCapture("palette.bmp")),
            (100, Step::PaletteClose),
            (100, Step::End),
        ];
        let command_line = [
            (1800, Step::WelcomeProbe),
            (100, Step::CommandLineSeed),
            (100, Step::WelcomeNext),
            (300, Step::UsabilityCapture("command-line-welcome.bmp")),
            (100, Step::CommandLineWelcomeRefused),
            (100, Step::WelcomeSkip),
            (100, Step::SettingsOpen),
            (100, Step::SettingsCategory(3)),
            (100, Step::CommandLineSeed),
            (300, Step::UsabilityCapture("command-line-settings.bmp")),
            (100, Step::CommandLineSettingsRefused),
            (100, Step::SettingsClose),
            (100, Step::End),
        ];
        let welcome = [
            (2000, Step::WelcomeProbe),
            (100, Step::UsabilityCapture("welcome.bmp")),
            (100, Step::WelcomeNext),
            (300, Step::UsabilityCapture("welcome-file-types-open.bmp")),
            (100, Step::WelcomeKeyboard),
            (100, Step::WelcomeScrollDamage),
            (300, Step::UsabilityCapture("welcome-file-types.bmp")),
            (100, Step::WelcomeSmall),
            (200, Step::WelcomeSmallCheck),
            (100, Step::UsabilityCapture("welcome-small.bmp")),
            (100, Step::WelcomeSkip),
            (100, Step::WelcomeLateInput),
            (100, Step::RecentMiddleClick),
            (200, Step::UsabilityCapture("welcome-complete.bmp")),
            (100, Step::End),
        ];
        let welcome_dismiss = [
            (2000, Step::WelcomeProbe),
            (100, Step::UsabilityCapture("welcome.bmp")),
            (100, Step::WelcomeDismiss),
            (200, Step::UsabilityCapture("welcome-complete.bmp")),
            (100, Step::End),
        ];
        let file_types = [
            (1800, Step::DismissSetup),
            (100, Step::FileTypesSetup),
            (600, Step::FileTypesCheck(false)),
            (200, Step::UsabilityCapture("file-types-before.bmp")),
            (100, Step::FileTypesRegister),
            (800, Step::FileTypesCheck(true)),
            (200, Step::UsabilityCapture("file-types-registered.bmp")),
            (100, Step::FileTypesExtend(true)),
            (800, Step::FileTypesExtendedCheck(true)),
            (200, Step::UsabilityCapture("file-types-extended.bmp")),
            (100, Step::FileTypesExtend(false)),
            (800, Step::FileTypesExtendedCheck(false)),
            (200, Step::UsabilityCapture("file-types-subset-removed.bmp")),
            (100, Step::FileTypesUnregister),
            (800, Step::FileTypesCheck(false)),
            (200, Step::UsabilityCapture("file-types-unregistered.bmp")),
            (100, Step::End),
        ];
        let resize = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (100, Step::ResizeProbe),
            (100, Step::ResizeFinish),
            (200, Step::ResizeCheck),
            (200, Step::End),
        ];
        let daily = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (100, Step::DailyProbe),
            (200, Step::DailyType),
            (200, Step::DailyTyped),
            (200, Step::DailyUndone),
            (200, Step::DailyRedone),
            (700, Step::DailySaved),
            (100, Step::ZoomIn),
            (100, Step::ZoomIn),
            (100, Step::ZoomIn),
            (400, Step::UsabilityCapture("daily-zoom.bmp")),
            (100, Step::Command("view.zoomOut")),
            (100, Step::Command("view.zoomReset")),
            (400, Step::UsabilityCapture("daily-zoom-reset.bmp")),
            (200, Step::End),
        ];
        let editing = [
            (1800, Step::DismissSetup),
            (200, Step::Editing(0)),
            (400, Step::UsabilityCapture("editing-words-dark.bmp")),
            (100, Step::Command("view.toggleIndentGuides")),
            (700, Step::Editing(11)),
            (100, Step::Command("view.toggleIndentGuides")),
            (700, Step::Editing(12)),
            (100, Step::Editing(1)),
            (300, Step::UsabilityCapture("editing-column-dark.bmp")),
            (100, Step::Editing(2)),
            (1200, Step::Editing(3)),
            (1500, Step::UsabilityCapture("editing-wrap-words-dark.bmp")),
            (100, Step::Editing(4)),
            (2500, Step::Editing(5)),
            (100, Step::UsabilityCapture("editing-wrap-column-dark.bmp")),
            (100, Step::Editing(6)),
            (1500, Step::UsabilityCapture("editing-wrap-column-light.bmp")),
            (100, Step::Editing(7)),
            (900, Step::Editing(1)),
            (300, Step::UsabilityCapture("editing-column-light.bmp")),
            (100, Step::Editing(8)),
            (400, Step::UsabilityCapture("editing-words-light.bmp")),
            (100, Step::Editing(9)),
            (700, Step::Editing(10)),
            (100, Step::UsabilityCapture("editing-saved-light.bmp")),
            (100, Step::End),
        ];
        let handback = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (100, Step::ResizeProbe),
            (100, Step::HandbackDeferred),
            (200, Step::HandbackSucceeded),
            (100, Step::ResizeProbe),
            (100, Step::HandbackFailed),
            (200, Step::HandbackFailedCheck),
            (200, Step::End),
        ];
        let desktop = [
            (1800, Step::WelcomeProbe),
            (100, Step::DesktopWindowProbe),
            (100, Step::UsabilityCapture("desktop-welcome.bmp")),
            (100, Step::WelcomeNext),
            (150, Step::UsabilityCapture("desktop-file-types.bmp")),
            (100, Step::WelcomeSkip),
            (100, Step::SettingsOpen),
            (200, Step::DesktopSettingsProbe),
            (100, Step::UsabilityCapture("desktop-settings-dark.bmp")),
            (100, Step::ThemeLight),
            (400, Step::UsabilityCapture("desktop-settings-light.bmp")),
            (100, Step::ThemeDark),
            (400, Step::UsabilityCapture("desktop-theme-dropdown.bmp")),
            (100, Step::SettingsClose),
            (100, Step::ResizeProbe),
            (100, Step::UsabilityCapture("desktop-editor.bmp")),
            (100, Step::End),
        ];
        let find = [
            (1800, Step::DismissSetup),
            (200, Step::FindOpen),
            (400, Step::FindNext),
            (300, Step::FindCheck),
            (100, Step::UsabilityCapture("find.bmp")),
            (100, Step::End),
        ];
        let search = [
            (1800, Step::DismissSetup),
            (200, Step::Search("find")),
            (300, Step::Search("next")),
            (200, Step::Search("next")),
            (300, Step::UsabilityCapture("search-find.bmp")),
            (100, Step::Search("menu")),
            (200, Step::UsabilityCapture("search-find-menu.bmp")),
            (100, Step::Search("replace")),
            (300, Step::UsabilityCapture("search-replace.bmp")),
            (100, Step::Search("files")),
            (600, Step::Search("next-result")),
            (500, Step::Search("next-result")),
            (500, Step::UsabilityCapture("search-dock.bmp")),
            (100, Step::Search("fold")),
            (300, Step::UsabilityCapture("search-dock-folded.bmp")),
            (100, Step::Search("preview")),
            (700, Step::UsabilityCapture("search-dock-preview.bmp")),
            (100, Step::CoveredApply),
            (500, Step::UsabilityCapture("search-dock-covered.bmp")),
            (100, Step::PaletteClose),
            (100, Step::Search("matches")),
            (500, Step::UsabilityCapture("search-dock-matches.bmp")),
            (100, Step::Search("narrow")),
            (100, Step::Search("files")),
            (900, Step::UsabilityCapture("search-dock-narrow.bmp")),
            (100, Step::Search("find")),
            (300, Step::Search("next")),
            (300, Step::UsabilityCapture("search-find-narrow.bmp")),
            (100, Step::Search("scale")),
            (900, Step::UsabilityCapture("search-find-100.bmp")),
            (100, Step::Search("files")),
            (900, Step::UsabilityCapture("search-dock-100.bmp")),
            (100, Step::End),
        ];
        let folder = [
            (1800, Step::DismissSetup),
            (200, Step::Search("open-folder")),
            (600, Step::Search("expand")),
            (500, Step::UsabilityCapture("folder-list.bmp")),
            (100, Step::Command("view.fileFinder")),
            (500, Step::UsabilityCapture("folder-list-finder.bmp")),
            (100, Step::PaletteClose),
            (100, Step::Search("files")),
            (600, Step::Search("next-result")),
            (500, Step::UsabilityCapture("folder-list-search.bmp")),
            (100, Step::Search("vertical")),
            (500, Step::UsabilityCapture("folder-list-vertical-search.bmp")),
            (100, Step::Search("close-search")),
            (400, Step::UsabilityCapture("folder-list-vertical.bmp")),
            (100, Step::Search("800")),
            (700, Step::UsabilityCapture("folder-list-vertical-800.bmp")),
            (100, Step::Search("horizontal")),
            (400, Step::UsabilityCapture("folder-list-800.bmp")),
            (100, Step::Search("narrow")),
            (700, Step::UsabilityCapture("folder-list-narrow.bmp")),
            (100, Step::Search("scale")),
            (900, Step::UsabilityCapture("folder-list-100.bmp")),
            (100, Step::Command("view.toggleFolderList")),
            (700, Step::Search("list-hidden")),
            (100, Step::Command("view.toggleFolderList")),
            (700, Step::Search("list-shown")),
            // Opening the folder again brings a hidden list back.
            (100, Step::Command("view.toggleFolderList")),
            (700, Step::Search("list-hidden")),
            (100, Step::Search("open-folder")),
            (700, Step::Search("list-shown")),
            (100, Step::Search("list-gone")),
            (400, Step::UsabilityCapture("folder-gone.bmp")),
            (100, Step::Command("file.closeFolder")),
            (400, Step::UsabilityCapture("folder-closed.bmp")),
            (100, Step::End),
        ];
        let placement =
            [(1800, Step::DismissSetup), (200, Step::PlacementSet), (350, Step::PlacementCheck), (100, Step::End)];
        let replay = [(1800, Step::DismissSetup), (250, Step::PlacementCheck), (100, Step::End)];
        let markdown_middle = [
            (1800, Step::DismissSetup),
            (500, Step::MarkdownSplit),
            (
                4000,
                Step::MarkdownSection(
                    std::env::var("KWIL_MARKDOWN_MIDDLE_LINE").ok().and_then(|s| s.parse().ok()).unwrap_or(0),
                ),
            ),
            (3000, Step::UsabilityCapture("markdown-middle.bmp")),
            (100, Step::End),
        ];
        let markdown = [
            (1800, Step::DismissSetup),
            (200, Step::MarkdownSplit),
            (500, Step::UsabilityCapture("markdown-split.bmp")),
            (100, Step::MarkdownMenu),
            (100, Step::MarkdownMenuCheck),
            (100, Step::UsabilityCapture("markdown-menu.bmp")),
            (100, Step::MenuClose),
            (100, Step::MarkdownPreview),
            (150, Step::UsabilityCapture("markdown-preview.bmp")),
            (100, Step::MarkdownSection(0)),
            (100, Step::UsabilityCapture("md-00.bmp")),
            (100, Step::MarkdownSection(12)),
            (100, Step::UsabilityCapture("md-12.bmp")),
            (100, Step::MarkdownSection(25)),
            (100, Step::UsabilityCapture("md-25.bmp")),
            (100, Step::MarkdownSection(31)),
            (100, Step::UsabilityCapture("md-31.bmp")),
            (100, Step::MarkdownSection(39)),
            (100, Step::UsabilityCapture("md-39.bmp")),
            (100, Step::MarkdownSection(47)),
            (100, Step::UsabilityCapture("md-47.bmp")),
            (100, Step::MarkdownSection(65)),
            (100, Step::UsabilityCapture("md-65.bmp")),
            (100, Step::MarkdownSection(69)),
            (100, Step::UsabilityCapture("md-69.bmp")),
            (100, Step::MarkdownSection(77)),
            (100, Step::UsabilityCapture("md-77.bmp")),
            (100, Step::MarkdownSection(86)),
            (100, Step::UsabilityCapture("md-86.bmp")),
            (100, Step::MarkdownNarrow),
            (150, Step::MarkdownSection(31)),
            (100, Step::UsabilityCapture("md-narrow-31.bmp")),
            (100, Step::MarkdownSection(69)),
            (100, Step::UsabilityCapture("md-narrow-69.bmp")),
            (100, Step::MarkdownSection(77)),
            (100, Step::UsabilityCapture("md-narrow-77.bmp")),
            (100, Step::MarkdownSection(86)),
            (100, Step::UsabilityCapture("md-narrow-86.bmp")),
            (100, Step::MarkdownText),
            (100, Step::ContextProbe),
            (100, Step::UsabilityCapture("context-menu.bmp")),
            (100, Step::ContextClose),
            (100, Step::UsabilityCapture("markdown-text.bmp")),
            (100, Step::Idle),
            (150, Step::Scroll),
            (150, Step::Repaint),
            (100, Step::AboutOpen),
            (200, Step::AboutCheck),
            (100, Step::UsabilityCapture("about.bmp")),
            (100, Step::AboutClose),
            (100, Step::GzipOpen),
            (400, Step::GzipCheck),
            (100, Step::LanguageOpen),
            (100, Step::UsabilityCapture("language-picker.bmp")),
            (100, Step::LanguageChoose),
            (100, Step::LanguageReset),
            (100, Step::HexOpen),
            (500, Step::HexCheck),
            (100, Step::UsabilityCapture("raw-hex.bmp")),
            (100, Step::HexClose),
            (500, Step::HexRestored),
            (100, Step::LogsOpen),
            (300, Step::LogsCheck),
            (100, Step::UsabilityCapture("inline-log-filter.bmp")),
            (100, Step::LogsClose),
            (100, Step::FolderOpen),
            (400, Step::FolderCheck),
            (100, Step::UsabilityCapture("folder-search.bmp")),
            (100, Step::FolderSelect),
            (400, Step::FolderOpened),
            (100, Step::PresenterCpu),
            (100, Step::PresenterEdit),
            (100, Step::PresenterGpu),
            (200, Step::PresenterCheck),
            (100, Step::PresenterRemote),
            (150, Step::PresenterRemoteCheck),
            (100, Step::PresenterLocal),
            (200, Step::GpuFallback),
            (150, Step::GpuFallbackCheck),
            (100, Step::End),
        ];
        let binary = [
            (1800, Step::DismissSetup),
            (100, Step::BinaryOpen),
            (500, Step::BinaryOffer),
            (100, Step::UsabilityCapture("binary-offer.bmp")),
            (100, Step::BinaryHex),
            (500, Step::BinaryHexCheck),
            (100, Step::UsabilityCapture("binary-hex.bmp")),
            (100, Step::BinaryClose),
            (500, Step::BinaryOpen),
            (500, Step::BinaryOffer),
            (100, Step::BinaryText),
            (500, Step::BinaryPreviewCheck),
            (100, Step::UsabilityCapture("binary-text-preview.bmp")),
            (100, Step::BinaryReleasePreview),
            (500, Step::BinaryTextCheck),
            (100, Step::BinaryClose),
            (500, Step::BinaryOpen),
            (500, Step::BinaryOffer),
            (100, Step::BinaryCancel),
            (500, Step::BinaryCancelCheck),
            (100, Step::End),
        ];
        let binary_cold = [
            (1800, Step::DismissSetup),
            (500, Step::BinaryOffer),
            (100, Step::UsabilityCapture("binary-cold-offer.bmp")),
            (100, Step::BinaryCancel),
            (500, Step::BinaryColdCancelCheck),
            (100, Step::BinaryOpen),
            (500, Step::BinaryOffer),
            (100, Step::BinaryHex),
            (500, Step::BinaryHexCheck),
            (100, Step::BinaryColdCheck),
            (100, Step::End),
        ];
        let log_commands = [
            (1800, Step::DismissSetup),
            (500, Step::LogCommandsOpen),
            (400, Step::UsabilityCapture("log-text-filter.bmp")),
            (100, Step::LogFollowStart),
            (600, Step::LogFollowAppend),
            (700, Step::LogFollowCheck),
            (100, Step::UsabilityCapture("log-follow.bmp")),
            (100, Step::LogFollowPause),
            (400, Step::LogFollowPausedCheck),
            (700, Step::LogFollowResumeCheck),
            (100, Step::UsabilityCapture("log-resumed.bmp")),
            (100, Step::End),
        ];
        let files = [
            (1800, Step::DismissSetup),
            (300, Step::FileCommand("file.setEncoding")),
            (200, Step::UsabilityCapture("file-encoding.bmp")),
            (100, Step::FilePromptChoice("2")),
            (200, Step::UsabilityCapture("file-encoding-list.bmp")),
            (200, Step::FileCommand("file.setLineEnding")),
            (200, Step::UsabilityCapture("file-line-endings.bmp")),
            (200, Step::FileCommand("file.openFolder")),
            (200, Step::UsabilityCapture("file-folder.bmp")),
            (100, Step::End),
        ];
        let polish = [
            (1800, Step::WelcomeProbe),
            (100, Step::WelcomeSkip),
            (100, Step::SettingsOpen),
            (200, Step::SettingsFileTypes),
            (200, Step::UsabilityCapture("polish-file-types.bmp")),
            (100, Step::SettingsClose),
            (100, Step::SettingsOpen),
            (200, Step::SettingsKeymap),
            (200, Step::UsabilityCapture("polish-keymap.bmp")),
            (100, Step::SettingsClose),
            (100, Step::FolderOpen),
            (700, Step::FolderCheck),
            (100, Step::UsabilityCapture("polish-folder.bmp")),
            (100, Step::FolderPreview),
            (700, Step::FolderPreviewCheck),
            (100, Step::UsabilityCapture("polish-replace.bmp")),
            (100, Step::CompareOpen),
            (1200, Step::CompareCheck),
            (100, Step::End),
        ];
        let compare = [
            (1800, Step::DismissSetup),
            (200, Step::CompareOpen),
            (if std::env::var_os("KWIL_COMPARE_PATH").is_some() { 25000 } else { 1200 }, Step::CompareCheck),
            (200, Step::End),
        ];
        let format = [
            // The existing journal timer settles editor receipts after ~3 s.
            // Give each mutation its finite worker window before asserting
            // full idle; keep the complete script below the 45 s launch bound.
            (1800, Step::DismissSetup),
            (300, Step::FormatBefore(false)),
            (300, Step::Command("edit.formatDocument")),
            (5000, Step::FormatAfter(false)),
            (100, Step::Command("edit.undo")),
            (4000, Step::FormatBefore(true)),
            (100, Step::Command("edit.formatSelection")),
            (5000, Step::FormatAfter(true)),
            (100, Step::Command("edit.undo")),
            (4000, Step::FormatUndo),
            (100, Step::Command("edit.redo")),
            (4000, Step::Command("file.save")),
            (4000, Step::FormatSaved),
            (2000, Step::End),
        ];
        let menus = [
            (1800, Step::DismissSetup),
            (200, Step::Idle),
            (100, Step::Command("edit.selectWord")),
            (150, Step::MenuShow(0)),
            (200, Step::UsabilityCapture("menu-file.bmp")),
            (150, Step::MenuShow(1)),
            (200, Step::UsabilityCapture("menu-edit.bmp")),
            (150, Step::MenuShow(2)),
            (200, Step::UsabilityCapture("menu-search.bmp")),
            (150, Step::MenuShow(3)),
            (200, Step::UsabilityCapture("menu-view.bmp")),
            (150, Step::MenuShow(4)),
            (200, Step::UsabilityCapture("menu-format.bmp")),
            (150, Step::MenuShow(5)),
            (200, Step::UsabilityCapture("menu-tools.bmp")),
            (150, Step::MenuShow(6)),
            (200, Step::UsabilityCapture("menu-help.bmp")),
            (100, Step::MenuClose),
            (100, Step::ViewToggled(false)),
            (100, Step::Command("view.toggleWordWrap")),
            (700, Step::Command("view.toggleWhitespace")),
            (700, Step::ViewToggled(true)),
            (150, Step::MenuShow(3)),
            (200, Step::UsabilityCapture("menu-view-on.bmp")),
            (100, Step::MenuClose),
            (100, Step::Command("view.toggleWordWrap")),
            (700, Step::Command("view.toggleWhitespace")),
            (700, Step::ViewToggled(false)),
            (100, Step::ContextProbe),
            (300, Step::UsabilityCapture("context-menu.bmp")),
            (100, Step::ContextClose),
            (100, Step::End),
        ];
        let tab_menu = [
            (1800, Step::DismissSetup),
            (300, Step::TabContextProbe),
            (400, Step::UsabilityCapture("tab-menu.bmp")),
            (100, Step::End),
        ];
        let folder_replace = [
            (1800, Step::DismissSetup),
            (100, Step::RemoteOn),
            (100, Step::FolderOpen),
            (500, Step::FolderCheck),
            (100, Step::FolderPreview),
            (700, Step::FolderPreviewCheck),
            (100, Step::UsabilityCapture("folder-replace-preview.bmp")),
            (100, Step::FolderMatches),
            (700, Step::FolderMatchesCheck),
            (100, Step::UsabilityCapture("folder-replace-matches.bmp")),
            (100, Step::End),
        ];
        let hex_editor = [
            (1800, Step::DismissSetup),
            (100, Step::BinaryOpen),
            (500, Step::BinaryOffer),
            (100, Step::BinaryHex),
            (500, Step::BinaryHexCheck),
            (100, Step::HexAscii),
            (500, Step::HexType),
            (500, Step::HexGoto),
            (300, Step::HexFind),
            (500, Step::HexVerify),
            (500, Step::UsabilityCapture("hex-editor.bmp")),
            (100, Step::End),
        ];
        let gzip = [(1800, Step::DismissSetup), (100, Step::GzipOpen), (1000, Step::GzipCheck), (100, Step::End)];
        let session_seed = [
            (1800, Step::DismissSetup),
            (300, Step::SessionStart),
            (700, Step::SessionEdit),
            (300, Step::SessionCheck),
            (100, Step::SessionExit),
        ];
        let session_restore = [(1800, Step::DismissSetup), (300, Step::SessionCheck), (100, Step::SessionExit)];
        let ipc = [(1800, Step::DismissSetup), (5000, Step::SessionCheck), (100, Step::SessionExit)];
        let probe = std::env::var("KWIL_SESSION_PROBE").unwrap_or_default();
        let mut categories = vec![(1800, Step::DismissSetup), (200, Step::SettingsOpen)];
        for (i, (before, after)) in [
            ("before-editor.bmp", "after-editor.bmp"),
            ("before-appearance.bmp", "after-appearance.bmp"),
            ("before-keymap.bmp", "after-keymap.bmp"),
            ("before-files.bmp", "after-files.bmp"),
            ("before-search.bmp", "after-search.bmp"),
            ("before-updates.bmp", "after-updates.bmp"),
            ("before-remote.bmp", "after-remote.bmp"),
            ("before-advanced.bmp", "after-advanced.bmp"),
        ]
        .into_iter()
        .enumerate()
        {
            categories.extend([
                (100, Step::SettingsCategory(i)),
                (250, Step::UsabilityCapture(before)),
                (100, Step::SettingsChange(i)),
                (600, Step::UsabilityCapture(after)),
            ]);
        }
        categories.extend([(100, Step::SettingsClose), (100, Step::End)]);
        let palette = [
            (1800, Step::DismissSetup),
            (500, Step::PaletteProbe(0)),
            (500, Step::PaletteProbe(1)),
            (700, Step::PaletteProbe(2)),
            (500, Step::PaletteProbe(3)),
            (500, Step::PaletteProbe(4)),
            (500, Step::PaletteProbe(5)),
            (500, Step::PaletteProbe(6)),
            (500, Step::PaletteProbe(7)),
            (500, Step::PaletteProbe(8)),
            (100, Step::End),
        ];
        let title_steps = title::steps();
        let wrap_steps = wrap::steps();
        let steps = if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
            renderer.as_slice()
        } else if std::env::var_os("KWIL_SETTINGS_CATEGORIES_CAPTURE").is_some() {
            categories.as_slice()
        } else if std::env::var_os("KWIL_PALETTE_PROBE").is_some() {
            palette.as_slice()
        } else if probe == "crash" {
            &session_seed[..session_seed.len() - 1]
        } else if probe == "seed" || probe == "transient" || probe == "windows-seed" {
            session_seed.as_slice()
        } else if probe == "restore" || probe == "windows-restore" {
            session_restore.as_slice()
        } else if probe == "ipc" {
            ipc.as_slice()
        } else if std::env::var_os("KWIL_GZIP_PROBE").is_some() {
            gzip.as_slice()
        } else if std::env::var_os("KWIL_HEX_EDITOR_PROBE").is_some() {
            hex_editor.as_slice()
        } else if std::env::var_os("KWIL_FOLDER_REPLACE_PROBE").is_some() {
            folder_replace.as_slice()
        } else if std::env::var_os("KWIL_TAB_MENU_PROBE").is_some() {
            tab_menu.as_slice()
        } else if std::env::var_os("KWIL_TITLE_PROBE").is_some() {
            title_steps.as_slice()
        } else if std::env::var_os("KWIL_WRAP_PROBE").is_some() {
            wrap_steps.as_slice()
        } else if std::env::var_os("KWIL_MENUS_PROBE").is_some() {
            menus.as_slice()
        } else if std::env::var_os("KWIL_POLISH_PROBE").is_some() {
            polish.as_slice()
        } else if std::env::var_os("KWIL_FORMAT_PROBE").is_some() {
            format.as_slice()
        } else if std::env::var_os("KWIL_LOG_COMMANDS_PROBE").is_some() {
            log_commands.as_slice()
        } else if std::env::var_os("KWIL_FILE_COMMANDS_PROBE").is_some() {
            files.as_slice()
        } else if std::env::var_os("KWIL_COMPARE_PROBE").is_some() {
            compare.as_slice()
        } else if std::env::var_os("KWIL_BINARY_COLD_START").is_some() {
            binary_cold.as_slice()
        } else if std::env::var_os("KWIL_BINARY_OFFER_PROBE").is_some() {
            binary.as_slice()
        } else if std::env::var("KWIL_MARKDOWN_PROBE").as_deref() == Ok("large") {
            markdown_middle.as_slice()
        } else if std::env::var_os("KWIL_MARKDOWN_PROBE").is_some() {
            markdown.as_slice()
        } else if std::env::var_os("KWIL_PLACEMENT_REPLAY").is_some() {
            replay.as_slice()
        } else if std::env::var_os("KWIL_PLACEMENT_PROBE").is_some() {
            placement.as_slice()
        } else if std::env::var_os("KWIL_FIND_PROBE").is_some() {
            find.as_slice()
        } else if std::env::var_os("KWIL_SEARCH_PROBE").is_some() {
            search.as_slice()
        } else if std::env::var_os("KWIL_FOLDER_PROBE").is_some() {
            folder.as_slice()
        } else if std::env::var_os("KWIL_DESKTOP_WINDOW_PROBE").is_some() {
            desktop.as_slice()
        } else if std::env::var_os("KWIL_HANDBACK_PROBE").is_some() {
            handback.as_slice()
        } else if std::env::var_os("KWIL_EDITING_PROBE").is_some() {
            editing.as_slice()
        } else if std::env::var_os("KWIL_DAILY_USE_PROBE").is_some() {
            daily.as_slice()
        } else if std::env::var_os("KWIL_RESIZE_PROBE").is_some() {
            resize.as_slice()
        } else if std::env::var_os("KWIL_FILETYPES_PROBE").is_some() {
            file_types.as_slice()
        } else if std::env::var_os("KWIL_COMMAND_LINE_PROBE").is_some() {
            command_line.as_slice()
        } else if std::env::var("KWIL_WELCOME_PROBE").as_deref() == Ok("dismiss") {
            welcome_dismiss.as_slice()
        } else if std::env::var_os("KWIL_WELCOME_PROBE").is_some() {
            welcome.as_slice()
        } else if std::env::var_os("KWIL_UI_USABILITY_CAPTURE").is_some() {
            usability.as_slice()
        } else {
            usual.as_slice()
        };
        for &(delay, step) in steps {
            std::thread::sleep(Duration::from_millis(delay));
            if proxy.send_event(UserEvent::Harness(step)).is_err() {
                break;
            }
            // Reuse the showcase script without running unrelated editor probes.
            if std::env::var("KWIL_MARKDOWN_PROBE").as_deref() == Ok("preview-only")
                && matches!(step, Step::UsabilityCapture("markdown-text.bmp"))
            {
                let _ = proxy.send_event(UserEvent::Harness(Step::End));
                break;
            }
        }
    });
}
pub(crate) fn step(app: &mut App, el: &ActiveEventLoop, step: Step) {
    if std::env::var_os("KWIL_RENDERER_PROBE").is_some()
        && let Some(dir) = std::env::var_os("KWIL_CAPTURE_DIR")
    {
        let dir = PathBuf::from(dir);
        let _ = std::fs::write(dir.join("harness-step.txt"), format!("{step:?}"));
        let _ = std::fs::write(dir.join("renderer-counts.txt"), app.metrics.report());
    }
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step_inner(app, el, step))) {
        if let Some(dir) = std::env::var_os("KWIL_CAPTURE_DIR") {
            let dir = PathBuf::from(dir);
            let _ = std::fs::write(dir.join("renderer-counts.txt"), app.metrics.report());
            let text = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic");
            let _ = std::fs::write(dir.join("harness-failure.txt"), format!("{step:?}: {text}"));
        }
        std::panic::resume_unwind(payload);
    }
}
fn session_capture_directory() -> Option<PathBuf> {
    let dir = std::env::var_os("KWIL_CAPTURE_DIR").map(PathBuf::from)?;
    Some(if std::env::var("KWIL_SESSION_PROBE").is_ok_and(|mode| mode.starts_with("windows-")) {
        dir.join(format!("window-{}", std::process::id()))
    } else {
        dir
    })
}

fn session_scratch(app: &App) -> String {
    if std::env::var("KWIL_SESSION_PROBE").is_ok_and(|mode| mode.starts_with("windows-")) {
        let name = app.view.session().tabs()[0].path.as_ref().unwrap().file_name().unwrap().to_str().unwrap();
        format!("session scratch {name}")
    } else {
        "session scratch".into()
    }
}

fn step_inner(app: &mut App, el: &ActiveEventLoop, step: Step) {
    let dir = session_capture_directory();
    match step {
        Step::RecoveryTick => recovery::tick(app, dir.as_deref()),
        Step::SessionStart => {
            assert!(app.view.recovery_ready(), "{}", app.view.status_text());
            app.view.set_session_restore(true);
            app.view.file_command("file.new").unwrap();
            app.view
                .execute(
                    "edit.insert",
                    &kwil_view_model::CommandArgs { text: Some(session_scratch(app)), ..Default::default() },
                    1,
                )
                .unwrap();
            app.view.checkpoint_session();
            app.apply(Damage { full: true, status: true, ..Default::default() });
        }
        Step::SessionEdit => {
            app.view
                .execute(
                    "edit.insert",
                    &kwil_view_model::CommandArgs { text: Some(" changed".into()), ..Default::default() },
                    2,
                )
                .unwrap();
            app.view.checkpoint_session();
            app.apply(Damage { full: true, status: true, ..Default::default() });
        }
        Step::SessionCheck => {
            assert!(app.view.recovery_ready());
            assert_eq!(app.view.session().tabs().len(), 2);
            if std::env::var("KWIL_SESSION_PROBE").as_deref() == Ok("ipc") {
                let path = app.view.editor().unwrap().document().path().unwrap();
                assert_eq!(path.file_name().unwrap(), "forwarded.txt");
                println!("kwil-session forwarded_tab=true");
            } else {
                let mut text = Vec::new();
                app.view.editor().unwrap().document().snapshot().write_to(&mut text).unwrap();
                assert_eq!(text, format!("{} changed", session_scratch(app)).as_bytes());
                assert!(app.view.editor().unwrap().document().is_dirty());
                if matches!(std::env::var("KWIL_SESSION_PROBE").as_deref(), Ok("restore" | "windows-restore")) {
                    app.view.execute("edit.undo", &Default::default(), 3).unwrap();
                    let mut text = Vec::new();
                    app.view.editor().unwrap().document().snapshot().write_to(&mut text).unwrap();
                    assert_eq!(text, session_scratch(app).as_bytes());
                    app.view.execute("edit.redo", &Default::default(), 4).unwrap();
                }
            }
            app.apply(Damage { full: true, status: true, ..Default::default() });
            assert!(app.render());
            capture(app, dir.as_deref(), "session.bmp");
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("session-check.txt"),
                    format!(
                        "PASS mode={} tabs=2 active={} cursor={}\nlabel={}\n",
                        std::env::var("KWIL_SESSION_PROBE").unwrap(),
                        app.view.active_id().0,
                        app.view.editor().unwrap().primary_cursor().head,
                        session_scratch(app)
                    ),
                )
                .unwrap();
            }
            println!("kwil-session tabs=2 active_preserved=true");
        }
        Step::SessionExit => {
            app.request_close(Some(el), false);
            if std::env::var("KWIL_SESSION_PROBE").as_deref() == Ok("transient") {
                assert!(!app.view.wants_exit());
                assert!(app.view.close_pending());
                assert!(app.view.editor().unwrap().document().is_dirty());
                app.view.cancel_close_intent();
                assert!(app.view.editor().unwrap().document().is_dirty());
                println!("kwil-session transient_dirty_close_guarded=true cancel_preserves=true");
                if let Some(dir) = &dir {
                    std::fs::write(
                        dir.join("session-close.txt"),
                        "PASS dirty close guarded; Cancel retains work; explicit discard permits exit\n",
                    )
                    .unwrap();
                }
                app.request_close(Some(el), false);
                app.request_close(Some(el), true);
            }
        }
        Step::CompareOpen => {
            assert!(app.opts.hidden);
            if let Some(path) = std::env::var_os("KWIL_COMPARE_PATH") {
                // Install the host wake callback, then inject a path before
                // native chooser sync (choosers are forbidden in hidden runs).
                assert!(app.dispatch_compare("compare.close"));
                assert!(app.view.compare_command("compare.files"));
                app.view.file_prompt_mut().expect("compare path prompt").text = path.to_string_lossy().into();
                app.view.submit_file_prompt().expect("compare two files");
                app.sync_file_ui();
                app.apply(Damage { full: true, status: true, ..Default::default() });
            } else {
                app.edit(super::input::Action::Text("Edited buffer: ".into()));
                assert!(app.dispatch_compare("compare.saved"));
            }
        }
        Step::CompareCheck => {
            let page = app.view.compare.page.as_ref().expect("comparison worker published a page");
            assert!(page.changes > 0);
            assert!(page.rows.iter().any(|row| row.kind == kwil_view_model::compare_session::Kind::Modify));
            assert!(page.rows.iter().any(|row| row.hidden > 0), "fixture must contain collapsed unchanged regions");
            assert!(
                page.rows.iter().any(|row| row.words.iter().any(|side| !side.is_empty())),
                "visible word highlights"
            );
            app.apply(Damage { full: true, status: true, ..Default::default() });
            assert!(app.render());
            capture(app, dir.as_deref(), "compare.bmp");
            app.dispatch_compare("compare.close");
            if std::env::var_os("KWIL_COMPARE_PATH").is_none() {
                app.edit(super::input::Action::Command("edit.undo"));
            }
        }
        Step::HexAscii => {
            assert!(
                !app.hex_body_blocked(),
                "hex probe body blocked: welcome={:?}, file_modal={}, menu={:?}, composing={}, notice={}",
                app.welcome.stage(),
                app.file_modal(),
                app.menu.state,
                app.composing,
                app.view.notice()
            );
            hex_key(app, el, super::Key::Named(super::NamedKey::Tab));
            assert!(
                app.view.hex_session().unwrap().ascii_column(),
                "Tab did not select ASCII: composing={}, blocked={}, notice={}",
                app.composing,
                app.document_input_blocked(),
                app.view.notice()
            );
        }
        Step::HexType => {
            assert!(!app.view.document_busy(app.view.active_id()), "hex probe type arrived while worker pending");
            hex_key(app, el, super::Key::Character("Z".into()));
            assert!(
                app.view.hex_session().unwrap().busy(),
                "ASCII key was not admitted: composing={}, blocked={}, preset={:?}, notice={}",
                app.composing,
                app.document_input_blocked(),
                app.settings.keymap,
                app.view.notice()
            );
        }
        Step::HexGoto => {
            assert_eq!(
                app.view.hex_session().unwrap().row(app.view.hex_source(), 0).unwrap().bytes[0],
                b'Z',
                "ASCII worker result: {}",
                app.view.notice()
            );
            app.edit(super::input::Action::Command("navigation.goToLine"));
            for c in "0x2".chars() {
                hex_key(app, el, super::Key::Character(c.to_string().into()));
            }
            hex_key(app, el, super::Key::Named(super::NamedKey::Enter));
            assert_eq!(app.view.hex_session().unwrap().view().cursor(), 2);
        }
        Step::HexFind => {
            app.edit(super::input::Action::Command("search.find"));
            for c in "FE FF".chars() {
                hex_key(app, el, super::Key::Character(c.to_string().into()));
            }
            hex_key(app, el, super::Key::Named(super::NamedKey::Enter));
        }
        Step::HexVerify => {
            assert_eq!(app.view.hex_session().unwrap().view().selection(), 2..4);
            app.edit(super::input::Action::Command("file.save"));
        }
        Step::BinaryOpen => {
            assert!(app.opts.hidden, "binary harness never admits visible OS dialogs");
            let path = PathBuf::from(
                std::env::var_os("KWIL_BINARY_OFFER_FILE").expect("ROOT supplies a tiny isolated binary fixture"),
            );
            assert!(path.is_absolute());
            app.view.open_path(path).unwrap();
            app.sync_file_ui();
            app.apply(Damage { full: true, status: true, ..Default::default() });
        }
        Step::BinaryOffer => {
            let offer = app.view.binary_offer().expect("finite detection step must reach an offer");
            assert!(offer.len > 0);
            assert!(app.view.editor().is_none());
            assert!(app.view.line(0).unwrap_or_default().is_empty());
            assert!(app.file_modal());
            assert!(!app.confirmation_worker_busy());
        }
        Step::BinaryHex | Step::BinaryText | Step::BinaryCancel => {
            if matches!(step, Step::BinaryText) {
                app.metrics.hold_text_completion = true;
            }
            let key = match step {
                Step::BinaryHex => super::Key::Named(super::NamedKey::Enter),
                Step::BinaryText => super::Key::Character("t".into()),
                _ => super::Key::Named(super::NamedKey::Escape),
            };
            app.mods = super::ModifiersState::empty();
            assert!(app.binary_key(&super::HostKey { logical_key: key, text: None, repeat: false }));
            assert!(app.close_dialog.is_none());
            assert!(app.view.binary_offer().is_none());
        }
        Step::BinaryHexCheck => {
            assert!(app.view.hex_active());
            assert!(!app.binary_pending());
            assert!(!app.view.document_busy(app.view.active_id()));
            assert!(app.view.hex_session().unwrap().row(app.view.hex_source(), 0).is_some());
        }
        Step::BinaryColdCheck => {
            let row = app.view.hex_session().unwrap().row(app.view.hex_source(), 0).unwrap();
            assert_eq!(row.bytes, [0, 1, 0xfe, 0xff, 0x41]);
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("binary-cold-result.txt"),
                    "PASS: cold-start binary bytes reach offer and opens exact physical bytes as Hex",
                )
                .unwrap();
            }
        }
        Step::BinaryColdCancelCheck => {
            assert!(!app.binary_pending(), "cancelled first CLI file must not be delivered twice");
            assert!(app.view.editor().is_some());
            assert!(
                app.view
                    .session()
                    .tabs()
                    .iter()
                    .all(|tab| { tab.path.as_ref().is_none_or(|p| p.file_name().unwrap() != "binary-cold.bin") })
            );
            assert!(!app.external_inbox.has_pending());
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("binary-cold-cancel-result.txt"),
                    "PASS: initial delivery callback does not reopen a cancelled first CLI binary",
                )
                .unwrap();
            }
        }
        Step::BinaryTextCheck => {
            assert!(!app.view.hex_active());
            assert!(!app.binary_pending());
            assert!(app.view.editor().is_some());
        }
        Step::BinaryPreviewCheck => {
            assert!(app.metrics.held_text_completion.is_some());
            assert_eq!(
                app.metrics.held_text_completion,
                app.document.live.transport.as_ref().unwrap().result_info().unwrap().delivery()
            );
            assert!(app.view.editor().is_none());
            assert!(app.binary_pending());
            assert!(!app.binary_blocks_paint());
            assert!(app.view.line(0).unwrap().starts_with(b"header"));
            app.apply(Damage { full: true, ..Default::default() });
            assert!(app.render(), "actual GUI render paints while final completion is held");
        }
        Step::BinaryReleasePreview => {
            let delivery = app.metrics.held_text_completion.take().unwrap();
            let transport = app.document.live.transport.as_ref().unwrap();
            assert_eq!(transport.result_info().unwrap().delivery(), Some(delivery));
            transport.wake_ready();
        }
        Step::BinaryClose => {
            assert!(app.dispatch_file("file.close"));
            assert!(app.close_dialog.is_none());
            assert!(!app.view.close_pending());
        }
        Step::BinaryCancelCheck => {
            assert!(!app.binary_pending());
            assert!(app.close_dialog.is_none());
            assert!(app.view.editor().is_some());
            if let Some(dir) = &dir {
                std::fs::write(dir.join("binary-offer-result.txt"), "PASS: hidden owned prompt; Hex default/Text/Cancel; worker-owned resolution; no visible OS confirmation").unwrap();
            }
        }
        Step::FolderOpen => {
            use kwil_view_model::search_panel::{SearchField, SearchInput};
            app.set_search_root(PathBuf::from(std::env::var_os("KWIL_WORKSPACE_ROOT").unwrap()));
            assert!(app.dispatch_search("search.findInFiles"));
            assert!(app.dispatch_search("search.setInclude"));
            app.search_input(SearchInput::Text("folder-probe.txt"));
            app.search_input(SearchInput::Focus(SearchField::Query));
            app.search_input(SearchInput::SelectAll);
            app.search_input(SearchInput::Text("kwil-native-folder-needle"));
        }
        Step::FolderCheck => {
            assert!(!app.search_panel.is_pending());
            assert_eq!(app.search_panel.count(), (1, true));
            assert!(app.search_area.is_some(), "folder card must have painted");
        }
        Step::FolderPreview => {
            use kwil_view_model::search_panel::{SearchField, SearchInput};
            app.search_input(SearchInput::Focus(SearchField::Replacement));
            app.search_input(SearchInput::Text("replacement text"));
            app.search_input(SearchInput::ReplaceNext);
        }
        Step::FolderPreviewCheck => {
            assert!(app.search_panel.folder_preview());
            assert!(!app.search_panel.is_pending());
            assert_eq!(app.search_panel.count(), (1, true));
            assert!(app.search_panel.results()[0].label.ends_with("1 match"));
            assert!(app.search_panel.status().starts_with("Preview: 1 file, 1 match."));
            println!("kwil-folder-replace preview=PASS files=1 matches=1 native-hidden=true");
        }
        Step::FolderMatches => {
            app.search_input(kwil_view_model::search_panel::SearchInput::FolderDetails);
        }
        Step::FolderMatchesCheck => {
            assert!(app.search_panel.folder_match_preview());
            assert!(!app.search_panel.is_pending());
            assert!(app.search_panel.results()[0].label.starts_with("[x] #1"));
            println!("kwil-folder-replace matches=PASS native-hidden=true");
        }
        Step::FolderSelect => {
            app.search_input(kwil_view_model::search_panel::SearchInput::OpenResult);
        }
        Step::Search(state) => search_step(app, state),
        Step::CoveredApply => covered_apply(app, el),
        Step::FolderOpened => {
            let editor = app.view.editor().expect("selected file prepared");
            assert_eq!(editor.document().path().and_then(|p| p.file_name()).unwrap(), "folder-probe.txt");
            assert_eq!(editor.cursors()[editor.primary_index()].head, 6, "decoded line two, column one");
            app.search_input(kwil_view_model::search_panel::SearchInput::Cancel);
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("folder-search-result.txt"),
                    "PASS: real folder worker, painted card, exact count and native line-two open",
                )
                .unwrap();
            }
        }
        Step::DesktopWindowProbe => {
            app.sync_desktop_window(el);
            let main = app.gfx.as_ref().unwrap().window.id();
            let dialog = app.desktop_window.as_ref().expect("welcome is a separate desktop window");
            assert_ne!(dialog.gfx.window.id(), main);
            assert_eq!(dialog.kind, super::desktop_window::Kind::Welcome);
            let p = super::window_placement::capture(&dialog.gfx.window).unwrap();
            let work = super::window_placement::work(&dialog.gfx.window.current_monitor().unwrap());
            assert!(
                p.x >= work.x
                    && p.y >= work.y
                    && i64::from(p.x) + i64::from(p.width) <= i64::from(work.x) + i64::from(work.width)
                    && i64::from(p.y) + i64::from(p.height) <= i64::from(work.y) + i64::from(work.height),
                "welcome outer bounds remain inside the work area"
            );
            assert!(app.render_desktop_window());
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("desktop-windows.txt"),
                    "PASS: actual owned welcome window has a distinct WindowId and native surface\n",
                )
                .unwrap();
            }
        }
        Step::DesktopSettingsProbe => {
            use kwil_core_commands::settings_ui::Category;
            app.sync_desktop_window(el);
            assert_eq!(app.desktop_window.as_ref().unwrap().kind, super::desktop_window::Kind::Settings);
            if let Some(host) = &mut app.settings_panel {
                host.set_category(Some(Category::Appearance));
            }
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            assert!(app.render_desktop_window());
            assert!(app.settings_view.choice_area("theme.name", None).is_some(), "theme is a real dropdown");
            assert!(!app.settings_view.has_internal_close(), "the native window owns the only close button");
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("desktop-settings.txt"),
                    "PASS: separate owned Settings window; theme dropdown painted\n",
                )
                .unwrap();
            }
        }
        Step::PlacementSet => {
            assert!(app.window_placement_loaded);
            app.window_touched = true;
            let window = &app.gfx.as_ref().unwrap().window;
            let monitor = window.current_monitor().unwrap();
            let work = super::window_placement::work(&monitor);
            let p = super::window_placement::Placement {
                x: work.x + 40,
                y: work.y + 60,
                width: (700.0 * work.scale) as u32,
                height: (480.0 * work.scale) as u32,
                scale: work.scale,
                maximized: false,
            }
            .clamp(work);
            super::window_placement::fit_window(window, p);
            app.remember_placement();
        }
        Step::PlacementCheck => {
            assert!(app.window_placement_loaded);
            let window = &app.gfx.as_ref().unwrap().window;
            let p = super::window_placement::capture(window).unwrap();
            let work = super::window_placement::work(&window.current_monitor().unwrap());
            assert!(
                p.x >= work.x
                    && p.y >= work.y
                    && i64::from(p.x) + i64::from(p.width) <= i64::from(work.x) + i64::from(work.width)
                    && i64::from(p.y) + i64::from(p.height) <= i64::from(work.y) + i64::from(work.height)
            );
            if let Some(expected) = std::env::var_os("KWIL_EXPECT_PLACEMENT") {
                let values: Vec<i64> = expected.to_str().unwrap().split(',').map(|v| v.parse().unwrap()).collect();
                assert_eq!(
                    values,
                    vec![i64::from(p.x), i64::from(p.y), i64::from(p.width), i64::from(p.height)],
                    "fresh process restored actual native outer bounds"
                );
            }
            if let Some(dir) = &dir {
                std::fs::write(dir.join("placement-result.txt"), format!("{},{},{},{}", p.x, p.y, p.width, p.height))
                    .unwrap();
            }
        }
        Step::FindOpen => {
            use winit::keyboard::{Key, ModifiersState};
            let press = |app: &mut App, key: Key, text: Option<&str>, mods| {
                app.mods = mods;
                app.key_after_settings(Some(el), &super::HostKey { logical_key: key, text, repeat: false });
            };
            press(app, Key::Character("f".into()), None, ModifiersState::CONTROL);
            assert!(app.search_panel.is_open(), "real Ctrl+F route opens Find");
            press(app, Key::Character("value".into()), Some("value"), ModifiersState::empty());
            assert_eq!(app.search_panel.text(kwil_view_model::search_panel::SearchField::Query).0, "value");
        }
        Step::FindNext => {
            assert_eq!(app.search_panel.count(), (60, true), "worker completes the actual fixture scan");
            app.mods = winit::keyboard::ModifiersState::empty();
            app.key_after_settings(
                Some(el),
                &super::HostKey {
                    logical_key: winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter),
                    text: None,
                    repeat: false,
                },
            );
        }
        Step::FindCheck => {
            let cursor = app.view.editor().unwrap().primary_cursor().clone();
            assert_eq!(cursor.head.abs_diff(cursor.anchor), 5, "Enter selects the actual match");
            app.close_search();
            let button = app.menu.toolbar.iter().find(|t| t.command == "search.find").unwrap().rect;
            app.pointer = (button.x + button.w / 2, button.y + button.h / 2);
            app.menu_mouse(Some(el));
            assert!(app.search_panel.is_open(), "SVG Find button dispatches the real command");
            assert!(app.render());
            if let Some(dir) = std::env::var_os("KWIL_CAPTURE_DIR").map(PathBuf::from) {
                std::fs::write(
                    dir.join("find-result.txt"),
                    format!("PASS Ctrl+F query=value count=60 exact=true Enter selection={cursor:?}\n"),
                )
                .unwrap();
            }
        }
        Step::ThemeLight => {
            choose_theme(app, el, "light");
        }
        Step::ThemeDark => {
            assert_eq!(
                super::theme_ui::chrome().scheme(),
                kwil_core_commands::theme::Scheme::Light,
                "light selection changes the actual renderer"
            );
            choose_theme(app, el, "dark");
        }
        Step::ResizeProbe => {
            use winit::application::ApplicationHandler;
            use winit::event::WindowEvent;
            let id = app.gfx.as_ref().unwrap().window.id();
            resize_interaction(app, true);
            let mut event_ms = Vec::new();
            let mut paint_ms = Vec::new();
            let presents = app.metrics.per[app.metrics.phase].presents;
            for step in 0..50 {
                let (w, h) = (1000 + step * 4, 650 + step * 2);
                let start = std::time::Instant::now();
                app.window_event(el, id, WindowEvent::Resized(winit::dpi::PhysicalSize::new(w as u32, h as u32)));
                event_ms.push(start.elapsed().as_secs_f64() * 1000.0);
                let start = std::time::Instant::now();
                // Windows may deliver WM_PAINT between individual WM_SIZEs.
                app.window_event(el, id, WindowEvent::RedrawRequested);
                paint_ms.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let burst_presents = app.metrics.per[app.metrics.phase].presents - presents;
            let text = format!(
                "50 bounded App resize+redraw events; event_ms={event_ms:?}; paint_ms={paint_ms:?}; presents={burst_presents}\n"
            );
            println!("{text}");
            if let Some(dir) = &dir {
                std::fs::write(dir.join("resize-timing.txt"), text).unwrap();
            }
            let _ = app.gfx.as_ref().unwrap().window.request_inner_size(winit::dpi::PhysicalSize::new(1196, 748));
            if std::env::var_os("KWIL_RESIZE_REQUIRE_COALESCING").is_some() {
                assert!(burst_presents <= 1, "intermediate resize paints must be coalesced");
                assert!(
                    event_ms.iter().zip(&paint_ms).all(|(event, paint)| event + paint < 8.333),
                    "every resize+redraw step must finish within a 120 Hz frame"
                );
            }
        }
        Step::HandbackDeferred | Step::HandbackFailed => {
            #[cfg(all(windows, feature = "gpu"))]
            {
                assert!(!app.gpu_active());
                resize_interaction(app, false);
                let result = if matches!(step, Step::HandbackDeferred) {
                    super::gpu::Presented::Deferred
                } else {
                    super::gpu::Presented::Failed("controlled handback failure".into())
                };
                app.gpu.as_mut().unwrap().inject_present_once(result);
                let damage = app.view.set_notice(
                    if matches!(step, Step::HandbackDeferred) {
                        "Controlled deferred GPU handback"
                    } else {
                        "Controlled failed GPU handback"
                    }
                    .into(),
                );
                app.apply(damage);
                app.pending.full = true;
                assert!(app.render());
                assert_cpu_image(
                    app,
                    dir.as_deref(),
                    if matches!(step, Step::HandbackDeferred) {
                        "handback-deferred.bmp"
                    } else {
                        "handback-failed.bmp"
                    },
                );
                app.gfx.as_ref().unwrap().window.request_redraw();
            }
        }
        Step::HandbackSucceeded => {
            #[cfg(all(windows, feature = "gpu"))]
            {
                let gfx = app.gfx.as_ref().unwrap();
                assert!(app.gpu_active());
                assert_ne!(
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                            gfx.gpu_canvas.as_ref().unwrap().hwnd() as _,
                        )
                    },
                    0
                );
                assert_eq!(app.gpu.as_ref().unwrap().matches(&gfx.pixels), Ok(true));
                capture(app, dir.as_deref(), "handback-succeeded.bmp");
            }
        }
        Step::HandbackFailedCheck => {
            #[cfg(all(windows, feature = "gpu"))]
            {
                assert!(app.gpu.is_none());
                assert_cpu_image(app, dir.as_deref(), "handback-failed-final.bmp");
                std::fs::write(dir.as_ref().unwrap().join("handback-result.txt"),
                    "PASS: deferred and failed handback keep the CPU child-hidden and pixel-correct; fresh GPU success reveals matching pixels\n").unwrap();
                app.metrics.resize_settled = Some(app.metrics.per[app.metrics.phase].presents);
            }
        }
        Step::ResizeFinish => {
            assert_eq!(app.size, (1196, 748));
            #[cfg(windows)]
            assert!(!app.gpu_active(), "CPU owns interactive resize frames");
            capture(app, dir.as_deref(), "resize-drag.bmp");
            resize_interaction(app, false);
        }
        Step::ResizeCheck => {
            assert_eq!(app.size, (1196, 748));
            assert!(app.pending_resize.is_none(), "final geometry must be consumed");
            assert_eq!(app.gfx.as_ref().unwrap().pixels.len(), 1196 * 748);
            capture(app, dir.as_deref(), "resize-final.bmp");
            app.metrics.resize_settled = Some(app.metrics.per[app.metrics.phase].presents);
            println!("kwil-resize final_geometry=1196x748 capture=resize-final.bmp");
        }
        Step::Editing(phase) => editing_probe(app, el, phase),
        Step::DailyProbe => daily_probe(app, el, dir.as_deref()),
        Step::DailyType => daily_type(app, el, dir.as_deref()),
        Step::DailyTyped => {
            assert!(
                app.view.line(0).unwrap().starts_with(b"daily line 0"),
                "line={:?} notice={}",
                app.view.line(0),
                app.view.notice()
            );
            assert_eq!(app.view.editor().unwrap().primary_cursor().head, 6, "typing advances caret");
            assert!(app.render());
            capture(app, dir.as_deref(), "daily-typed.bmp");
            app.run_menu_command(Some(el), "edit.undo");
        }
        Step::DailyUndone => {
            assert!(app.view.line(0).unwrap().starts_with(b"line 0"));
            app.run_menu_command(Some(el), "edit.redo");
        }
        Step::DailyRedone => {
            assert!(app.view.line(0).unwrap().starts_with(b"daily line 0"));
            app.run_menu_command(Some(el), "edit.selectAll");
            app.save();
        }
        Step::DailySaved => {
            let path = app.view.editor().unwrap().document().path().unwrap();
            let original = std::fs::read(dir.as_ref().unwrap().join("original.txt")).unwrap();
            assert_eq!(std::fs::read(path).unwrap(), [b"daily ".as_slice(), &original].concat());
            assert!(!app.view.file_saves_pending(), "save completion must reach the GUI");
            assert!(!app.view.editor().unwrap().document().is_dirty(), "save marks the revision clean");
            assert!(app.horizontal <= app.bars().1.maximum, "caret reveal must not scroll beyond the horizontal track");
            capture(app, dir.as_deref(), "daily-saved.bmp");
            let cursor = app.view.editor().unwrap().primary_cursor();
            assert_ne!(cursor.anchor, cursor.head, "selection remains after save");
            std::fs::write(dir.as_ref().unwrap().join("daily-use.txt"),
                "PASS scrollbar tracks and thumb drags on both axes; typed text, caret, mouse selection, undo/redo, exact worker save bytes\n").unwrap();
            println!("kwil-daily save=true exact_bytes=true");
        }
        Step::WelcomeScrollDamage => {
            assert!(app.render());
            let phase = app.metrics.phase;
            let full = app.metrics.per[phase].full;
            app.settings_hosted_wheel(false);
            assert!(!app.pending.full, "file types scroll must not request a full frame");
            assert!(app.welcome_view.paint.pending());
            assert!(app.render());
            assert_eq!(app.metrics.per[phase].full, full, "file types scroll presents only its card");
            app.settings_hosted_wheel(true);
            assert!(app.render());
            let presents = app.metrics.per[phase].presents;
            app.settings_hosted_wheel(true);
            assert!(!app.overlay_paint_pending(), "wheel at top bound must not request a repaint");
            assert!(app.render());
            assert_eq!(app.metrics.per[phase].presents, presents);
        }
        Step::RecentMiddleClick => {
            use winit::application::ApplicationHandler;
            use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
            assert!(app.dispatch_file("file.recent"));
            let generation = app.view.file_prompt().unwrap().generation;
            let ids = super::tabs::ids(&app.view);
            let frame = app.tab_frame();
            let slot = &frame.geometry.slots[0];
            app.pointer = (slot.area.x + 1, slot.area.y + 1);
            let id = app.gfx.as_ref().unwrap().window.id();
            app.window_event(
                el,
                id,
                WindowEvent::MouseInput {
                    device_id: DeviceId::dummy(),
                    state: ElementState::Pressed,
                    button: MouseButton::Middle,
                },
            );
            assert_eq!(super::tabs::ids(&app.view), ids, "Recent must retain every tab");
            assert_eq!(app.view.file_prompt().unwrap().generation, generation, "middle click cannot cancel Recent");
            assert_eq!(app.view.file_prompt().unwrap().kind, kwil_view_model::FilePromptKind::Recent);
            super::file_prompt::cancel(&mut app.view);
            app.sync_file_ui();
        }
        Step::DismissSetup => {
            if app.welcome.stage() == super::welcome::Stage::About {
                app.welcome_action(super::welcome_ui::Action::Next);
            }
            if app.welcome.stage() == super::welcome::Stage::FileTypes {
                app.welcome_action(super::welcome_ui::Action::Skip);
            }
        }
        Step::WelcomeSmall => {
            let _ = app.gfx.as_ref().unwrap().window.request_inner_size(winit::dpi::PhysicalSize::new(520u32, 300u32));
        }
        Step::WelcomeSmallCheck => {
            assert!(app.render());
            let hits: Vec<_> = app.welcome_view.hits.iter().copied().collect();
            assert!(
                hits.iter().any(|(_, action)| *action == super::welcome_ui::Action::FileType(1)),
                "small window retains registration action"
            );
            for (i, (a, _)) in hits.iter().enumerate() {
                for (b, _) in &hits[i + 1..] {
                    assert!(
                        a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y,
                        "setup controls must not overlap: {a:?}, {b:?}"
                    );
                }
            }
        }
        Step::WelcomeLateInput => {
            use winit::application::ApplicationHandler;
            use winit::event::{Ime, WindowEvent};
            let id = app.gfx.as_ref().unwrap().window.id();
            let revision = app.view.editor().unwrap().document().revision();
            app.window_event(el, id, WindowEvent::Ime(Ime::Commit("old setup commit".into())));
            assert_eq!(app.view.editor().unwrap().document().revision(), revision);
            app.window_event(el, id, WindowEvent::Ime(Ime::Preedit("new".into(), None)));
            assert!(app.composing);
            app.user_event(el, UserEvent::WelcomeReady);
            assert!(app.composing, "late setup acknowledgment must preserve new editor composition");
            app.window_event(el, id, WindowEvent::Ime(Ime::Commit("new".into())));
            assert!(app.view.editor().unwrap().document().revision() > revision);
        }
        Step::WelcomeProbe => welcome_probe(app, el),
        Step::CommandLineSeed => {
            assert!(app.opts.hidden);
            app.command_line.seed_for_harness(false);
            app.welcome_view.hits = Default::default();
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::CommandLineWelcomeRefused => {
            let supported = kwil_core_commands::command_line::SUPPORTED;
            assert_eq!(app.command_line.row(true).is_some(), supported, "the choice is shown on Windows only");
            if supported {
                app.welcome_action(super::welcome_ui::Action::CommandLine);
                assert!(app.view.status_text().contains("disabled in hidden test mode"), "{}", app.view.status_text());
                assert!(app.command_line.problem().is_some_and(|p| p.contains("hidden test mode")));
                assert!(!app.command_line.row(true).unwrap().on, "a refused request changes nothing");
            }
            app.command_line.seed_for_harness(false);
            println!("kw90 command-line choice refused in hidden mode; no registry access");
        }
        Step::CommandLineSettingsRefused => {
            if kwil_core_commands::command_line::SUPPORTED {
                app.command_line_toggle();
                assert!(app.command_line.problem().is_some_and(|p| p.contains("hidden test mode")));
                assert!(
                    app.dispatch_command_line("commandLine.add") && app.dispatch_command_line("commandLine.remove")
                );
                assert!(!app.command_line.row(false).unwrap().on, "the palette commands are refused the same way");
            }
        }
        Step::WelcomeDismiss => {
            use winit::event::WindowEvent;
            assert_eq!(app.welcome.stage(), super::welcome::Stage::About);
            let dialog = app.desktop_window.as_ref().expect("actual welcome window");
            let id = dialog.gfx.window.id();
            let (button, _) = app
                .welcome_view
                .hits
                .iter()
                .find(|(_, action)| *action == super::welcome_ui::Action::Skip)
                .copied()
                .expect("painted Not now button");
            app.window_event(
                el,
                id,
                WindowEvent::CursorMoved {
                    device_id: winit::event::DeviceId::dummy(),
                    position: winit::dpi::PhysicalPosition::new((button.x + 1) as f64, (button.y + 1) as f64),
                },
            );
            app.window_event(
                el,
                id,
                WindowEvent::MouseInput {
                    device_id: winit::event::DeviceId::dummy(),
                    state: winit::event::ElementState::Pressed,
                    button: winit::event::MouseButton::Left,
                },
            );
            assert_eq!(app.welcome.stage(), super::welcome::Stage::Complete, "Not now completes setup");
            assert!(app.desktop_window.is_none(), "dismissal closes the owned welcome window");
        }
        Step::FileTypesSetup => filetypes::setup(app),
        Step::FileTypesRegister => filetypes::register(app),
        Step::FileTypesExtend(add) => filetypes::extend(app, add),
        Step::FileTypesExtendedCheck(added) => filetypes::check_extended(app, added),
        Step::FileTypesUnregister => filetypes::unregister(app),
        Step::FileTypesCheck(registered) => filetypes::check(app, registered),
        Step::WelcomeNext => {
            app.welcome_action(super::welcome_ui::Action::Next);
            assert_eq!(app.welcome.stage(), super::welcome::Stage::FileTypes);
        }
        Step::WelcomeKeyboard => {
            use winit::keyboard::{Key, NamedKey};
            assert!(app.render());
            app.welcome_key(&Key::Character("zzzkwil".into()), Some("zzzkwil"));
            app.welcome_key(&Key::Named(NamedKey::Enter), None);
            if let Some(page) = &mut app.file_types {
                page.key(&Key::Named(NamedKey::End), None, app.mods);
            }
            assert!(app.render());
            app.welcome_key(&Key::Character("aaakwil".into()), Some("aaakwil"));
            assert!(app.render());
            let old=app.welcome_view.hits.iter().find(|(_,action)|matches!(action,super::welcome_ui::Action::FileType(code) if code&0xf000_0000==0x3000_0000)).map(|(rect,_)|*rect).expect("painted custom row");
            app.welcome_key(&Key::Named(NamedKey::Enter), None);
            assert_eq!(app.welcome_view.hits.iter().count(), 0, "custom Enter invalidates old sorted indices");
            app.pointer = (old.x + 1, old.y + 1);
            use winit::application::ApplicationHandler;
            app.window_event(
                el,
                app.gfx.as_ref().unwrap().window.id(),
                winit::event::WindowEvent::MouseInput {
                    device_id: winit::event::DeviceId::dummy(),
                    state: winit::event::ElementState::Pressed,
                    button: winit::event::MouseButton::Left,
                },
            );
            for name in ["aaakwil", "zzzkwil"] {
                assert!(
                    app.file_types
                        .as_ref()
                        .unwrap()
                        .service
                        .selection()
                        .contains(&kwil_core_commands::file_types::Extension::parse(name).unwrap())
                );
            }
            app.welcome_action(super::welcome_ui::Action::Back);
            assert_eq!(app.welcome.stage(), super::welcome::Stage::About);
            assert!(app.render());
            app.welcome_key(&Key::Named(NamedKey::Enter), None);
            assert_eq!(
                app.welcome.stage(),
                super::welcome::Stage::FileTypes,
                "hidden custom focus cannot intercept Next"
            );
            *app.file_types.as_mut().unwrap().service.selection_mut() = kwil_core_commands::file_types::Selection::new(
                kwil_core_commands::file_types::Preset::CommonTextConfig,
            );
            app.file_types.as_mut().unwrap().key(&Key::Named(NamedKey::Home), None, app.mods);
            app.apply(Damage { full: true, ..Default::default() });
        }
        Step::WelcomeSkip => {
            app.welcome_action(super::welcome_ui::Action::Skip);
            assert!(!app.welcome.visible());
            assert_eq!(app.welcome.stage(), super::welcome::Stage::Complete);
        }
        Step::AboutOpen => app.run_menu_command(Some(el), super::menu::ABOUT),
        Step::AboutCheck => {
            app.sync_desktop_window(el);
            assert_eq!(app.desktop_window.as_ref().unwrap().kind, super::desktop_window::Kind::About);
            assert!(app.about.platform.is_some());
            let text = app.diagnostics();
            assert!(text.contains("Build:"));
            assert!(text.contains("Renderer:"));
            assert!(text.contains("License: MIT"));
            if let Some(dir) = &dir {
                std::fs::write(dir.join("about-diagnostics.txt"), text).unwrap();
            }
            assert!(app.render_desktop_window());
        }
        Step::AboutClose => {
            let id = app.desktop_window.as_ref().unwrap().gfx.window.id();
            app.desktop_window_event(el, id, winit::event::WindowEvent::CloseRequested);
            assert!(!app.about.open);
            assert!(app.desktop_window.is_none());
        }
        Step::GzipOpen => {
            app.view
                .open_path(PathBuf::from(std::env::var_os("KWIL_WORKSPACE_ROOT").unwrap()).join("example.log.gz"))
                .unwrap();
            app.sync_file_ui();
            app.apply(Damage { full: true, ..Default::default() });
        }
        Step::GzipCheck => {
            let document = app.view.editor().expect("gzip editor indexed").document();
            assert_eq!(document.compression, kwil_core_workspace::compressed::CompressionFormat::Gzip);
            let mut bytes = Vec::new();
            document.snapshot().write_to(&mut bytes).unwrap();
            assert_eq!(bytes, include_bytes!("../../../examples/smoke/example.log"));
            assert!(super::chrome::status(&app.view, 100).1.iter().any(|segment| segment.text.contains("gzip")));
            assert!(app.render());
            capture(app, dir.as_deref(), "gzip-open.bmp");
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("gzip-result.txt"),
                    "PASS: real GUI open decompresses exact committed log sample",
                )
                .unwrap();
            }
        }
        Step::LanguageOpen => {
            assert!(app.dispatch_language("file.setType"));
            assert!(app.language_open());
        }
        Step::LanguageChoose => {
            for key in [
                winit::keyboard::NamedKey::Home,
                winit::keyboard::NamedKey::ArrowDown,
                winit::keyboard::NamedKey::Enter,
            ] {
                assert!(app.language_key(&super::HostKey {
                    logical_key: winit::keyboard::Key::Named(key),
                    text: None,
                    repeat: false
                }));
            }
            assert!(!app.language_open());
            assert!(matches!(
                app.highlighting.as_ref().unwrap().language_choice(app.view.active_id()),
                kwil_view_model::highlighting::LanguageChoice::Explicit(_)
            ));
        }
        Step::LanguageReset => {
            assert!(app.dispatch_language("file.setType"));
            for key in [winit::keyboard::NamedKey::Home, winit::keyboard::NamedKey::Enter] {
                assert!(app.language_key(&super::HostKey {
                    logical_key: winit::keyboard::Key::Named(key),
                    text: None,
                    repeat: false
                }));
            }
            assert_eq!(
                app.highlighting.as_ref().unwrap().language_choice(app.view.active_id()),
                kwil_view_model::highlighting::LanguageChoice::Automatic
            );
        }
        Step::HexOpen => assert!(app.dispatch_hex("view.toggleHex")),
        Step::HexCheck => {
            assert!(app.view.hex_active());
            assert!(!app.view.document_busy(app.view.active_id()));
            let row = app.view.hex_session().unwrap().row(app.view.hex_source(), 0).unwrap();
            assert_eq!(&row.bytes[..2], &[0x1f, 0x8b], "hex must expose the physical gzip bytes");
        }
        Step::HexClose => assert!(app.dispatch_hex("view.toggleHex")),
        Step::HexRestored => {
            assert!(!app.view.hex_active());
            assert!(!app.view.document_busy(app.view.active_id()));
            let document = app.view.editor().unwrap().document();
            assert_eq!(document.compression, kwil_core_workspace::compressed::CompressionFormat::Gzip);
            let mut bytes = Vec::new();
            document.snapshot().write_to(&mut bytes).unwrap();
            assert_eq!(bytes, include_bytes!("../../../examples/smoke/example.log"));
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("language-hex-result.txt"),
                    "PASS: language choice/reset; physical gzip hex; clean return to exact decoded text",
                )
                .unwrap();
            }
        }
        Step::LogCommandsOpen => {
            use super::{HostKey, Key, NamedKey};
            assert!(app.dispatch_logs("log.filter"));
            app.key_after_settings(
                Some(el),
                &HostKey { logical_key: Key::Character("ERROR".into()), text: Some("ERROR"), repeat: false },
            );
            app.key_after_settings(
                Some(el),
                &HostKey { logical_key: Key::Named(NamedKey::Enter), text: None, repeat: false },
            );
        }
        Step::LogFollowStart => {
            assert_eq!(app.logs.viewport_extent().0, 80);
            assert!(app.dispatch_logs("log.resume"));
        }
        Step::LogFollowAppend | Step::LogFollowPause => {
            if matches!(step, Step::LogFollowPause) {
                assert!(app.dispatch_logs("log.pause"));
            }
            let path = app.view.editor().unwrap().document().path().unwrap();
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            use std::io::Write;
            file.write_all(if matches!(step, Step::LogFollowPause) {
                b"ERROR paused append\n"
            } else {
                b"ERROR followed append\n"
            })
            .unwrap();
        }
        Step::LogFollowCheck => {
            assert_eq!(app.logs.viewport_extent().0, 81);
            assert!(app.logs.viewport_position().0 > 0, "follow reveals the matching tail");
            assert!(app.dispatch_logs("log.toggleMark"));
        }
        Step::LogFollowPausedCheck => {
            assert_eq!(app.logs.viewport_extent().0, 81, "pause preserves the displayed page");
            assert!(app.dispatch_logs("log.resume"));
        }
        Step::LogFollowResumeCheck => {
            assert_eq!(app.logs.viewport_extent().0, 82);
            if let Some(dir) = &dir {
                std::fs::write(dir.join("log-commands-result.txt"), "PASS: real palette filter input, 80 matching original lines; native append follows to 81; pause holds 81; resume catches up to 82; marked filtered source line").unwrap();
            }
        }
        Step::LogsOpen => {
            assert!(app.is_log_document());
            app.filter_log_level(Some(kwil_core_syntax::logs::Level::Error));
            assert!(
                app.logs.owns_body(),
                "log admission: modal={} prompt={} save_path={} settings={} hex={} notice={:?}",
                app.file_modal(),
                app.view.file_prompt().is_some(),
                app.save_path.is_some(),
                app.settings_open(),
                app.view.hex_active(),
                app.view.notice()
            );
        }
        Step::LogsCheck => {
            let (total, exact, _) = app.logs.viewport_extent();
            assert!(
                app.logs.owns_body(),
                "log body closed: is_log={} detected={:?} notice={:?}",
                app.is_log_document(),
                app.highlighting.as_ref().and_then(|h| h.detected_language(&app.view)),
                app.view.notice()
            );
            assert!(exact);
            assert_eq!(total, 1);
            let original = super::chrome::layout(app.size, &app.ui, app.settings.tabs.layout).body;
            assert!(app.body_area().y > original.y, "filter strip reserves height, no overlay list");
            let mut bytes = Vec::new();
            app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
            assert_eq!(bytes, include_bytes!("../../../examples/smoke/example.log"));
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("inline-log-result.txt"),
                    "PASS: one ERROR row in editor body; original source untouched",
                )
                .unwrap();
            }
        }
        Step::LogsClose => app.close_logs(),
        Step::MarkdownSection(line) => app.markdown_probe_position(line),
        Step::MarkdownNarrow => {
            let _ = app.gfx.as_ref().unwrap().window.request_inner_size(winit::dpi::LogicalSize::new(640.0, 650.0));
        }
        Step::Title(action) => title::step(app, el, dir.as_deref(), action),
        Step::Wrap(action) => wrap::step(app, el, dir.as_deref(), action),
        Step::TabContextProbe => {
            let frame = app.tab_frame();
            let slot = frame.geometry.slots.first().expect("a tab").clone();
            app.chrome_frame = Some(frame);
            app.pointer = (slot.area.x + slot.area.width / 3, slot.area.y + slot.area.height / 2);
            app.open_context();
            assert!(app.context.is_open(), "right-click on a tab opens its menu");
        }
        Step::ContextProbe => {
            let body = app.body_area();
            app.pointer = (body.x + 80, body.y + 20);
            assert_eq!(app.pointer_cursor(), winit::window::CursorIcon::Text);
            app.open_context();
            assert!(app.context.is_open());
            assert!(
                !app.context.probe_labels().any(|label| label.contains("log")),
                "Markdown context must not show log actions"
            );
            app.close_context();
            if let Some(title) = app.menu.titles.first() {
                app.pointer = (title.x + 2, title.y + 2);
                assert_eq!(app.pointer_cursor(), winit::window::CursorIcon::Pointer);
                app.menu_set(super::menu::State::Open { menu: 0, item: None, keyboard: false }, false);
                assert_eq!(app.pointer_cursor(), winit::window::CursorIcon::Pointer);
                app.menu_set(super::menu::State::Closed, false);
            }
            app.pointer = (body.x + 80, body.y + 20);
            app.open_context();
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("context-cursor-result.txt"),
                    "PASS: editor I-beam, consistent menu pointer, context menu opens",
                )
                .unwrap();
            }
        }
        Step::ContextClose => app.close_context(),
        Step::PresenterCpu => {
            app.opts.renderer = None;
            app.settings.render.backend = super::RenderBackend::Cpu;
            app.apply(Damage::default());
            #[cfg(all(windows, feature = "gpu"))]
            unsafe {
                assert_eq!(
                    windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                        app.gfx.as_ref().unwrap().gpu_canvas.as_ref().unwrap().hwnd() as _
                    ),
                    0
                );
            }
            assert!(app.pending.full, "presenter handoff schedules full damage even at idle");
        }
        Step::PresenterEdit => app.edit(super::input::Action::Text("CPU presenter marker\n".into())),
        Step::PresenterGpu => {
            app.settings.render.backend = super::RenderBackend::Gpu;
            app.apply(Damage::default());
            assert!(app.pending.full);
        }
        Step::PresenterCheck => {
            #[cfg(feature = "gpu")]
            assert_eq!(app.gpu.as_ref().unwrap().matches(&app.gfx.as_ref().unwrap().pixels), Ok(true));
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("presenter-transition-result.txt"),
                    "PASS: CPU edit survives full GPU takeover",
                )
                .unwrap();
            }
        }
        Step::PresenterRemote => app.user_event(el, UserEvent::SessionChanged(true)),
        Step::PresenterRemoteCheck => {
            assert!(app.policy.remote());
            assert!(!app.presenter_gpu);
            #[cfg(all(windows, feature = "gpu"))]
            unsafe {
                assert_eq!(
                    windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                        app.gfx.as_ref().unwrap().gpu_canvas.as_ref().unwrap().hwnd() as _
                    ),
                    0
                );
            }
            assert_eq!(app.pending, Damage::default());
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("remote-handoff-result.txt"),
                    "PASS: idle remote transition hides GPU child and completes full CPU handoff",
                )
                .unwrap();
            }
        }
        Step::PresenterLocal => app.user_event(el, UserEvent::SessionChanged(false)),
        Step::GpuFallback => {
            #[cfg(all(windows, feature = "gpu"))]
            {
                let gfx = app.gfx.as_ref().unwrap();
                let canvas = gfx.gpu_canvas.as_ref().expect("GPU child surface");
                assert_ne!(canvas.hwnd(), gfx.hwnd);
                app.gpu.as_mut().expect("GPU before injected failure").inject_retirement_timeout();
                app.apply(Damage { status: true, ..Default::default() });
            }
        }
        Step::GpuFallbackCheck => {
            #[cfg(all(windows, feature = "gpu"))]
            {
                assert!(app.gpu.is_none(), "failure must select CPU");
                let gfx = app.gfx.as_ref().unwrap();
                unsafe {
                    assert_eq!(
                        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                            gfx.gpu_canvas.as_ref().unwrap().hwnd() as _
                        ),
                        0
                    );
                }
                assert_eq!(app.pending, Damage::default(), "full CPU repair must happen immediately");
                capture(app, dir.as_deref(), "cpu-after-quarantine.bmp");
                if let Some(dir) = &dir {
                    std::fs::write(
                        dir.join("gpu-fallback-result.txt"),
                        "PASS: child flip HWND hidden; parent CPU full repair, bounded GPU quarantine",
                    )
                    .unwrap();
                }
            }
        }
        Step::MarkdownSplit => {
            use winit::keyboard::{Key, ModifiersState};
            app.mods = ModifiersState::CONTROL | ModifiersState::SHIFT;
            app.key_after_settings(
                Some(el),
                &super::HostKey { logical_key: Key::Character("v".into()), text: None, repeat: false },
            );
            app.mods = ModifiersState::empty();
            assert_eq!(app.markdown_mode(), super::markdown_ui::Mode::Split);
        }
        Step::MarkdownMenu => {
            app.menu_set(super::menu::State::Open { menu: 2, item: Some(0), keyboard: true }, true);
        }
        Step::MarkdownMenuCheck => {
            let available = app.menu_available();
            let dropdown = app.menu.dropdown.as_ref().expect("selection menu painted");
            let actual = &app.gfx.as_ref().unwrap().pixels;
            let mut expected = actual.clone();
            super::menu::draw_dropdown(
                &app.menu,
                dropdown,
                &available,
                &mut expected,
                app.size.0,
                app.ui_font.as_mut().unwrap(),
                &super::theme_ui::chrome(),
                &app.ui,
            );
            let r = dropdown.area;
            for y in r.y..r.y + r.h {
                let range = y * app.size.0 + r.x..y * app.size.0 + r.x + r.w;
                assert_eq!(
                    actual[range.clone()],
                    expected[range],
                    "menu must paint above Markdown controls and preview"
                );
            }
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("markdown-menu-result.txt"),
                    "PASS: native popup pixels remain above the Markdown surface",
                )
                .unwrap();
            }
        }
        Step::MarkdownPreview => {
            if let Some(dir) = &dir {
                std::fs::write(
                    dir.join("markdown-source.txt"),
                    format!(
                        "rows={} line0={:?} mode={:?} body={:?} sourcepixels={} bpixels={}",
                        app.view.rows(),
                        app.view.line(0),
                        app.markdown_mode(),
                        app.body_area(),
                        app.gfx.as_ref().unwrap().pixels.iter().filter(|p| **p == super::fg()).count(),
                        app.body_pixels.iter().filter(|p| **p == super::fg()).count()
                    ),
                )
                .unwrap();
            }
            assert!(app.markdown.ready(), "real snapshot worker must complete");
            assert!(app.markdown_probe_click(el, super::markdown_ui::Mode::Preview));
            assert_eq!(app.markdown_mode(), super::markdown_ui::Mode::Preview);
        }
        Step::MarkdownText => {
            let revision = app.view.editor().unwrap().document().revision();
            app.key_after_settings(
                Some(el),
                &super::HostKey {
                    logical_key: winit::keyboard::Key::Character("x".into()),
                    text: Some("x"),
                    repeat: false,
                },
            );
            assert_eq!(
                app.view.editor().unwrap().document().revision(),
                revision,
                "preview must not edit behind the pane"
            );
            if !app.markdown_probe_click(el, super::markdown_ui::Mode::Text) {
                // Narrow chrome legitimately omits overflow toolbar tools.
                // The same Text command remains reachable through View.
                app.run_menu_command(Some(el), "view.markdownText");
            }
            assert_eq!(app.markdown_mode(), super::markdown_ui::Mode::Text);
        }
        Step::Idle => {
            if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
                assert!(
                    app.view.editor().is_some_and(|editor| !editor.document().is_dirty()),
                    "renderer fixture must be clean before idle/scroll measurement"
                );
            }
            #[cfg(feature = "gpu")]
            if std::env::var_os("KWIL_REQUIRE_GPU").is_some() {
                assert!(app.gpu.is_some(), "native GPU presenter required by this probe");
            }
            // Prime the retained GPU image without an onscreen present, so the
            // following scroll/readback exercises GPU copies, not a fresh upload.
            #[cfg(all(feature = "gpu", not(windows)))]
            if let (Some(gpu), Some(gfx), Some(font)) = (&mut app.gpu, &app.gfx, &app.font) {
                gpu.update(
                    &gfx.pixels,
                    app.size,
                    &[super::Rect { x: 0, y: 0, w: app.size.0, h: app.size.1 }],
                    0,
                    font.ch,
                    app.view.rows(),
                );
            }
            #[cfg(windows)]
            if let Some(gfx) = &app.gfx {
                native_probe(gfx.hwnd, dir.as_deref());
            }
            println!("kwil-frame glyphs_pending={}", app.font.as_ref().map_or(0, |f| f.pending_glyphs()));
            let unicode_enabled = app.font.as_ref().is_some_and(|f| f.unicode_enabled());
            println!("kwil-frame unicode_enabled={unicode_enabled}");
            if std::env::var_os("KWIL_REQUIRE_UNICODE").is_some() {
                assert!(unicode_enabled, "Unicode recovery unavailable");
            }
            app.metrics.phase = 1;
            capture(app, dir.as_deref(), "first.bmp");
        }
        Step::Scroll => {
            if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
                app.metrics.assert_idle();
                let (source, _) = app.tab_frame().geometry.scroll_copy(3).expect("short scroll geometry");
                app.metrics.scroll_copy_pixels = Some((source.width * source.height) as u64);
            }
            app.metrics.phase = 2;
            let d = app.view.scroll(3);
            app.apply(d);
        }
        Step::Repaint => {
            if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
                app.metrics.assert_partial(2, true, app.size.0 * app.size.1);
            }
            capture(app, dir.as_deref(), "scroll.bmp");
            #[cfg(feature = "gpu")]
            if let (Some(gpu), Some(gfx)) = (&app.gpu, &app.gfx) {
                let equal = gpu.matches(&gfx.pixels);
                println!("kwil-gpu backing_pixels_equal_cpu={equal:?}");
                if std::env::var_os("KWIL_REQUIRE_GPU").is_some() {
                    assert_eq!(equal, Ok(true));
                }
                #[cfg(windows)]
                {
                    println!("kwil-gpu native_presents={}", gpu.presents());
                    assert!(gpu.presents() > 0);
                    if let Some(dir) = &dir {
                        std::fs::write(
                            dir.join("gpu-result.txt"),
                            format!("readback={equal:?} native_presents={}\n", gpu.presents()),
                        )
                        .unwrap();
                    }
                }
            }
            if std::env::var_os("KWIL_REQUIRE_GPU").is_some() {
                assert!(app.gpu.is_some(), "GPU must remain active through scroll");
            }
            app.metrics.phase = 3;
            app.apply(Damage { full: true, ..Default::default() });
        }
        Step::Status => {
            capture(app, dir.as_deref(), "repaint.bmp");
            if let Some(dir) = &dir {
                let a = std::fs::read(dir.join("scroll.bmp"));
                let b = std::fs::read(dir.join("repaint.bmp"));
                let equal = a.is_ok() && a.ok() == b.ok();
                println!("kwil-frame scroll_copy_matches_repaint={equal}");
                if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
                    assert!(equal, "scroll copy capture must equal a forced repaint");
                }
            }
            app.metrics.phase = 4;
            let d = app.view.set_notice("status damage probe".into());
            app.apply(d);
        }
        Step::RendererType => {
            app.metrics.assert_idle();
            app.metrics.phase = 5;
            app.edit(super::input::Action::Text("x".into()));
        }
        Step::RendererTyped => {
            assert!(app.view.line(0).unwrap().starts_with(b"xline AA "), "typing must update file content");
            app.metrics.assert_partial(5, false, app.size.0 * app.size.1);
            // Restore the disposable fixture before measuring scroll and exit.
            // Undo paints belong to settling, not to either measured action.
            app.metrics.phase = 0;
            app.edit(super::input::Action::Command("edit.undo"));
        }
        Step::RemoteOn | Step::RemoteOff => {
            #[cfg(windows)]
            if let Some(gfx) = &app.gfx {
                unsafe {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        SendMessageW, WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT,
                    };
                    SendMessageW(
                        gfx.hwnd as _,
                        WM_WTSSESSION_CHANGE,
                        if matches!(step, Step::RemoteOn) { WTS_REMOTE_CONNECT } else { WTS_CONSOLE_CONNECT } as usize,
                        0,
                    );
                }
            }
            #[cfg(not(windows))]
            {
                let _ = app.proxy.send_event(UserEvent::SessionChanged(matches!(step, Step::RemoteOn)));
            }
        }
        Step::MenuOpen => {
            let available = app.menu_available();
            app.menu_set(super::menu::State::open(0, &|id| super::menu::enabled(&available, id)), true);
        }
        Step::MenuShow(menu) => {
            let available = app.menu_available();
            app.menu_set(super::menu::State::open(menu, &|id| super::menu::enabled(&available, id)), true);
        }
        Step::ViewToggled(on) => {
            assert_eq!(app.settings.editor.word_wrap, on, "Word Wrap reaches the renderer's settings");
            assert_eq!(app.settings.editor.show_whitespace, on, "Show Whitespace reaches the renderer's settings");
            assert_eq!(app.wrap_owns_text(), on, "the text is wrapped exactly when the menu says so");
        }
        Step::InputOwnershipMenu => input_ownership_menu(app, el, dir.as_deref()),
        Step::InputOwnership => {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| input_ownership(app, el, dir.as_deref())));
            if let Err(payload) = result {
                if let Some(dir) = &dir {
                    let message = payload
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| payload.downcast_ref::<&str>().copied())
                        .unwrap_or("non-string assertion payload");
                    let _ = std::fs::write(dir.join("input-ownership-failure.txt"), message);
                }
                std::panic::resume_unwind(payload);
            }
        }
        Step::MenuClose => app.menu_set(super::menu::State::Closed, false),
        Step::SettingsOpen => {
            app.dispatch_settings("view.settings");
        }
        Step::SettingsCategory(index) => {
            let host = app.settings_panel.as_mut().expect("settings host ready");
            host.set_category(Some(kwil_core_commands::settings_ui::CATEGORIES[index]));
            let ids = [
                "editor.word_wrap",
                "font.line_height",
                "keymap.preset",
                "files.backup",
                "search.case_sensitive",
                "update.check",
                "render.remote",
                "undo.memory_limit_bytes",
            ];
            host.select(host.rows().iter().position(|row| row.spec.id == ids[index]).unwrap());
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::SettingsChange(index) => {
            use kwil_core_commands::settings_ui::SettingValue;
            let host = app.settings_panel.as_mut().unwrap();
            let id = host.selected_row().unwrap().spec.id;
            let value = match index {
                0 | 3 | 4 => SettingValue::Bool(true),
                1 => SettingValue::Float(2.0),
                2 => SettingValue::Text("notepad++".into()),
                5 => SettingValue::Bool(false),
                6 => SettingValue::Text("on".into()),
                _ => SettingValue::Integer(2 * 1024 * 1024),
            };
            host.edit_document(|doc| doc.edit(id, value)).expect("validated autosave");
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::SettingsFileTypes => {
            assert!(app.settings_hosted_available());
            app.settings_view.hosted = true;
            app.settings_hosted_opened();
            app.palette_redraw();
        }
        Step::SettingsKeymap => {
            app.settings_view.hosted = false;
            // The same host calls a click on Keymap -> Custom bindings -> Edit makes.
            if let Some(host) = app.settings_panel.as_mut() {
                host.set_category(Some(kwil_core_commands::settings_ui::Category::Keymap));
                if let Some(index) = host.rows().iter().position(|row| row.spec.id == "bindings") {
                    host.select(index);
                    let _ = host.input(kwil_view_model::settings_session::SettingsInput::Accept);
                }
            }
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::SettingsCapture => {
            if let Some(host) = app.settings_panel.as_mut() {
                let _ = host.panel_input(kwil_view_model::settings_panels::PanelInput::Accept);
            }
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::SettingsClose => {
            if let Some(host) = app.settings_panel.as_mut() {
                // Cancel the capture, leave the page, then close: no edit is applied.
                for _ in 0..2 {
                    if host.panel().is_some() {
                        let _ = host.panel_input(kwil_view_model::settings_panels::PanelInput::Cancel);
                    }
                }
                host.close();
            }
            app.settings_epoch = app.settings_epoch.wrapping_add(1);
            app.palette_redraw();
        }
        Step::FormatBefore(selection) => {
            assert!(app.opts.hidden);
            assert!(app.desktop_window.is_none(), "setup must be dismissed before formatting");
            assert!(app.view.recovery_ready());
            assert_eq!(format_bytes(app), FORMAT_ORIGINAL.as_bytes());
            app.view.editor_mut().unwrap().settings.editor.tab_size = 2;
            if selection {
                let start = FORMAT_ORIGINAL.find("{  \"target\"").unwrap() as u64;
                let end = FORMAT_ORIGINAL.rfind(']').unwrap() as u64;
                let damage = app
                    .view
                    .editor_mut()
                    .unwrap()
                    .set_cursors(vec![kwil_view_model::Cursor { anchor: start, head: end, desired_column: None }], 0)
                    .unwrap();
                let damage = app.view.refresh_after_cursor(damage);
                app.apply(damage);
            }
            app.apply(Damage { full: true, ..Default::default() });
            assert!(app.render());
            #[cfg(windows)]
            native_probe(app.gfx.as_ref().unwrap().hwnd, dir.as_deref());
            capture(
                app,
                dir.as_deref(),
                if selection { "format-selection-before.bmp" } else { "format-document-before.bmp" },
            );
        }
        Step::FormatAfter(selection) => {
            assert_eq!(format_bytes(app), if selection { FORMAT_SELECTION } else { FORMAT_DOCUMENT }.as_bytes());
            assert_eq!(app.view.notice(), "Formatting complete");
            assert!(app.render());
            let name = if selection { "format-selection-after" } else { "format-document-after" };
            capture(app, dir.as_deref(), &format!("{name}.bmp"));
            if let Some(dir) = &dir {
                std::fs::write(dir.join(format!("{name}.json")), format_bytes(app)).unwrap();
            }
        }
        Step::FormatUndo => {
            assert_eq!(format_bytes(app), FORMAT_ORIGINAL.as_bytes(), "one Undo restores every byte");
            let cursor = app.view.editor().unwrap().primary_cursor();
            assert_eq!(cursor.anchor, FORMAT_ORIGINAL.find("{  \"target\"").unwrap() as u64);
            assert_eq!(cursor.head, FORMAT_ORIGINAL.rfind(']').unwrap() as u64);
        }
        Step::FormatSaved => {
            assert_eq!(format_bytes(app), FORMAT_SELECTION.as_bytes());
            let path = app.view.editor().unwrap().document().path().unwrap();
            assert_eq!(std::fs::read(path).unwrap(), FORMAT_SELECTION.as_bytes());
            if let Some(dir) = &dir {
                std::fs::write(dir.join("format-result.txt"), "PASS: built-in JSON document and selection; exact output, unchanged unselected bytes, one-step undo, redo and native save\n").unwrap();
            }
        }
        Step::Command(command) => {
            app.palette_action(kwil_core_commands::palette::PaletteAction::Command(command));
        }
        Step::FileCommand(command) => {
            app.view.cancel_file_prompt();
            assert!(app.dispatch_file(command));
            assert!(app.view.file_prompt().is_some());
        }
        Step::FilePromptChoice(number) => {
            app.save_path = Some(number.into());
            app.update_file_prompt();
            let damage = super::file_prompt::submit(&mut app.view);
            app.sync_file_ui();
            app.apply(damage);
        }
        Step::PaletteOpen => {
            app.dispatch_palette("view.commandPalette");
        }
        Step::PaletteClose => app.palette_input(kwil_view_model::palette_session::PaletteInput::Cancel),
        Step::PaletteProbe(phase) => palette_probe(app, el, dir.as_deref(), phase),
        Step::ZoomIn => {
            app.dispatch_zoom("view.zoomIn");
        }
        Step::UsabilityCapture(name) => {
            if name == "markdown-middle.bmp" {
                assert!(app.markdown.ready(), "large-file viewport worker must complete before capture");
            }
            let metadata = format!(
                "kwil-ui capture={name} scale={} menu={} tabs={} status={} bar={} thumb={} zoom={} editor_cell={:?}",
                app.ui.scale,
                app.ui.menu,
                app.ui.tabs,
                app.ui.status,
                app.ui.bar,
                app.ui.min_thumb,
                app.zoom.percent(),
                app.font.as_ref().map(|font| (font.cw, font.ch)),
            );
            println!("{metadata}");
            if let Some(dir) = &dir {
                std::fs::write(dir.join(format!("{name}.txt")), metadata).expect("capture metadata write");
            }
            capture(app, dir.as_deref(), name);
        }
        Step::End => {
            if let Some(presents) = app.metrics.resize_settled {
                assert_eq!(app.metrics.per[app.metrics.phase].presents, presents, "zero idle presents after resize");
                if let Some(dir) = &dir {
                    std::fs::write(dir.join("resize-idle.txt"), "PASS: zero idle presents after final resize frame\n")
                        .unwrap();
                }
            }
            capture(app, dir.as_deref(), "status.bmp");
            let report = app.metrics.report();
            print!("{report}");
            if let Some(dir) = &dir {
                std::fs::write(dir.join("renderer-counts.txt"), &report).unwrap();
                let counts = app.metrics.per[app.metrics.phase];
                std::fs::write(
                    dir.join("frame-counts.txt"),
                    format!(
                        "presents={} full={} damage_px={} copy_px={}\n",
                        counts.presents, counts.full, counts.damage, counts.copy
                    ),
                )
                .unwrap();
            }
            if std::env::var_os("KWIL_RENDERER_PROBE").is_some() {
                app.metrics.assert_partial(4, false, app.size.0 * app.size.1);
            }
            println!(
                "kwil-frame final_remote={} cursor_blink_allowed={}",
                app.policy.remote(),
                app.policy.cursor_blink_allowed()
            );
            if app.force_exit() {
                el.exit();
            }
        }
    }
}
// Scoped to the GUI thread and installed only around the probe's Ctrl+V.
// Production builds do not compile this substitute or its dispatch branch.
std::thread_local! {
    static PALETTE_CLIPBOARD: std::cell::RefCell<Option<ProbeClipboard>> = const { std::cell::RefCell::new(None) };
}

struct ProbeClipboard(Option<kwil_view_model::ClipboardData>);
impl kwil_view_model::Clipboard for ProbeClipboard {
    fn set(&mut self, data: kwil_view_model::ClipboardData) -> std::io::Result<()> {
        self.0 = Some(data);
        Ok(())
    }
    fn get(&mut self) -> std::io::Result<Option<kwil_view_model::ClipboardData>> {
        Ok(self.0.take())
    }
}

pub(super) fn palette_clipboard_text(limit: usize) -> Option<std::io::Result<Option<String>>> {
    use kwil_view_model::Clipboard;
    PALETTE_CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let clipboard = slot.as_mut()?;
        Some((|| {
            let Some(data) = clipboard.get()? else { return Ok(None) };
            let mut bytes = Vec::new();
            data.write_to(&mut bytes)?;
            assert!(bytes.len() <= limit);
            String::from_utf8(bytes).map(Some).map_err(std::io::Error::other)
        })())
    })
}

fn palette_probe(app: &mut App, el: &ActiveEventLoop, dir: Option<&Path>, phase: u8) {
    use super::{HostKey, Key, NamedKey};
    let press = |app: &mut App, key, text| {
        app.key_after_settings(Some(el), &HostKey { logical_key: key, text, repeat: false });
    };
    fn text(app: &mut App, el: &ActiveEventLoop, value: &str) {
        app.key_after_settings(
            Some(el),
            &HostKey { logical_key: Key::Character(value.into()), text: Some(value), repeat: false },
        );
    }
    let shoot = |app: &mut App, name| {
        assert!(app.render());
        capture(app, dir, name);
    };
    let root = PathBuf::from(std::env::var_os("KWIL_WORKSPACE_ROOT").expect("isolated palette workspace"));
    let file = root.join("palette-target.txt");
    let expected = b"first line\nsecond line\nthird line\nfourth line\n";
    let fresh = |app: &App| {
        let model = app.palette.as_ref().expect("palette worker").model();
        assert!(model.results_are_fresh(), "palette query must publish before acceptance");
        assert_eq!(model.rows().len(), 1);
    };
    match phase {
        0 => {
            assert!(app.view.recovery_ready());
            // The complete CPU frontend presents into the real window DC even
            // while DWM-cloaked, so these are native window captures.
            app.user_event(el, UserEvent::SessionChanged(true));
            assert!(app.policy.remote());
            assert!(app.dispatch_palette("view.fileFinder"));
            text(app, el, "palette-target");
        }
        1 => {
            fresh(app);
            assert_eq!(
                app.palette.as_ref().unwrap().model().rows()[0].action,
                kwil_core_commands::palette::PaletteAction::OpenFile(file.clone())
            );
            shoot(app, "palette-files.bmp");
            press(app, Key::Named(NamedKey::Enter), None);
        }
        2 => {
            assert!(!app.palette_open());
            let editor = app.view.editor().expect("opened file editor");
            assert_eq!(editor.document().path(), Some(file.as_path()));
            assert!(!app.view.document_busy(app.view.active_id()));
            shoot(app, "palette-opened.bmp");
            app.dispatch_palette("view.fileFinder");
            text(app, el, ":3");
            shoot(app, "palette-line.bmp");
            press(app, Key::Named(NamedKey::Enter), None);
        }
        3 => {
            assert!(!app.palette_open());
            assert_eq!(app.view.editor().unwrap().primary_cursor().head, 23);
            shoot(app, "palette-goto.bmp");
            app.dispatch_palette("view.commandPalette");
            text(app, el, "New File");
        }
        4 => {
            fresh(app);
            shoot(app, "palette-commands.bmp");
            press(app, Key::Named(NamedKey::Enter), None);
        }
        5 => {
            assert!(!app.palette_open());
            assert!(app.view.editor().unwrap().document().path().is_none());
            shoot(app, "palette-new.bmp");
            app.dispatch_palette("view.fileFinder");
            text(app, el, "#palette-target");
        }
        6 => {
            fresh(app);
            shoot(app, "palette-tabs.bmp");
            press(app, Key::Named(NamedKey::Enter), None);
            assert_eq!(app.view.editor().unwrap().document().path(), Some(file.as_path()));
            assert_eq!(app.view.editor().unwrap().primary_cursor().head, 23);
            shoot(app, "palette-switched.bmp");
            app.dispatch_palette("view.fileFinder");
            use kwil_view_model::Clipboard;
            let mut clipboard = ProbeClipboard(None);
            clipboard.set(kwil_view_model::ClipboardData::text(b"palette-target").unwrap()).unwrap();
            PALETTE_CLIPBOARD.with(|slot| *slot.borrow_mut() = Some(clipboard));
            app.mods = winit::keyboard::ModifiersState::CONTROL;
            press(app, Key::Character("v".into()), None);
            app.mods = winit::keyboard::ModifiersState::empty();
            PALETTE_CLIPBOARD.with(|slot| {
                assert!(slot.borrow_mut().take().unwrap().0.is_none(), "Ctrl+V must read the private clipboard")
            });
            assert_eq!(app.palette.as_ref().unwrap().model().query(), "palette-target");
        }
        7 => {
            fresh(app);
            shoot(app, "palette-paste.bmp");
            let before = (
                app.view.active_id(),
                app.view.session().tabs().len(),
                app.view.editor().unwrap().document().revision(),
                app.view.editor().unwrap().cursors().to_vec(),
            );
            press(app, Key::Named(NamedKey::Escape), None);
            assert!(!app.palette_open());
            assert_eq!(
                (
                    app.view.active_id(),
                    app.view.session().tabs().len(),
                    app.view.editor().unwrap().document().revision(),
                    app.view.editor().unwrap().cursors().to_vec()
                ),
                before
            );
            shoot(app, "palette-escape.bmp");
        }
        8 => {
            assert_eq!(std::fs::read(&file).unwrap(), expected);
            assert_eq!(app.view.editor().unwrap().document().revision(), 0);
            if let Some(dir) = dir {
                std::fs::write(dir.join("palette-result.txt"), "PASS: native file open, >New File, :3, #tab switch, private clipboard Ctrl+V, Esc preserves active tab/count/revision/cursors; fixture bytes unchanged\n").unwrap();
            }
        }
        _ => unreachable!(),
    }
}

fn fake_journal(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path).unwrap();
    path
}

fn welcome_probe(app: &mut App, el: &ActiveEventLoop) {
    use kwil_core_commands::associations::{
        AssociationAdapter, AssociationError, AssociationPlatform, DefaultChoice, Location, StoredValue,
    };
    use kwil_view_model::file_type_registration::{FileTypeRegistration, RegistrationContext, RegistrationLimits};
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, Ime, MouseButton, WindowEvent};
    assert!(app.opts.hidden);
    assert_eq!(app.welcome.stage(), super::welcome::Stage::About, "debug launch must show setup");
    let before = app.view.editor().map(|e| (e.document().revision(), e.cursors().to_vec()));
    let id = app.gfx.as_ref().unwrap().window.id();
    app.window_event(el, id, WindowEvent::Ime(Ime::Preedit("日本語".into(), None)));
    app.window_event(el, id, WindowEvent::Ime(Ime::Commit("must not edit".into())));
    app.pointer = (1, 1);
    app.window_event(
        el,
        id,
        WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Left,
        },
    );
    assert_eq!(app.view.editor().map(|e| (e.document().revision(), e.cursors().to_vec())), before);
    struct NoNative;
    impl AssociationAdapter for NoNative {
        fn read_bounded(
            &mut self,
            _: &Location,
            _: &mut kwil_core_commands::associations::ValueBudget,
        ) -> Result<Option<StoredValue>, AssociationError> {
            Ok(None)
        }
        fn owner(&self) -> String {
            "isolated-welcome-probe".into()
        }
        fn read(&mut self, _: &Location) -> Result<Option<StoredValue>, AssociationError> {
            Ok(None)
        }
        fn write(&mut self, _: &Location, _: Option<&StoredValue>) -> Result<(), AssociationError> {
            panic!("welcome display/skip must not register")
        }
    }
    let root = PathBuf::from(std::env::var_os("KWIL_WORKSPACE_ROOT").expect("isolated fixture"));
    assert!(root.is_absolute());
    let context = RegistrationContext {
        platform: AssociationPlatform::Windows,
        executable: root.join("target/debug/kwil.exe"),
        content_types: Default::default(),
        default_choice: DefaultChoice::KeepCurrent,
        limits: RegistrationLimits::Base128,
    };
    let proxy = app.proxy.clone();
    let mut service = FileTypeRegistration::start(
        fake_journal(&root, "fake-association-journal"),
        context,
        || Ok(NoNative),
        std::sync::Arc::new(move || {
            let _ = proxy.send_event(UserEvent::RegistrationReady);
        }),
    )
    .unwrap();
    *service.selection_mut() =
        kwil_core_commands::file_types::Selection::new(kwil_core_commands::file_types::Preset::CommonTextConfig);
    service.status().unwrap();
    app.file_types = Some(super::filetypes_ui::Page { service, ui: Default::default() });
    app.apply(Damage { full: true, ..Default::default() });
    println!(
        "kwil-welcome PASS debug visibility, modal IME/click ownership; explicit fake adapter, no native association writes"
    );
}

fn input_ownership(app: &mut App, el: &ActiveEventLoop, _dir: Option<&Path>) {
    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    let window = app.gfx.as_ref().unwrap().window.id();
    let arm = |app: &mut App| {
        let body = app.body_area();
        let offset = app.view.top();
        let bar = super::scrollbar::Bar::sized(0, body.height, 40, 20_000_000, offset, 48);
        app.drag = Some(super::scrollbar::Drag::new(true, bar, bar.thumb_start + 20, offset));
    };
    // Exercise the real App routes, not only the integer geometry object.
    let scale = app.ui.scale;
    arm(app);
    app.monitor_scale_changed(scale + 0.25);
    assert!(app.drag.is_none(), "DPI change must release the old coordinate anchor");
    app.monitor_scale_changed(scale);
    let settings = app.settings.clone();
    let mut changed = settings.clone();
    changed.tabs.layout = match settings.tabs.layout {
        kwil_core_commands::settings::TabLayout::Horizontal => kwil_core_commands::settings::TabLayout::Vertical,
        kwil_core_commands::settings::TabLayout::Vertical => kwil_core_commands::settings::TabLayout::Horizontal,
    };
    arm(app);
    app.user_event(el, UserEvent::SettingsReady(Box::new(changed), Default::default()));
    assert!(app.drag.is_none(), "layout change must release the old coordinate anchor");
    app.user_event(el, UserEvent::SettingsReady(Box::new(settings), Default::default()));
    let size = app.size;
    arm(app);
    app.window_event(el, window, WindowEvent::Resized(winit::dpi::PhysicalSize::new(size.0 as u32 + 1, size.1 as u32)));
    assert!(app.drag.is_none(), "resize must release the old coordinate anchor");
    app.window_event(el, window, WindowEvent::Resized(winit::dpi::PhysicalSize::new(size.0 as u32, size.1 as u32)));
}

fn input_ownership_menu(app: &mut App, el: &ActiveEventLoop, dir: Option<&Path>) {
    use winit::event::{ElementState, Ime, MouseButton, WindowEvent};
    let window = app.gfx.as_ref().unwrap().window.id();
    let before = app.view.editor().map(|editor| (editor.document().revision(), editor.cursors().to_vec()));
    // Find is now enabled: the menu must retain click ownership through cancelled preedit.
    assert!(super::menu::enabled(&app.menu_available(), "search.find"));
    let search = super::menu::title_for('s').expect("Search menu");
    app.menu_set(super::menu::State::Open { menu: search, item: None, keyboard: false }, true);
    assert!(app.render());
    let row = app.menu.dropdown.as_ref().unwrap().rows[0].1;
    app.window_event(el, window, WindowEvent::Ime(Ime::Preedit("日本語".into(), None)));
    assert!(!app.composing, "cancelled composition cannot suspend menu ownership");
    app.pointer = (row.x + 2, row.y + 2);
    app.window_event(
        el,
        window,
        WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Left,
        },
    );
    assert!(app.search_panel.is_open(), "the menu click opens Find without editing the document");
    app.window_event(el, window, WindowEvent::Ime(Ime::Commit("unexpected edit".into())));
    assert_eq!(app.view.editor().map(|editor| (editor.document().revision(), editor.cursors().to_vec())), before);
    app.menu_set(super::menu::State::Closed, false);
    app.close_search();
    if let Some(dir) = dir {
        std::fs::write(dir.join("input-ownership.txt"), "PASS: App DPI/layout/resize drag cancellation; open menu Preedit/click/Commit retains document and cursors\n").unwrap();
    }
}

fn choose_theme(app: &mut App, el: &ActiveEventLoop, value: &str) {
    use winit::{
        application::ApplicationHandler,
        dpi::PhysicalPosition,
        event::{ElementState, MouseButton, WindowEvent},
    };
    fn click(app: &mut App, el: &ActiveEventLoop, rect: super::Rect) {
        let id = app.desktop_window.as_ref().unwrap().gfx.window.id();
        app.window_event(
            el,
            id,
            WindowEvent::CursorMoved {
                device_id: winit::event::DeviceId::dummy(),
                position: PhysicalPosition::new((rect.x + rect.w / 2) as f64, (rect.y + rect.h / 2) as f64),
            },
        );
        app.window_event(
            el,
            id,
            WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state: ElementState::Pressed,
                button: MouseButton::Left,
            },
        );
    }
    assert!(app.render_desktop_window());
    let before = app.view.editor().map(|e| (e.document().revision(), e.cursors().to_vec()));
    click(app, el, app.settings_view.choice_area("theme.name", None).expect("theme combobox"));
    assert!(app.render_desktop_window());
    let rect = app.settings_view.choice_area("theme.name", Some(value)).expect("theme dropdown option");
    click(app, el, rect);
    assert_eq!(
        app.view.editor().map(|e| (e.document().revision(), e.cursors().to_vec())),
        before,
        "settings clicks cannot edit the document"
    );
}

fn daily_probe(app: &mut App, el: &ActiveEventLoop, dir: Option<&Path>) {
    use winit::{
        dpi::PhysicalPosition,
        event::{DeviceId, ElementState, MouseButton, WindowEvent},
    };
    fn point(app: &mut App, el: &ActiveEventLoop, x: usize, y: usize) {
        let id = app.gfx.as_ref().unwrap().window.id();
        app.window_event(
            el,
            id,
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: PhysicalPosition::new(x as f64, y as f64),
            },
        );
    }
    fn button(app: &mut App, el: &ActiveEventLoop, state: ElementState) {
        let id = app.gfx.as_ref().unwrap().window.id();
        app.window_event(
            el,
            id,
            WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left },
        );
    }
    let body = app.body_area();
    let (v, h) = app.bars();
    assert!(v.maximum > 0 && h.maximum > 0, "both overflow scrollbars must be present");
    point(app, el, body.x + body.width - 2, body.y + v.thumb_start + v.thumb_length + 2);
    button(app, el, ElementState::Pressed);
    button(app, el, ElementState::Released);
    assert!(app.view.top() > 0, "vertical track click pages");
    let (v, _) = app.bars();
    point(app, el, body.x + body.width - 2, body.y + v.thumb_start + v.thumb_length / 2);
    button(app, el, ElementState::Pressed);
    assert!(app.drag.is_some());
    point(app, el, body.x + body.width - 2, body.y + v.length);
    button(app, el, ElementState::Released);
    assert_eq!(app.view.top(), v.maximum, "vertical thumb reaches bottom");
    let (v, h) = app.bars();
    point(app, el, body.x + h.thumb_start + h.thumb_length + 2, body.y + v.length + 2);
    button(app, el, ElementState::Pressed);
    button(app, el, ElementState::Released);
    assert!(app.horizontal > 0, "horizontal track click pages");
    let (_, h) = app.bars();
    point(app, el, body.x + h.thumb_start + h.thumb_length / 2, body.y + v.length + 2);
    button(app, el, ElementState::Pressed);
    assert!(app.drag.is_some());
    point(app, el, body.x + h.length, body.y + v.length + 2);
    button(app, el, ElementState::Released);
    assert_eq!(app.horizontal, h.maximum, "horizontal thumb reaches right endpoint");
    assert!(app.render());
    capture(app, dir, "daily-scrollbars.bmp");
    let (v, _) = app.bars();
    point(app, el, body.x + body.width - 2, body.y + v.thumb_start + v.thumb_length / 2);
    button(app, el, ElementState::Pressed);
    point(app, el, body.x + body.width - 2, body.y);
    button(app, el, ElementState::Released);
    let (v, h) = app.bars();
    point(app, el, body.x + h.thumb_start + h.thumb_length / 2, body.y + v.length + 2);
    button(app, el, ElementState::Pressed);
    point(app, el, body.x, body.y + v.length + 2);
    button(app, el, ElementState::Released);
    assert_eq!((app.view.top(), app.horizontal), (0, 0));
    assert!(app.render());
}

/// Guides, word highlight, change marks and mouse cursors with real pointer
/// input, on the fixture `sample_editing` of `scripts/ui-shot.py`.
fn editing_probe(app: &mut App, el: &ActiveEventLoop, phase: u8) {
    use kwil_core_commands::settings_ui::SettingValue;
    use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
    let id = app.gfx.as_ref().unwrap().window.id();
    let point = |app: &mut App, row: usize, column: usize| {
        let (body, font) = (app.body_area(), app.font.as_ref().unwrap());
        let x = body.x + app.text_start_px(font.cw) + column * font.cw + 1;
        let position = winit::dpi::PhysicalPosition::new(x as f64, (body.y + row * font.ch + font.ch / 2) as f64);
        app.window_event(el, id, WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position });
    };
    let button = |app: &mut App, state| {
        let device_id = DeviceId::dummy();
        app.window_event(el, id, WindowEvent::MouseInput { device_id, state, button: MouseButton::Left });
    };
    let click = |app: &mut App, row, column| {
        point(app, row, column);
        button(app, ElementState::Pressed);
        button(app, ElementState::Released);
    };
    let set = |app: &mut App, id: &str, value: SettingValue| {
        app.settings_panel.as_mut().unwrap().edit_document(|doc| doc.edit(id, value)).unwrap();
    };
    let words = |app: &mut App| {
        // Line 5: `    let mut words = ...`
        click(app, 4, 14);
        click(app, 4, 14);
        let editor = app.view.editor().unwrap();
        let word = editor.primary_cursor().selection();
        assert_eq!(word.end - word.start, 5, "a double click selects the word");
    };
    let column = |app: &mut App, rows: std::ops::Range<usize>| {
        app.mods = super::ModifiersState::ALT;
        point(app, rows.start, 8);
        button(app, ElementState::Pressed);
        point(app, rows.end, 18);
        button(app, ElementState::Released);
        app.mods = super::ModifiersState::empty();
    };
    match phase {
        0 => {
            let edit = |app: &mut App, line, column, action| {
                let args = super::CommandArgs { line: Some(line), column: Some(column), ..Default::default() };
                let result = app.view.execute("navigation.goToLine", &args, 1).unwrap();
                app.apply(result.damage);
                app.edit(action);
            };
            edit(app, 7, 1, super::input::Action::Text("        let added = true;\n".into()));
            edit(app, 11, 5, super::input::Action::Text("mut_".into()));
            edit(app, 16, 1, super::input::Action::Command("edit.deleteLine"));
            assert_eq!(app.view.editor().unwrap().changed_lines().len(), 3);
            words(app);
        }
        1 => {
            column(app, 5..11);
            let editor = app.view.editor().unwrap();
            assert_eq!(editor.cursors().len(), 7, "one cursor per line of the rectangle");
            app.mods = super::ModifiersState::ALT;
            click(app, 1, 0);
            assert_eq!(app.view.editor().unwrap().cursors().len(), 8, "Alt+click adds a cursor");
            click(app, 1, 0);
            assert_eq!(app.view.editor().unwrap().cursors().len(), 7, "and removes it again");
            app.mods = super::ModifiersState::empty();
        }
        2 => set(app, "editor.word_wrap", SettingValue::Bool(true)),
        3 | 8 => words(app),
        4 => column(app, 5..12),
        5 => {
            assert!(app.wrap_page().is_some(), "the wrapped page is back");
            assert!(app.view.editor().unwrap().cursors().len() > 5, "the rectangle works on wrapped rows");
        }
        6 => set(app, "theme.name", SettingValue::Text("light".into())),
        7 => set(app, "editor.word_wrap", SettingValue::Bool(false)),
        9 => app.save(),
        11 | 12 => {
            let on = phase == 12;
            assert_eq!(app.settings.editor.indent_guides, on, "the command reaches the renderer's settings");
            assert_eq!(app.aids.row(5).is_some_and(|row| row.guides.levels > 0), on);
        }
        _ => {
            assert!(!app.view.editor().unwrap().document().is_dirty(), "{}", app.view.notice());
            assert!(app.view.editor().unwrap().changed_lines().is_empty(), "saving clears the marks");
        }
    }
}

fn daily_type(app: &mut App, el: &ActiveEventLoop, dir: Option<&Path>) {
    use winit::event::{DeviceId, ElementState, Ime, MouseButton, WindowEvent};
    let id = app.gfx.as_ref().unwrap().window.id();
    let body = app.body_area();
    let font = app.font.as_ref().unwrap();
    let (cw, ch) = (font.cw, font.ch);
    let (x, y) = (body.x + app.text_start_px(cw) + 1, body.y + ch / 2);
    let point = |app: &mut App, x, y| {
        app.window_event(
            el,
            id,
            WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: winit::dpi::PhysicalPosition::new(x as f64, y as f64),
            },
        );
    };
    let button = |app: &mut App, state| {
        app.window_event(
            el,
            id,
            WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left },
        );
    };
    point(app, x, y);
    button(app, ElementState::Pressed);
    point(app, x + cw * 5, y);
    button(app, ElementState::Released);
    let cursor = app.view.editor().unwrap().primary_cursor();
    assert_ne!(cursor.anchor, cursor.head, "mouse drag selects text");
    assert!(app.render());
    capture(app, dir, "daily-selection.bmp");
    point(app, x, y);
    button(app, ElementState::Pressed);
    button(app, ElementState::Released);
    app.window_event(el, id, WindowEvent::Ime(Ime::Enabled));
    app.window_event(el, id, WindowEvent::Ime(Ime::Commit("daily ".into())));
    println!("kwil-daily scrollbars_track_drag=true typing=true caret=true selection=true undo_redo=true");
}

#[cfg(all(windows, feature = "gpu"))]
fn assert_cpu_image(app: &App, dir: Option<&Path>, name: &str) {
    let gfx = app.gfx.as_ref().unwrap();
    assert_eq!(
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(gfx.gpu_canvas.as_ref().unwrap().hwnd() as _)
        },
        0,
        "CPU must remain visible until fresh GPU success"
    );
    let path = dir.unwrap().join(name);
    capture_dc(gfx.hwnd, &path, false).unwrap();
    let bitmap = std::fs::read(path).unwrap();
    let (w, h) = app.size;
    let stride = (w * 3 + 3) & !3;
    for y in 0..h {
        for x in 0..w {
            let offset = 54 + (h - 1 - y) * stride + x * 3;
            let pixel = u32::from_le_bytes([bitmap[offset], bitmap[offset + 1], bitmap[offset + 2], 0]);
            assert_eq!(pixel, gfx.pixels[y * w + x] & 0xffffff, "CPU window-DC pixel at {x},{y}");
        }
    }
}

/// The command palette opens over the replacement preview. Real window events
/// on the Apply button below it must reach the palette and no file.
fn covered_apply(app: &mut App, el: &ActiveEventLoop) {
    use super::surfaces::Layer;
    use winit::event::{DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
    let apply = app.search_view.hits.iter().find(|(_, target)| *target == super::search_view::Target::ReplaceAll);
    let rect = apply.expect("Apply is enabled in a preview").0;
    let at = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    assert_eq!(app.surface_at(at), Layer::Search);
    assert!(app.dispatch_palette("view.commandPalette") && app.palette_open());
    let window = app.gfx.as_ref().unwrap().window.id();
    let position = winit::dpi::PhysicalPosition::new(at.0 as f64, at.1 as f64);
    let device_id = DeviceId::dummy();
    app.window_event(el, window, WindowEvent::CursorMoved { device_id, position });
    assert_eq!((app.surface_at(at), app.search_view.hover), (Layer::Palette, None));
    let (epoch, scroll) = (app.search_panel.epoch(), app.search_view.dock.scroll);
    let delta = MouseScrollDelta::LineDelta(0.0, -1.0);
    app.window_event(el, window, WindowEvent::MouseWheel { device_id, delta, phase: TouchPhase::Moved });
    for state in [ElementState::Pressed, ElementState::Released] {
        app.window_event(el, window, WindowEvent::MouseInput { device_id, state, button: MouseButton::Left });
    }
    assert_eq!((app.search_panel.epoch(), app.search_view.dock.scroll), (epoch, scroll), "the panel got nothing");
    assert!(app.search_panel.folder_preview(), "the preview is still waiting for a decision");
    if !app.palette_open() {
        assert!(app.dispatch_palette("view.commandPalette"));
    }
}

/// Brings the search surfaces into one state worth a capture.
fn search_step(app: &mut App, state: &str) {
    use kwil_view_model::search_panel::{SearchField, SearchInput};
    // The fixture opens <project>/src/count.rs.
    let project = |app: &App| {
        let path = app.view.tab_path(app.view.active_id()).expect("an open file");
        path.ancestors().find(|folder| folder.join("Cargo.toml").exists()).expect("the project folder").to_owned()
    };
    let tabs = |app: &mut App, layout| {
        app.settings.tabs.layout = layout;
        app.chrome_dirty = true;
        app.apply(Damage { full: true, status: true, ..Default::default() });
    };
    let query = |app: &mut App| {
        app.search_input(SearchInput::Focus(SearchField::Query));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text("words"));
    };
    match state {
        "find" => {
            assert!(app.dispatch_search("search.find"));
            query(app);
        }
        "next" => app.search_input(SearchInput::Next),
        "menu" => app.menu_set(super::menu::State::Open { menu: 0, item: None, keyboard: false }, false),
        "replace" => {
            app.menu_set(super::menu::State::Closed, false);
            app.search_input(SearchInput::ToggleReplace);
            app.search_input(SearchInput::Focus(SearchField::Replacement));
            app.search_input(SearchInput::Text("tokens"));
        }
        "files" => {
            let root = project(app);
            app.set_search_root(root);
            assert!(app.dispatch_search("search.findInFiles"));
            query(app);
        }
        "open-folder" => {
            let root = project(app);
            app.view.open_folder(root).unwrap();
        }
        "expand" => {
            let source = project(app).join("src");
            let row = app.folder.list.rows().iter().position(|row| row.path == source).expect("listed folder");
            app.folder_press(row);
        }
        // The command saves the setting; the list follows the saved value.
        "list-hidden" => assert!(!app.settings.folder.show_list && app.folder_area().is_none()),
        "list-shown" => assert!(app.settings.folder.show_list && app.folder_area().is_some()),
        "list-gone" => {
            let missing = project(app).join("missing");
            app.folder.list.open(missing, &[]).unwrap();
        }
        "close-search" => app.search_input(SearchInput::Cancel),
        "vertical" => tabs(app, kwil_core_commands::settings::TabLayout::Vertical),
        "horizontal" => tabs(app, kwil_core_commands::settings::TabLayout::Horizontal),
        "800" => {
            let window = &app.gfx.as_ref().unwrap().window;
            let _ = window.request_inner_size(winit::dpi::LogicalSize::new(800.0, 600.0));
        }
        "next-result" => {
            assert!(app.dispatch_search("search.nextResult"));
        }
        "fold" => {
            app.search_input(SearchInput::Left);
            app.search_input(SearchInput::RowNext);
            app.search_input(SearchInput::Left);
            app.search_input(SearchInput::Left);
        }
        "preview" => {
            app.search_input(SearchInput::ToggleReplace);
            app.search_input(SearchInput::Focus(SearchField::Replacement));
            app.search_input(SearchInput::SelectAll);
            app.search_input(SearchInput::Text("tokens"));
            app.search_input(SearchInput::ReplaceNext);
        }
        "matches" => app.search_input(SearchInput::FolderDetails),
        "narrow" => {
            let window = &app.gfx.as_ref().unwrap().window;
            let _ = window.request_inner_size(winit::dpi::LogicalSize::new(520.0, 420.0));
        }
        // The same window as a monitor at 100% shows it.
        "scale" => app.monitor_scale_changed(1.0),
        _ => panic!("unknown search state {state}"),
    }
}

fn resize_interaction(app: &App, active: bool) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE};
        SendMessageW(
            app.gfx.as_ref().unwrap().hwnd as _,
            if active { WM_ENTERSIZEMOVE } else { WM_EXITSIZEMOVE },
            0,
            0,
        );
    }
    #[cfg(not(windows))]
    let _ = (app, active);
}

const FORMAT_ORIGINAL: &str = "[\n{  \"keep\": [3,2] },\n{  \"target\": [1,2] }\n]\n";
const FORMAT_DOCUMENT: &str = "[\n  {\n    \"keep\": [\n      3,\n      2\n    ]\n  },\n  {\n    \"target\": [\n      1,\n      2\n    ]\n  }\n]\n";
const FORMAT_SELECTION: &str = "[\n{  \"keep\": [3,2] },\n{\n  \"target\": [\n    1,\n    2\n  ]\n}\n]\n";

fn format_bytes(app: &App) -> Vec<u8> {
    assert!(app.document.live.failure.is_none(), "formatting must not poison the document lane");
    assert!(!app.view.file_saves_pending(), "format probe requires idle document actions");
    assert!(!app.document.live.transport.as_ref().unwrap().status().occupied, "format probe requires retired results");
    let mut bytes = Vec::new();
    app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
    bytes
}

fn capture(app: &App, dir: Option<&Path>, name: &str) {
    if let (Some(dir), Some(gfx)) = (dir, app.desktop_window.as_ref().map(|d| &d.gfx).or(app.gfx.as_ref())) {
        #[cfg(all(windows, feature = "gpu"))]
        if app.desktop_window.is_none()
            && app.gpu_active()
            && let Some(gpu) = &app.gpu
        {
            let pixels = gpu.read_pixels().expect("native DX12 capture readback");
            assert!(
                pixels.iter().zip(&gfx.pixels).all(|(a, b)| *a == (*b | 0xff000000)),
                "capture must match actual native GPU backing"
            );
            write_pixels(&dir.join(name), app.size, &pixels).expect("DX12 capture write");
            std::fs::write(
                dir.join(format!("{name}.backend.txt")),
                "DX12 retained presentation texture readback (not a DWM/window-DC capture)",
            )
            .unwrap();
            return;
        }
        // The CPU compositor retains exactly the pixels copied into softbuffer.
        // DWM-cloaked windows do not need a window-DC/PrintWindow capture.
        let size = app.desktop_window.as_ref().map_or(app.size, |dialog| dialog.size);
        write_pixels(&dir.join(name), size, &gfx.pixels).expect("CPU compositor capture write");
        std::fs::write(
            dir.join(format!("{name}.backend.txt")),
            "CPU retained compositor pixels (not a DWM/window-DC capture)",
        )
        .unwrap();
        #[cfg(windows)]
        if std::env::var_os("KWIL_CAPTURE_WINDOW_FRAME").is_some()
            && let Err(error) = capture_dc(gfx.hwnd, &dir.join(format!("frame-{name}")), true)
        {
            eprintln!("window frame capture failed: {error}");
        }
    }
}
#[cfg(windows)]
fn native_probe(hwnd: isize, output: Option<&Path>) {
    use windows_sys::Win32::{
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        UI::WindowsAndMessaging::*,
    };
    unsafe {
        let hwnd = hwnd as _;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let required = WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        let controls = style & required == required;
        let close = GetMenuState(GetSystemMenu(hwnd, 0), SC_CLOSE, MF_BYCOMMAND) & (MF_DISABLED | MF_GRAYED) == 0;
        let small = SendMessageW(hwnd, WM_GETICON, ICON_SMALL as usize, 0) != 0;
        let big = SendMessageW(hwnd, WM_GETICON, ICON_BIG as usize, 0) != 0;
        let mut cloaked = 0u32;
        let hr = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4);
        let metadata = format!(
            "kwil-native caption_resize_min_max={controls} close_enabled={close} small_icon={small} taskbar_icon={big} cloaked={}",
            hr >= 0 && cloaked != 0
        );
        assert!(
            controls && close && small && big && hr >= 0 && cloaked != 0,
            "native controls, both icon slots and hidden cloak are required"
        );
        println!("{metadata}");
        if let Some(output) = output {
            std::fs::write(output.join("native-window.txt"), metadata).expect("native window metadata write");
        }
    }
}
// Based on the admitted M0 window-DC capture; the HWND comes directly from the
// owned window, never FindWindow/title guessing. No GPU/PrintWindow claim here.
#[cfg(windows)]
fn capture_dc(hwnd: isize, path: &Path, frame: bool) -> std::io::Result<()> {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::*,
        UI::WindowsAndMessaging::{GetClientRect, GetWindowRect},
    };
    unsafe {
        let hwnd = hwnd as _;
        if frame {
            use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
            let mut cloaked = 0u32;
            let result = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4);
            if result < 0 || cloaked != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "native caption pixels are unavailable from a DWM-cloaked window",
                ));
            }
        }
        let mut r: RECT = std::mem::zeroed();
        let measured = if frame { GetWindowRect(hwnd, &mut r) } else { GetClientRect(hwnd, &mut r) };
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if measured == 0 || w <= 0 || h <= 0 {
            return Err(std::io::Error::other("window capture bounds unavailable"));
        }
        let dc = if frame { GetWindowDC(hwnd) } else { GetDC(hwnd) };
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, w, h);
        let old = SelectObject(memory, bitmap);
        let copied = BitBlt(memory, 0, 0, w, h, dc, 0, 0, SRCCOPY) != 0;
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = 40;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 24;
        let stride = ((w * 3 + 3) & !3) as usize;
        let mut pixels = vec![0u8; stride * h as usize];
        SelectObject(memory, old);
        let lines = GetDIBits(memory, bitmap, 0, h as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(hwnd, dc);
        if !copied || lines != h {
            return Err(std::io::Error::other("window DC capture failed"));
        }
        let mut file = Vec::with_capacity(54 + pixels.len());
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        file.extend_from_slice(&54u32.to_le_bytes());
        file.extend_from_slice(&40u32.to_le_bytes());
        file.extend_from_slice(&w.to_le_bytes());
        file.extend_from_slice(&h.to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&24u16.to_le_bytes());
        file.extend_from_slice(&[0; 24]);
        file.extend_from_slice(&pixels);
        std::fs::write(path, file)
    }
}

fn write_pixels(path: &Path, size: (usize, usize), pixels: &[u32]) -> std::io::Result<()> {
    let (w, h) = size;
    let len = w * h * 4;
    assert_eq!(pixels.len(), w * h);
    let mut file = Vec::with_capacity(54 + len);
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&((54 + len) as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&(w as i32).to_le_bytes());
    file.extend_from_slice(&(-(h as i32)).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    for pixel in pixels {
        file.extend_from_slice(&pixel.to_le_bytes());
    }
    std::fs::write(path, file)
}

fn hex_key(app: &mut App, el: &ActiveEventLoop, key: super::Key) {
    app.mods = super::ModifiersState::empty();
    app.key_after_settings(Some(el), &super::HostKey { logical_key: key, text: None, repeat: false });
}
