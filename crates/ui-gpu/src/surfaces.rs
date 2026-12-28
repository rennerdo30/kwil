//! Which surface owns a point of the window. Clicks, the wheel, hover, drags
//! and the pointer shape all ask here, so nothing ever reaches a control that
//! another surface is drawn over.
use super::*;

/// Everything that can lie over the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layer {
    Language,
    Context,
    /// Command palette, file finder, Go to line and the theme picker.
    Palette,
    Settings,
    /// A file prompt card.
    Prompt,
    Menu,
    /// The Find card or the docked folder search.
    Search,
    /// The list of the open folder.
    Folder,
    Logs,
    /// The text and the window chrome.
    Page,
}

/// Topmost first: the reverse of the order in which `App::paint` draws them.
pub(super) const TOP_DOWN: [Layer; 9] = [
    Layer::Language,
    Layer::Context,
    Layer::Palette,
    Layer::Settings,
    Layer::Prompt,
    Layer::Menu,
    Layer::Search,
    Layer::Folder,
    Layer::Logs,
];

/// Distinguishes the wheel remainders of the surfaces; the text has its own.
pub(super) fn wheel_kind(surface: Layer) -> Option<u64> {
    TOP_DOWN.iter().position(|top| *top == surface).map(|index| index as u64 + 1)
}

impl App {
    /// An open surface that takes the pointer at `point`. All but the panels
    /// beside the text are modal for the pointer: they take the whole window.
    fn surface_takes(&self, surface: Layer, point: (usize, usize)) -> bool {
        match surface {
            Layer::Language => self.language_owns_input(),
            Layer::Context => self.context.is_open(),
            Layer::Palette => self.palette_open(),
            Layer::Settings => self.settings_open(),
            Layer::Prompt => self.save_path.is_some(),
            Layer::Menu => self.menu.state.is_open(),
            Layer::Search => self.search_panel.is_open() && self.search_area.is_some_and(|area| area.contains(point)),
            Layer::Folder => self.folder_contains(point),
            Layer::Logs => self.logs.is_open(),
            Layer::Page => true,
        }
    }
    pub(super) fn surface_at(&self, point: (usize, usize)) -> Layer {
        TOP_DOWN.into_iter().find(|surface| self.surface_takes(*surface, point)).unwrap_or(Layer::Page)
    }
    /// Something is open above the search surface, over it or beside it.
    pub(super) fn search_covered(&self) -> bool {
        let above = TOP_DOWN.into_iter().take_while(|surface| *surface != Layer::Search);
        above.into_iter().any(|surface| self.surface_takes(surface, self.pointer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_ui::host_dispatch_tests::{finish, host, text};
    use kwil_view_model::search_panel::{SearchField, SearchInput, SearchMode};

    fn open_text_menu(app: &mut App) {
        let at = app.pointer;
        app.chrome_frame = Some(app.tab_frame());
        let text = app.chrome_frame.as_ref().unwrap().geometry.text;
        app.pointer = (text.x + 5, text.y + 5);
        app.open_context();
        app.pointer = at;
    }
    /// Each state that can lie over the docked panel, opened and closed again.
    type Cover = (Layer, fn(&mut App), fn(&mut App));
    const COVERS: [Cover; 6] = [
        (
            Layer::Palette,
            |app| assert!(app.dispatch_theme("theme.select")),
            |app| app.palette_input(kwil_view_model::palette_session::PaletteInput::Cancel),
        ),
        (Layer::Palette, |app| assert!(app.dispatch_palette("navigation.goToLine")), |app| app.goto = None),
        (Layer::Prompt, |app| app.save_path = Some("name".into()), |app| app.save_path = None),
        (
            Layer::Menu,
            |app| app.menu.state = menu::State::Open { menu: 0, item: None, keyboard: false },
            |app| app.menu.state = menu::State::Closed,
        ),
        (Layer::Context, open_text_menu, App::close_context),
        (
            Layer::Language,
            |app| app.language_picker.area = Some(Rect { x: 0, y: 0, w: 1, h: 1 }),
            |app| app.language_picker.area = None,
        ),
    ];

    #[test]
    fn nothing_over_the_docked_panel_lets_the_pointer_through() {
        let (mut app, rx) = host("one words two");
        app.start_search();
        app.set_search_root(std::env::temp_dir().join("kwil-no-such-folder"));
        app.dispatch_search("search.replaceInFiles");
        app.search_input(SearchInput::Focus(SearchField::Query));
        text(&mut app, "words");
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.mode(), SearchMode::Files);
        let area = app.search_dock_area().expect("docked");
        app.search_area = Some(area);
        app.search_view.area = Some(area);
        app.search_view.epoch = app.search_panel.epoch();
        let button = Rect { x: area.x + 40, y: area.y + 20, w: 60, h: 20 };
        app.search_view.hits = Default::default();
        app.search_view.hits.push(button, search_view::Target::ToggleReplace);
        app.pointer = (button.x + 5, button.y + 5);
        let shown = |app: &App| app.search_panel.visible_fields().contains(&SearchField::Replacement);
        for (surface, open, close) in COVERS {
            let before = shown(&app);
            open(&mut app);
            assert_eq!(app.surface_at(app.pointer), surface);
            assert!(app.search_covered(), "{surface:?} also hides the tooltips");
            app.search_hover();
            assert_eq!(app.search_view.hover, None, "{surface:?} hides the hover");
            assert!(!app.search_mouse() && !app.search_pressed(), "{surface:?} keeps the click");
            assert_eq!(shown(&app), before, "{surface:?} lies over the button");
            assert_ne!(app.pointer_cursor(), winit::window::CursorIcon::NsResize);
            close(&mut app);
            assert_eq!(app.surface_at(app.pointer), Layer::Search, "{surface:?} is closed again");
            app.search_hover();
            assert_eq!(app.search_view.hover, Some(search_view::Target::ToggleReplace));
            app.search_view.epoch = app.search_panel.epoch();
            assert!(app.search_pressed());
            assert_ne!(shown(&app), before, "without a cover the button works");
            app.search_view.epoch = app.search_panel.epoch();
        }
        app.pointer = (area.x + 5, area.y - 5);
        assert_eq!(app.surface_at(app.pointer), Layer::Page);
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn nothing_over_the_folder_list_lets_the_pointer_through() {
        let (mut app, _rx) = host("text");
        app.folder.list.open(std::env::temp_dir().join("kwil-no-such-folder"), &[]).unwrap();
        let area = app.folder_area().expect("the list is shown");
        app.folder.painted = Some(area);
        app.pointer = (area.x + area.w - 1, area.y + 40);
        for (surface, open, close) in COVERS {
            open(&mut app);
            assert_eq!(app.surface_at(app.pointer), surface);
            app.folder_track();
            assert_eq!(app.folder.hover, None, "{surface:?} hides the hover");
            assert!(!app.folder_mouse() && app.folder.drag.is_none(), "{surface:?} keeps the click");
            close(&mut app);
            assert_eq!(app.surface_at(app.pointer), Layer::Folder);
            app.folder_track();
            assert!(app.folder.hover.is_some());
            assert!(app.folder_mouse() && app.folder.drag.take().is_some(), "without a cover the edge can be dragged");
        }
        app.folder.list.close();
        document_ui::fixtures::settle_app(app);
    }

    #[test]
    fn every_surface_has_its_own_wheel_and_the_text_has_none_of_them() {
        let kinds: std::collections::HashSet<_> = TOP_DOWN.into_iter().filter_map(wheel_kind).collect();
        assert_eq!(kinds.len(), TOP_DOWN.len());
        assert_eq!(wheel_kind(Layer::Page), None);
    }
}
