//! Keys that were typed for a text before another one was put in front of it.
use crate::{CommandArgs, Cursor, SessionDocumentId, View, Workspace};

/// A command with its arguments, or `None` for input that cannot be carried out
/// in a text that is not in front.
pub type LateKey = Option<(&'static str, CommandArgs)>;

impl Workspace {
    /// Types `keys` into `document`. The step that they waited for is lost, so
    /// the caret may stand anywhere in the old text: nothing but what is typed
    /// here is changed, and the first key that would reach other text ends it.
    /// Returns what the user has to know, if anything was typed.
    pub fn type_late(
        &mut self,
        document: SessionDocumentId,
        keys: impl IntoIterator<Item = LateKey>,
    ) -> Option<String> {
        let title = self.tab_title(document);
        let mut view = self.view_mut(document).filter(|view| view.editor().is_some());
        let (mut place, mut typed, mut left_out) = (None, false, String::new());
        for key in keys {
            if let (Some(view), Some((id, args))) = (&mut view, &key)
                && view.late_key(&mut place, id, args)
            {
                typed = true;
                continue;
            }
            // Everything behind this key belongs to a place that is not known.
            view = None;
            left_out.push_str(key.and_then(|(_, args)| args.text).as_deref().unwrap_or_default());
        }
        match (typed, left_out.is_empty()) {
            (false, true) => None,
            (true, true) => Some(format!("Your last keys went to {title}")),
            (true, false) => Some(format!("Your last keys went to {title}. Not added: {left_out}")),
            (false, false) if title.is_empty() => Some(format!("The tab is gone. Not added: {left_out}")),
            (false, false) => Some(format!("Not added to {title}: {left_out}")),
        }
    }
}

impl View {
    /// `place` is where the typing began and how long the text was then.
    fn late_key(&mut self, place: &mut Option<(u64, u64)>, id: &str, args: &CommandArgs) -> bool {
        let Some(editor) = self.editor_mut() else { return false };
        let length = editor.document().buffer().len();
        let (start, before) = *place.get_or_insert((editor.primary_cursor().head, length));
        let cursor = editor.primary_cursor().clone();
        let (first, last) = (cursor.head <= start, cursor.head >= start + length.saturating_sub(before));
        let known = match id {
            "edit.insert" | "edit.newline" => true,
            "edit.backspace" | "motion.left" => !first,
            "edit.delete" | "motion.right" => !last,
            _ => false,
        };
        // Typing must not replace what was selected before the lost step.
        known
            && (length != before || editor.set_cursors(vec![Cursor::caret(cursor.head)], 0).is_ok())
            && self.execute(id, args, 1).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> LateKey {
        Some(("edit.insert", CommandArgs { text: Some(text.into()), typed: true, ..Default::default() }))
    }
    fn command(id: &'static str) -> LateKey {
        Some((id, CommandArgs::default()))
    }

    #[test]
    fn late_keys_change_nothing_but_what_they_typed() {
        let (left, right) = (command("motion.left"), command("motion.right"));
        let (back, delete) = (command("edit.backspace"), command("edit.delete"));
        let cases: [(Vec<LateKey>, &str, &str); 9] = [
            (vec![text("Q"), text("R")], "one QRtwo", ""),
            (vec![text("Q"), text("R"), left.clone(), back.clone()], "one Rtwo", ""),
            (vec![text("Q"), left.clone(), delete.clone(), text("R")], "one Rtwo", ""),
            (vec![text("Q"), left.clone(), right.clone(), command("edit.newline")], "one Q\ntwo", ""),
            // These would delete or reach what was there before.
            (vec![back.clone(), text("R")], "one two", "R"),
            (vec![text("Q"), delete, text("R")], "one Qtwo", "R"),
            (vec![text("Q"), back.clone(), back.clone(), text("R")], "one two", "R"),
            (vec![text("Q"), left.clone(), left, text("R")], "one Qtwo", "R"),
            // A step to another row, or any other command.
            (vec![text("Q"), None, back, text("R"), text("S")], "one Qtwo", "RS"),
        ];
        for (keys, expected, left_out) in cases {
            for selected in [false, true] {
                let mut view = Workspace::new(View::new(None)).unwrap();
                let first = view.active_id();
                view.execute("edit.insert", &CommandArgs { text: Some("one two".into()), ..Default::default() }, 1)
                    .unwrap();
                let anchor = if selected { 0 } else { 4 };
                let cursor = Cursor { anchor, head: 4, desired_column: None };
                view.editor_mut().unwrap().set_cursors(vec![cursor], 0).unwrap();
                view.file_command("file.new").unwrap();
                let notice = view.type_late(first, keys.clone()).unwrap_or_default();
                let mut bytes = Vec::new();
                view.view(first).unwrap().editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
                assert_eq!(String::from_utf8(bytes).unwrap(), expected, "{keys:?} selected {selected}");
                assert_eq!(notice.contains("ot added"), !left_out.is_empty(), "{notice}");
                assert!(notice.ends_with(left_out), "{notice}");
                assert_eq!(view.editor().unwrap().document().buffer().len(), 0, "the tab in front stays empty");
            }
        }
    }

    #[test]
    fn late_keys_for_a_tab_that_is_gone_are_shown() {
        let mut view = Workspace::new(View::new(None)).unwrap();
        let gone = SessionDocumentId(u64::MAX);
        let notice = view.type_late(gone, [text("Q"), command("edit.backspace"), text("R")]);
        assert_eq!(notice.as_deref(), Some("The tab is gone. Not added: QR"));
        assert_eq!(view.type_late(gone, [None, command("edit.backspace")]), None);
    }
}
