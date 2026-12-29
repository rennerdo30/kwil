//! File commands share the existing prompt and document-worker loan.
use super::*;
use crate::document_worker::FileAction;
use kwil_core_text::encoding::Encoding;

// Canonical encoding_rs names plus the engine's UTF-32 codecs.
const ENCODINGS: &[&str] = &[
    "UTF-8",
    "UTF-16LE",
    "UTF-16BE",
    "UTF-32LE",
    "UTF-32BE",
    "Big5",
    "EUC-JP",
    "ISO-2022-JP",
    "EUC-KR",
    "GBK",
    "gb18030",
    "IBM866",
    "ISO-8859-2",
    "ISO-8859-3",
    "ISO-8859-4",
    "ISO-8859-5",
    "ISO-8859-6",
    "ISO-8859-7",
    "ISO-8859-8",
    "ISO-8859-8-I",
    "ISO-8859-10",
    "ISO-8859-13",
    "ISO-8859-14",
    "ISO-8859-15",
    "ISO-8859-16",
    "KOI8-R",
    "KOI8-U",
    "macintosh",
    "Shift_JIS",
    "windows-874",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1256",
    "windows-1257",
    "windows-1258",
    "x-mac-cyrillic",
    "x-user-defined",
];

impl FilePromptKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Open => "Open by path",
            Self::SaveAs => "Save as path",
            Self::SaveUncompressedAs => "Save uncompressed as path",
            Self::Recent => "Open recent",
            Self::Folder => "Open Folder",
            Self::Encoding => "Change Encoding",
            Self::ReopenEncoding => "Reopen with encoding",
            Self::SaveEncoding => "Save with encoding",
            Self::LineEnding => "Change Line Endings",
            Self::Reload => "Discard local edits and reload?",
            Self::SaveConflict => "The file changed on disk since it was opened",
        }
    }
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Encoding => &["Read the file again with another encoding", "Save the file with another encoding"],
            Self::ReopenEncoding | Self::SaveEncoding => ENCODINGS,
            Self::LineEnding => &["LF (Linux, macOS)", "CRLF (Windows)", "CR (old Mac files)"],
            Self::Reload => &["Reload from disk (discard my changes)"],
            Self::SaveConflict => &["Overwrite the file with my version", "Reload from disk (discard my changes)"],
            _ => &[],
        }
    }
}

impl Workspace {
    pub fn take_workspace_folder(&mut self) -> Option<PathBuf> {
        self.files.folder.take()
    }
    /// True once after the user opened a folder, also the one that is open
    /// already; not for a folder that came back with the session.
    pub fn take_folder_opened(&mut self) -> bool {
        std::mem::take(&mut self.files.folder_opened)
    }
    /// True once after a listed file turned out to be a folder.
    pub fn take_folder_outdated(&mut self) -> bool {
        std::mem::take(&mut self.files.folder_outdated)
    }
    /// The open folder, saved and restored with the session.
    pub fn open_folder_state(&self) -> Option<&OpenFolder> {
        self.session.folder()
    }
    /// Check the folder on the file worker, then adopt it.
    pub fn open_folder(&mut self, path: PathBuf) -> io::Result<()> {
        if self.files.queue.len() >= 256 {
            return Err(io::Error::other("File worker is busy; retry"));
        }
        self.files.queue.push_back(DocumentRequest::SetFolder { path });
        self.pump_files();
        Ok(())
    }
    /// Remember which folders are expanded, for the next start.
    pub fn set_expanded_folders(&mut self, expanded: Vec<PathBuf>) {
        if let Some(folder) = self.session.folder().filter(|folder| folder.expanded != expanded) {
            let root = folder.root.clone();
            self.set_open_folder(Some(OpenFolder { root, expanded }));
        }
    }

    pub(super) fn set_open_folder(&mut self, folder: Option<OpenFolder>) {
        if let Err(error) = self.session.set_folder(folder) {
            self.set_notice(format!("The folder is not remembered: {error}"));
        }
        self.checkpoint_session();
    }

    pub(super) fn command_prompt(&mut self, kind: FilePromptKind) {
        self.files.next_prompt = self.files.next_prompt.wrapping_add(1);
        self.files.prompt = Some(FilePrompt {
            generation: self.files.next_prompt,
            kind,
            document: self.active_id(),
            revision: self.editor_job_revision(self.active_id()),
            text: String::new(),
        });
        self.prompt_notice();
    }

    pub(super) fn file_feature_command(&mut self, command: &str) -> io::Result<bool> {
        let kind = match command {
            "file.openFolder" => Some(FilePromptKind::Folder),
            "file.setEncoding" => Some(FilePromptKind::Encoding),
            "file.setLineEnding" => Some(FilePromptKind::LineEnding),
            "file.reload" | "file.keepChanges" | "file.closeFolder" => None,
            _ => return Ok(false),
        };
        if command == "file.openFolder" {
            self.command_prompt(FilePromptKind::Folder);
            return Ok(true);
        }
        if command == "file.closeFolder" {
            if self.session.folder().is_none() {
                self.set_notice("No folder is open".into());
            } else {
                self.set_open_folder(None);
                // Find in Files and the file finder go back to where Kwil started.
                self.files.folder = std::env::current_dir().ok();
            }
            return Ok(true);
        }
        if self.hex_owns_document(self.active_id()) {
            self.set_notice("Switch to text view before changing text file options".into());
            return Ok(true);
        }
        let id = self.active_id();
        let tab = self.session.tabs().iter().find(|tab| tab.id == id).unwrap();
        let named = self.editor().map_or(self.views[&id].path.is_some(), |editor| editor.document().path().is_some());
        let dirty = self.editor().map_or(tab.revision != tab.saved_revision, |editor| editor.document().is_dirty());
        if command == "file.reload" || command == "file.keepChanges" {
            if !named {
                self.set_notice("Open a file from disk first".into());
            } else if command == "file.reload" && dirty {
                self.command_prompt(FilePromptKind::Reload);
            } else {
                self.submit_file_action(if command == "file.reload" {
                    FileAction::Reload(None)
                } else {
                    FileAction::Keep
                })?;
            }
        } else {
            let mut kind = kind.unwrap();
            if kind == FilePromptKind::Encoding && (dirty || !named) {
                kind = FilePromptKind::SaveEncoding;
            }
            self.command_prompt(kind);
        }
        Ok(true)
    }

    pub(super) fn submit_command_prompt(&mut self, prompt: FilePrompt) -> io::Result<()> {
        let result = (|| {
            if prompt.kind == FilePromptKind::Folder {
                let path = PathBuf::from(&prompt.text);
                if !path.is_absolute() {
                    return Err(io::Error::other("Enter an absolute folder path"));
                }
                return self.open_folder(path);
            }
            if prompt.document != self.active_id() || self.editor_job_revision(prompt.document) != prompt.revision {
                return Err(io::Error::other("Document changed; reopen the file command"));
            }
            let index = prompt
                .text
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .filter(|&n| n < prompt.kind.choices().len())
                .ok_or_else(|| io::Error::other("Choose a listed number, then Enter"))?;
            let action = match prompt.kind {
                FilePromptKind::Encoding => {
                    let kind = if index == 0 { FilePromptKind::ReopenEncoding } else { FilePromptKind::SaveEncoding };
                    if index == 0
                        && (self.views[&prompt.document].path.is_none()
                            || self.editor().map_or_else(
                                || {
                                    let tab = self.session.tabs().iter().find(|tab| tab.id == prompt.document).unwrap();
                                    tab.revision != tab.saved_revision
                                },
                                |editor| editor.document().is_dirty(),
                            ))
                    {
                        return Err(io::Error::other("Save your changes before reopening with an encoding"));
                    }
                    self.command_prompt(kind);
                    return Ok(());
                }
                FilePromptKind::ReopenEncoding => {
                    FileAction::Reload(Some(Encoding::for_label(ENCODINGS[index]).map_err(io::Error::other)?))
                }
                FilePromptKind::SaveEncoding => {
                    FileAction::Encoding(Encoding::for_label(ENCODINGS[index]).map_err(io::Error::other)?)
                }
                FilePromptKind::LineEnding => FileAction::LineEnding(match index {
                    0 => crate::DocumentLineEnding::Lf,
                    1 => crate::DocumentLineEnding::CrLf,
                    _ => crate::DocumentLineEnding::Cr,
                }),
                FilePromptKind::Reload => FileAction::Reload(None),
                FilePromptKind::SaveConflict if index == 0 => return self.overwrite_external_change(prompt.document),
                FilePromptKind::SaveConflict => FileAction::Reload(None),
                _ => unreachable!(),
            };
            self.submit_file_action(action)
        })();
        if result.is_err() && self.files.prompt.is_none() {
            self.files.prompt = Some(prompt);
        }
        result
    }

    fn submit_file_action(&mut self, action: FileAction) -> io::Result<()> {
        let id = self.active_id();
        let revision = self.editor_job_revision(id);
        let key = kwil_core_search::worker::SearchKey { document_id: id.0, revision, generation: 0 };
        self.submit_editor_job(key, PendingEditorAction::File(action))
    }

    pub(super) fn finish_file_action(&mut self, id: DocumentId, _success: bool) -> Option<FileAction> {
        let action = self.files.loans.remove(&id).and_then(|loan| loan.file_action);
        // Reinstall the destination after either outcome: a failed worker
        // conversion may already have closed its previous recovery journal.
        if action.is_some_and(FileAction::resets_journal) {
            self.files.observed.remove(&id);
            self.files.seeded.remove(&id);
            self.files.durable.remove(&id);
            self.files.replacement_journals.remove(&id);
            self.files.journal_failed.remove(&id);
            self.hex.seed.insert(id);
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};
    fn drive(workspace: &mut Workspace, rx: &mpsc::Receiver<DocumentResult>, done: impl Fn(&Workspace) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(workspace) {
            let result = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("{}: {error}", workspace.notice()));
            workspace.test_document_result(result);
        }
    }
    fn choose(workspace: &mut Workspace, choice: &str) {
        workspace.file_prompt_mut().unwrap().text = choice.into();
        workspace.submit_file_prompt().unwrap();
    }
    fn bytes(workspace: &Workspace) -> Vec<u8> {
        let mut bytes = Vec::new();
        workspace.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
        bytes
    }
    #[test]
    fn classic_mac_large_open_is_published_by_document_worker() {
        use std::io::Write;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("cr-open-{}-{}.txt", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut fixture = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        // Put the first terminator beyond the bounded newline sample.
        fixture.write_all(&vec![b'x'; 64 << 10]).unwrap();
        let block = b"x\r".repeat(32768);
        for _ in 0..32 {
            fixture.write_all(&block).unwrap();
        }
        drop(fixture);
        let state = std::env::temp_dir().join(format!(
            "kwil-cr-open-state-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let (tx, rx) = mpsc::channel();
        let ui = std::thread::current().id();
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace
            .start_document_worker_at(Some(state.clone()), move |result| {
                assert_ne!(std::thread::current().id(), ui);
                tx.send(result).unwrap();
            })
            .unwrap();
        drive(&mut workspace, &rx, Workspace::recovery_ready);
        let id = workspace.open_path(path.clone()).unwrap();
        assert!(workspace.editor().is_none(), "opening only queues work before publication");
        drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(id));
        let document = workspace.editor().unwrap().document();
        assert_eq!(document.line_ending.label(), "CR");
        assert_eq!(document.snapshot().line_count(), 1_048_577);
        assert_eq!(document.snapshot().line_start(1_048_576).unwrap(), Some((2 << 20) + (64 << 10)));
        drop(workspace);
        while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn classic_mac_open_edit_save_convert_round_trip() {
        fn retire_fixture_save(workspace: &mut Workspace) {
            let editor = workspace.editor_mut().unwrap();
            if editor.has_completed_save_completion() {
                let mut retirement = None;
                editor.take_completed_save_completion(&mut retirement).unwrap();
                drop(retirement);
            }
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "kwil-cr-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("classic.txt");
        std::fs::write(&path, b"one\rtwo\r").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace
            .start_document_worker_at(Some(root.join("state")), move |result| {
                tx.send(result).unwrap();
            })
            .unwrap();
        drive(&mut workspace, &rx, Workspace::recovery_ready);
        let id = workspace.open_path(path.clone()).unwrap();
        drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(id));
        assert_eq!(workspace.editor().unwrap().document().line_ending.label(), "CR");
        assert!(workspace.status_text().contains("  |  CR"));
        assert_eq!(workspace.editor().unwrap().document().snapshot().line_count(), 3);
        workspace.save_document(id, None).unwrap();
        drive(&mut workspace, &rx, |w| !w.file_saves_pending());
        retire_fixture_save(&mut workspace);
        assert_eq!(std::fs::read(&path).unwrap(), b"one\rtwo\r");
        workspace.editor_mut().unwrap().newline().unwrap();
        workspace.save_document(id, None).unwrap();
        drive(&mut workspace, &rx, |w| !w.file_saves_pending());
        retire_fixture_save(&mut workspace);
        assert_eq!(std::fs::read(&path).unwrap(), b"\rone\rtwo\r");
        for (choice, expected) in [("1", "\none\ntwo\n"), ("2", "\r\none\r\ntwo\r\n"), ("3", "\rone\rtwo\r")] {
            workspace.file_command("file.setLineEnding").unwrap();
            choose(&mut workspace, choice);
            drive(&mut workspace, &rx, |w| !w.document_busy(id));
            assert_eq!(bytes(&workspace), expected.as_bytes());
            workspace.save_document(id, None).unwrap();
            drive(&mut workspace, &rx, |w| !w.file_saves_pending());
            retire_fixture_save(&mut workspace);
            assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
        }
        drop(workspace);
        while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn file_commands_use_shared_encoding_save_reload_keep_and_folder_workers() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "kwil-file-commands-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("source.txt");
        std::fs::write(&path, b"caf\xe9\r\nnext\n").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace
            .start_document_worker_at(Some(root.join("state")), move |result| {
                tx.send(result).unwrap();
            })
            .unwrap();
        drive(&mut workspace, &rx, Workspace::recovery_ready);
        let id = workspace.open_path(path.clone()).unwrap();
        drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(id));
        workspace.file_command("file.setEncoding").unwrap();
        choose(&mut workspace, "1");
        let cp = ENCODINGS.iter().position(|&name| name == "windows-1252").unwrap() + 1;
        choose(&mut workspace, &cp.to_string());
        drive(&mut workspace, &rx, |w| !w.document_busy(id));
        assert_eq!(bytes(&workspace), "café\r\nnext\n".as_bytes());
        workspace.save_document(id, None).unwrap();
        drive(&mut workspace, &rx, |w| !w.file_saves_pending());
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xe9\r\nnext\n", "unchanged regions stay byte exact");
        workspace.file_command("file.setEncoding").unwrap();
        choose(&mut workspace, "2");
        choose(&mut workspace, "2");
        drive(&mut workspace, &rx, |w| !w.document_busy(id));
        assert!(workspace.editor().unwrap().document().is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xe9\r\nnext\n", "encoding selection waits for save");
        workspace.save_document(id, None).unwrap();
        drive(&mut workspace, &rx, |w| !w.file_saves_pending());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            "café\r\nnext\n".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()
        );
        for (choice, text) in [("2", "café\r\nnext\r\n"), ("1", "café\nnext\n")] {
            workspace.file_command("file.setLineEnding").unwrap();
            choose(&mut workspace, choice);
            drive(&mut workspace, &rx, |w| !w.document_busy(id));
            assert_eq!(bytes(&workspace), text.as_bytes());
            workspace.save_document(id, None).unwrap();
            drive(&mut workspace, &rx, |w| !w.file_saves_pending());
            assert_eq!(
                std::fs::read(&path).unwrap(),
                text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()
            );
        }
        std::fs::rename(&path, root.join("previous-one.txt")).unwrap();
        std::fs::write(&path, b"disk one\n").unwrap();
        workspace.file_command("file.reload").unwrap();
        drive(&mut workspace, &rx, |w| !w.document_busy(id));
        assert_eq!(bytes(&workspace), b"disk one\n");
        workspace
            .execute("edit.insert", &crate::CommandArgs { text: Some("local ".into()), ..Default::default() }, 1)
            .unwrap();
        std::fs::rename(&path, root.join("previous-two.txt")).unwrap();
        std::fs::write(&path, b"disk two\n").unwrap();
        workspace.file_command("file.keepChanges").unwrap();
        drive(&mut workspace, &rx, |w| !w.document_busy(id));
        assert_eq!(bytes(&workspace), b"local disk one\n");
        assert!(workspace.editor().unwrap().document().is_dirty());
        assert_eq!(
            workspace.editor().unwrap().document().original.as_ref().unwrap().check().unwrap(),
            kwil_core_text::FileState::Unchanged
        );
        workspace.file_command("file.reload").unwrap();
        assert_eq!(workspace.file_prompt().unwrap().kind, FilePromptKind::Reload);
        workspace.cancel_file_prompt();
        assert_eq!(bytes(&workspace), b"local disk one\n");
        workspace.file_command("file.reload").unwrap();
        choose(&mut workspace, "1");
        drive(&mut workspace, &rx, |w| !w.document_busy(id));
        assert_eq!(bytes(&workspace), b"disk two\n");
        assert!(!workspace.editor().unwrap().document().is_dirty());
        let malformed = root.join("malformed.txt");
        std::fs::write(&malformed, b"a\xff\r\n").unwrap();
        let malformed_id = workspace.open_path(malformed.clone()).unwrap();
        drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(malformed_id));
        workspace.file_command("file.setEncoding").unwrap();
        choose(&mut workspace, "1");
        choose(&mut workspace, "1");
        drive(&mut workspace, &rx, |w| !w.document_busy(malformed_id));
        workspace.file_command("file.setLineEnding").unwrap();
        choose(&mut workspace, "1");
        drive(&mut workspace, &rx, |w| !w.document_busy(malformed_id));
        workspace.save_document(malformed_id, None).unwrap();
        drive(&mut workspace, &rx, |w| !w.file_saves_pending());
        assert_eq!(std::fs::read(&malformed).unwrap(), b"a\xff\n", "ending conversion keeps opaque invalid bytes");
        workspace.file_command("file.openFolder").unwrap();
        choose(&mut workspace, root.to_str().unwrap());
        drive(&mut workspace, &rx, |w| w.files.folder.is_some());
        assert_eq!(workspace.take_workspace_folder(), Some(root.clone()));
        assert!(workspace.take_folder_opened() && !workspace.take_folder_opened(), "the user opened it, said once");
        workspace.set_expanded_folders(vec![root.join("state")]);
        drive(&mut workspace, &rx, |w| !w.files.persist_inflight && !w.files.persist_pending);
        drop(workspace);
        while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
        // The next start brings the folder back, which is not opening one.
        let (tx, rx) = mpsc::channel();
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace
            .start_document_worker_at(Some(root.join("state")), move |result| {
                tx.send(result).unwrap();
            })
            .unwrap();
        drive(&mut workspace, &rx, Workspace::recovery_ready);
        let folder = OpenFolder { root: root.clone(), expanded: vec![root.join("state")] };
        assert_eq!(workspace.open_folder_state(), Some(&folder));
        assert_eq!(workspace.take_workspace_folder(), Some(root.clone()));
        assert!(!workspace.take_folder_opened());
        drop(workspace);
        while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Lines with a change mark; a place with deleted lines shows as `(line, line)`.
    fn marks(workspace: &Workspace) -> Vec<(u64, u64)> {
        workspace.editor().unwrap().changed_lines().iter().map(|run| (run.new.start, run.new.end)).collect()
    }
    fn type_at_line(workspace: &mut Workspace, line: u64, text: &str) {
        let place = crate::CommandArgs { line: Some(line), column: Some(1), ..Default::default() };
        workspace.execute("navigation.goToLine", &place, 1).unwrap();
        let args = crate::CommandArgs { text: Some(text.into()), ..Default::default() };
        workspace.execute("edit.insert", &args, 1).unwrap();
    }

    fn copy_folder(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_folder(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn a_sorted_file_with_unreadable_bytes_saves_and_survives_a_crash() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "kwil-sort-recovery-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let start = |state: std::path::PathBuf| {
            let (tx, rx) = mpsc::channel();
            let mut workspace = Workspace::new(View::new(None)).unwrap();
            workspace.set_session_restore(true);
            workspace
                .start_document_worker_at(Some(state), move |result| {
                    let _ = tx.send(result);
                })
                .unwrap();
            drive(&mut workspace, &rx, Workspace::recovery_ready);
            (workspace, rx)
        };
        // Far from both ends, where the encoding is not looked for. The second
        // file is Shift_JIS with a character its encoder writes differently.
        let line =
            |n: u32, extra: &[u8]| [format!("line {n:05}").as_bytes(), if n == 9000 { extra } else { b"" }].concat();
        let text = |lines: &mut dyn Iterator<Item = u32>, extra: &[u8]| {
            lines.map(|n| line(n, extra)).collect::<Vec<_>>().join(&b"\r\n"[..])
        };
        for (name, extra) in [("utf8.txt", &b" caf\x92"[..]), ("japanese.txt", b" \x93\xfa\x87\x9a\xfd")] {
            let path = root.join(name);
            let (before, after) = (text(&mut (0..18_000).rev(), extra), text(&mut (0..18_000), extra));
            std::fs::write(&path, &before).unwrap();
            let (mut workspace, rx) = start(root.join(format!("state-{name}")));
            let id = workspace.open_path(path.clone()).unwrap();
            drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(id));
            if name == "japanese.txt" {
                workspace.file_command("file.setEncoding").unwrap();
                choose(&mut workspace, "1");
                let label = ENCODINGS.iter().position(|label| label.eq_ignore_ascii_case("shift_jis")).unwrap() + 1;
                choose(&mut workspace, &label.to_string());
                drive(&mut workspace, &rx, |w| !w.document_busy(id));
            } else {
                let document = workspace.editor().unwrap().document();
                assert_eq!(document.encoding, crate::DocumentEncoding::Utf8, "found without the bad byte");
            }
            assert!(workspace.start_text_command("edit.sortLinesAscending").unwrap(), "large enough for the worker");
            drive(&mut workspace, &rx, |w| !w.search_replacement_pending() && !w.document_busy(id));
            assert_eq!(workspace.notice(), "Lines sorted");
            drive(&mut workspace, &rx, |w| !w.recovery_pending(id));

            // What is on disk now is all a crash would leave.
            let crashed = root.join(format!("crashed-{name}"));
            copy_folder(&root.join(format!("state-{name}")), &crashed);
            let (mut restarted, restarted_rx) = start(crashed);
            restarted.activate(id);
            drive(&mut restarted, &restarted_rx, |w| w.editor().is_some() && !w.document_busy(id));
            let copy = root.join(format!("recovered-{name}"));
            restarted.save_document(id, Some(copy.clone())).unwrap();
            drive(&mut restarted, &restarted_rx, |w| !w.file_saves_pending());
            assert!(std::fs::read(&copy).unwrap() == after, "{name}: recovery replays the sort byte for byte");

            workspace.save_document(id, None).unwrap();
            drive(&mut workspace, &rx, |w| !w.file_saves_pending());
            assert!(std::fs::read(&path).unwrap() == after, "{name}: {}", workspace.notice());
            for (workspace, rx) in [(workspace, rx), (restarted, restarted_rx)] {
                drop(workspace);
                while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn change_marks_follow_save_reload_format_and_session_restore_in_every_line_ending() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for ending in ["\n", "\r\n", "\r"] {
            let root = std::env::temp_dir().join(format!(
                "kwil-change-marks-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("data.json");
            let text = ["{", "    \"a\": 1,", "    \"b\": 2,", "    \"c\": 3", "}", ""].join(ending);
            std::fs::write(&path, &text).unwrap();
            let (tx, rx) = mpsc::channel();
            let mut workspace = Workspace::new(View::new(None)).unwrap();
            workspace.set_session_restore(true);
            workspace
                .start_document_worker_at(Some(root.join("state")), move |result| {
                    let _ = tx.send(result);
                })
                .unwrap();
            drive(&mut workspace, &rx, Workspace::recovery_ready);
            let id = workspace.open_path(path.clone()).unwrap();
            drive(&mut workspace, &rx, |w| w.editor().is_some() && !w.document_busy(id));
            assert_eq!(marks(&workspace), [], "{ending:?}: a file just opened");

            type_at_line(&mut workspace, 2, " ");
            type_at_line(&mut workspace, 4, " ");
            assert_eq!(marks(&workspace), [(1, 2), (3, 4)], "{ending:?}");
            workspace.save_document(id, None).unwrap();
            drive(&mut workspace, &rx, |w| !w.file_saves_pending());
            assert_eq!(marks(&workspace), [], "{ending:?}: saved");
            workspace.execute("edit.undo", &crate::CommandArgs::default(), 1).unwrap();
            assert_eq!(marks(&workspace), [(3, 4)], "{ending:?}: undo below the save");
            workspace.execute("edit.redo", &crate::CommandArgs::default(), 1).unwrap();
            assert_eq!(marks(&workspace), [], "{ending:?}");

            type_at_line(&mut workspace, 3, " ");
            assert_eq!(marks(&workspace), [(2, 3)], "{ending:?}");
            workspace.file_command("file.reload").unwrap();
            choose(&mut workspace, "1");
            drive(&mut workspace, &rx, |w| !w.document_busy(id));
            assert_eq!(marks(&workspace), [], "{ending:?}: reloaded");
            type_at_line(&mut workspace, 5, " ");
            assert_eq!(marks(&workspace), [(4, 5)], "{ending:?}: the reloaded text is the new reference");
            workspace.execute("edit.undo", &crate::CommandArgs::default(), 1).unwrap();
            assert_eq!(marks(&workspace), [], "{ending:?}");

            // The formatter puts the two indented lines back.
            workspace.format_command(false, Some("json".into())).unwrap();
            drive(&mut workspace, &rx, |w| !w.document_busy(id));
            assert_eq!(marks(&workspace), [(1, 2), (3, 4)], "{ending:?}: {}", workspace.notice());
            workspace.execute("edit.undo", &crate::CommandArgs::default(), 1).unwrap();
            assert_eq!(marks(&workspace), [], "{ending:?}: undo of the formatting");
            assert!(!workspace.editor().unwrap().document().is_dirty());

            workspace.request_window_close(false).unwrap();
            drive(&mut workspace, &rx, Workspace::wants_exit);
            drop(workspace);
            while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
            let (tx, rx) = mpsc::channel();
            let mut restarted = Workspace::new(View::new(None)).unwrap();
            restarted.set_session_restore(true);
            restarted
                .start_document_worker_at(Some(root.join("state")), move |result| {
                    let _ = tx.send(result);
                })
                .unwrap();
            drive(&mut restarted, &rx, Workspace::recovery_ready);
            restarted.activate(id);
            drive(&mut restarted, &rx, |w| w.editor().is_some() && !w.document_busy(id));
            assert_eq!(restarted.editor().unwrap().document().path(), Some(path.as_path()), "{ending:?}");
            assert_eq!(marks(&restarted), [], "{ending:?}: restored");
            type_at_line(&mut restarted, 2, "x");
            assert_eq!(marks(&restarted), [(1, 2)], "{ending:?}: marks go on after a restart");
            drop(restarted);
            while !matches!(rx.recv_timeout(Duration::from_secs(15)).unwrap(), DocumentResult::Stopped(Ok(()))) {}
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn file_commands_picker_lists_supported_endings_and_encodings_without_iso2022jp() {
        for label in ENCODINGS {
            Encoding::for_label(label).unwrap();
        }
        assert!(ENCODINGS.iter().any(|label| label.eq_ignore_ascii_case("ISO-2022-JP")));
        let endings = FilePromptKind::LineEnding.choices();
        assert!(endings[0].starts_with("LF ") && endings[1].starts_with("CRLF ") && endings[2].starts_with("CR "));
    }
}
