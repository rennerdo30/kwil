//! "Register file types" page inside the settings window, over the
//! `file_type_registration` service (KW46). The checkboxes start from what is
//! really registered; explicit register/unregister actions act on the selection.
//! This page never claims an
//! operating-system result the service has not reported: Windows registers
//! "Open with" only and the default app stays the user's choice in Settings.
//!
//! Requires ROOT adoption of `core_commands::file_types` and
//! `view_model::file_type_registration`; until then `hosted_none` is compiled
//! instead and no entry row exists.
use super::*;
use desktop::{Colors, Field, Hits, Sizes, Style, inset};
use kwil_core_commands::file_types::{self, Extension, Group, Preset, Selection};
use kwil_view_model::file_type_registration::{ActionError, ActionErrorKind, FileTypeRegistration, RegistrationStatus};
use settings_ui::{HostedPage, Target};

const PRESET: u32 = 0x1000_0000;
const TOGGLE: u32 = 0x2000_0000;
const CUSTOM: u32 = 0x3000_0000;
const GROUP: u32 = 0x4000_0000;
const PRIMARY: u32 = 1;
const UNREGISTER: u32 = 3;
const ADD: u32 = 4;
const FIELD: u32 = 5;
const REGISTER_ALL: u32 = 6;
const RETRY: u32 = 7;
const MASK: u32 = 0xf000_0000;

const PRESETS: [(Preset, &str); 4] = [
    (Preset::CommonTextConfig, "Common"),
    (Preset::AllTextTypes, "All text types"),
    (Preset::PlainTextOnly, "Plain text"),
    (Preset::Custom, "Custom"),
];

fn group_title(group: Group) -> &'static str {
    match group {
        Group::PlainText => "Plain text",
        Group::Markup => "Markup and documents",
        Group::Data => "Data",
        Group::Configuration => "Configuration",
        Group::Systems => "C, C++ and systems languages",
        Group::Managed => "Java, .NET and JVM languages",
        Group::Scripts => "Scripts",
        Group::Web => "Web",
        Group::Build => "Build and project files",
        Group::Scientific => "Scientific and shaders",
    }
}

const WINDOWS_NOTE: &str = "Adds Kwil to “Open with” for your account only. Windows keeps the default app your choice: set it in Settings › Apps › Default apps.";
const MACOS_NOTE: &str = "Asks Launch Services to list this Kwil app for the chosen types, for your account only.";
const LINUX_NOTE: &str =
    "Adds a desktop entry and file-type choices for your account only. Nothing outside your home folder changes.";
const BUILD_NOTE: &str =
    "Registrations point to this cargo build folder. A rebuild replaces the executable. You can still register.";

/// What the platform will do, stated before anything is requested.
fn platform_note() -> &'static str {
    if cfg!(windows) {
        WINDOWS_NOTE
    } else if cfg!(target_os = "macos") {
        MACOS_NOTE
    } else {
        LINUX_NOTE
    }
}

fn error_text(error: &ActionError) -> String {
    match &error.kind {
        ActionErrorKind::Busy => "A registration request is still running.".into(),
        ActionErrorKind::Queue(_) => "The registration service is not accepting requests; try again.".into(),
        ActionErrorKind::EmptySelection => "Select at least one file type.".into(),
        ActionErrorKind::UnadoptedCapacity { selected, limit } => {
            format!("{selected} types selected; this build registers at most {limit} at once.")
        }
        ActionErrorKind::MissingContentTypes(missing) => {
            let list: Vec<&str> = missing.iter().take(8).map(Extension::as_str).collect();
            format!("No verified content type for: {}{}", list.join(", "), if missing.len() > 8 { ", …" } else { "" })
        }
        ActionErrorKind::StaleReview => "The selection changed after the review; review again.".into(),
        ActionErrorKind::StaleCurrentFile => "The current file changed; review again.".into(),
        ActionErrorKind::InvalidNativePath => "Kwil's own path cannot be registered.".into(),
        ActionErrorKind::Extension(kwil_core_commands::file_types::ExtensionError::UnsafeAssociation) =>
            "Executable scripts, system-managed types and non-text formats cannot be registered. You can still edit them in Kwil.".into(),
        ActionErrorKind::Extension(_) => "Use letters, digits, _, - or + (up to 64), like “log” or “.cfg”.".into(),
        ActionErrorKind::Exhausted => "The registration journal is full; see the settings documentation.".into(),
    }
}

/// One plain sentence about the real state, and whether it needs attention.
fn status_text(service: &FileTypeRegistration) -> (String, bool) {
    match service.registration_status() {
        RegistrationStatus::Pending => return ("Working…".into(), false),
        RegistrationStatus::Failed { message, .. } => return (desktop::visible(message, 200), true),
        _ => {}
    }
    match service.registered() {
        Some([]) if service.has_registration() => {
            ("Some Kwil entries need attention. Select their types and unregister to retry.".into(), true)
        }
        Some([]) => ("No file types registered.".into(), false),
        Some(types) => {
            let n = types.len();
            (format!("Kwil is in “Open with” for {n} file type{}.", if n == 1 { "" } else { "s" }), false)
        }
        // The receipt cannot name single types (Linux), or no status yet.
        None if service.has_registration() => ("Kwil is registered.".into(), false),
        None => ("Checking file types…".into(), false),
    }
}

/// Whether the last known status names this type as registered. Unknown and
/// pending states are not claimed either way; the count line says which.
fn registered(service: &FileTypeRegistration, extension: &Extension) -> bool {
    service
        .registered()
        .filter(|_| !matches!(service.registration_status(), RegistrationStatus::Pending))
        .is_some_and(|types| types.contains(extension))
}

/// What badge fits in the remaining width of a registered extension cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegisteredBadge {
    Full,
    Compact,
    Dot,
    None,
}

fn registered_badge(available: usize, full_w: usize, compact_w: usize, dot_w: usize) -> RegisteredBadge {
    if available >= full_w {
        RegisteredBadge::Full
    } else if available >= compact_w {
        RegisteredBadge::Compact
    } else if available >= dot_w {
        RegisteredBadge::Dot
    } else {
        RegisteredBadge::None
    }
}

/// One rule for every type: the checkbox reads ".ext"; a registered type adds
/// a quiet accent "registered" (or compact fallback in narrow cells) after it.
/// Unregistered types carry no label.
#[allow(clippy::too_many_arguments)]
fn type_cell(
    buf: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    cell: Rect,
    service: &FileTypeRegistration,
    extension: &Extension,
    hovered: bool,
    c: &Colors,
    s: &Sizes,
) {
    let label = format!(".{}", extension.as_str());
    let checked = service.selection().contains(extension);
    let check = desktop::checkbox(buf, stride, font, cell, &label, checked, hovered, false, true, c, s);
    if registered(service, extension) {
        let x = check.x + check.w + s.gap + font.measure(&label, cell.w) + s.gap;
        let mark = Rect { x, w: (cell.x + cell.w).saturating_sub(x), ..cell };
        let full_w = font.small().width("registered");
        let compact_w = font.small().width("reg.");
        let dot_size = (s.hairline.max(2) * 3).min(mark.h);
        match registered_badge(mark.w, full_w, compact_w, dot_size) {
            RegisteredBadge::Full => {
                desktop::label(buf, stride, font.small(), mark, "registered", c.accent);
            }
            RegisteredBadge::Compact => {
                desktop::label(buf, stride, font.small(), mark, "reg.", c.accent);
            }
            RegisteredBadge::Dot => {
                let y = mark.y + (mark.h.saturating_sub(dot_size)) / 2;
                crate::canvas::Canvas::new(buf, stride).fill(Rect { x: mark.x, y, w: dot_size, h: dot_size }, c.accent);
            }
            RegisteredBadge::None => {}
        }
    }
}

/// Page-local state: custom-extension draft and scroll. Everything else is
/// read from the service on each paint.
#[derive(Default)]
pub(super) struct RegistrationUi {
    pub setup: bool,
    scroll: usize,
    rows: (usize, usize),
    custom: String,
    cursor: usize,
    select_all: bool,
    field_focused: bool,
    error: Option<String>,
}

pub(super) struct AccessibleItem {
    pub code: u32,
    pub label: String,
    pub checked: Option<bool>,
    pub enabled: bool,
}

pub(super) struct AccessibilitySnapshot {
    pub notes: Vec<String>,
    pub custom_text: String,
    pub field_code: u32,
    pub add_code: u32,
    pub presets: Vec<AccessibleItem>,
    pub groups: Vec<(String, AccessibleItem)>,
    pub extensions: Vec<AccessibleItem>,
    pub actions: Vec<AccessibleItem>,
}

pub(super) struct Page {
    pub service: FileTypeRegistration,
    pub ui: RegistrationUi,
}

/// Flattened list: group headers and rows of checkbox cells.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Header(usize),
    Cells(Vec<u32>),
}

fn lines(selection: &Selection, columns: usize) -> Vec<Line> {
    let columns = columns.max(1);
    let mut out = Vec::new();
    for (g, group) in file_types::groups().iter().enumerate() {
        out.push(Line::Header(g));
        let cells: Vec<u32> = file_types::catalog()
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.group == *group)
            .map(|(index, _)| TOGGLE | index as u32)
            .collect();
        out.extend(cells.chunks(columns).map(|chunk| Line::Cells(chunk.to_vec())));
    }
    // Selected extensions outside the catalog: added by hand.
    let custom: Vec<u32> = selection
        .extensions()
        .iter()
        .enumerate()
        .filter(|(_, ext)| !file_types::catalog().iter().any(|entry| entry.extension == ext.as_str()))
        .map(|(index, _)| CUSTOM | index as u32)
        .collect();
    if !custom.is_empty() {
        out.push(Line::Header(usize::MAX));
        out.extend(custom.chunks(columns).map(|chunk| Line::Cells(chunk.to_vec())));
    }
    out
}

impl HostedPage for Page {
    fn title(&self) -> &'static str {
        "File types"
    }
    fn summary(&self) -> String {
        let (status, _) = status_text(&self.service);
        format!("Open files with Kwil from your file manager · {status}")
    }
    fn keywords(&self) -> &'static str {
        "register file types extensions associations open with default app explorer finder"
    }
    fn draw(
        &mut self,
        buf: &mut [u32],
        stride: usize,
        font: &mut font::UiFont,
        content: Rect,
        c: &Colors,
        s: &Sizes,
        hover: Option<u32>,
        hits: &mut Hits<Target>,
    ) {
        if content.h < s.control * 10 || content.w < s.control * 18 {
            self.draw_compact(buf, stride, font, content, c, s, hover, hits);
            return;
        }
        let hot = |code| hover == Some(code);
        let area = inset(content, s.pad);
        let mut y = area.y;
        // Platform truth first.
        for line in desktop::wrap(font, platform_note(), area.w, 2) {
            desktop::label(buf, stride, font, Rect { x: area.x, y, w: area.w, h: s.text }, &line, c.muted);
            y += s.text;
        }
        if self.service.registers_build_folder() {
            for line in desktop::wrap(font, BUILD_NOTE, area.w, 3) {
                desktop::label(buf, stride, font, Rect { x: area.x, y, w: area.w, h: s.text }, &line, c.error);
                y += s.text;
            }
        }
        y += s.gap;
        // Presets.
        let labels: Vec<&str> = PRESETS.iter().map(|(_, label)| *label).collect();
        let bar = Rect { x: area.x, y, w: area.w, h: s.control };
        let current = PRESETS.iter().position(|(preset, _)| *preset == self.service.selection().preset());
        if let Some(segments) = desktop::segments(font, bar, &labels, s) {
            let hovered = (0..PRESETS.len()).find(|i| hot(PRESET | *i as u32));
            desktop::segmented(buf, stride, font, &segments, &labels, current, hovered, None, c, s);
            for (i, rect) in segments.iter().enumerate() {
                hits.push(*rect, Target::Hosted(PRESET | i as u32));
            }
        }
        y += s.control + s.gap;
        // Custom extension entry.
        let add_w = desktop::button_width(font, "Add", s);
        let field = Rect { x: area.x, y, w: area.w.saturating_sub(add_w + s.gap).min(s.control * 10), h: s.control };
        let add = Rect { x: field.x + field.w + s.gap, y, w: add_w, h: s.control };
        desktop::text_field(
            buf,
            stride,
            font,
            field,
            Field {
                text: &self.ui.custom,
                cursor: self.ui.cursor.min(self.ui.custom.len()),
                placeholder: "Add an extension, like .cfg",
                focused: self.ui.field_focused,
                hovered: hot(FIELD),
                search: false,
                clear: false,
            },
            c,
            s,
        );
        hits.push(field, Target::Hosted(FIELD));
        desktop::button(buf, stride, font, add, "Add", Style::Secondary, hot(ADD), false, c, s);
        hits.push(add, Target::Hosted(ADD));
        y += s.control + s.gap;
        let bottom_y = self.draw_actions(buf, stride, font, area, y, c, s, hover, hits);
        // Scrollable grid of the catalog, bounded to the visible lines.
        let list = Rect { x: area.x, y, w: area.w, h: bottom_y.saturating_sub(y) };
        let cell_w = (s.control * 9).min(list.w.saturating_sub(s.thumb + s.gap)).max(1);
        let columns = (list.w.saturating_sub(s.thumb + s.gap) / cell_w).max(1);
        let row_h = s.list_row;
        let all = lines(self.service.selection(), columns);
        let visible = (list.h / row_h).max(1);
        self.ui.scroll = self.ui.scroll.min(all.len().saturating_sub(visible));
        self.ui.rows = (visible, all.len());
        for (slot, line) in all.iter().skip(self.ui.scroll).take(visible).enumerate() {
            let r = Rect { x: list.x, y: list.y + slot * row_h, w: list.w.saturating_sub(s.thumb + s.gap), h: row_h };
            if r.y + r.h > list.y + list.h {
                break;
            }
            match line {
                Line::Header(group) => {
                    let title = file_types::groups().get(*group).map_or("Added by you", |g| group_title(*g));
                    let pen = desktop::label(buf, stride, font, Rect { w: r.w / 2, ..r }, title, c.fg);
                    if let Some(group) = file_types::groups().get(*group) {
                        Self::group_toggle(buf, stride, font, r, pen, *group, &self.service, hover, c, s, hits);
                    }
                }
                Line::Cells(cells) => {
                    for (i, code) in cells.iter().enumerate() {
                        let cell = Rect { x: r.x + i * cell_w, w: cell_w - s.gap, ..r };
                        let extension = match code & MASK {
                            TOGGLE => file_types::catalog()
                                .get((code & !MASK) as usize)
                                .and_then(|e| Extension::parse(e.extension).ok()),
                            _ => self.service.selection().extensions().get((code & !MASK) as usize).cloned(),
                        };
                        let Some(extension) = extension else { continue };
                        type_cell(buf, stride, font, cell, &self.service, &extension, hot(*code), c, s);
                        hits.push(cell, Target::Hosted(*code));
                    }
                }
            }
        }
        desktop::scroll_thumb(
            buf,
            stride,
            Rect { x: list.x + list.w - s.thumb - s.gap, y: list.y, w: s.thumb + s.gap, h: visible * row_h },
            self.ui.scroll,
            visible,
            all.len(),
            c,
            s,
        );
    }
}

impl Page {
    #[allow(clippy::too_many_arguments)]
    fn group_toggle(
        buf: &mut [u32],
        stride: usize,
        font: &mut font::UiFont,
        row: Rect,
        pen: usize,
        group: Group,
        service: &FileTypeRegistration,
        hover: Option<u32>,
        c: &Colors,
        s: &Sizes,
        hits: &mut Hits<Target>,
    ) {
        let all_on = file_types::catalog()
            .iter()
            .filter(|e| e.group == group)
            .all(|e| Extension::parse(e.extension).is_ok_and(|x| service.selection().contains(&x)));
        let label = if all_on { "Clear group" } else { "Select group" };
        let code = GROUP | group as u32;
        let w = desktop::button_width(font, label, s);
        let max_w = (row.x + row.w).saturating_sub(pen + s.gap);
        if max_w < w.min(s.control * 2) {
            return;
        }
        let w = w.min(max_w);
        let h = s.control.min(row.h);
        let b = Rect { x: pen + s.gap, y: row.y + (row.h.saturating_sub(h)) / 2, w, h };
        desktop::button(buf, stride, font, b, label, Style::Link, hover == Some(code), false, c, s);
        hits.push(b, Target::Hosted(code));
    }

    fn action_specs(&self) -> Vec<(u32, &'static str, Style, bool)> {
        let status = self.service.registration_status();
        let pending = matches!(status, RegistrationStatus::Pending);
        let failed = matches!(status, RegistrationStatus::Failed { .. });
        let ready = self.service.registered().is_some() && !pending;
        let has_selection = !self.service.selection().extensions().is_empty();
        let mut actions = vec![
            (PRIMARY, "Register selected", Style::Primary, ready && has_selection),
            (UNREGISTER, "Unregister selected", Style::Danger, ready && has_selection),
            (REGISTER_ALL, "Register all text types", Style::Secondary, ready),
        ];
        if failed {
            actions.push((RETRY, "Retry", Style::Primary, !pending));
        }
        actions
    }

    /// Keep all actions visible (including Retry when status failed). Wrap whole
    /// buttons on narrow pages and never overlap content above `min_y`.
    #[allow(clippy::too_many_arguments)]
    fn draw_actions(
        &self,
        buf: &mut [u32],
        stride: usize,
        font: &mut font::UiFont,
        area: Rect,
        min_y: usize,
        c: &Colors,
        s: &Sizes,
        hover: Option<u32>,
        hits: &mut Hits<Target>,
    ) -> usize {
        let actions = self.action_specs();
        let mut placed = Vec::new();
        let (mut x, mut row) = (0, 0);
        for (code, label, style, active) in actions {
            let w = desktop::button_width(font, label, s).min(area.w);
            if x > 0 && x + w > area.w {
                row += 1;
                x = 0;
            }
            placed.push((code, label, style, active, x, row, w));
            x += w + s.gap;
        }
        let height = (row + 1) * (s.control + s.gap) - s.gap;
        let y = (area.y + area.h).saturating_sub(height).max(min_y);
        for (code, label, style, active, x, row, w) in placed {
            let by = y + row * (s.control + s.gap);
            if by >= area.y + area.h {
                continue;
            }
            let r = Rect { x: area.x + x, y: by, w, h: s.control.min((area.y + area.h).saturating_sub(by)) };
            desktop::button(
                buf,
                stride,
                font,
                r,
                label,
                if active { style } else { Style::Subtle },
                hover == Some(code),
                false,
                c,
                s,
            );
            if active {
                hits.push(r, Target::Hosted(code));
            }
        }
        let (state, attention) = status_text(&self.service);
        let text = self.ui.error.as_deref().unwrap_or(&state);
        let wrapped = desktop::wrap(font, text, area.w, 2);
        let top = y.saturating_sub(s.gap + wrapped.len() * s.text);
        if top >= min_y {
            for (index, line) in wrapped.iter().enumerate() {
                let r = Rect { x: area.x, y: top + index * s.text, w: area.w, h: s.text };
                desktop::label(
                    buf,
                    stride,
                    font,
                    r,
                    line,
                    if attention || self.ui.error.is_some() { c.error } else { c.muted },
                );
            }
            top.saturating_sub(s.gap)
        } else {
            min_y
        }
    }
    /// Small windows scroll the entire form, not just the extension grid. The
    /// explicit action stays in its own reserved row and cannot cover a field.
    #[allow(clippy::too_many_arguments)]
    fn draw_compact(
        &mut self,
        buf: &mut [u32],
        stride: usize,
        font: &mut font::UiFont,
        content: Rect,
        c: &Colors,
        s: &Sizes,
        hover: Option<u32>,
        hits: &mut Hits<Target>,
    ) {
        let area = inset(content, s.hairline * 2);
        if area.h < s.control {
            return;
        }
        let bottom_y = self.draw_actions(buf, stride, font, area, area.y, c, s, hover, hits);
        let top = Rect { h: bottom_y.saturating_sub(area.y + s.hairline * 2), ..area };
        let columns = (top.w.saturating_sub(s.thumb + s.gap) / (s.control * 9).max(1)).max(1);
        let rows = lines(self.service.selection(), columns);
        let notes = if self.service.registers_build_folder() {
            desktop::wrap(font, BUILD_NOTE, top.w.saturating_sub(s.thumb + s.gap), 4)
        } else {
            vec!["Scroll for all types · Open with only".into()]
        };
        let total = rows.len() + 3 + notes.len();
        let visible = top.h / s.list_row.max(1);
        self.ui.scroll = self.ui.scroll.min(total.saturating_sub(visible.max(1)));
        self.ui.rows = (visible.max(1), total);
        for slot in 0..visible {
            let index = self.ui.scroll + slot;
            if index >= total {
                break;
            }
            let row = Rect {
                x: top.x,
                y: top.y + slot * s.list_row,
                w: top.w.saturating_sub(s.thumb + s.gap),
                h: s.list_row,
            };
            if index < notes.len() {
                desktop::label(buf, stride, font, row, &notes[index], c.muted);
                continue;
            }
            let index = index - notes.len() + 1;
            match index {
                1 | 2 => {
                    let first = (index - 1) * 2;
                    for (i, (preset, _)) in PRESETS.iter().enumerate().skip(first).take(2) {
                        let width = row.w.saturating_sub(s.gap) / 2;
                        let r =
                            Rect { x: row.x + (i - first) * (width + s.gap), w: width, h: s.control.min(row.h), ..row };
                        let label = match i {
                            0 => "Common",
                            1 => "All text types",
                            2 => "Plain text",
                            _ => "Custom",
                        };
                        let code = PRESET | i as u32;
                        let style = if self.service.selection().preset() == *preset {
                            Style::Primary
                        } else {
                            Style::Secondary
                        };
                        desktop::button(buf, stride, font, r, label, style, hover == Some(code), false, c, s);
                        hits.push(r, Target::Hosted(code));
                    }
                }
                3 => {
                    let add_w = (s.control * 2).min(row.w / 3);
                    let field = Rect { w: row.w.saturating_sub(add_w + s.gap), h: s.control.min(row.h), ..row };
                    desktop::text_field(
                        buf,
                        stride,
                        font,
                        field,
                        Field {
                            text: &self.ui.custom,
                            cursor: self.ui.cursor.min(self.ui.custom.len()),
                            placeholder: "Custom extension",
                            focused: self.ui.field_focused,
                            hovered: hover == Some(FIELD),
                            search: false,
                            clear: false,
                        },
                        c,
                        s,
                    );
                    hits.push(field, Target::Hosted(FIELD));
                    let add = Rect { x: field.x + field.w + s.gap, w: add_w, ..field };
                    desktop::button(buf, stride, font, add, "Add", Style::Secondary, hover == Some(ADD), false, c, s);
                    hits.push(add, Target::Hosted(ADD));
                }
                _ => match &rows[index - 4] {
                    Line::Header(group) => {
                        let title = file_types::groups().get(*group).map_or("Added by you", |g| group_title(*g));
                        let pen = desktop::label(buf, stride, font, Rect { w: row.w / 2, ..row }, title, c.muted);
                        if let Some(group) = file_types::groups().get(*group) {
                            Self::group_toggle(buf, stride, font, row, pen, *group, &self.service, hover, c, s, hits);
                        }
                    }
                    Line::Cells(cells) => {
                        for (i, code) in cells.iter().enumerate() {
                            let extension = if code & MASK == TOGGLE {
                                file_types::catalog()
                                    .get((code & !MASK) as usize)
                                    .and_then(|e| Extension::parse(e.extension).ok())
                            } else {
                                self.service.selection().extensions().get((code & !MASK) as usize).cloned()
                            };
                            if let Some(extension) = extension {
                                let width = row.w / columns;
                                let r = Rect { x: row.x + i * width, w: width.saturating_sub(s.gap), ..row };
                                type_cell(buf, stride, font, r, &self.service, &extension, hover == Some(*code), c, s);
                                hits.push(r, Target::Hosted(*code));
                            }
                        }
                    }
                },
            }
        }
        desktop::scroll_thumb(
            buf,
            stride,
            Rect { x: area.x + area.w.saturating_sub(s.thumb), w: s.thumb, ..top },
            self.ui.scroll,
            visible,
            total,
            c,
            s,
        );
    }
    pub(super) fn custom_focused(&self) -> bool {
        self.ui.field_focused
    }
    pub(super) fn blur_custom(&mut self) {
        self.ui.field_focused = false;
        self.ui.select_all = false;
    }
    pub(super) fn accessibility_state(&self) -> AccessibilitySnapshot {
        let mut notes = vec![platform_note().to_owned()];
        if self.service.registers_build_folder() {
            notes.push(BUILD_NOTE.to_owned());
        }
        let (status, _) = status_text(&self.service);
        notes.push(self.ui.error.clone().unwrap_or(status));
        let current_preset = self.service.selection().preset();
        let presets = PRESETS
            .iter()
            .enumerate()
            .map(|(i, (preset, label))| AccessibleItem {
                code: PRESET | i as u32,
                label: (*label).to_owned(),
                checked: Some(*preset == current_preset),
                enabled: true,
            })
            .collect();
        let mut groups = Vec::new();
        let mut extensions = Vec::new();
        for (g, group) in file_types::groups().iter().enumerate() {
            let group_entries: Vec<(usize, Extension)> = file_types::catalog()
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.group == *group)
                .filter_map(|(index, entry)| Extension::parse(entry.extension).ok().map(|ext| (index, ext)))
                .collect();
            let all_on = group_entries.iter().all(|(_, ext)| self.service.selection().contains(ext));
            groups.push((
                group_title(*group).to_owned(),
                AccessibleItem {
                    code: GROUP | g as u32,
                    label: if all_on { "Clear group".into() } else { "Select group".into() },
                    checked: None,
                    enabled: true,
                },
            ));
            for (index, ext) in group_entries {
                let is_reg = registered(&self.service, &ext);
                extensions.push(AccessibleItem {
                    code: TOGGLE | index as u32,
                    label: if is_reg {
                        format!(".{} (registered)", ext.as_str())
                    } else {
                        format!(".{}", ext.as_str())
                    },
                    checked: Some(self.service.selection().contains(&ext)),
                    enabled: true,
                });
            }
        }
        for (index, ext) in self.service.selection().extensions().iter().enumerate() {
            if !file_types::catalog().iter().any(|entry| entry.extension == ext.as_str()) {
                let is_reg = registered(&self.service, ext);
                extensions.push(AccessibleItem {
                    code: CUSTOM | index as u32,
                    label: if is_reg {
                        format!(".{} (registered)", ext.as_str())
                    } else {
                        format!(".{}", ext.as_str())
                    },
                    checked: Some(true),
                    enabled: true,
                });
            }
        }
        let actions = self
            .action_specs()
            .into_iter()
            .map(|(code, label, _, enabled)| AccessibleItem { code, label: label.to_owned(), checked: None, enabled })
            .collect();
        AccessibilitySnapshot {
            notes,
            custom_text: self.ui.custom.clone(),
            field_code: FIELD,
            add_code: ADD,
            presets,
            groups,
            extensions,
            actions,
        }
    }
    /// One click; every action is a real service call or a local selection edit.
    pub(super) fn click(&mut self, code: u32) {
        self.ui.error = None;
        let result: Result<(), String> = match (code & MASK, code) {
            (PRESET, _) => {
                if let Some((preset, _)) = PRESETS.get((code & !MASK) as usize) {
                    // Custom keeps the current choices; the others replace them.
                    if *preset != Preset::Custom {
                        *self.service.selection_mut() = Selection::new(*preset);
                    } else {
                        if let Some(first) = self.service.selection().extensions().first().cloned() {
                            let _ = self.service.selection_mut().toggle(first, true);
                        }
                        self.ui.field_focused = true;
                        self.ui.cursor = self.ui.custom.len();
                        self.ui.select_all = false;
                    }
                }
                Ok(())
            }
            (TOGGLE, _) => file_types::catalog()
                .get((code & !MASK) as usize)
                .and_then(|entry| Extension::parse(entry.extension).ok())
                .map_or(Ok(()), |extension| {
                    let on = !self.service.selection().contains(&extension);
                    self.service.selection_mut().toggle(extension, on).map_err(|_| "Too many types selected".into())
                }),
            (CUSTOM, _) => {
                let extension = self.service.selection().extensions().get((code & !MASK) as usize).cloned();
                extension.map_or(Ok(()), |extension| {
                    self.service.selection_mut().toggle(extension, false).map_err(|_| "Selection unchanged".into())
                })
            }
            (GROUP, _) => {
                let group = file_types::groups().get((code & !MASK) as usize).copied();
                let entries: Vec<Extension> = file_types::catalog()
                    .iter()
                    .filter(|entry| Some(entry.group) == group)
                    .filter_map(|entry| Extension::parse(entry.extension).ok())
                    .collect();
                let on = !entries.iter().all(|e| self.service.selection().contains(e));
                entries
                    .into_iter()
                    .try_for_each(|e| self.service.selection_mut().toggle(e, on))
                    .map_err(|_| "Too many types selected".into())
            }
            (_, FIELD) => {
                if !self.ui.field_focused {
                    self.ui.cursor = self.ui.custom.len();
                }
                self.ui.field_focused = true;
                self.ui.select_all = false;
                Ok(())
            }
            (_, ADD) => self.add_custom(),
            (_, PRIMARY) => self.service.register_checked().map_err(|e| error_text(&e)),
            (_, UNREGISTER) => self.service.unregister_checked().map_err(|e| error_text(&e)),
            (_, REGISTER_ALL) => self.service.register_all_text().map_err(|e| error_text(&e)),
            (_, RETRY) => self.service.status().map(|_| ()).map_err(|e| error_text(&e)),
            _ => Ok(()),
        };
        if code != FIELD && code != ADD && code != (PRESET | 3) {
            self.ui.field_focused = false;
            self.ui.select_all = false;
        }
        self.ui.error = result.err();
    }

    fn add_custom(&mut self) -> Result<(), String> {
        let text = self.ui.custom.trim().to_owned();
        if text.is_empty() {
            return Ok(());
        }
        self.service.selection_mut().add_custom(&text).map_err(|error| {
            error_text(&ActionError {
                kind: ActionErrorKind::Extension(error),
                action: kwil_view_model::file_type_registration::RegistrationAction::Status,
            })
        })?;
        self.ui.custom.clear();
        self.ui.cursor = 0;
        self.ui.select_all = false;
        Ok(())
    }

    fn clear_selected_custom(&mut self) {
        self.ui.custom.clear();
        self.ui.cursor = 0;
        self.ui.select_all = false;
    }

    pub(super) fn paste(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if !trimmed.chars().all(|c| c.is_ascii_graphic()) {
            self.ui.error = Some("Use letters, digits, _, - or + (up to 64), like “log” or “.cfg”.".into());
            return;
        }
        self.ui.field_focused = true;
        if self.ui.select_all {
            self.clear_selected_custom();
        }
        let max = file_types::MAX_EXTENSION_BYTES + 1;
        let room = max.saturating_sub(self.ui.custom.len());
        let insert = &trimmed[..trimmed.len().min(room)];
        let cursor = self.ui.cursor.min(self.ui.custom.len());
        self.ui.custom.insert_str(cursor, insert);
        self.ui.cursor = cursor + insert.len();
    }

    /// Keys while the page is showing. Text goes only to the custom field;
    /// extensions are ASCII, so IME commits are not accepted here.
    /// Returns `true` when the key was handled (e.g. Escape blurred the field).
    pub(super) fn key(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState) -> bool {
        self.ui.error = None;
        self.ui.cursor = self.ui.cursor.min(self.ui.custom.len());
        match key {
            Key::Named(NamedKey::Escape) if self.ui.field_focused => {
                self.blur_custom();
                return true;
            }
            Key::Named(NamedKey::Escape) => return false,
            Key::Named(NamedKey::Home) if self.ui.field_focused => {
                self.ui.cursor = 0;
                self.ui.select_all = false;
            }
            Key::Named(NamedKey::End) if self.ui.field_focused => {
                self.ui.cursor = self.ui.custom.len();
                self.ui.select_all = false;
            }
            Key::Named(NamedKey::ArrowLeft) if self.ui.field_focused => {
                self.ui.cursor = if self.ui.select_all { 0 } else { self.ui.cursor.saturating_sub(1) };
                self.ui.select_all = false;
            }
            Key::Named(NamedKey::ArrowRight) if self.ui.field_focused => {
                self.ui.cursor = if self.ui.select_all {
                    self.ui.custom.len()
                } else {
                    (self.ui.cursor + 1).min(self.ui.custom.len())
                };
                self.ui.select_all = false;
            }
            Key::Named(NamedKey::Home) => self.ui.scroll = 0,
            Key::Named(NamedKey::End) => self.ui.scroll = usize::MAX,
            Key::Named(NamedKey::Enter) if !self.ui.custom.is_empty() => {
                self.ui.error = self.add_custom().err();
            }
            Key::Named(NamedKey::Backspace) if self.ui.field_focused => {
                if self.ui.select_all {
                    self.clear_selected_custom();
                } else if self.ui.cursor > 0 {
                    let prev = self.ui.custom[..self.ui.cursor].char_indices().next_back().map_or(0, |(idx, _)| idx);
                    self.ui.custom.remove(prev);
                    self.ui.cursor = prev;
                }
            }
            Key::Named(NamedKey::Delete) if self.ui.field_focused => {
                if self.ui.select_all {
                    self.clear_selected_custom();
                } else if self.ui.cursor < self.ui.custom.len() {
                    self.ui.custom.remove(self.ui.cursor);
                }
            }
            Key::Character(c)
                if self.ui.field_focused && (mods.control_key() || mods.super_key()) && c.eq_ignore_ascii_case("a") =>
            {
                self.ui.select_all = !self.ui.custom.is_empty();
                self.ui.cursor = self.ui.custom.len();
            }
            Key::Named(NamedKey::ArrowDown | NamedKey::PageDown) => {
                let (visible, total) = self.ui.rows;
                self.ui.scroll = desktop::wheel(self.ui.scroll, false, visible, total);
            }
            Key::Named(NamedKey::ArrowUp | NamedKey::PageUp) => {
                let (visible, total) = self.ui.rows;
                self.ui.scroll = desktop::wheel(self.ui.scroll, true, visible, total);
            }
            _ if !(mods.control_key() || mods.super_key()) => {
                if let Some(text) = text.filter(|t| t.chars().all(|c| c.is_ascii_graphic())) {
                    self.ui.field_focused = true;
                    if self.ui.select_all {
                        self.clear_selected_custom();
                    }
                    let max = file_types::MAX_EXTENSION_BYTES + 1;
                    if self.ui.custom.len() + text.len() <= max {
                        let cursor = self.ui.cursor.min(self.ui.custom.len());
                        self.ui.custom.insert_str(cursor, text);
                        self.ui.cursor = cursor + text.len();
                    }
                }
            }
            _ => return false,
        }
        true
    }
}

impl App {
    pub(super) fn settings_hosted_available(&self) -> bool {
        self.file_types.is_some()
    }

    pub(super) fn settings_hosted_click(&mut self, code: u32) {
        if let Some(page) = &mut self.file_types {
            page.click(code);
        }
        self.settings_epoch = self.settings_epoch.wrapping_add(1);
        self.palette_redraw();
    }

    pub(super) fn settings_hosted_key(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let is_paste = (self.mods.control_key() || self.mods.super_key())
            && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v"));
        if is_paste {
            let hwnd = self.desktop_window.as_ref().map_or(0, |d| d.gfx.hwnd);
            if let Ok(Some(text)) = clipboard::SystemClipboard(hwnd).get_text(file_types::MAX_EXTENSION_BYTES + 1)
                && let Some(page) = &mut self.file_types
            {
                page.paste(&text);
            }
        } else if let Some(page) = &mut self.file_types {
            page.key(&event.logical_key, event.text.as_deref(), self.mods);
        }
        self.settings_epoch = self.settings_epoch.wrapping_add(1);
        self.palette_redraw();
    }

    /// Opening the page asks the worker for the durable state first, so a
    /// restarted process shows an earlier registration before offering more.
    pub(super) fn settings_hosted_opened(&mut self) {
        if let Some(page) = &mut self.file_types {
            page.ui.error = page.service.status().err().map(|e| error_text(&e));
        }
    }

    /// Wheel over the hosted page.
    pub(super) fn settings_hosted_wheel(&mut self, up: bool) {
        if let Some(page) = &mut self.file_types {
            let (visible, total) = page.ui.rows;
            let next = desktop::wheel(page.ui.scroll, up, visible, total);
            if next != page.ui.scroll {
                page.ui.scroll = next;
                if self.welcome.visible() {
                    self.welcome_view.hits = desktop::Hits::default();
                    self.welcome_view.paint.request();
                } else {
                    self.settings_view.hover = None;
                    self.settings_view.paint.request();
                }
                self.request_frame();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_grid_lists_every_offered_extension_once_with_bounded_lines() {
        let selection = Selection::new(Preset::AllTextTypes);
        for columns in [1, 3, 7] {
            let all = lines(&selection, columns);
            let cells: Vec<u32> = all
                .iter()
                .filter_map(|line| match line {
                    Line::Cells(cells) => Some(cells.clone()),
                    Line::Header(_) => None,
                })
                .flatten()
                .collect();
            assert_eq!(cells.len(), file_types::catalog().len());
            assert!(all.iter().all(|line| !matches!(line, Line::Cells(c) if c.len() > columns)));
            let mut unique = cells.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), cells.len());
        }
        // Java, C/C++, headers and the common config/data/markup types are offered.
        for ext in ["java", "c", "cpp", "h", "hpp", "json", "toml", "yaml", "yml", "md"] {
            assert!(file_types::catalog().iter().any(|e| e.extension == ext), "{ext} missing");
        }
    }

    #[test]
    fn hand_added_extensions_get_their_own_section_and_codes() {
        let mut selection = Selection::default();
        selection.add_custom(".kwilcfg").unwrap();
        let all = lines(&selection, 4);
        assert!(all.contains(&Line::Header(usize::MAX)));
        assert!(all.iter().any(|line| matches!(line, Line::Cells(c) if c.contains(&CUSTOM))));
    }

    #[test]
    fn errors_never_claim_success_or_a_default_app() {
        let action = kwil_view_model::file_type_registration::RegistrationAction::Status;
        for kind in [
            ActionErrorKind::Busy,
            ActionErrorKind::EmptySelection,
            ActionErrorKind::UnadoptedCapacity { selected: 240, limit: 128 },
            ActionErrorKind::StaleReview,
            ActionErrorKind::Exhausted,
        ] {
            let text = error_text(&ActionError { kind, action: action.clone() }).to_lowercase();
            assert!(!text.contains("registered for") && !text.contains("default app"), "{text}");
        }
        assert!(platform_note().contains("account"));
        for note in [WINDOWS_NOTE, MACOS_NOTE, LINUX_NOTE] {
            assert!(note.contains("account only"), "{note}");
        }
        assert!(WINDOWS_NOTE.contains("Open with") && WINDOWS_NOTE.contains("your choice"));
        assert!(LINUX_NOTE.contains("home folder"));
        if cfg!(windows) {
            assert!(platform_note().contains("Open with") && platform_note().contains("your choice"));
        }
    }

    #[test]
    fn custom_field_editing_backspace_escape_paste_and_custom_preset_scroll() {
        use kwil_core_commands::associations::{
            AssociationAdapter, AssociationError, AssociationPlatform, Change, DefaultChoice, Location, StoredValue,
            ValueBudget,
        };
        use kwil_view_model::file_type_registration::{RegistrationContext, RegistrationLimits};
        struct Dummy;
        impl AssociationAdapter for Dummy {
            fn owner(&self) -> String {
                "dummy".into()
            }
            fn read(&mut self, _: &Location) -> Result<Option<StoredValue>, AssociationError> {
                Ok(None)
            }
            fn read_bounded(
                &mut self,
                _: &Location,
                _: &mut ValueBudget,
            ) -> Result<Option<StoredValue>, AssociationError> {
                Ok(None)
            }
            fn write(&mut self, _: &Location, _: Option<&StoredValue>) -> Result<(), AssociationError> {
                Ok(())
            }
            fn sync_restored(&mut self, _: &[Change]) -> Result<(), AssociationError> {
                Ok(())
            }
        }
        let dir = std::env::temp_dir().join(format!("kwil-ft-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let service = FileTypeRegistration::start(
            dir.join("journal.log"),
            RegistrationContext {
                platform: AssociationPlatform::Windows,
                executable: dir.join("kwil.exe"),
                content_types: Default::default(),
                default_choice: DefaultChoice::KeepCurrent,
                limits: RegistrationLimits::RootAdopted256,
            },
            || Ok(Dummy),
            std::sync::Arc::new(|| {}),
        )
        .unwrap();
        let mut page = Page { service, ui: RegistrationUi::default() };
        page.ui.custom = "abc".into();
        page.ui.cursor = 3;
        page.ui.field_focused = false;
        let none = ModifiersState::empty();
        // Backspace must NOT pop when custom field is unfocused.
        page.key(&Key::Named(NamedKey::Backspace), None, none);
        assert_eq!(page.ui.custom, "abc");
        // Focus field, move cursor left, insert in the middle, delete, and Escape blurs first.
        page.click(FIELD);
        assert!(page.custom_focused());
        page.key(&Key::Named(NamedKey::ArrowLeft), None, none);
        assert_eq!(page.ui.cursor, 2);
        page.key(&Key::Character("X".into()), Some("X"), none);
        assert_eq!(page.ui.custom, "abXc");
        page.key(&Key::Named(NamedKey::Backspace), None, none);
        assert_eq!(page.ui.custom, "abc");
        page.key(&Key::Named(NamedKey::Delete), None, none);
        assert_eq!(page.ui.custom, "ab");
        // Ctrl+A + paste replaces selection.
        page.key(&Key::Character("a".into()), None, ModifiersState::CONTROL);
        assert!(page.ui.select_all);
        page.paste(" .cfg \n");
        assert_eq!(page.ui.custom, ".cfg");
        // Escape blurs focused field first instead of falling through.
        assert!(page.key(&Key::Named(NamedKey::Escape), None, none));
        assert!(!page.custom_focused());
        assert!(!page.key(&Key::Named(NamedKey::Escape), None, none));
        // Clicking Custom preset must NOT jump to hardcoded scroll = 3.
        page.ui.scroll = 1;
        page.click(PRESET | 3);
        assert_eq!(page.ui.scroll, 1);
        assert!(page.custom_focused());
        drop(page);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_status_exposes_retry_action_and_retry_reissues_status() {
        use kwil_core_commands::associations::{
            AssociationAdapter, AssociationError, AssociationPlatform, Change, DefaultChoice, Location, StoredValue,
            ValueBudget,
        };
        use kwil_view_model::file_type_registration::{RegistrationContext, RegistrationLimits};
        struct Failing;
        impl AssociationAdapter for Failing {
            fn owner(&self) -> String {
                "failing".into()
            }
            fn read(&mut self, _: &Location) -> Result<Option<StoredValue>, AssociationError> {
                Err(AssociationError("status unavailable".into()))
            }
            fn read_bounded(
                &mut self,
                _: &Location,
                _: &mut ValueBudget,
            ) -> Result<Option<StoredValue>, AssociationError> {
                Err(AssociationError("status unavailable".into()))
            }
            fn write(&mut self, _: &Location, _: Option<&StoredValue>) -> Result<(), AssociationError> {
                Err(AssociationError("status unavailable".into()))
            }
            fn sync_restored(&mut self, _: &[Change]) -> Result<(), AssociationError> {
                Ok(())
            }
        }
        let dir = std::env::temp_dir().join(format!("kwil-ft-retry-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut service = FileTypeRegistration::start(
            dir.join("journal.log"),
            RegistrationContext {
                platform: AssociationPlatform::Windows,
                executable: dir.join("kwil.exe"),
                content_types: Default::default(),
                default_choice: DefaultChoice::KeepCurrent,
                limits: RegistrationLimits::RootAdopted256,
            },
            || Ok(Failing),
            std::sync::Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let _ = service.status().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(service.registration_status(), RegistrationStatus::Failed { .. }) {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            rx.recv_timeout(rem).unwrap();
            let _ = service.worker_ready();
        }
        let mut page = Page { service, ui: RegistrationUi::default() };
        let snap = page.accessibility_state();
        let retry = snap.actions.iter().find(|a| a.label == "Retry").expect("Retry action must be exposed on failure");
        assert_eq!(retry.code, RETRY);
        assert!(retry.enabled, "Retry must stay enabled after initial status failure");
        page.click(RETRY);
        assert!(page.ui.error.is_none(), "Retry must reissue status without error: {:?}", page.ui.error);
        drop(page);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registered_badge_falls_back_cleanly_in_narrow_cells() {
        assert_eq!(registered_badge(80, 60, 24, 6), RegisteredBadge::Full);
        assert_eq!(registered_badge(40, 60, 24, 6), RegisteredBadge::Compact);
        assert_eq!(registered_badge(10, 60, 24, 6), RegisteredBadge::Dot);
        assert_eq!(registered_badge(3, 60, 24, 6), RegisteredBadge::None);
    }
}
