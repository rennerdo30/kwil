//! First-run desktop card. Input remains owned by setup until explicit completion.
use super::*;
use crate::canvas::Canvas;
use desktop::{Colors, Hits, Sizes, Style};
use settings_ui::{HostedPage, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Next,
    Back,
    Skip,
    FileType(u32),
    /// Tick or untick "Use Kwil from the command line and Win+R".
    CommandLine,
}

#[derive(Default)]
pub(super) struct WelcomeView {
    pub paint: desktop::Paint,
    pub rows: (usize, usize),
    pub hits: Hits<Action>,
    pub area: Option<Rect>,
    pub scroll: usize,
    pub problem: Option<String>,
    pub focus: usize,
    /// The command-line choice, set by the owner of the state before each paint.
    pub command_line: Option<command_line_ui::Row>,
    /// Action under the pointer, for button hover.
    pub hover: Option<Action>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    model: &welcome::Model,
    view: &mut WelcomeView,
    page: Option<&mut filetypes_ui::Page>,
    pixels: &mut [u32],
    size: (usize, usize),
    font: &mut font::UiFont,
    theme: &kwil_core_commands::theme::Theme,
    metrics: &chrome::Metrics,
) -> Option<Rect> {
    view.hits = Hits::default();
    if !model.visible() {
        view.area = None;
        return None;
    }
    let (w, h) = size;
    let s = Sizes::new(metrics);
    let c = Colors::new(theme);
    let width = w;
    let height = h;
    let area = Rect { x: (w - width) / 2, y: (h - height) / 2, w: width, h: height };
    view.area = Some(area);
    let hover = view.hover;
    let hot = |action: Action| hover == Some(action);
    Canvas::new(pixels, w).fill(area, c.surface);
    let pad = metrics.dip(32.0).min(width / 4);
    let outer = desktop::inset(area, pad);
    let container_w = outer.w.min(metrics.dip(760.0));
    let inner = Rect { x: outer.x + (outer.w - container_w) / 2, w: container_w, ..outer };
    let footer_h = s.control.min(inner.h);
    let footer = Rect { y: inner.y + inner.h - footer_h, h: footer_h, ..inner };
    let title = if model.stage() == welcome::Stage::About { "Welcome to Kwil" } else { "Make Kwil yours" };
    let header = if model.stage() == welcome::Stage::About {
        0
    } else if h < metrics.dip(420.0) {
        s.text
    } else {
        s.header
    };
    if header > 0 {
        desktop::label(pixels, w, font.heading(), Rect { h: header.min(inner.h), ..inner }, title, c.fg);
    }
    let content_y = (inner.y + header).min(footer.y);
    let mut content = Rect { y: content_y, h: footer.y.saturating_sub(content_y + s.gap), ..inner };
    if model.stage() == welcome::Stage::About {
        let (visible, total) = draw_about(pixels, w, font, content, view.scroll, &c, &s, metrics);
        view.rows = (visible, total);
        view.scroll = view.scroll.min(total.saturating_sub(visible));
        if total > visible {
            desktop::scroll_thumb(
                pixels,
                w,
                Rect { x: content.x + content.w.saturating_sub(s.thumb), y: content.y, w: s.thumb, h: content.h },
                view.scroll,
                visible,
                total,
                &c,
                &s,
            );
        }
        let button = Rect {
            x: footer.x + footer.w.saturating_sub(metrics.dip(180.0)),
            w: metrics.dip(180.0).min(footer.w),
            ..footer
        };
        desktop::button(pixels, w, font, button, "Continue", Style::Primary, hot(Action::Next), false, &c, &s);
        view.hits.push(button, Action::Next);
        let skip = Rect { w: metrics.dip(120.0).min(footer.w / 3), ..footer };
        desktop::button(pixels, w, font, skip, "Not now", Style::Subtle, hot(Action::Skip), false, &c, &s);
        view.hits.push(skip, Action::Skip);
    } else {
        // The command-line choice sits under the file-type step, always visible.
        let choice = view.command_line.clone().filter(|_| content.h > s.control * 4).map(|row| {
            let height = s.control + s.text + s.gap;
            let choice = Rect { y: content.y + content.h - height, h: height, ..content };
            content.h -= height + s.gap;
            (choice, row)
        });
        if let Some(page) = page {
            page.ui.setup = true;
            let mut hits = Hits::default();
            page.draw(pixels, w, font, content, &c, &s, None, &mut hits);
            for (rect, target) in hits.iter() {
                if let Target::Hosted(code) = target {
                    view.hits.push(*rect, Action::FileType(*code));
                }
            }
        } else {
            let text = view
                .problem
                .as_deref()
                .unwrap_or("Preparing file-type registration… You can also set this up later in Settings.");
            for (i, line) in desktop::wrap(font, text, content.w, 4).iter().enumerate() {
                desktop::label(
                    pixels,
                    w,
                    font,
                    Rect { y: content.y + i * s.text, h: s.text, ..content },
                    line,
                    c.muted,
                );
            }
        }
        if let Some((choice, row)) = choice {
            draw_command_line_choice(pixels, w, font, choice, &row, &c, &s);
            view.hits.push(choice, Action::CommandLine);
        }
        let bw = metrics.dip(125.0).min(footer.w / 2);
        let back = Rect { w: bw, ..footer };
        desktop::button(pixels, w, font, back, "Back", Style::Secondary, hot(Action::Back), false, &c, &s);
        view.hits.push(back, Action::Back);
        let skip = Rect { x: footer.x + footer.w - bw, w: bw, ..footer };
        let label = if model.stage() == welcome::Stage::Registering { "Working…" } else { "Skip for now" };
        desktop::button(pixels, w, font, skip, label, Style::Subtle, hot(Action::Skip), false, &c, &s);
        if model.stage() != welcome::Stage::Registering {
            view.hits.push(skip, Action::Skip);
        }
    }
    view.focus = view.focus.min(view.hits.iter().count().saturating_sub(1));
    if let Some((rect, action)) = view.hits.iter().nth(view.focus) {
        // No keyboard-origin signal exists, so the dialog's keyboard target
        // (the one Enter activates) always shows the ring. Continue is the
        // one accent-filled button.
        let over = if *action == Action::Next { c.accent } else { c.surface };
        desktop::focus_ring(pixels, w, *rect, s.radius, over, &c, &s);
    }
    Some(area)
}

/// Checkbox, title and one state line. The whole block is the click target.
fn draw_command_line_choice(
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    area: Rect,
    row: &command_line_ui::Row,
    c: &Colors,
    s: &Sizes,
) {
    desktop::hline(pixels, stride, area.x, area.y, area.w, c, s);
    let line = Rect { y: area.y + s.gap, h: s.control, ..area };
    let boxed = desktop::checkbox(
        pixels,
        stride,
        font,
        line,
        "Use Kwil from the command line and Win+R",
        row.on,
        false,
        false,
        !row.busy,
        c,
        s,
    );
    let x = boxed.x + boxed.w + s.gap;
    let detail = Rect { x, y: line.y + line.h, w: area.w.saturating_sub(x - area.x), h: s.text };
    desktop::label(pixels, stride, font, detail, &row.detail, if row.problem { c.error } else { c.muted });
}

#[allow(clippy::too_many_arguments)]
fn draw_about(
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    area: Rect,
    scroll: usize,
    c: &Colors,
    s: &Sizes,
    m: &chrome::Metrics,
) -> (usize, usize) {
    let compact = area.h < m.dip(430.0);
    let row_h = s.text.max(1);
    let visible = (area.h / row_h).max(1);
    let offset_y = scroll.saturating_mul(row_h);
    let in_view = |top: usize, h: usize| -> Option<usize> {
        let shifted = top as isize - offset_y as isize;
        let end = shifted + h as isize;
        (end > 0 && shifted < area.h as isize).then_some(shifted.max(0) as usize + area.y)
    };
    let in_view_rect = |top: usize, h: usize| -> Option<Rect> {
        let shifted = top as isize - offset_y as isize;
        let start = shifted.max(0);
        let end = (shifted + h as isize).min(area.h as isize);
        (end > start).then_some(Rect { x: area.x, y: area.y + start as usize, w: area.w, h: (end - start) as usize })
    };
    let fits_line = |top: usize, h: usize| -> Option<usize> {
        let shifted = top as isize - offset_y as isize;
        (shifted >= 0 && shifted + h as isize <= area.h as isize).then_some(area.y + shifted as usize)
    };
    let mut rel_y = 0usize;
    if !compact {
        let icon_size = m.dip(48.0);
        if let Some(y) = fits_line(rel_y, icon_size) {
            desktop::blit_logo(pixels, stride, (area.x, y), icon_size);
            desktop::label(
                pixels,
                stride,
                font,
                Rect { x: area.x + icon_size + s.pad, y, w: area.w.saturating_sub(icon_size + s.pad), h: icon_size },
                "KWIL",
                c.muted,
            );
        }
        rel_y += icon_size + m.dip(20.0);
    }
    if let Some(r) = in_view_rect(rel_y, m.dip(46.0))
        && let Some(y) = in_view(rel_y, m.dip(46.0))
    {
        let h = m.dip(46.0).min(r.y + r.h - y);
        if h > 0 {
            desktop::label(pixels, stride, font.heading(), Rect { y, h, ..area }, "Make room for your text.", c.fg);
        }
    }
    rel_y += m.dip(48.0);
    let subtitle = "A fast, focused place for notes, code and big files. Open your work and get straight to it.";
    for line in desktop::wrap(font, subtitle, area.w, 2) {
        if let Some(y) = fits_line(rel_y, s.text) {
            desktop::label(pixels, stride, font, Rect { y, h: s.text, ..area }, &line, c.muted);
        }
        rel_y += s.text;
    }
    rel_y += m.dip(if compact { 12.0 } else { 24.0 });
    let features = [
        ("Big files. No heavy lifting.", welcome::BENEFITS[1]),
        ("A little more focus.", welcome::BENEFITS[2]),
        ("Your work stays yours.", welcome::BENEFITS[3]),
    ];
    if compact {
        for (title, _) in features {
            if let Some(y) = fits_line(rel_y, s.text) {
                desktop::label(pixels, stride, font, Rect { y, h: s.text, ..area }, title, c.fg);
            }
            rel_y += s.text + m.dip(5.0);
        }
    } else {
        let gap = m.dip(12.0);
        let width = area.w.saturating_sub(2 * gap) / 3;
        let height = m.dip(126.0);
        if let Some(clip) = in_view_rect(rel_y, height) {
            let base_y = area.y as isize + (rel_y as isize - offset_y as isize);
            let clip_bottom = clip.y + clip.h;
            for (i, (title, detail)) in features.iter().enumerate() {
                let x = area.x + i * (width + gap);
                let card = Rect { x, y: clip.y, w: width, h: clip.h };
                desktop::row(pixels, stride, card, desktop::RowState::new(false, false), c, s);
                let pad = m.dip(14.0);
                let content_x = x + pad;
                let content_w = width.saturating_sub(2 * pad);
                let bar_top = base_y + pad as isize;
                let bar_h = m.dip(3.0) as isize;
                let bar_y0 = bar_top.max(clip.y as isize);
                let bar_y1 = (bar_top + bar_h).min(clip_bottom as isize);
                if bar_y1 > bar_y0 {
                    Canvas::new(pixels, stride).fill(
                        Rect { x: content_x, y: bar_y0 as usize, w: m.dip(22.0), h: (bar_y1 - bar_y0) as usize },
                        c.accent,
                    );
                }
                let mut line_y = base_y + (pad + m.dip(12.0)) as isize;
                for line in desktop::wrap(font, title, content_w, 2) {
                    if line_y >= clip.y as isize && line_y + s.text as isize <= clip_bottom as isize {
                        desktop::label(
                            pixels,
                            stride,
                            font,
                            Rect { x: content_x, y: line_y as usize, w: content_w, h: s.text },
                            &line,
                            c.fg,
                        );
                    }
                    line_y += s.text as isize;
                }
                line_y += m.dip(6.0) as isize;
                for line in desktop::wrap(font, detail, content_w, 3) {
                    if line_y >= clip.y as isize && line_y + s.text as isize <= clip_bottom as isize {
                        desktop::label(
                            pixels,
                            stride,
                            font,
                            Rect { x: content_x, y: line_y as usize, w: content_w, h: s.text },
                            &line,
                            c.muted,
                        );
                    }
                    line_y += s.text as isize;
                }
            }
        }
        rel_y += height;
    }
    rel_y += m.dip(if compact { 8.0 } else { 20.0 });
    if let Some(y) = fits_line(rel_y, s.text) {
        desktop::label(pixels, stride, font, Rect { y, h: s.text, ..area }, welcome::TECHNOLOGY[0], c.accent);
    }
    rel_y += s.text + m.dip(4.0);
    for line in desktop::wrap(font, welcome::TECHNOLOGY[1], area.w, 3) {
        if let Some(y) = fits_line(rel_y, s.text) {
            desktop::label(pixels, stride, font, Rect { y, h: s.text, ..area }, &line, c.muted);
        }
        rel_y += s.text;
    }
    let total = rel_y.div_ceil(row_h).max(1);
    (visible, total)
}

struct RegistrationNotificationProducer {
    path: std::path::PathBuf,
    mode: registration_host::HostMode,
    proxy: HostProxy,
    transfer: notification::ProducerTransfer,
}
impl RegistrationNotificationProducer {
    fn run(self) {
        let Self { path, mode, proxy, transfer } = self;
        transfer.start();
        let result = registration_host::prepare(&path, mode).and_then(|prepared| {
            let wake = proxy.clone();
            kwil_view_model::file_type_registration::FileTypeRegistration::start(
                prepared.journal,
                prepared.context,
                prepared.factory,
                std::sync::Arc::new(move || {
                    let _ = wake.send_event(UserEvent::RegistrationReady);
                }),
            )
            .map(|mut service| {
                let _ = service.status();
                Box::new(service)
            })
            .map_err(|error| error.to_string())
        });
        if result.is_err() {
            transfer.no_owner_created();
        }
        let _ = proxy.send_event(UserEvent::RegistrationStarted(transfer.publish(result)));
    }
}

impl App {
    pub(super) fn adopt_registration_notification(
        &mut self,
        mut result: notification::Delivery<
            Result<Box<kwil_view_model::file_type_registration::FileTypeRegistration>, String>,
        >,
    ) -> Damage {
        if !result.matches(&self.proxy, notification::SlotKind::Registration) {
            self.proxy.fail(notification::Reason::Identity);
            return Damage::default();
        }
        self.welcome_view.hits = Default::default();
        self.registration_starting = false;
        match result.value_mut() {
            Ok(service) => {
                service.worker_ready();
                let ui = Default::default();
                if let Err(reason) = result.adopt_into(&mut self.file_types, |result| {
                    let Ok(service) = result else { unreachable!() };
                    filetypes_ui::Page { service: *service, ui }
                }) {
                    self.proxy.fail(reason);
                }
            }
            Err(_) => {
                if let Err(reason) = result.consume_error(|result| {
                    let Err(error) = result else { unreachable!() };
                    self.view.set_notice(format!("File-type setup: {error}"));
                    self.welcome_view.problem = Some(error);
                }) {
                    self.proxy.fail(reason);
                }
            }
        }
        Damage { full: true, status: true, ..Default::default() }
    }
    /// One background preparation per App. Native setup is never started merely
    /// by displaying About; this is called after the user's Next/open-page action.
    pub(super) fn start_registration(&mut self) {
        if self.file_types.is_some() || self.registration_starting {
            return;
        }
        if let Some(preparation) = self.registration_prep.as_ref() {
            if !preparation.is_finished() {
                return;
            }
            let result = self.registration_prep.take().unwrap().join();
            if result.is_err() {
                self.welcome_view.problem = Some("Registration preparation failed".into());
                return;
            }
        }
        let Some(path) = self.registration_path.clone() else {
            self.welcome_view.problem = Some("Settings location is not ready yet. Try again shortly.".into());
            return;
        };
        let mode = if self.opts.hidden {
            registration_host::HostMode::HiddenHarness
        } else {
            registration_host::HostMode::Interactive
        };
        let proxy = self.proxy.clone();
        let transfer = match proxy.reserve(
            notification::SlotKind::Registration,
            2 * std::mem::size_of::<RegistrationNotificationProducer>()
                + 2 * std::mem::size_of::<
                    notification::Delivery<
                        Result<Box<kwil_view_model::file_type_registration::FileTypeRegistration>, String>,
                    >,
                >(),
        ) {
            Ok(transfer) => transfer,
            Err(reason) => {
                proxy.fail(reason);
                self.welcome_view.problem = Some(format!("Registration notification admission: {reason:?}"));
                return;
            }
        };
        self.registration_starting = true;
        let capture = RegistrationNotificationProducer { path, mode, proxy, transfer };
        match std::thread::Builder::new().name("kwil-registration-prepare".into()).spawn(move || capture.run()) {
            Ok(thread) => self.registration_prep = Some(thread),
            Err(error) => {
                self.registration_starting = false;
                self.welcome_view.problem = Some(error.to_string());
            }
        }
    }

    /// Modal routing runs before all editor/menu input routes, including IME.
    pub(super) fn welcome_input(&mut self, event: &WindowEvent) -> bool {
        if !self.welcome.visible() {
            return false;
        }
        match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                self.mods = modifiers.state();
                true
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = (position.x.max(0.0) as usize, position.y.max(0.0) as usize);
                let hover = self.welcome_view.hits.at(self.pointer);
                if hover != self.welcome_view.hover {
                    self.welcome_view.hover = hover;
                    self.welcome_view.paint.request();
                    self.request_frame();
                }
                true
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                if let Some(action) = self.welcome_view.hits.at(self.pointer) {
                    self.welcome_action(action);
                }
                true
            }
            WindowEvent::MouseInput { .. } | WindowEvent::Touch(_) | WindowEvent::DroppedFile(_) => true,
            WindowEvent::MouseWheel { delta, .. } => {
                let up = match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y > 0.0,
                    MouseScrollDelta::PixelDelta(p) => p.y > 0.0,
                };
                if self.welcome.stage() == welcome::Stage::About {
                    let (visible, total) = self.welcome_view.rows;
                    let next = desktop::wheel(self.welcome_view.scroll, up, visible, total);
                    if next != self.welcome_view.scroll {
                        self.welcome_view.scroll = next;
                        self.welcome_view.hits = Hits::default();
                        self.welcome_view.paint.request();
                        self.request_frame();
                    }
                } else {
                    self.settings_hosted_wheel(up);
                }
                true
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    self.welcome_key(&event.logical_key, event.text.as_deref());
                }
                true
            }
            WindowEvent::Ime(_) => {
                // Compositions are never rebound to the document under setup.
                self.composing = false;
                self.ime_destination = Some(ime::Destination::Cancelled);
                true
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.welcome_view.hits = Hits::default();
                false
            }
            _ => false,
        }
    }

    pub(super) fn welcome_key(&mut self, key: &Key, text: Option<&str>) {
        match key {
            Key::Named(NamedKey::Tab) => {
                if let Some(page) = &mut self.file_types {
                    page.blur_custom();
                }
                let count = self.welcome_view.hits.iter().count();
                if count > 0 {
                    self.welcome_view.focus = if self.mods.shift_key() {
                        (self.welcome_view.focus + count - 1) % count
                    } else {
                        (self.welcome_view.focus + 1) % count
                    };
                }
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if self.welcome.stage() == welcome::Stage::FileTypes
                    && self.file_types.as_ref().is_some_and(|page| page.custom_focused())
                {
                    if let Some(page) = &mut self.file_types {
                        page.key(key, text, self.mods);
                    }
                    self.welcome_view.hits = Hits::default();
                } else {
                    let action = self.welcome_view.hits.iter().nth(self.welcome_view.focus).map(|(_, action)| *action);
                    if let Some(action) = action {
                        self.welcome_action(action);
                    }
                }
            }
            Key::Named(NamedKey::Escape) => {
                if matches!(self.welcome.stage(), welcome::Stage::About | welcome::Stage::FileTypes) {
                    self.welcome_action(Action::Skip);
                }
            }
            Key::Named(NamedKey::ArrowDown | NamedKey::PageDown) if self.welcome.stage() == welcome::Stage::About => {
                let (visible, total) = self.welcome_view.rows;
                let step = if matches!(key, Key::Named(NamedKey::PageDown)) { visible.max(1) } else { 2 };
                self.welcome_view.scroll =
                    self.welcome_view.scroll.saturating_add(step).min(total.saturating_sub(visible));
            }
            Key::Named(NamedKey::ArrowUp | NamedKey::PageUp) if self.welcome.stage() == welcome::Stage::About => {
                let (visible, _) = self.welcome_view.rows;
                let step = if matches!(key, Key::Named(NamedKey::PageUp)) { visible.max(1) } else { 2 };
                self.welcome_view.scroll = self.welcome_view.scroll.saturating_sub(step);
            }
            _ if self.welcome.stage() == welcome::Stage::FileTypes => {
                if let Some(page) = &mut self.file_types {
                    page.key(key, text, self.mods);
                }
                self.welcome_view.hits = Hits::default();
            }
            _ => {}
        }

        self.welcome_view.paint.request();
        self.request_frame();
    }

    pub(super) fn welcome_action(&mut self, action: Action) {
        match action {
            Action::Next => {
                self.welcome.next();
                self.start_registration();
                self.command_line_refresh();
            }
            Action::Back => {
                self.welcome.back();
                if let Some(page) = &mut self.file_types {
                    page.blur_custom();
                }
            }
            Action::Skip => self.welcome.skip_registration(),
            Action::CommandLine => self.command_line_toggle(),
            Action::FileType(code) => {
                if let Some(page) = &mut self.file_types {
                    page.click(code);
                }
                self.welcome_registration_changed();
            }
        }
        if let Some(worker) = &mut self.welcome_worker
            && let Err(error) = self.welcome.persist_completion(worker)
        {
            self.welcome_view.problem = Some(error.to_string());
        }
        self.drag = None;
        if !matches!(action, Action::CommandLine) {
            self.welcome_view.focus = 0;
        }
        self.welcome_view.hits = Hits::default();
        if !self.welcome.visible() {
            let _ = self.proxy.send_event(UserEvent::OpenExternal);
        }
        self.selecting = false;
        self.composing = false;
        self.ime_destination = Some(ime::Destination::Cancelled);
        self.apply(Damage { full: true, status: true, ..Default::default() });
    }

    pub(super) fn welcome_registration_changed(&mut self) {
        let Some(page) = &self.file_types else { return };
        let was_visible = self.welcome.visible();
        registration_progress(&mut self.welcome, page.service.registration_status());
        if let Some(worker) = &mut self.welcome_worker
            && let Err(error) = self.welcome.persist_completion(worker)
        {
            self.welcome_view.problem = Some(error.to_string());
        }
        if was_visible && !self.welcome.visible() {
            let _ = self.proxy.send_event(UserEvent::OpenExternal);
            let applied = matches!(
                self.file_types.as_ref().map(|page| page.service.registration_status()),
                Some(kwil_view_model::file_type_registration::RegistrationStatus::Applied { .. })
            );
            self.command_line_apply_default(applied);
        }
    }
}

fn registration_progress(
    model: &mut welcome::Model,
    status: &kwil_view_model::file_type_registration::RegistrationStatus,
) {
    use kwil_view_model::file_type_registration::RegistrationStatus;
    match status {
        RegistrationStatus::Pending if model.stage() == welcome::Stage::FileTypes => {
            model.begin_registration();
        }
        RegistrationStatus::Applied { .. } if model.stage() == welcome::Stage::Registering => {
            model.registration_finished()
        }
        RegistrationStatus::Skipped => model.skip_registration(),
        status if !matches!(status, RegistrationStatus::Pending) => model.registration_failed(),
        _ => {}
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use kwil_view_model::file_type_registration::RegistrationStatus;
    #[test]
    fn welcome_nonpending_undo_recovery_cancel_and_failure_restore_navigation_without_completion() {
        for status in [
            RegistrationStatus::Unregistered { journal_id: 1 },
            RegistrationStatus::RetainedRecovery { journal_id: 1, transactions_left: 31 },
            RegistrationStatus::Cancelled,
            RegistrationStatus::NoRetainedReceipt { transactions_left: 32 },
            RegistrationStatus::Failed { message: "denied".into(), recovery: Some(1) },
        ] {
            let mut model = welcome::Model::default();
            model.ready(true);
            model.next();
            registration_progress(&mut model, &RegistrationStatus::Pending);
            assert_eq!(model.stage(), welcome::Stage::Registering);
            registration_progress(&mut model, &status);
            assert_eq!(model.stage(), welcome::Stage::FileTypes, "{status:?}");
            model.back();
            assert_eq!(model.stage(), welcome::Stage::About);
        }
    }
    #[test]
    fn welcome_only_explicit_skip_and_applied_registration_complete_setup() {
        for status in [RegistrationStatus::Applied { journal_id: 1 }, RegistrationStatus::Skipped] {
            let mut model = welcome::Model::default();
            model.ready(true);
            model.next();
            model.begin_registration();
            if matches!(status, RegistrationStatus::Skipped) {
                model.registration_failed();
            }
            registration_progress(&mut model, &status);
            assert_eq!(model.stage(), welcome::Stage::Complete);
        }
    }

    #[test]
    fn welcome_escape_skips_about_and_command_line_toggle_preserves_focus() {
        let (mut app, _) = crate::search_ui::host_dispatch_tests::host("");
        app.welcome.ready(true);
        assert_eq!(app.welcome.stage(), welcome::Stage::About);
        app.welcome_key(&Key::Named(NamedKey::Escape), None);
        assert_eq!(app.welcome.stage(), welcome::Stage::Complete, "Escape on About skips/dismisses");
        app.welcome = welcome::Model::default();
        app.welcome.ready(true);
        app.welcome.next();
        app.welcome_view.focus = 3;
        app.welcome_action(Action::CommandLine);
        assert_eq!(app.welcome_view.focus, 3, "CommandLine toggle preserves focus");
    }

    #[test]
    fn welcome_about_draws_partially_clipped_cards_on_short_window() {
        let Some(mut font) = font::UiFont::load(15.0) else { return };
        let m = chrome::Metrics::new(1.0);
        let theme = theme_ui::chrome();
        let c = desktop::Colors::new(&theme);
        let s = Sizes::new(&m);
        let size = (760, 480);
        let mut pixels = vec![c.surface; size.0 * size.1];
        // Area >= 430 tall selects the 3-card layout. Scrolling into the middle
        // of the 126 DIP card row (offset_y ~ 200) previously hid the entire card
        // block because `top.checked_sub(offset_y)` returned None.
        let area = Rect { x: 20, y: 20, w: 720, h: 432 };
        let _ = draw_about(&mut pixels, size.0, &mut font, area, 10, &c, &s, &m);
        let top_painted = (area.y..area.y + 80)
            .any(|y| pixels[y * size.0 + area.x..y * size.0 + area.x + area.w].iter().any(|&px| px != c.surface));
        assert!(top_painted, "partially clipped cards straddling scroll offset must still render");
        let leaked_above =
            (0..area.y).any(|y| pixels[y * size.0..y * size.0 + size.0].iter().any(|&px| px != c.surface));
        let leaked_below = (area.y + area.h..size.1)
            .any(|y| pixels[y * size.0..y * size.0 + size.0].iter().any(|&px| px != c.surface));
        assert!(!leaked_above && !leaked_below, "clipped card drawing must stay inside area bounds");
    }
}
