//! Input while the next wrapped page is laid out.
//!
//! A letter changes the text at the caret at once and the page follows. Only a
//! step to another row, or a click before the page is there, needs the rows of
//! that page: until then nobody knows where the caret will be. What comes after
//! such a step waits in its order, whatever it is: keys, clicks, commands,
//! composed text and closing. It is handled later exactly as if it came later,
//! with its own modifiers, place and time.
use super::*;
use kwil_view_model::{SessionDocumentId, wrap_host::WrapHost, wrap_session::CancelReason, wrap_session::MutationGate};
use std::time::Instant;

const MAX_WAITING: usize = 256;
/// Places in a full queue that are kept for shortcuts and commands.
const KEPT_FOR_COMMANDS: usize = 16;

pub(super) enum Input {
    Key {
        key: Key,
        text: Option<String>,
        repeat: bool,
        /// What the key does to the text, if that is all it does.
        edit: Option<input::Action>,
    },
    Composed(String),
    Button(ElementState, MouseButton),
    Action(input::Action),
    Command(&'static str),
    /// Alt alone, which opens the menu bar.
    MenuBar,
    Close {
        discard: bool,
    },
    /// A dropped file, or a request of assistive technology.
    Event(Box<UserEvent>),
}
struct Waiting {
    input: Input,
    mods: ModifiersState,
    pointer: (usize, usize),
    at: Instant,
}
#[derive(Default)]
pub(super) struct Queue {
    waiting: std::collections::VecDeque<Waiting>,
    /// What the waiting input is for: the document in front, and whether a
    /// comparison covers it.
    front: Option<(SessionDocumentId, bool)>,
    /// When the input came that is carried out now.
    at: Option<Instant>,
    /// Nothing waits any more: a second Escape, or a second request to close.
    hurry: bool,
}
impl Queue {
    pub(super) fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }
    fn has(&self, wanted: impl Fn(&Input) -> bool) -> bool {
        self.waiting.iter().any(|waiting| wanted(&waiting.input))
    }
    /// Drops the presses and releases at these places.
    pub(super) fn give_up_clicks(&mut self, at: impl Fn((usize, usize)) -> bool) {
        self.waiting.retain(|waiting| !(matches!(waiting.input, Input::Button(..)) && at(waiting.pointer)));
    }
    pub(super) fn has_press(&self, button: MouseButton) -> bool {
        self.has(|input| matches!(input, Input::Button(ElementState::Pressed, pressed) if *pressed == button))
    }
}

impl App {
    /// When the current input came. It may have waited since.
    pub(super) fn input_time(&self) -> Instant {
        self.wrap.queue.at.unwrap_or_else(Instant::now)
    }
    /// The caret is on its way to a row that is not known yet.
    fn wrap_step_pending(&self) -> bool {
        let pending = |host: &WrapHost| host.mutation_gate() == MutationGate::RefusedPending;
        self.wrap_owns_text() && (self.wrap.busy || self.wrap_live() && self.wrap.shared.as_ref().is_some_and(pending))
    }
    /// The row under the pointer is not known before the page is there.
    fn wrap_press_pending(&self) -> bool {
        self.wrap_owns_text()
            && (self.wrap.busy
                || self.wrap_live()
                    && self.wrap_page().is_none()
                    && self.wrap.shared.as_ref().is_some_and(|host| !host.page_failed()))
    }
    /// Input that comes now has to wait for its turn.
    pub(super) fn wrap_input_waits(&mut self) -> bool {
        self.wrap_sync_live();
        if self.file_modal() || self.wrap.queue.hurry {
            return false; // a dialog has the keyboard and the mouse
        }
        self.wrap_leave_document();
        !self.wrap.queue.is_empty() || self.wrap_step_pending()
    }
    fn wrap_front(&self) -> (SessionDocumentId, bool) {
        (self.view.active_id(), self.view.compare.open)
    }
    pub(super) fn wrap_wait(&mut self, input: Input) {
        let front = self.wrap_front();
        let room = match &input {
            // The second one ends the wait, so there is at most one of each.
            Input::Close { .. } | Input::Key { key: Key::Named(NamedKey::Escape), .. } => usize::MAX,
            Input::Command(_) | Input::Action(input::Action::Command(_)) => MAX_WAITING + KEPT_FOR_COMMANDS,
            Input::Key { .. } if self.mods.control_key() || self.mods.super_key() => MAX_WAITING + KEPT_FOR_COMMANDS,
            _ => MAX_WAITING,
        };
        let queue = &mut self.wrap.queue;
        if queue.waiting.len() >= room {
            let damage = self.view.set_notice("Still wrapping the text; try again in a moment".into());
            self.apply(damage);
            return;
        }
        if queue.is_empty() {
            queue.front = Some(front);
        }
        queue.waiting.push_back(Waiting { input, mods: self.mods, pointer: self.pointer, at: Instant::now() });
    }
    /// True if the key waits or was one that ends the wait.
    pub(super) fn wrap_takes_key(&mut self, el: Option<&ActiveEventLoop>, ev: &HostKey<'_>) -> bool {
        if input::modifier(&ev.logical_key) || !self.wrap_input_waits() {
            return false;
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            if self.wrap.queue.has(|input| matches!(input, Input::Key { key: Key::Named(NamedKey::Escape), .. })) {
                self.wrap_hurry(el);
                return true;
            }
            let vim = self.settings.keymap == kwil_core_commands::Preset::Vim;
            let leaves_mode = vim
                && self
                    .keys
                    .as_ref()
                    .is_some_and(|keys| !keys.is_pending() && keys.mode() != kwil_core_commands::Mode::Normal);
            // Alone it stops the step. Behind other input, or to leave a mode of
            // Vim, it comes after what was typed before it.
            if self.wrap.queue.is_empty() && !leaves_mode {
                return false;
            }
        }
        let edit = match &self.keys {
            Some(keys) => match Self::unbound_key(keys, &ev.logical_key, ev.text, self.mods) {
                UnboundKey::Edit(action) => Some(action),
                _ => None,
            },
            None => input::translate(&ev.logical_key, ev.text, self.mods, false),
        };
        self.wrap_wait(Input::Key {
            key: ev.logical_key.clone(),
            text: ev.text.map(str::to_owned),
            repeat: ev.repeat,
            edit,
        });
        true
    }
    /// A press or release of a mouse button anywhere in the window. A plain
    /// click on text that is on screen needs no waiting step: it says itself
    /// where the caret goes.
    pub(super) fn wrap_takes_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let waits = if state == ElementState::Released {
            self.wrap.queue.has_press(button)
        } else {
            self.wrap_input_waits()
                && !(button == MouseButton::Left
                    && self.wrap.queue.is_empty()
                    && self.mods.is_empty()
                    && self.wrap_page().is_some()
                    && self.text_takes_press())
        };
        if waits {
            self.wrap_wait(Input::Button(state, button));
        }
        waits
    }
    pub(super) fn wrap_takes_text_press(&mut self) -> bool {
        self.wrap_sync_live();
        let waits = !self.wrap.queue.hurry && self.wrap_press_pending();
        if waits {
            self.wrap_wait(Input::Button(ElementState::Pressed, MouseButton::Left));
        }
        waits
    }
    pub(super) fn wrap_takes_close(&mut self, el: Option<&ActiveEventLoop>, discard: bool) -> bool {
        if self.wrap.queue.has(|input| matches!(input, Input::Close { .. })) {
            // Asked twice: a page that never comes must not keep the window open.
            self.wrap_hurry(el);
            return true;
        }
        let waits = self.wrap_input_waits();
        if waits {
            self.wrap_wait(Input::Close { discard });
        }
        waits
    }

    /// Carries out what waits, as far as the caret is known.
    pub(super) fn wrap_run_waiting(&mut self, el: Option<&ActiveEventLoop>) {
        while !self.wrap.queue.is_empty() {
            self.wrap_sync_live();
            if self.file_modal() || self.wrap_step_pending() {
                return;
            }
            self.wrap_leave_document();
            let next = self.wrap.queue.waiting.front().map(|waiting| &waiting.input);
            if matches!(next, Some(Input::Button(ElementState::Pressed, _))) && self.wrap_press_pending() {
                return;
            }
            self.wrap_run_next(el);
        }
    }
    /// The steps that are still on their way are dropped, and everything else is
    /// carried out now.
    fn wrap_hurry(&mut self, el: Option<&ActiveEventLoop>) {
        self.wrap.queue.hurry = true;
        while !self.wrap.queue.is_empty() && !self.file_modal() {
            if let Some(host) = &mut self.wrap.shared
                && host.mutation_gate() != MutationGate::Allowed
            {
                host.cancel_steps(CancelReason::Escape);
            }
            self.wrap_leave_document();
            self.wrap_run_next(el);
        }
        self.wrap.queue.hurry = false;
    }
    fn wrap_run_next(&mut self, el: Option<&ActiveEventLoop>) {
        // With the queue out of the way this input does not wait again.
        let mut rest = std::mem::take(&mut self.wrap.queue.waiting);
        let Some(next) = rest.pop_front() else { return };
        let (mods, pointer) = (self.mods, self.pointer);
        (self.mods, self.wrap.queue.at) = (next.mods, Some(next.at));
        // A composition that began since then has nothing to do with this input.
        let composition = (std::mem::take(&mut self.composing), self.ime_destination.take(), self.search_ime.take());
        match next.input {
            Input::Key { key, text, repeat, .. } => {
                let key = HostKey { logical_key: key, text: text.as_deref(), repeat };
                if self.save_path.is_some() || !self.settings_key(&key) {
                    self.key_after_settings(el, &key);
                }
            }
            Input::Composed(text) => self.composed(text),
            Input::Button(state, button) => {
                self.pointer = next.pointer;
                if state == ElementState::Released && self.selecting && self.pointer != self.text_drag_start() {
                    self.text_drag_to();
                }
                self.mouse_button(el, state, button);
                self.pointer = pointer;
                let released = |waiting: &Waiting| matches!(waiting.input, Input::Button(ElementState::Released, up) if up == button);
                if state == ElementState::Pressed
                    && self.selecting
                    && pointer != next.pointer
                    && !rest.iter().any(released)
                {
                    // The button is still down and the pointer has moved since.
                    self.text_drag_to();
                }
            }
            Input::Action(action) => self.edit(action),
            Input::Command(command) => self.run_menu_command(el, command),
            Input::MenuBar => {
                self.menu_bar_toggle();
            }
            Input::Close { discard } => self.request_close(el, discard),
            Input::Event(event) => {
                if let Some(el) = el {
                    winit::application::ApplicationHandler::user_event(self, el, *event);
                }
            }
        }
        (self.mods, self.wrap.queue.at) = (mods, None);
        (self.composing, self.ime_destination, self.search_ime) = composition;
        self.wrap.queue.waiting.append(&mut rest);
        // A command may have opened another tab for what was typed after it.
        self.wrap.queue.front = Some(self.wrap_front());
    }
    /// Another tab, or a comparison, came to the front by itself, as with a file
    /// from another program. What was typed before that goes into its document.
    fn wrap_leave_document(&mut self) {
        let (active, compared) = self.wrap_front();
        let queue = &mut self.wrap.queue;
        let left = queue.front.filter(|(document, before)| *document != active || compared && !before);
        let Some((document, _)) = left else { return };
        queue.front = None;
        let at = self.started.elapsed();
        let keys = std::mem::take(&mut queue.waiting).into_iter().map(|waiting| {
            let action = match waiting.input {
                Input::Key { edit, .. } => edit?,
                Input::Action(action) => action,
                Input::Composed(text) => input::Action::Text(text),
                _ => return None,
            };
            let (id, text) = match action {
                input::Action::Text(text) => ("edit.insert", Some(text)),
                input::Action::Command(id) => (id, None),
            };
            let extend = waiting.mods.shift_key() && text.is_none();
            Some((id, CommandArgs { text, typed: true, at, extend, ..Default::default() }))
        });
        if let Some(notice) = self.view.type_late(document, keys) {
            self.view.set_notice(notice);
            self.apply(Damage { full: true, status: true, ..Default::default() });
            self.view.checkpoint_session();
        }
    }
}
