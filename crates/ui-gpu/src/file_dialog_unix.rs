//! rfd uses NSSavePanel/NSOpenPanel on macOS and the desktop portal on Linux.
//! Construct futures on the GUI thread, await off-thread, and feed the same
//! identity-checked Gate used by Windows. No native dialog is used by tests.
use super::{Event, Outcome, Port, Request};
use kwil_view_model::FilePromptKind;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

type Reply = Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>>;
type Job = (Request, Reply);

pub(crate) struct Worker {
    dialog: rfd::AsyncFileDialog,
    sender: Option<mpsc::Sender<Job>>,
    cancelled: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
}

impl Worker {
    pub fn set_parent(&mut self, parent: &winit::window::Window) {
        self.dialog = rfd::AsyncFileDialog::new().set_parent(parent);
    }
    pub fn spawn(complete: impl Fn(Event) + Send + 'static) -> io::Result<Self> {
        let (sender, receiver) = mpsc::channel::<Job>();
        let cancelled = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let occupied = busy.clone();
        thread::Builder::new().name("kwil-file-dialog".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                complete(Event::Ready);
                while let Ok((request, reply)) = receiver.recv() {
                    // Note: rfd 0.18 returns only Option<FileHandle> from
                    // AsyncFileDialog::{pick_file, save_file}, so portal or
                    // backend errors cannot be distinguished from user cancel.
                    let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        pollster::block_on(reply).map(|file| file.path().to_path_buf())
                    })) {
                        Ok(Some(path)) if !cancel.load(Ordering::Acquire) => Outcome::Accepted(path),
                        Ok(_) => Outcome::Cancelled,
                        Err(_) => Outcome::Failed("file dialog worker panicked".into()),
                    };
                    occupied.store(false, Ordering::Release);
                    complete(Event::Completed { ticket: *request.ticket, outcome });
                }
            }))
            .map_err(|_| "file dialog worker panicked".to_string());
            occupied.store(false, Ordering::Release);
            complete(Event::Stopped(result));
        })?;
        Ok(Self { dialog: rfd::AsyncFileDialog::new(), sender: Some(sender), cancelled, busy })
    }
}

impl Port for Worker {
    fn submit(&mut self, request: Request) -> Result<(), (Request, String)> {
        let Some(sender) = &self.sender else { return Err((request, "file dialog stopped".into())) };
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err((request, "file dialog already active".into()));
        }
        self.cancelled.store(false, Ordering::Release);
        let mut dialog = self.dialog.clone().set_directory(&request.directory);
        // Never prefill a suggested name on Open prompts, and skip non-UTF-8
        // names because rfd::AsyncFileDialog::set_file_name accepts only String
        // (lossy replacement would corrupt the suggested filename).
        if !matches!(request.ticket.kind(), FilePromptKind::Open | FilePromptKind::Folder)
            && let Some(name) = request.suggested_name.as_deref().and_then(|s| s.to_str())
        {
            dialog = dialog.set_file_name(name);
        }
        // rfd constructs the AppKit sheet here, on winit's main thread. Its
        // future is awaited on the worker so the GUI keeps pumping events.
        let future: Reply = match request.ticket.kind() {
            FilePromptKind::SaveAs | FilePromptKind::SaveUncompressedAs => Box::pin(dialog.save_file()),
            FilePromptKind::Open => Box::pin(dialog.pick_file()),
            FilePromptKind::Folder => Box::pin(dialog.pick_folder()),
            _ => unreachable!("native ticket is Open, Folder or SaveAs"),
        };
        if let Err(error) = sender.send((request, future)) {
            self.busy.store(false, Ordering::Release);
            return Err((error.0.0, "file dialog worker stopped".into()));
        }
        Ok(())
    }
    fn cancel(&mut self) {
        // rfd does not expose programmatic dismissal. Retain the native owner
        // until the user dismisses the panel, and reject its late result.
        self.cancelled.store(true, Ordering::Release);
    }
    fn shutdown(&mut self) {
        self.cancel();
        self.sender = None;
        // Stopped follows the active panel's terminal receipt, never precedes it.
    }
}
