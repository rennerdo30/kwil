//! Lazy AccessKit trees. Only state-changing events request a snapshot; only
//! changed nodes are submitted. Text comes exclusively from painted viewport
//! caches, never from a document read or a selection-sized allocation.
use super::*;
use accesskit::{Action, ActionData, Node, NodeId, Role, TextPosition, TextSelection, TreeInfo, TreeUpdate};
use kwil_view_model::folder_list::RowKind;
use std::collections::BTreeMap;

const ROOT: NodeId = NodeId(1);
const MENU: NodeId = NodeId(2);
const TABS: NodeId = NodeId(3);
const EDITOR: NodeId = NodeId(4);
const STATUS: NodeId = NodeId(5);
const OVERLAY: NodeId = NodeId(6);
const QUERY: NodeId = NodeId(7);
const NEW_TAB: NodeId = NodeId(8);
const WINDOW_BUTTONS: [NodeId; 3] = [NodeId(9), NodeId(10), NodeId(11)];
const TAB_PLACE: NodeId = NodeId(12);
const SEARCH: NodeId = NodeId(13);
const SEARCH_STATUS: NodeId = NodeId(14);
const FOLDER: NodeId = NodeId(15);
const ROW: u64 = 1 << 32;
const TAB: u64 = 2 << 32;
const ITEM: u64 = 3 << 32;
const FIND: u64 = 4 << 32;
const ENTRY: u64 = 5 << 32;

struct Handler {
    window: WindowId,
    proxy: HostProxy,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_ui::host_dispatch_tests::host;

    fn start(text: &str) -> App {
        let (mut app, _) = host(text);
        let damage = app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.view.refresh_after_cursor(damage);
        app
    }

    #[test]
    fn viewport_excludes_document_and_exposes_unicode_selection() {
        let text = format!("日本語 first\nsecond\nthird\n{}", "not visible\n".repeat(100));
        let app = start(&text);
        let snapshot = app.accessibility_snapshot(false);
        let exposed: String = snapshot.text.keys().map(|id| snapshot.nodes[id].value().unwrap()).collect();
        assert!(exposed.starts_with("日本語 first\nsecond\nthird\n"));
        assert!(!exposed.contains("not visible"));
        assert!(snapshot.text.len() <= app.view.rows());
        let caret = snapshot.nodes[&EDITOR].text_selection().unwrap();
        assert_eq!(snapshot.source(caret.focus), Some(0));
        assert_eq!(snapshot.source(snapshot.position(6).unwrap()), Some(6));
        assert_eq!(snapshot.position(6).unwrap().character_index, 2, "Unicode scalar, not UTF-8 byte index");
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn complete_visible_document_has_no_synthetic_final_newline() {
        for text in ["Accessible first line\n日本語 second line", "日本語\n", ""] {
            let app = start(text);
            let snapshot = app.accessibility_snapshot(false);
            let exposed: String = snapshot.text.keys().map(|id| snapshot.nodes[id].value().unwrap()).collect();
            assert_eq!(exposed, text, "TextPattern must preserve the document's final newline state");
            document_ui::fixtures::settle_app(app);
        }
    }

    #[test]
    fn caret_change_updates_editor_without_resending_text_and_idle_is_empty() {
        let mut app = start("日本語 first\nsecond");
        let before = app.accessibility_snapshot(false);
        assert!(before.delta(Some(&before)).is_none());
        let damage = app
            .view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 3, head: 6, desired_column: None }], 0)
            .unwrap();
        app.view.refresh_after_cursor(damage);
        let after = app.accessibility_snapshot(false);
        let update = after.delta(Some(&before)).unwrap();
        assert!(update.tree.is_none());
        assert!(update.nodes.iter().any(|(id, _)| *id == EDITOR));
        assert!(update.nodes.iter().all(|(id, _)| id.0 < ROW), "unchanged TextRuns must not be resent");
        let selection = after.nodes[&EDITOR].text_selection().unwrap();
        assert_eq!((after.source(selection.anchor), after.source(selection.focus)), (Some(3), Some(6)));
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn prompt_focus_and_removal_update_parent_and_dirty_tabs_are_announced() {
        let mut app = start("dirty");
        let before = app.accessibility_snapshot(false);
        assert!(before.nodes[&NodeId(TAB)].label().unwrap().contains("unsaved changes"));
        app.view.file_command("file.setLineEnding").unwrap();
        let prompt = app.accessibility_snapshot(false);
        assert_eq!(prompt.nodes[&OVERLAY].label(), Some("Change Line Endings"));
        assert_eq!(prompt.focus, Some(QUERY));
        assert_eq!(prompt.nodes[&NodeId(ITEM)].label(), Some("LF (Linux, macOS)"));
        app.view.cancel_file_prompt();
        let after = app.accessibility_snapshot(false);
        let update = after.delta(Some(&prompt)).unwrap();
        assert_eq!(update.focus, EDITOR);
        assert!(!after.nodes.contains_key(&OVERLAY));
        assert!(update.nodes.iter().any(|(id, _)| *id == ROOT));
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn list_entries_tell_their_level_place_and_number_also_when_the_folder_is_scrolled_away() {
        use crate::search_ui::host_dispatch_tests::{until, worker_host, worker_stop};
        let (mut app, rx, root) = worker_host("");
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        for file in ["src/a.rs", "src/b.rs", "src/c.rs", "z.txt"] {
            std::fs::write(project.join(file), "").unwrap();
        }
        app.view.open_folder(project).unwrap();
        until(&mut app, &rx, |app| app.folder.list.rows().len() == 2);
        app.folder.painted = app.folder_area();
        app.folder_press(0);
        until(&mut app, &rx, |app| app.folder.list.rows().len() == 5);
        // Rows: src, a.rs, b.rs, c.rs, z.txt. The first two are scrolled away.
        app.folder_wheel_for_test(2, 3);
        let snapshot = app.accessibility_snapshot(false);
        let place = |row: u64| {
            let id = NodeId(ENTRY + row);
            let node = &snapshot.nodes[&id];
            let (around, _) = snapshot.nodes.iter().find(|(_, other)| other.children().contains(&id)).unwrap();
            (*around, node.level(), node.position_in_set(), snapshot.nodes[around].size_of_set())
        };
        assert_eq!(place(0), (FOLDER, Some(0), Some(0), Some(2)));
        assert_eq!(place(2), (NodeId(ENTRY), Some(1), Some(1), Some(3)));
        assert_eq!(place(4), (FOLDER, Some(0), Some(1), Some(2)));
        assert!(!snapshot.nodes.contains_key(&NodeId(ENTRY + 1)), "other hidden rows cost nothing");
        assert_eq!(snapshot.focus, Some(NodeId(ENTRY)), "the keyboard is still on the folder");
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_moved_tab_tells_its_place_and_leaves_the_text_alone() {
        let mut app = start("text");
        assert!(app.dispatch_file("file.new"));
        let moved = app.view.active_id();
        app.pending = Damage::default();
        assert!(app.dispatch_file("file.moveTabLeft"));
        assert!(!app.pending.full && app.chrome_dirty, "only the strip and the status bar change");
        let snapshot = app.accessibility_snapshot(false);
        let tab = |at: usize| &snapshot.nodes[&snapshot.nodes[&TABS].children()[at]];
        assert_eq!(snapshot.nodes[&TABS].size_of_set(), Some(2));
        assert_eq!((tab(0).position_in_set(), tab(1).position_in_set()), (Some(0), Some(1)));
        assert_eq!((tab(0).is_selected(), app.view.active_id()), (Some(true), moved));
        assert_eq!(snapshot.nodes[&TAB_PLACE].label(), Some("Tab 1 of 2"));
        assert!(!snapshot.nodes[&STATUS].label().unwrap().contains("Tab 1"), "caret moves do not repeat it");
        assert_eq!(app.view.notice(), "", "nothing on screen is covered");
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn pending_prepared_page_keeps_the_editor_text_provider_present() {
        let mut app = start("text awaiting layout");
        app.view.set_body_policy(kwil_view_model::ViewBodyPolicy::Prepared);
        let snapshot = app.accessibility_snapshot(false);
        let children = snapshot.nodes[&EDITOR].children();
        assert_eq!(children.len(), 1, "pending layout must not remove TextPattern support");
        assert_eq!(snapshot.nodes[&children[0]].role(), Role::TextRun);
        assert_eq!(snapshot.nodes[&children[0]].value(), Some(""));
        assert!(snapshot.nodes[&EDITOR].text_selection().is_some());
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn prepared_reflow_keeps_live_document_range_until_replacement() {
        struct Changes;
        impl accesskit_consumer::TreeChangeHandler for Changes {
            fn node_added(&mut self, _: &accesskit_consumer::NodeRef) {}
            fn node_updated(&mut self, _: &accesskit_consumer::NodeRef, _: &accesskit_consumer::NodeRef) {}
            fn focus_moved(
                &mut self,
                _: Option<&accesskit_consumer::NodeRef>,
                _: Option<&accesskit_consumer::NodeRef>,
            ) {
            }
            fn node_removed(&mut self, _: &accesskit_consumer::NodeRef) {}
        }
        let text = "Accessible first line\n日本語 second line";
        let mut app = start(text);
        app.settings.editor.word_wrap = true;
        let before = app.accessibility_snapshot(false);
        let mut consumer = accesskit_consumer::Tree::new(before.delta(None).unwrap(), true);
        let range = consumer
            .state()
            .root()
            .children()
            .find(|node| node.role() == Role::MultilineTextInput)
            .unwrap()
            .document_range()
            .downgrade();
        assert_eq!(range.upgrade(consumer.state()).unwrap().text(), text);

        // Reflow clears the legacy viewport before the worker publishes a page.
        // A UIA range already returned to the reader must still be readable.
        app.view.set_body_policy(kwil_view_model::ViewBodyPolicy::Prepared);
        let pending = app.accessibility_snapshot_with_previous(false, Some(&before));
        if let Some(update) = pending.delta(Some(&before)) {
            consumer.update_and_process_changes(update, &mut Changes);
        }
        assert_eq!(range.upgrade(consumer.state()).expect("reflow must not invalidate a live UIA range").text(), text);
        assert_eq!(pending.text, before.text, "source mappings remain valid for the unchanged revision");

        app.view.set_body_policy(kwil_view_model::ViewBodyPolicy::LogicalLines);
        let ready = app.accessibility_snapshot_with_previous(false, Some(&pending));
        if let Some(update) = ready.delta(Some(&pending)) {
            consumer.update_and_process_changes(update, &mut Changes);
        }
        assert_eq!(range.upgrade(consumer.state()).unwrap().text(), text);

        // A new document revision cannot reuse retained text from before an edit.
        app.view.execute("edit.insert", &CommandArgs { text: Some("new ".into()), ..Default::default() }, 1).unwrap();
        app.view.set_body_policy(kwil_view_model::ViewBodyPolicy::Prepared);
        let changed = app.accessibility_snapshot_with_previous(false, Some(&ready));
        assert!(changed.nodes[&NodeId(ROW)].value().unwrap().is_empty());
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn hex_active_hides_editor_text_and_ignores_set_text_selection() {
        let (mut app, rx) = host("secret text underneath hex");
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        let before = app.accessibility_snapshot(false);
        assert!(before.nodes[&EDITOR].text_selection().is_some());
        assert!(before.nodes[&EDITOR].supports_action(Action::SetTextSelection));
        assert!(
            before.text.keys().any(|id| before.nodes[id].value().is_some_and(|v| v.contains("secret"))),
            "text mode exposes text editor lines"
        );
        // Open a temporary raw file in Hex mode directly and wait for worker wakes.
        let root = crate::test_support::directory("kwil-a11y-hex").unwrap();
        let path = root.join("physical.bin");
        std::fs::write(&path, b"HEXDATA!").unwrap();
        app.start_document_at(Some(root.join("recovery")));
        let drain_until = |app: &mut App, pred: &dyn Fn(&mut App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !pred(app) {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                let event = rx.recv_timeout(rem).unwrap();
                match event {
                    UserEvent::DocumentReady => {
                        app.document_ready();
                        document_ui::fixtures::publish(app);
                    }
                    UserEvent::Notice(notice) => {
                        let d = app.view.set_notice(notice);
                        app.apply(d);
                    }
                    _ => {}
                }
            }
        };
        drain_until(&mut app, &|a| a.view.recovery_ready());
        app.view.open_hex_path(path.clone(), 3).unwrap();
        app.apply(kwil_view_model::hex_session::body_damage());
        drain_until(&mut app, &|a| {
            a.view.hex_active() && a.view.hex_session().is_some_and(|s| s.row(a.view.hex_source(), 0).is_some())
        });
        assert!(app.view.hex_active());
        let hex_snap = app.accessibility_snapshot(false);
        assert_eq!(hex_snap.nodes[&EDITOR].label(), Some("Hex view"));
        assert!(hex_snap.nodes[&EDITOR].is_read_only());
        assert!(hex_snap.nodes[&EDITOR].text_selection().is_none());
        assert!(!hex_snap.nodes[&EDITOR].supports_action(Action::SetTextSelection));
        let exposed: String = hex_snap.text.keys().map(|id| hex_snap.nodes[id].value().unwrap()).collect();
        assert!(!exposed.contains("secret"), "hex view must not leak hidden text editor lines: {exposed}");
        assert!(exposed.contains("HEXDATA!"), "hex view should expose rendered hex rows: {exposed}");
        // Wait for worker idle and cleanly shut down before settling (matches hex_host::tests::stop).
        let idle_pred = |a: &mut App| {
            let t = a.document.live.transport.as_ref().unwrap().status();
            !t.closed
                && !t.worker_done
                && t.failure.is_none()
                && !t.occupied
                && !t.retry_pending
                && !t.retry_acknowledgement_required
                && !a.view.document_busy(a.view.active_id())
                && !a.view.file_saves_pending()
                && a.view.recovery_notice().is_none()
        };
        drain_until(&mut app, &idle_pred);
        app.view.request_window_close(true).unwrap();
        drain_until(&mut app, &|a| a.view.wants_exit() && !a.view.file_saves_pending());
        drain_until(&mut app, &|a| a.may_exit());
        document_ui::fixtures::settle_app(app);
        drop(rx);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hosted_file_types_page_replaces_hidden_settings_rows() {
        use kwil_core_commands::associations::{
            AssociationAdapter, AssociationError, AssociationPlatform, Change, DefaultChoice, Location, StoredValue,
            ValueBudget,
        };
        use kwil_view_model::file_type_registration::{FileTypeRegistration, RegistrationContext, RegistrationLimits};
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
        let mut app = start("hello");
        let dir = std::env::temp_dir().join(format!("kwil-a11y-ft-{}", std::process::id()));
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
        let mut panel = kwil_view_model::settings_session::SettingsSession::start(
            dir.join("settings.toml"),
            std::sync::Arc::new(|| {}),
        )
        .unwrap();
        panel.open();
        app.settings_panel = Some(panel);
        app.file_types = Some(filetypes_ui::Page { service, ui: Default::default() });
        app.settings_view.hosted = true;
        let snap = app.accessibility_snapshot(true);
        assert_eq!(snap.nodes[&OVERLAY].role(), Role::Dialog);
        assert_eq!(snap.nodes[&OVERLAY].label(), Some("File types"));
        assert!(!snap.nodes.contains_key(&QUERY), "hosted File types page must not expose hidden Settings search box");
        assert!(
            snap.nodes.values().any(|n| n.role() == Role::Button && n.label() == Some("Back to Settings")),
            "hosted File types page must expose Back to Settings"
        );
        assert!(
            snap.nodes.values().any(|n| n.role() == Role::CheckBox && n.label() == Some(".txt")),
            "hosted File types page must expose extension checkboxes"
        );
        let _ = app.file_types.take();
        let _ = app.settings_panel.take();
        let _ = std::fs::remove_dir_all(&dir);
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn welcome_and_about_expose_real_dialog_nodes_instead_of_empty_listbox() {
        let mut app = start("hello");
        app.about.open = true;
        let about_snap = app.accessibility_snapshot(true);
        assert_eq!(about_snap.nodes[&OVERLAY].role(), Role::Dialog);
        assert_eq!(about_snap.nodes[&OVERLAY].label(), Some("About Kwil"));
        assert!(!about_snap.nodes.contains_key(&QUERY), "About must not expose a fake ListBox query input");
        assert!(
            about_snap.nodes.values().any(|n| n.role() == Role::Label && n.label().is_some_and(|l| l.contains("Kwil"))),
            "About must expose readable text labels"
        );
        assert!(
            about_snap.nodes.values().any(|n| n.role() == Role::Button && n.label() == Some("Copy diagnostics")),
            "About must expose Copy diagnostics button"
        );
        app.about.open = false;

        let mut welcome = welcome::Model::default();
        welcome.ready(true);
        app.welcome = welcome;
        let welcome_snap = app.accessibility_snapshot(true);
        assert_eq!(welcome_snap.nodes[&OVERLAY].role(), Role::Dialog);
        assert_eq!(welcome_snap.nodes[&OVERLAY].label(), Some("Welcome to Kwil"));
        assert!(!welcome_snap.nodes.contains_key(&QUERY), "Welcome must not expose a fake ListBox query input");
        assert!(
            welcome_snap.nodes.values().any(|n| n.role() == Role::Button && n.label() == Some("Continue")),
            "Welcome must expose Continue button"
        );
        assert!(
            welcome_snap.nodes.values().any(|n| n.role() == Role::Button && n.label() == Some("Not now")),
            "Welcome must expose Not now button"
        );
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn escaped_cell_positions_never_jump_mid_byte_or_past_start() {
        let mut text = String::new();
        let mut positions = Vec::new();
        let raw = b"a\x00\xC2\x80b";
        let cells = text::cells(raw, 40, 4);
        for cell in cells {
            push_mapped(&mut text, &mut positions, raw, 10, &cell);
        }
        assert!(text.contains("\\x00"), "{text}");
        for window in positions.windows(2) {
            assert!(window[0] <= window[1], "positions must be monotonic: {positions:?}");
        }
        // Every character of the escaped "\x00" maps cleanly to source byte 11.
        let esc_start = text.find("\\x00").unwrap();
        let char_idx = text[..esc_start].chars().count();
        assert_eq!(&positions[char_idx..char_idx + 4], &[11, 11, 11, 11]);
    }

    #[test]
    fn focusing_prompt_option_does_not_mutate_save_path_or_prompt_text() {
        let mut app = start("dirty");
        app.view.file_command("file.setLineEnding").unwrap();
        app.save_path = Some("original".into());
        if let Some(prompt) = app.view.file_prompt_mut() {
            prompt.text = "keep-me".into();
        }
        let target = Target::Prompt("2".into());
        app.handle_focus_or_click_prompt(target, Action::Focus);
        assert_eq!(app.save_path.as_deref(), Some("original"));
        assert_eq!(app.view.file_prompt().unwrap().text, "keep-me");
        document_ui::fixtures::settle_app(app);
    }
}
impl Handler {
    fn send(&self, window_event: accesskit_winit::WindowEvent) {
        let _ = self
            .proxy
            .send_event(UserEvent::Accessibility(accesskit_winit::Event { window_id: self.window, window_event }));
    }
}
impl accesskit::ActivationHandler for Handler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.send(accesskit_winit::WindowEvent::InitialTreeRequested);
        None
    }
}
impl accesskit::ActionHandler for Handler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        self.send(accesskit_winit::WindowEvent::ActionRequested(request));
    }
}
impl accesskit::DeactivationHandler for Handler {
    fn deactivate_accessibility(&mut self) {
        self.send(accesskit_winit::WindowEvent::AccessibilityDeactivated);
    }
}

pub(super) struct Host {
    adapter: accesskit_winit::Adapter,
    pub active: bool,
    previous: Option<Snapshot>,
    requested_focus: Option<NodeId>,
}
impl Host {
    pub fn new(el: &ActiveEventLoop, window: &Window, proxy: &HostProxy) -> Self {
        let handler = || Handler { window: window.id(), proxy: proxy.clone() };
        Self {
            adapter: accesskit_winit::Adapter::with_direct_handlers(el, window, handler(), handler(), handler()),
            active: false,
            previous: None,
            requested_focus: None,
        }
    }
    pub fn process(&mut self, window: &Window, event: &WindowEvent) {
        if matches!(event, WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. }) {
            self.requested_focus = None;
        }
        self.adapter.process_event(window, event);
    }
    fn update(&mut self, mut snapshot: Snapshot) {
        if let Some(id) = self.requested_focus.filter(|id| snapshot.nodes.contains_key(id)) {
            snapshot.focus = Some(id);
        } else {
            self.requested_focus = None;
        }
        if let Some(update) = snapshot.delta(self.previous.as_ref()) {
            self.adapter.update_if_active(|| update);
        }
        self.previous = Some(snapshot);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum AboutTarget {
    Copy,
    License,
    Website,
    Close,
}

#[derive(Clone, PartialEq)]
enum Target {
    Editor,
    Menu(usize),
    Command(&'static str),
    Window(titlebar::Button),
    Tab(kwil_view_model::SessionDocumentId),
    Palette(kwil_core_commands::palette::PaletteAction),
    Setting(usize),
    Panel(usize),
    Hosted(u32),
    HostedBack,
    About(AboutTarget),
    Welcome(welcome_ui::Action),
    Prompt(String),
    Query,
    Search(search_view::Target),
    FolderRow(usize),
}

fn push_mapped_span(text: &mut String, positions: &mut Vec<u64>, span: &str, start: u64, end: u64, exact: bool) {
    for (offset, ch) in span.char_indices() {
        positions.push(if exact { (start + offset as u64).min(end) } else { start });
        text.push(ch);
    }
}

fn push_mapped(text: &mut String, positions: &mut Vec<u64>, line_bytes: &[u8], source: u64, cell: &text::Cell) {
    let start = source + cell.bytes.start as u64;
    let end = source + cell.bytes.end as u64;
    let exact = line_bytes.get(cell.bytes.clone()).is_some_and(|raw| raw == cell.text.as_bytes());
    push_mapped_span(text, positions, &cell.text, start, end, exact);
}

#[derive(Default)]
struct Snapshot {
    nodes: BTreeMap<NodeId, Node>,
    actions: BTreeMap<NodeId, Target>,
    // Character boundaries in each TextRun mapped to absolute source bytes.
    text: BTreeMap<NodeId, Vec<u64>>,
    focus: Option<NodeId>,
    identity: Option<(kwil_view_model::SessionDocumentId, u64, u64)>,
    next_tab: u64,
}
impl Snapshot {
    fn delta(&self, previous: Option<&Self>) -> Option<TreeUpdate> {
        let nodes: Vec<_> = self
            .nodes
            .iter()
            .filter(|(id, node)| previous.and_then(|old| old.nodes.get(id)) != Some(*node))
            .map(|(id, node)| (*id, node.clone()))
            .collect();
        if nodes.is_empty() && previous.is_some_and(|old| old.focus == self.focus) {
            return None;
        }
        Some(TreeUpdate {
            nodes,
            tree: previous.is_none().then(|| TreeInfo::new(ROOT)),
            focus: self.focus.unwrap_or(ROOT),
            tree_id: accesskit::TreeId::ROOT,
        })
    }
    fn insert(&mut self, id: NodeId, role: Role, label: impl Into<String>, target: Option<Target>) -> &mut Node {
        let mut node = Node::new(role);
        node.set_label(label.into());
        if let Some(target) = target {
            node.add_action(Action::Focus);
            if !matches!(target, Target::Editor | Target::Query) {
                node.add_action(Action::Click);
            }
            self.actions.insert(id, target);
        }
        self.nodes.insert(id, node);
        self.nodes.get_mut(&id).unwrap()
    }
    fn children(&mut self, id: NodeId, children: Vec<NodeId>) {
        self.nodes.get_mut(&id).unwrap().set_children(children);
    }
    fn list(&mut self, title: &str, query: &str, rows: Vec<(String, Target)>, selected: Option<usize>) {
        let selected = selected.filter(|index| *index < rows.len());
        self.insert(OVERLAY, Role::ListBox, title, None);
        self.insert(QUERY, Role::TextInput, title, Some(Target::Query)).set_value(query.to_string());
        let mut children = vec![QUERY];
        for (index, (label, target)) in rows.into_iter().enumerate() {
            let id = NodeId(ITEM + index as u64);
            self.insert(id, Role::ListBoxOption, label, Some(target)).set_selected(selected == Some(index));
            if selected == Some(index) {
                self.focus = Some(id);
            }
            children.push(id);
        }
        self.children(OVERLAY, children);
        self.focus = Some(selected.map_or(QUERY, |index| NodeId(ITEM + index as u64)));
    }
    fn dialog(&mut self, title: &str) {
        self.insert(OVERLAY, Role::Dialog, title, None);
    }
    fn add_label(&mut self, next: &mut u64, children: &mut Vec<NodeId>, text: impl Into<String>) {
        let id = NodeId(*next);
        *next += 1;
        self.insert(id, Role::Label, text, None);
        children.push(id);
    }
    fn add_button(
        &mut self,
        next: &mut u64,
        children: &mut Vec<NodeId>,
        label: impl Into<String>,
        target: Target,
        enabled: bool,
        toggled: Option<bool>,
    ) -> NodeId {
        let id = NodeId(*next);
        *next += 1;
        let node = self.insert(id, Role::Button, label, enabled.then_some(target));
        if !enabled {
            node.set_disabled();
        }
        if let Some(on) = toggled {
            node.set_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False });
        }
        children.push(id);
        id
    }
    fn add_hosted_file_types<F>(
        &mut self,
        next: &mut u64,
        children: &mut Vec<NodeId>,
        page: &filetypes_ui::Page,
        wrap: F,
    ) where
        F: Fn(u32) -> Target,
    {
        let info = page.accessibility_state();
        for note in info.notes {
            self.add_label(next, children, note);
        }
        for preset in info.presets {
            self.add_button(next, children, preset.label, wrap(preset.code), preset.enabled, preset.checked);
        }
        let field_id = NodeId(*next);
        *next += 1;
        self.insert(field_id, Role::TextInput, "Add an extension", Some(wrap(info.field_code)))
            .set_value(info.custom_text);
        children.push(field_id);
        self.add_button(next, children, "Add", wrap(info.add_code), true, None);
        for (title, toggle) in info.groups {
            self.add_label(next, children, title);
            self.add_button(next, children, toggle.label, wrap(toggle.code), toggle.enabled, None);
        }
        for ext in info.extensions {
            let id = NodeId(*next);
            *next += 1;
            let node = self.insert(id, Role::CheckBox, ext.label, ext.enabled.then(|| wrap(ext.code)));
            if let Some(on) = ext.checked {
                node.set_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False });
            }
            if !ext.enabled {
                node.set_disabled();
            }
            children.push(id);
        }
        for action in info.actions {
            self.add_button(next, children, action.label, wrap(action.code), action.enabled, None);
        }
    }
    fn position(&self, byte: u64) -> Option<TextPosition> {
        // Clamp an offscreen endpoint to the nearest exposed boundary. This
        // represents only the intersection with the viewport, never reads it.
        let (&node, positions) = self
            .text
            .iter()
            .find(|(_, p)| p.last().is_some_and(|end| byte <= *end))
            .or_else(|| self.text.last_key_value())?;
        let index = positions.partition_point(|at| *at < byte).min(positions.len().saturating_sub(1));
        Some(TextPosition { node, character_index: index })
    }
    fn source(&self, position: TextPosition) -> Option<u64> {
        self.text.get(&position.node)?.get(position.character_index).copied()
    }
    fn line(&mut self, row: usize, text: String, positions: Vec<u64>, bounds: accesskit::Rect) -> NodeId {
        let id = NodeId(ROW + row as u64);
        let mut node = Node::new(Role::TextRun);
        node.set_character_lengths(text.chars().map(|ch| ch.len_utf8() as u8).collect::<Vec<_>>());
        node.set_value(text);
        node.set_bounds(bounds);
        self.nodes.insert(id, node);
        self.text.insert(id, positions);
        id
    }
}

impl App {
    pub(super) fn accessibility_sync(&mut self) {
        // Text that is a moment away is not text that is gone.
        if self.wrap_holds_frame() || !std::mem::take(&mut self.accessibility_dirty) {
            return;
        }
        if self.accessibility.as_ref().is_some_and(|host| host.active) {
            let snapshot = self.accessibility_snapshot(false);
            self.accessibility.as_mut().unwrap().update(snapshot);
        }
        if self.desktop_window.as_ref().is_some_and(|d| d.accessibility.active) {
            let snapshot = self.accessibility_snapshot(true);
            self.desktop_window.as_mut().unwrap().accessibility.update(snapshot);
        }
    }
    fn accessibility_snapshot(&self, dialog: bool) -> Snapshot {
        let previous = if dialog {
            self.desktop_window.as_ref().and_then(|d| d.accessibility.previous.as_ref())
        } else {
            self.accessibility.as_ref().and_then(|host| host.previous.as_ref())
        };
        self.accessibility_snapshot_with_previous(dialog, previous)
    }
    fn accessibility_snapshot_with_previous(&self, dialog: bool, previous: Option<&Snapshot>) -> Snapshot {
        let mut tree = Snapshot {
            next_tab: previous.map_or(TAB, |old| old.next_tab),
            identity: Some((
                self.view.active_id(),
                self.view.input_epoch(),
                self.view.editor().map_or(0, |e| e.document().revision()),
            )),
            ..Default::default()
        };
        tree.insert(ROOT, Role::Window, if dialog { "Settings — Kwil" } else { "Kwil" }, None);
        let mut root = Vec::new();
        if !dialog {
            tree.insert(MENU, Role::MenuBar, "Menu", None);
            let mut titles = Vec::new();
            let available = self.menu_available();
            for (index, menu) in menu::MENUS.iter().enumerate() {
                let id = NodeId(100 + index as u64 * 100);
                tree.insert(id, Role::MenuItem, menu::text(menu.title), Some(Target::Menu(index)));
                titles.push(id);
                if self.menu.state.menu() == Some(index) {
                    tree.focus = Some(id);
                    if let menu::State::Open { item, .. } = self.menu.state {
                        let mut items = Vec::new();
                        for (slot, entry) in menu.entries.iter().enumerate() {
                            if let menu::Entry::Item(label, command) = entry {
                                let child = NodeId(id.0 + slot as u64 + 1);
                                let node = tree.insert(
                                    child,
                                    Role::MenuItem,
                                    menu::text(label),
                                    Some(Target::Command(command)),
                                );
                                if let Some(on) = menu::checked(&available, command) {
                                    node.set_toggled(if on {
                                        accesskit::Toggled::True
                                    } else {
                                        accesskit::Toggled::False
                                    });
                                }
                                if !menu::enabled(&available, command) {
                                    node.set_disabled();
                                }
                                if item == Some(slot) {
                                    tree.focus = Some(child);
                                }
                                items.push(child);
                            }
                        }
                        tree.children(id, items);
                    }
                }
            }
            tree.children(MENU, titles);
            let total = self.view.session().tabs().len();
            tree.insert(TABS, Role::TabList, "Documents", None).set_size_of_set(total);
            let mut tabs = Vec::new();
            let old_tabs: BTreeMap<_, _> = previous
                .into_iter()
                .flat_map(|old| old.actions.iter())
                .filter_map(
                    |(node, target)| {
                        if let Target::Tab(document) = target { Some((document.0, *node)) } else { None }
                    },
                )
                .collect();
            for (index, tab) in self.view.session().tabs().iter().enumerate() {
                // Session document IDs may span u64. Allocate accessibility
                // identities independently and never reuse a retired tab ID.
                let id = old_tabs.get(&tab.id.0).copied().unwrap_or_else(|| {
                    let id = NodeId(tree.next_tab);
                    tree.next_tab += 1;
                    id
                });
                let dirty = if self.view.tab_dirty(tab.id) { ", unsaved changes" } else { "" };
                let node = tree.insert(
                    id,
                    Role::Tab,
                    format!("{}{dirty}", self.view.tab_title(tab.id)),
                    Some(Target::Tab(tab.id)),
                );
                node.set_selected(tab.id == self.view.active_id());
                node.set_position_in_set(index);
                tabs.push(id);
            }
            tree.children(TABS, tabs);
            tree.insert(NEW_TAB, Role::Button, "New file", Some(Target::Command("file.new")));
            let hex_active = self.view.hex_active();
            tree.insert(
                EDITOR,
                Role::MultilineTextInput,
                if hex_active { "Hex view" } else { "Editor" },
                Some(Target::Editor),
            );
            let mut lines = Vec::new();
            let body = self.body_area();
            let columns = self.columns() as usize;
            if hex_active {
                if let Some(session) = self.view.hex_session() {
                    let source = self.view.hex_source();
                    for row in 0..self.text_rows().min(session.view().rows()) {
                        let Some(hex_row) = session.row(source, row) else { continue };
                        let line_text = hex_row.text();
                        let len = line_text.chars().count();
                        let positions = (0..=len).map(|i| hex_row.offset + i as u64).collect();
                        let bounds = accesskit::Rect::new(
                            body.x as f64,
                            (body.y + row * self.ch()) as f64,
                            (body.x + body.width) as f64,
                            (body.y + (row + 1) * self.ch()) as f64,
                        );
                        lines.push(tree.line(row, line_text, positions, bounds));
                    }
                }
                if lines.is_empty() {
                    let summary = self.hex_status();
                    let len = summary.chars().count();
                    let positions = (0..=len).map(|i| i as u64).collect();
                    let bounds = accesskit::Rect::new(
                        body.x as f64,
                        body.y as f64,
                        (body.x + body.width) as f64,
                        (body.y + self.ch()) as f64,
                    );
                    lines.push(tree.line(0, summary, positions, bounds));
                }
                tree.children(EDITOR, lines);
                tree.nodes.get_mut(&EDITOR).unwrap().set_read_only();
            } else {
                for row in 0..self.text_rows() {
                    let mut text = String::new();
                    let mut positions = Vec::new();
                    if let Some(page) = self.wrap_page() {
                        let Some(line) = page.rows().get(row) else { break };
                        for atom in page.atoms(row) {
                            let span = atom.text();
                            let source_len = atom.source.end.saturating_sub(atom.source.start);
                            let exact = span.len() as u64 == source_len;
                            push_mapped_span(
                                &mut text,
                                &mut positions,
                                span,
                                atom.source.start,
                                atom.source.end,
                                exact,
                            );
                        }
                        positions.push(line.source_coverage.end);
                        // A hard line end also describes EOF. Only actual line
                        // separators belong in TextPattern's document text.
                        if line.hard_line_end && !(page.at_end && row + 1 == page.rows().len()) {
                            text.push('\n');
                            positions.push(line.source_coverage.end);
                        }
                    } else {
                        let Some(bytes) = self.view.line(row) else { break };
                        let source = self.view.line_source(row).map_or(0, |range| range.start);
                        let mut end = source;
                        for cell in text::cells(bytes, columns, self.settings.editor.tab_size as usize) {
                            end = source + cell.bytes.end as u64;
                            push_mapped(&mut text, &mut positions, bytes, source, &cell);
                        }
                        positions.push(end);
                        if self.view.line_count().is_none_or(|count| self.view.line_number(row) < count) {
                            text.push('\n');
                            positions.push(end);
                        }
                    }
                    let bounds = accesskit::Rect::new(
                        body.x as f64,
                        (body.y + row * self.ch()) as f64,
                        (body.x + body.width) as f64,
                        (body.y + (row + 1) * self.ch()) as f64,
                    );
                    lines.push(tree.line(row, text, positions, bounds));
                }
                if lines.is_empty()
                    && self.settings.editor.word_wrap
                    && self.view.body_policy() == kwil_view_model::ViewBodyPolicy::Prepared
                    && self.view.editor().is_some()
                    && let Some(old) = previous.filter(|old| old.identity == tree.identity)
                    && let Some(editor) = old.nodes.get(&EDITOR)
                {
                    // A temporary empty run would invalidate ranges already handed
                    // to a reader (missing runs or out-of-bounds character indices).
                    // Retain only this unchanged document's last bounded viewport.
                    for id in editor.children() {
                        if let Some(positions) = old.text.get(id) {
                            tree.nodes.insert(*id, old.nodes[id].clone());
                            tree.text.insert(*id, positions.clone());
                            lines.push(*id);
                        }
                    }
                }
                if lines.is_empty() {
                    // Keep TextPattern available while the prepared viewport is
                    // pending. Otherwise the native adapter sees an unsupported ->
                    // supported transition and cannot announce the new selection.
                    let at = self.view.editor().map_or(0, |editor| editor.primary_cursor().head);
                    let bounds = accesskit::Rect::new(
                        body.x as f64,
                        body.y as f64,
                        (body.x + body.width) as f64,
                        (body.y + self.ch()) as f64,
                    );
                    lines.push(tree.line(0, String::new(), vec![at], bounds));
                }
                tree.children(EDITOR, lines);
                if let Some(cursor) = self.view.editor().map(|editor| editor.primary_cursor())
                    && let (Some(anchor), Some(focus)) = (tree.position(cursor.anchor), tree.position(cursor.head))
                {
                    let node = tree.nodes.get_mut(&EDITOR).unwrap();
                    node.set_text_selection(TextSelection { anchor, focus });
                    node.add_action(Action::SetTextSelection);
                } else if let Some(position) = tree.position(0) {
                    let node = tree.nodes.get_mut(&EDITOR).unwrap();
                    node.set_text_selection(TextSelection { anchor: position, focus: position });
                    node.set_read_only();
                }
            }
            let (notice, mut segments) = if self.view.hex_active() {
                (self.hex_status(), vec![chrome::Segment { text: "Hex".into(), command: None, warn: false }])
            } else if self.wrap_owns_text() || self.view.wrap_input_blocked() {
                self.wrap_status()
            } else {
                chrome::status(&self.view, self.zoom.percent())
            };
            if !self.view.hex_active()
                && let Some(host) = &self.highlighting
            {
                segments.push(chrome::language_segment(host.language_status(&self.view)));
            }
            // The compare summary moved from the status bar into the compare
            // header; screen readers still hear it in the live status region.
            let compare = if self.view.compare.open { self.view.compare.header() } else { String::new() };
            let status = std::iter::once(compare)
                .chain(std::iter::once(notice))
                .chain(segments.into_iter().map(|s| s.text))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            tree.insert(STATUS, Role::Status, status, None).set_live(accesskit::Live::Polite);
            root.extend([MENU, TABS, NEW_TAB]);
            if self.folder_shown() {
                tree.insert(FOLDER, Role::Tree, self.folder.list.title(), None);
                let entry = |row: usize| NodeId(ENTRY + row as u64);
                let mut levels: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
                for (index, row) in self.folder_rows() {
                    let (id, selected) = (entry(index), index == self.folder.list.selected());
                    let node = tree.insert(id, Role::TreeItem, folder_ui::label(row), Some(Target::FolderRow(index)));
                    node.set_selected(selected);
                    // Both count from 0. The size of the set is read from the
                    // node around it, so every folder contains its entries.
                    node.set_level(row.depth);
                    node.set_position_in_set(row.position);
                    if let RowKind::Folder { open } = row.kind {
                        node.set_expanded(open);
                    }
                    if selected && self.folder_has_keys() {
                        tree.focus = Some(id);
                    }
                    let level = row.parent.map_or(FOLDER, entry);
                    tree.nodes.get_mut(&level).unwrap().set_size_of_set(row.siblings);
                    levels.entry(level).or_default().push(id);
                }
                for (level, rows) in levels {
                    tree.children(level, rows);
                }
                root.push(FOLDER);
            }
            root.push(EDITOR);
            if self.search_panel.is_open() {
                self.search_nodes(&mut tree);
                root.push(SEARCH);
            }
            root.push(STATUS);
            // Sighted users see where the active tab stands; this says it when
            // it changes. Apart from the status, which changes with every caret
            // move and would repeat it.
            let active = self.view.session().tabs().iter().position(|tab| tab.id == self.view.active_id());
            if let Some(index) = active.filter(|_| total > 1) {
                let place = format!("Tab {} of {total}", index + 1);
                tree.insert(TAB_PLACE, Role::Status, place, None).set_live(accesskit::Live::Polite);
                root.push(TAB_PLACE);
            }
            // Buttons the system draws are announced by the system.
            if self.ui.caption.button > 0 {
                let maximize = if self.title_state().maximized { "Restore" } else { "Maximize" };
                for ((id, button), name) in
                    WINDOW_BUTTONS.into_iter().zip(titlebar::BUTTONS).zip(["Minimize", maximize, "Close"])
                {
                    tree.insert(id, Role::Button, name, Some(Target::Window(button)));
                    root.push(id);
                }
            }
        }
        if dialog {
            if let Some(panel) = self.settings_panel.as_ref().filter(|panel| panel.is_open()) {
                if self.settings_view.hosted {
                    tree.dialog("File types");
                    let mut next = ITEM;
                    let mut children = Vec::new();
                    let back =
                        tree.add_button(&mut next, &mut children, "Back to Settings", Target::HostedBack, true, None);
                    if let Some(page) = &self.file_types {
                        tree.add_hosted_file_types(&mut next, &mut children, page, Target::Hosted);
                    }
                    tree.children(OVERLAY, children);
                    tree.focus = Some(back);
                } else if let Ok(Some(first)) = panel.panel_window(0, 1) {
                    let offset = first.selection.saturating_sub(6);
                    if let Ok(Some(window)) = panel.panel_window(offset, 32) {
                        let rows = window
                            .rows
                            .iter()
                            .enumerate()
                            .map(|(index, row)| {
                                (
                                    format!("{}: {}. {}", row.title, row.value, row.description),
                                    Target::Panel(window.offset + index),
                                )
                            })
                            .collect();
                        let query = window
                            .capture
                            .as_deref()
                            .or(window.edit_text.as_ref().map(|edit| {
                                if edit.column == kwil_view_model::settings_panels::EditColumn::Key {
                                    edit.key.as_str()
                                } else {
                                    edit.value.as_str()
                                }
                            }))
                            .unwrap_or(&window.query);
                        tree.list(window.title, query, rows, Some(window.selection.saturating_sub(window.offset)));
                    }
                } else {
                    let rows = panel
                        .rows()
                        .into_iter()
                        .enumerate()
                        .map(|(index, row)| {
                            (
                                format!(
                                    "{}: {}. {}",
                                    row.spec.title,
                                    settings_ui::value_text(row.spec.kind, &row.current),
                                    row.spec.description
                                ),
                                Target::Setting(index),
                            )
                        })
                        .collect();
                    tree.list(
                        "Settings",
                        panel.input_text(),
                        rows,
                        (!panel.is_searching() && !panel.is_editing()).then_some(panel.selected()),
                    );
                }
            } else if self.about.open {
                tree.dialog("About Kwil");
                let mut next = ITEM;
                let mut children = Vec::new();
                tree.add_label(&mut next, &mut children, format!("Kwil {}", env!("CARGO_PKG_VERSION")));
                for (key, value) in self.about_facts() {
                    tree.add_label(&mut next, &mut children, format!("{key}: {value}"));
                }
                if !self.about.notice.is_empty() {
                    tree.add_label(&mut next, &mut children, self.about.notice.clone());
                }
                let copy = tree.add_button(
                    &mut next,
                    &mut children,
                    "Copy diagnostics",
                    Target::About(AboutTarget::Copy),
                    true,
                    None,
                );
                tree.add_button(
                    &mut next,
                    &mut children,
                    if self.about.license { "Diagnostics" } else { "Licenses" },
                    Target::About(AboutTarget::License),
                    true,
                    None,
                );
                tree.add_button(&mut next, &mut children, "Website", Target::About(AboutTarget::Website), true, None);
                tree.add_button(&mut next, &mut children, "Close", Target::About(AboutTarget::Close), true, None);
                tree.children(OVERLAY, children);
                tree.focus = Some(copy);
            } else {
                tree.dialog("Welcome to Kwil");
                let mut next = ITEM;
                let mut children = Vec::new();
                if self.welcome.stage() == welcome::Stage::About {
                    tree.add_label(&mut next, &mut children, "Make room for your text.");
                    tree.add_label(
                        &mut next,
                        &mut children,
                        "A fast, focused place for notes, code and big files. Open your work and get straight to it.",
                    );
                    for benefit in welcome::BENEFITS {
                        tree.add_label(&mut next, &mut children, *benefit);
                    }
                    for tech in welcome::TECHNOLOGY {
                        tree.add_label(&mut next, &mut children, *tech);
                    }
                    let cont = tree.add_button(
                        &mut next,
                        &mut children,
                        "Continue",
                        Target::Welcome(welcome_ui::Action::Next),
                        true,
                        None,
                    );
                    tree.add_button(
                        &mut next,
                        &mut children,
                        "Not now",
                        Target::Welcome(welcome_ui::Action::Skip),
                        true,
                        None,
                    );
                    tree.focus = Some(cont);
                } else {
                    if let Some(page) = &self.file_types {
                        tree.add_hosted_file_types(&mut next, &mut children, page, |code| {
                            Target::Welcome(welcome_ui::Action::FileType(code))
                        });
                    } else {
                        tree.add_label(
                            &mut next,
                            &mut children,
                            self.welcome_view.problem.as_deref().unwrap_or(
                                "Preparing file-type registration… You can also set this up later in Settings.",
                            ),
                        );
                    }
                    if let Some(row) = self.command_line.row(true) {
                        let id = NodeId(next);
                        next += 1;
                        let node = tree.insert(
                            id,
                            Role::CheckBox,
                            format!("Use Kwil from the command line and Win+R. {}", row.detail),
                            (!row.busy).then_some(Target::Welcome(welcome_ui::Action::CommandLine)),
                        );
                        node.set_toggled(if row.on { accesskit::Toggled::True } else { accesskit::Toggled::False });
                        if row.busy {
                            node.set_disabled();
                        }
                        children.push(id);
                    }
                    let back = tree.add_button(
                        &mut next,
                        &mut children,
                        "Back",
                        Target::Welcome(welcome_ui::Action::Back),
                        true,
                        None,
                    );
                    let registering = self.welcome.stage() == welcome::Stage::Registering;
                    tree.add_button(
                        &mut next,
                        &mut children,
                        if registering { "Working…" } else { "Skip for now" },
                        Target::Welcome(welcome_ui::Action::Skip),
                        !registering,
                        None,
                    );
                    tree.focus = Some(back);
                }
                tree.children(OVERLAY, children);
            }
        } else if let Some(prompt) = self.view.file_prompt() {
            let choices: Vec<String> = if prompt.kind == kwil_view_model::FilePromptKind::Recent {
                self.view.session().recent().iter().take(12).map(|path| path.display().to_string()).collect()
            } else {
                prompt.kind.choices().iter().map(|s| s.to_string()).collect()
            };
            let selected = prompt.text.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1));
            let rows = choices.into_iter().enumerate().map(|(i, s)| (s, Target::Prompt((i + 1).to_string()))).collect();
            tree.list(prompt.kind.title(), &prompt.text, rows, selected);
        } else if let Some(model) = self
            .goto
            .as_ref()
            .map(|p| &p.model)
            .or_else(|| self.palette.as_ref().filter(|p| p.model().is_open()).map(|p| p.model()))
        {
            let rows = model
                .rows()
                .iter()
                .map(|row| (format!("{} {}", row.title, row.category), Target::Palette(row.action.clone())))
                .collect();
            let title = match model.mode() {
                kwil_core_commands::palette::PaletteMode::Line => "Go to Line",
                kwil_core_commands::palette::PaletteMode::Files => "File finder",
                kwil_core_commands::palette::PaletteMode::Tabs => "Tabs",
                kwil_core_commands::palette::PaletteMode::Commands => "Command palette",
            };
            tree.list(title, model.query(), rows, model.selected());
        }
        if tree.nodes.contains_key(&OVERLAY) {
            root.push(OVERLAY);
        }
        tree.children(ROOT, root);
        tree.focus.get_or_insert(if dialog { ROOT } else { EDITOR });
        tree
    }
    /// The Find card or the docked folder search, from its painted controls.
    fn search_nodes(&self, tree: &mut Snapshot) {
        use kwil_view_model::search_panel::{SearchField, SearchMode};
        use search_view::Target as Find;
        let panel = &self.search_panel;
        let files = panel.mode() == SearchMode::Files;
        let title = match panel.mode() {
            SearchMode::Find => "Find",
            SearchMode::Replace => "Find and replace",
            SearchMode::Files => "Find in files",
        };
        tree.insert(SEARCH, Role::Group, title, None);
        let results = self.search.as_ref().and_then(|session| panel.tree(session));
        let options = panel.options();
        let mut children = Vec::new();
        for (index, (_, target)) in self.search_view.hits.iter().enumerate() {
            let target = *target;
            let (role, name) = match target {
                Find::Resize => continue,
                Find::Field(_) => (Role::TextInput, target.name().into()),
                Find::Result(row) => {
                    let Some(name) = results.and_then(|tree| tree.describe(row, |path| panel.result_path(path))) else {
                        continue;
                    };
                    (Role::ListBoxOption, name)
                }
                Find::Preview(row) => {
                    let Some(row) = panel.results().get(row) else { continue };
                    (Role::CheckBox, row.text().to_owned())
                }
                Find::ReplaceNext if files => (Role::Button, "Preview replacement".into()),
                Find::ReplaceAll if files => (Role::Button, "Apply replacement".into()),
                _ => (Role::Button, target.name().to_owned()),
            };
            let id = NodeId(FIND + index as u64);
            let node = tree.insert(id, role, name, Some(Target::Search(target)));
            let toggled = match target {
                Find::Regex => Some(options.regex),
                Find::Case => Some(options.case_sensitive),
                Find::Word => Some(options.whole_word),
                Find::Selection => Some(options.in_selection),
                Find::ToggleReplace => Some(panel.visible_fields().contains(&SearchField::Replacement)),
                Find::Preview(row) => panel.results().get(row).and_then(|row| row.included),
                _ => None,
            };
            if let Some(on) = toggled {
                node.set_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False });
            }
            let focused = match target {
                Find::Field(field) => {
                    node.set_value(panel.text(field).0);
                    !panel.list_focused() && field == panel.field()
                }
                Find::Result(row) => {
                    let selected = results.and_then(|tree| tree.selected()) == Some(row);
                    node.set_selected(selected);
                    selected && panel.list_focused()
                }
                _ => false,
            };
            if focused && self.search_focused() && !self.menu.state.is_open() {
                tree.focus = Some(id);
            }
            children.push(id);
        }
        let mut status = if files { panel.status().to_owned() } else { panel.counter(&self.view).label() };
        if let Some((message, _)) = panel.message().filter(|_| !files) {
            status = format!("{message} {status}");
        }
        tree.insert(SEARCH_STATUS, Role::Status, status.trim_end(), None).set_live(accesskit::Live::Polite);
        children.push(SEARCH_STATUS);
        tree.children(SEARCH, children);
    }
    /// Whether a control of the main window can be used. What keeps the pointer
    /// away from it also keeps assistive technology away.
    fn accessibility_admits(&self, target: &Target) -> bool {
        self.desktop_window.is_none()
            && (self.view.file_prompt().is_none() || matches!(target, Target::Prompt(_) | Target::Query))
            && (!self.palette_open() && self.goto.is_none() || matches!(target, Target::Palette(_) | Target::Query))
            && !(matches!(target, Target::Search(_) | Target::FolderRow(_)) && self.search_covered())
    }
    #[cfg(test)]
    pub(super) fn accessibility_admits_search(&self, target: search_view::Target) -> bool {
        self.accessibility_admits(&Target::Search(target))
    }
    #[cfg(test)]
    pub(super) fn accessibility_admits_folder_row(&self) -> bool {
        self.accessibility_admits(&Target::FolderRow(0))
    }
    pub(super) fn accessibility_event(&mut self, el: &ActiveEventLoop, event: accesskit_winit::Event) {
        let dialog = self.desktop_window.as_ref().is_some_and(|d| d.gfx.window.id() == event.window_id);
        let host = if dialog {
            self.desktop_window.as_mut().map(|d| &mut d.accessibility)
        } else if self.gfx.as_ref().is_some_and(|g| g.window.id() == event.window_id) {
            self.accessibility.as_mut()
        } else {
            None
        };
        let Some(host) = host else { return };
        match event.window_event {
            accesskit_winit::WindowEvent::InitialTreeRequested => {
                host.active = true;
                host.previous = None;
                host.requested_focus = None;
            }
            accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                host.active = false;
                host.previous = None;
                host.requested_focus = None;
            }
            accesskit_winit::WindowEvent::ActionRequested(request) => {
                let Some(snapshot) = host.previous.as_ref() else { return };
                let Some(target) = snapshot.actions.get(&request.target_node).cloned() else { return };
                // Reject stale requests against a replaced document/list/query.
                let expected_node = snapshot.nodes.get(&request.target_node).cloned();
                let expected_identity = snapshot.identity;
                let expected_text = snapshot.text.clone();
                let current = self.accessibility_snapshot(dialog);
                if !dialog && !self.accessibility_admits(&target) {
                    return;
                }
                if expected_identity != current.identity
                    || expected_node.as_ref() != current.nodes.get(&request.target_node)
                    || Some(&target) != current.actions.get(&request.target_node)
                    || expected_text != current.text
                {
                    return;
                }
                if request.action == Action::SetTextSelection && matches!(target, Target::Editor) {
                    if self.view.hex_active() {
                        return;
                    }
                    if let Some(ActionData::SetTextSelection(selection)) = request.data
                        && let (Some(anchor), Some(head)) =
                            (current.source(selection.anchor), current.source(selection.focus))
                        && let Some(editor) = self.view.editor_mut()
                    {
                        let damage =
                            editor.set_cursors(vec![kwil_view_model::Cursor { anchor, head, desired_column: None }], 0);
                        if let Ok(damage) = damage {
                            let damage = self.view.refresh_after_cursor(damage);
                            self.apply(damage);
                        }
                    }
                } else if matches!(request.action, Action::Focus | Action::Click) {
                    match target {
                        Target::Menu(index) => {
                            let available = self.menu_available();
                            self.menu_set(menu::State::open(index, &|id| menu::enabled(&available, id)), true);
                        }
                        Target::Command(id) if request.action == Action::Click => {
                            if menu::enabled(&self.menu_available(), id) {
                                self.menu_set(menu::State::Closed, false);
                                self.run_menu_command(Some(el), id);
                            }
                        }
                        Target::Command(id) => {
                            if let Some(menu) = self.menu.state.menu()
                                && let Some(item) = menu::MENUS[menu]
                                    .entries
                                    .iter()
                                    .position(|entry| matches!(entry, menu::Entry::Item(_, command) if *command == id))
                            {
                                self.menu_set(menu::State::Open { menu, item: Some(item), keyboard: true }, true);
                            }
                        }
                        Target::FolderRow(row) => {
                            if request.action == Action::Click {
                                self.folder_press(row);
                            } else {
                                self.folder_select(row);
                            }
                        }
                        Target::Search(target) => {
                            // Focusing a button must not press it.
                            if request.action == Action::Click || matches!(target, search_view::Target::Field(_)) {
                                self.search_press(target);
                            }
                        }
                        Target::Window(button) => {
                            if request.action == Action::Click {
                                self.window_button(el, button);
                            }
                        }
                        Target::Tab(id) => {
                            self.view.activate(id);
                            self.folder_focus(false);
                            self.sync_file_ui();
                            self.close_search();
                            self.view.checkpoint_session();
                            self.apply(Damage { full: true, status: true, ..Default::default() });
                        }
                        Target::Hosted(code) => {
                            if request.action == Action::Click {
                                self.settings_hosted_click(code);
                            } else {
                                self.palette_redraw();
                            }
                        }
                        Target::HostedBack => {
                            if request.action == Action::Click {
                                self.settings_view.hosted = false;
                                self.settings_epoch = self.settings_epoch.wrapping_add(1);
                            }
                            self.palette_redraw();
                        }
                        Target::About(action) => {
                            if request.action == Action::Click {
                                match action {
                                    AboutTarget::Copy => self.about_action(about::Action::Copy),
                                    AboutTarget::License => self.about_action(about::Action::License),
                                    AboutTarget::Website => self.about_action(about::Action::Website),
                                    AboutTarget::Close => {
                                        self.about.open = false;
                                        self.sync_desktop_window(el);
                                    }
                                }
                            }
                            self.palette_redraw();
                        }
                        Target::Welcome(action) => {
                            if request.action == Action::Click {
                                self.welcome_action(action);
                                self.sync_desktop_window(el);
                            } else {
                                self.palette_redraw();
                            }
                        }
                        Target::Setting(index) => {
                            if let Some(panel) = &mut self.settings_panel {
                                panel.select(index);
                            }
                            if request.action == Action::Click {
                                self.settings_input(kwil_view_model::settings_session::SettingsInput::Accept);
                            }
                            self.request_frame();
                        }
                        Target::Panel(index) => {
                            if let Some(panel) = &mut self.settings_panel {
                                let _ = panel.panel_select(index);
                            }
                            if request.action == Action::Click {
                                self.settings_input(kwil_view_model::settings_session::SettingsInput::Accept);
                            }
                            self.request_frame();
                        }
                        Target::Prompt(_) => {
                            self.handle_focus_or_click_prompt(target, request.action);
                        }
                        Target::Palette(action) if request.action == Action::Click => {
                            if let Some(palette) = &mut self.palette {
                                let _ = palette.input(kwil_view_model::palette_session::PaletteInput::Cancel);
                            }
                            self.goto = None;
                            self.palette_action(action);
                        }
                        Target::Palette(action) => {
                            // Model lists have at most MAX_RESULTS entries; keep keyboard
                            // navigation at the row the accessibility client focused.
                            for _ in 0..kwil_core_commands::palette::MAX_RESULTS {
                                let model = self
                                    .goto
                                    .as_ref()
                                    .map(|p| &p.model)
                                    .or_else(|| self.palette.as_ref().map(|p| p.model()));
                                if model.is_none_or(|m| {
                                    m.selected().and_then(|i| m.rows().get(i)).is_some_and(|row| row.action == action)
                                }) {
                                    break;
                                }
                                if let Some(prompt) = &mut self.goto {
                                    prompt.model.next();
                                } else if let Some(palette) = &mut self.palette {
                                    let _ = palette.input(kwil_view_model::palette_session::PaletteInput::Next);
                                }
                            }
                            self.request_frame();
                        }
                        Target::Query => {
                            if dialog
                                && let Some(panel) = &mut self.settings_panel
                                && !panel.is_editing()
                                && panel.panel().is_none()
                            {
                                self.settings_input(kwil_view_model::settings_session::SettingsInput::Search);
                                self.palette_redraw();
                            }
                        }
                        Target::Editor => {
                            self.menu_set(menu::State::Closed, false);
                            self.folder_focus(false);
                        }
                    }
                    if request.action == Action::Focus {
                        let host = if dialog {
                            self.desktop_window.as_mut().map(|d| &mut d.accessibility)
                        } else {
                            self.accessibility.as_mut()
                        };
                        if let Some(host) = host {
                            host.requested_focus = Some(request.target_node);
                        }
                    }
                }
            }
        }
        self.accessibility_dirty = true;
    }

    fn handle_focus_or_click_prompt(&mut self, target: Target, action: Action) {
        if let Target::Prompt(value) = target {
            if action == Action::Click {
                self.save_path = Some(value.clone());
                if let Some(prompt) = self.view.file_prompt_mut() {
                    prompt.text = value;
                }
                let damage = file_prompt::submit(&mut self.view);
                self.apply(damage);
                self.sync_file_ui();
            } else {
                self.request_frame();
            }
        }
    }
}
