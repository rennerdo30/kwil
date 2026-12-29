//! Shared application used by the GUI and console entry points.

mod file_argument;
pub mod frontend;
mod instance;
mod startup;
mod window_sessions;
#[cfg(windows)]
mod windows;
use frontend::{Flags, Frontend, ProcessEnv, after_gui_failure, choose_frontend, current_platform};

use file_argument::FileArgument;
use kwil_core_text::TextFile;
use kwil_view_model::{Notify, View, Workspace, visual_rows::AllocationBudget};
use std::io::IsTerminal;
use std::ops::ControlFlow;
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
Kwil - a blazing fast plain text editor

Usage: kwil [options] [file[:line[:column]] ...]

Options:
  --gui        Force the window UI
  --tui        Force the terminal UI
  --new-window Open a separate window with its own saved session
  --wait       Return only when every given file is closed, for programs that start an
               editor (Git: git config --global core.editor \"kwil --wait\")
  --renderer auto|cpu|gpu  Select the GUI rendering backend (overrides settings)
  --update     Check for an update now and install it
  --register-command-line  Add Kwil to your user PATH and Win+R (Windows; no administrator needed)
  --unregister-file-types  Remove Kwil from \"Open with\", your PATH and Win+R (Windows; the uninstaller runs this)
  --version    Print the version
  -h, --help   Print this help
  --           Treat following arguments as literal file names

Keys: arrows, PageUp/PageDown, Ctrl+Home/End to move; Ctrl+Q to quit (Esc in the terminal UI).
Auto-update: checked once a day after start-up; set KWIL_NO_UPDATE=1 or put a
kwil.no-update file next to the executable to turn it off.";

#[derive(Default)]
struct Args {
    gui: bool,
    tui: bool,
    hidden: bool,
    new_window: bool,
    wait: bool,
    restore_window: Option<String>,
    update: bool,
    unregister_file_types: bool,
    register_command_line: bool,
    renderer: Option<kwil_ui_gpu::RenderBackend>,
    files: Vec<FileArgument>,
}

fn join_primary_instance(
    hidden: bool,
    independent_window: bool,
    namespace: Option<&std::ffi::OsStr>,
) -> Result<bool, &'static str> {
    if independent_window {
        return Ok(false);
    }
    if !hidden {
        return Ok(true);
    }
    match namespace {
        None => Ok(false),
        Some(namespace) if namespace.to_str().is_some_and(|value| value.starts_with("kwil-test-")) => Ok(true),
        Some(_) => Err("hidden IPC requires a kwil-test- namespace"),
    }
}

fn recoverable_gui_start_failure(reason: &kwil_ui_gpu::GuiStartReason) -> bool {
    matches!(
        reason,
        kwil_ui_gpu::GuiStartReason::Admission(_)
            | kwil_ui_gpu::GuiStartReason::Markdown(_)
            | kwil_ui_gpu::GuiStartReason::EventLoop(_)
    )
}

fn parse_args() -> Result<Args, String> {
    parse_args_values(std::env::args_os().skip(1))
}

fn parse_args_values(mut arguments: impl Iterator<Item = std::ffi::OsString>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut literal = false;
    while let Some(arg) = arguments.next() {
        if literal {
            a.files.push(FileArgument::parse(arg, true)?);
            if a.files.len() > kwil_core_workspace::instance::MAX_OPEN_FILES {
                return Err("too many files (maximum 128)".into());
            }
            continue;
        }
        match arg.to_str() {
            Some("--") => literal = true,
            Some("--gui") => a.gui = true,
            Some("--tui") => a.tui = true,
            Some("--renderer") => {
                if a.renderer.is_some() {
                    return Err("--renderer was specified more than once".into());
                }
                let value = arguments.next().ok_or("--renderer requires auto, cpu or gpu")?;
                a.renderer = Some(
                    value
                        .to_str()
                        .and_then(kwil_ui_gpu::RenderBackend::parse)
                        .ok_or("--renderer requires auto, cpu or gpu")?,
                );
            }
            Some(value) if value.starts_with("--renderer=") => {
                if a.renderer.is_some() {
                    return Err("--renderer was specified more than once".into());
                }
                a.renderer = Some(
                    kwil_ui_gpu::RenderBackend::parse(&value[11..]).ok_or("--renderer requires auto, cpu or gpu")?,
                );
            }
            // Agent and test runs: window composed but never shown (Windows).
            Some("--hidden") => a.hidden = true,
            Some("--new-window") => a.new_window = true,
            Some("--wait") => a.wait = true,
            Some("--restore-window") => {
                let id =
                    arguments.next().and_then(|id| id.into_string().ok()).ok_or("missing saved window identity")?;
                if a.restore_window.is_some() || !kwil_core_workspace::window_session::valid_window_id(&id) {
                    return Err("invalid saved window identity".into());
                }
                a.restore_window = Some(id);
            }
            Some("--update") => a.update = true,
            Some("--unregister-file-types") => a.unregister_file_types = true,
            Some("--register-command-line") => a.register_command_line = true,
            Some("--version" | "-V") => {
                println!("kwil {VERSION}");
                std::process::exit(0);
            }
            Some("--help" | "-h") => {
                println!("{HELP}");
                std::process::exit(0);
            }
            Some(s) if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => {
                a.files.push(FileArgument::parse(arg, false)?);
                if a.files.len() > kwil_core_workspace::instance::MAX_OPEN_FILES {
                    return Err("too many files (maximum 128)".into());
                }
            }
        }
    }
    if a.gui && a.tui {
        return Err("--gui and --tui exclude each other".into());
    }
    if a.new_window && a.restore_window.is_some() {
        return Err("--new-window and --restore-window exclude each other".into());
    }
    if a.wait && a.files.is_empty() {
        return Err("--wait needs at least one file to wait for".into());
    }
    // A separate window is its own session, not the editor a launcher can wait
    // on; kwil.com would return as soon as that window appears.
    if a.wait && (a.new_window || a.restore_window.is_some()) {
        return Err("--wait cannot be combined with --new-window or --restore-window".into());
    }
    if a.tui && a.renderer.is_some() {
        return Err("--renderer selects the GUI backend, not the terminal UI".into());
    }
    if !a.files.is_empty() {
        let directory =
            std::env::current_dir().map_err(|error| format!("cannot resolve working directory: {error}"))?;
        a.files = a.files.into_iter().map(|file| file.resolve(&directory)).collect::<Result<_, _>>()?;
    }
    Ok(a)
}

pub fn run() -> ExitCode {
    speed_mark("process entry");
    #[cfg(windows)]
    windows::attach_parent_console();
    run_app(false)
}

pub fn run_console() -> ExitCode {
    speed_mark("console process entry");
    run_app(true)
}

fn run_app(console_launcher: bool) -> ExitCode {
    speed_mark("app entry");
    let presentation = |platform| {
        #[cfg(windows)]
        let streams = windows::standard_streams();
        #[cfg(not(windows))]
        let streams = if std::io::stderr().is_terminal() {
            startup::StandardStreams::Terminal
        } else {
            startup::StandardStreams::Redirected
        };
        startup::error_presentation(std::env::args_os().skip(1), console_launcher, streams, &ProcessEnv, platform)
    };
    let dialog = |message: &str| {
        #[cfg(windows)]
        windows::show_error(message);
        #[cfg(not(windows))]
        let _ = message;
    };
    if let Err(code) = startup::recover(
        || presentation(current_platform()),
        kwil_update::recover_on_startup,
        |message| eprintln!("{message}"),
        dialog,
    ) {
        return code;
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("kwil: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    speed_mark("recovery and arguments ready");
    if args.update {
        return match kwil_update::disabled_reason(VERSION) {
            Some(why) => {
                eprintln!("kwil: updates are off ({why})");
                ExitCode::FAILURE
            }
            None => match kwil_update::check_and_install(VERSION) {
                Ok(kwil_update::Outcome::UpToDate) => {
                    println!("kwil {VERSION} is up to date");
                    ExitCode::SUCCESS
                }
                Ok(kwil_update::Outcome::Installed(v)) => {
                    println!("Updated to {v}; restart Kwil to use it");
                    ExitCode::SUCCESS
                }
                Ok(kwil_update::Outcome::Staged(v)) => {
                    println!("Update {v} staged; it will finish installing after Kwil exits");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("kwil: update failed: {e}");
                    ExitCode::FAILURE
                }
            },
        };
    }
    if args.register_command_line {
        return match kwil_ui_gpu::command_line_registration(true) {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("kwil: cannot add Kwil to your PATH: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.unregister_file_types {
        use kwil_view_model::file_type_registration::RemoveAllOutcome;
        // File types first: the uninstaller gives this command 10 s and the
        // PATH broadcast is the part that may wait. A refusal in one part never
        // hides the other.
        let file_types = match kwil_ui_gpu::remove_file_types(std::time::Duration::from_secs(60)) {
            Ok(RemoveAllOutcome::NothingRegistered) => {
                println!("No Kwil file types are registered");
                ExitCode::SUCCESS
            }
            Ok(RemoveAllOutcome::Removed) => {
                println!("Removed Kwil from \"Open with\" and restored the previous handlers");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("kwil: cannot remove the file types: {e}");
                ExitCode::FAILURE
            }
        };
        let mut command_line_failed = false;
        if kwil_ui_gpu::COMMAND_LINE_SUPPORTED {
            match kwil_ui_gpu::command_line_registration(false) {
                Ok(message) => println!("{message}"),
                Err(e) => {
                    eprintln!("kwil: cannot remove Kwil from your PATH: {e}");
                    command_line_failed = true;
                }
            }
        }
        return if command_line_failed { ExitCode::FAILURE } else { file_types };
    }

    // The view and how many leading arguments it already covers.
    let make_view = || match args.files.first() {
        Some(file) => match initial_argument_view(file) {
            // `kwil <folder>` travels with the later arguments; the document
            // worker opens it. Asked only after a failure, so that a file
            // costs no extra disk access before the first frame.
            Err(_) if file.path.is_dir() => Ok((View::new(None), 0)),
            view => view.map(|view| (view, 1)),
        },
        None => Ok((View::new(None), 0)),
    };
    let requests = kwil_core_workspace::instance::OpenFiles {
        files: args
            .files
            .iter()
            .map(|file| kwil_core_workspace::instance::OpenFile {
                path: file.path.clone(),
                line: file.line,
                column: file.column,
            })
            .collect(),
        wait: args.wait.then(instance::wait_token),
    };
    if let Err(error) = requests.encode() {
        eprintln!("kwil: {error}");
        return ExitCode::from(2);
    }
    let hidden = args.hidden;
    let on_first_frame = move |_gui: bool| -> Box<dyn FnOnce(Notify)> {
        Box::new(move |notify: Notify| {
            kwil_ui_gpu::repair_file_type_registrations_after_first_frame(hidden);
            #[cfg(windows)]
            if _gui {
                windows::first_frame();
            }
            #[cfg(all(windows, debug_assertions))]
            if !_gui && std::env::var_os("KWIL_TRACE_LAUNCH").is_some() {
                eprintln!("kwil: TUI ready");
            }
            kwil_update::spawn_background(VERSION, notify);
        })
    };
    // Hidden IPC checks require an explicit test namespace; default hidden runs
    // never join or claim the owner's live instance. Explicit --tui requests
    // must not be swallowed by forwarding to a running GUI.
    // (--renderer keeps single-instance semantics so benchmarks and users
    // launching Kwil with --renderer still own the IPC endpoint.)
    let join_primary = match join_primary_instance(
        args.hidden,
        args.new_window || args.restore_window.is_some() || args.tui,
        std::env::var_os("KWIL_INSTANCE_NAMESPACE").as_deref(),
    ) {
        Ok(join) => join,
        Err(error) => {
            eprintln!("kwil: {error}");
            return ExitCode::FAILURE;
        }
    };
    let endpoint = if !join_primary {
        None
    } else {
        match instance::endpoint() {
            Ok(endpoint) => Some(endpoint),
            Err(error) => {
                eprintln!("kwil: instance setup failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    if let Some(endpoint) = &endpoint
        && args.wait
    {
        // Hand the files to the running editor and stay until they are closed.
        speed_mark("IPC wait");
        let result = instance::forward_and_wait(endpoint, &requests);
        if let Some(code) = wait_exit(&result) {
            return code;
        }
    } else if let Some(endpoint) = &endpoint {
        speed_mark("IPC connect");
        match instance::try_forward(endpoint, &requests) {
            Ok(true) => {
                speed_mark("IPC acknowledged");
                #[cfg(windows)]
                if !console_launcher && windows::gui_child() {
                    // The existing UI accepted the request. Complete the console
                    // launch handshake without constructing a second window.
                    windows::first_frame();
                }
                return ExitCode::SUCCESS;
            }
            Ok(false) => {}
            Err(error) => {
                eprintln!("kwil: cannot contact the running instance: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    // An accepted handoff needs no desktop, terminal or renderer. Select a
    // frontend only when this process must actually start one.
    speed_mark("frontend selection");
    let platform = current_platform();
    let presentation = presentation(platform);
    let in_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let frontend = choose_frontend(&ProcessEnv, Flags { gui: args.gui, tui: args.tui }, platform);
    if let Frontend::Error(e) = frontend {
        eprintln!("kwil: {e}");
        return ExitCode::from(2);
    }
    #[allow(unused_mut)]
    let mut use_gui = frontend == Frontend::Gui;
    if args.wait
        && use_gui
        && let Some(endpoint) = &endpoint
    {
        // No editor runs yet. A window that held its launcher until the whole
        // window closed would keep Git waiting after the file's tab is closed.
        // Servers and CI that must never start a window set this variable.
        if std::env::var_os("KWIL_NO_DETACHED_EDITOR").is_some() {
            eprintln!("kwil: no running instance to wait on, and KWIL_NO_DETACHED_EDITOR forbids starting one");
            return ExitCode::FAILURE;
        }
        let mut child = match spawn_primary(&args, console_launcher) {
            Ok(child) => child,
            Err(error) => {
                eprintln!("kwil: cannot start the editor: {error}");
                return ExitCode::FAILURE;
            }
        };
        instance::allow_foreground(child.id());
        let result = instance::wait_on_started_primary(endpoint, &requests, || {
            child.try_wait().ok().flatten().map(|status| format!("Kwil exited with {status} before it started"))
        });
        return wait_exit(&result).unwrap_or(ExitCode::FAILURE);
    }
    #[cfg(windows)]
    if console_launcher && use_gui {
        match windows::launch_gui() {
            Ok(code) => return code,
            Err(e) if after_gui_failure(in_terminal) == Frontend::Tui => {
                eprintln!("kwil: {e}; using the terminal UI");
                use_gui = false;
            }
            Err(e) => {
                let message = format!("{e}; no interactive terminal is attached");
                presentation.report(&format!("kwil: {message}"), |message| eprintln!("{message}"), dialog);
                return ExitCode::FAILURE;
            }
        }
    }
    let instance_owner = match endpoint {
        Some(endpoint) => match instance::claim(endpoint, &requests) {
            Ok(instance::Start::Primary(owner)) => Some(owner),
            Ok(instance::Start::Forwarded) => {
                #[cfg(windows)]
                if use_gui {
                    windows::first_frame();
                }
                return ExitCode::SUCCESS;
            }
            Err(error) => {
                eprintln!("kwil: cannot own an editor instance: {error}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    speed_mark("instance claimed");
    if !use_gui && !in_terminal {
        eprintln!("kwil: the terminal UI needs an interactive terminal");
        return ExitCode::FAILURE;
    }
    let (view, covered) = match make_view() {
        Ok(view) => view,
        Err(error) => {
            eprintln!("kwil: {error}");
            return ExitCode::FAILURE;
        }
    };
    let remaining = remaining_initial_files(&requests, covered);
    let external_ready = || {
        if let Some(owner) = &instance_owner {
            owner.ready(remaining.clone())
        } else {
            initial_delivery(remaining.clone())
        }
    };
    let mut workspace = match Workspace::try_new(view) {
        ControlFlow::Continue(mut workspace) => {
            if let Some(owner) = &instance_owner {
                workspace.set_wait_sink(owner.waits());
            }
            workspace
        }
        ControlFlow::Break(refusal) => {
            // Fatal process exit retains the original input or partial
            // workspace. This is not successful source retirement.
            let retained = std::mem::ManuallyDrop::new(refusal);
            presentation.report(&format!("kwil: {}", retained.error), |message| eprintln!("{message}"), dialog);
            return ExitCode::FAILURE;
        }
    };
    speed_mark("initial workspace ready");
    if use_gui || args.new_window || args.restore_window.is_some() {
        use kwil_core_workspace::window_session::WindowSession;
        let window = if let Some(id) = args.restore_window {
            WindowSession::Restore(id)
        } else if args.new_window {
            WindowSession::New
        } else {
            WindowSession::Primary
        };
        workspace.use_window_session(window, move |base, ids| {
            window_sessions::restore(base, ids, args.hidden, args.renderer)
        });
    }
    let budget = AllocationBudget::default();
    let (workspace, budget) = if use_gui {
        let opts = kwil_ui_gpu::GuiOptions { hidden: args.hidden, renderer: args.renderer };
        match kwil_ui_gpu::run_workspace_with_external_open(
            workspace,
            budget,
            opts,
            on_first_frame(true),
            Box::new(|_| {}),
            external_ready(),
        ) {
            ControlFlow::Continue(Ok(())) => return ExitCode::SUCCESS,
            ControlFlow::Break(refusal) if recoverable_gui_start_failure(&refusal.reason) => {
                #[cfg(windows)]
                if windows::gui_child() {
                    windows::report_gui_failure(&format!("{:?}", refusal.reason));
                    return ExitCode::from(windows::GUI_STARTUP_FAILED_EXIT);
                }
                if after_gui_failure(in_terminal) == Frontend::Tui {
                    eprintln!("kwil: {:?}; using the terminal UI", refusal.reason);
                    (refusal.workspace, refusal.budget)
                } else {
                    let retained = std::mem::ManuallyDrop::new(refusal);
                    presentation.report(
                        &format!("kwil: GUI startup retained: {:?}", retained.reason),
                        |message| eprintln!("{message}"),
                        dialog,
                    );
                    return ExitCode::FAILURE;
                }
            }
            ControlFlow::Break(refusal) => {
                let retained = std::mem::ManuallyDrop::new(refusal);
                presentation.report(
                    &format!("kwil: GUI startup retained: {:?}", retained.reason),
                    |message| eprintln!("{message}"),
                    dialog,
                );
                return ExitCode::FAILURE;
            }
            ControlFlow::Continue(Err(kwil_ui_gpu::GuiError::Shutdown(failure))) => {
                #[cfg(windows)]
                if windows::gui_child() {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    match failure.recover_unstarted(deadline) {
                        ControlFlow::Continue(original) => {
                            drop(original);
                            windows::report_gui_failure(&"GUI failed to start; falling back to terminal UI");
                            return ExitCode::from(windows::GUI_STARTUP_FAILED_EXIT);
                        }
                        ControlFlow::Break(failure) => {
                            let retained = std::mem::ManuallyDrop::new(failure);
                            presentation.report(
                                &format!("kwil: {}", **retained),
                                |message| eprintln!("{message}"),
                                dialog,
                            );
                            return ExitCode::FAILURE;
                        }
                    }
                }
                if after_gui_failure(in_terminal) == Frontend::Tui {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    match failure.recover_unstarted(deadline) {
                        ControlFlow::Continue(original) => original,
                        ControlFlow::Break(failure) => {
                            let retained = std::mem::ManuallyDrop::new(failure);
                            presentation.report(
                                &format!("kwil: {}", **retained),
                                |message| eprintln!("{message}"),
                                dialog,
                            );
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    let retained = std::mem::ManuallyDrop::new(failure);
                    presentation.report(&format!("kwil: {}", **retained), |message| eprintln!("{message}"), dialog);
                    return ExitCode::FAILURE;
                }
            }
            ControlFlow::Continue(Err(error)) => {
                // Unexpected legacy startup refusals may also retain sources.
                // Never reopen a file or fall back after losing its owner.
                let retained = std::mem::ManuallyDrop::new(error);
                presentation.report(&format!("kwil: {}", *retained), |message| eprintln!("{message}"), dialog);
                return ExitCode::FAILURE;
            }
        }
    } else {
        (workspace, budget)
    };
    if let Err(error) = validate_hidden_tui_root(
        args.hidden,
        std::env::var_os("KWIL_WORKSPACE_ROOT").as_deref().map(std::path::Path::new),
    ) {
        let _retained = std::mem::ManuallyDrop::new((workspace, budget));
        eprintln!("kwil: {error}");
        return ExitCode::FAILURE;
    }
    if !in_terminal {
        let _retained = std::mem::ManuallyDrop::new((workspace, budget));
        eprintln!("kwil: the terminal UI needs an interactive terminal");
        return ExitCode::FAILURE;
    }
    match kwil_ui_tui::run_workspace_with_external_open(workspace, budget, on_first_frame(false), external_ready()) {
        ControlFlow::Continue(Ok(())) => ExitCode::SUCCESS,
        ControlFlow::Continue(Err(e)) => {
            eprintln!("kwil: {e}");
            ExitCode::FAILURE
        }
        ControlFlow::Break(refusal) => {
            let retained = std::mem::ManuallyDrop::new(refusal);
            eprintln!("kwil: {}", retained.error);
            ExitCode::FAILURE
        }
    }
}

/// Reports the end of a `--wait` hand-off; None when no editor was running.
fn wait_exit(result: &instance::WaitResult) -> Option<ExitCode> {
    let (code, message) = result.exit()?;
    if let Some(message) = message {
        eprintln!("kwil: {message}");
    }
    Some(ExitCode::from(code))
}

/// Starts the editor detached from this launcher and its console, so closing the
/// terminal or ending the waiting launcher never ends the editor.
fn spawn_primary(args: &Args, console_launcher: bool) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    let mut exe = std::env::current_exe()?;
    // The console launcher is kwil.com; the window lives in its sibling kwil.exe.
    if cfg!(windows) && console_launcher {
        exe.set_file_name("kwil.exe");
    }
    let mut command = Command::new(exe);
    command.arg("--gui");
    if args.hidden {
        command.arg("--hidden");
    }
    if let Some(renderer) = args.renderer {
        command.args(["--renderer", renderer.as_str()]);
    }
    command.env_remove("KWIL_CONSOLE_LAUNCH").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()
}

fn speed_mark(_label: &str) {
    #[cfg(feature = "startup-bench")]
    kwil_ui_gpu::trace_startup(_label);
}

fn initial_view(path: &std::path::Path) -> Result<View, String> {
    let file = TextFile::open(path).map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    // The checked document worker owns binary classification and decoding.
    // Startup must neither reject binary encodings nor expose physical bytes.
    Ok(View::from_preview(path.to_path_buf(), file, Vec::new()))
}

fn initial_argument_view(file: &FileArgument) -> Result<View, String> {
    let mut view = initial_view(&file.path)?;
    if let Some(line) = file.line {
        view.execute(
            "navigation.goToLine",
            &kwil_view_model::CommandArgs { line: Some(line), column: file.column, ..Default::default() },
            1,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(view)
}

fn remaining_initial_files(
    requests: &kwil_core_workspace::instance::OpenFiles,
    covered: usize,
) -> kwil_core_workspace::instance::OpenFiles {
    // The first request already owns initial_argument_view, including its
    // deferred position, unless it names a folder. Only the other arguments
    // belong to the delivery callback. Forwarding to an existing instance
    // continues to use the complete batch.
    let files = requests.files.iter().skip(covered).cloned().collect();
    kwil_core_workspace::instance::OpenFiles { files, wait: None }
}

fn initial_delivery(requests: kwil_core_workspace::instance::OpenFiles) -> Box<dyn FnOnce(kwil_ui_gpu::ExternalOpen)> {
    Box::new(move |open| {
        if !requests.files.is_empty()
            && let Err(error) = open(requests)
        {
            eprintln!("kwil: initial file delivery failed: {error}");
        }
    })
}

fn validate_hidden_tui_root(hidden: bool, root: Option<&std::path::Path>) -> Result<(), &'static str> {
    if hidden && root.is_none_or(|root| !root.is_absolute()) {
        Err("hidden terminal runs require an absolute KWIL_WORKSPACE_ROOT; live recovery storage was not accessed")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::*;
    fn await_initial(
        workspace: &mut kwil_view_model::Workspace,
        transport: &mut kwil_view_model::workspace_document::WorkspaceDocumentTransport,
        receiver: &std::sync::mpsc::Receiver<()>,
        done: impl Fn(&kwil_view_model::Workspace) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // A published offer is not reusable request capacity until its
        // completed carrier has retired on the original producer. Observe
        // that capacity through the same owner-free worker events.
        while !done(workspace) || transport.status().occupied {
            let remaining =
                deadline.checked_duration_since(std::time::Instant::now()).expect("bounded initial delivery");
            receiver.recv_timeout(remaining).expect("initial delivery worker wake");
            transport.receive(workspace, true).expect("sealed initial delivery");
        }
    }

    #[test]
    fn hidden_ipc_requires_an_explicit_isolated_namespace_and_new_window_bypasses_it() {
        assert!(!join_primary_instance(true, false, None).unwrap());
        assert!(join_primary_instance(true, false, Some(std::ffi::OsStr::new("kwil"))).is_err());
        assert!(join_primary_instance(true, false, Some(std::ffi::OsStr::new("kwil-test-123"))).unwrap());
        assert!(!join_primary_instance(true, true, Some(std::ffi::OsStr::new("kwil-test-123"))).unwrap());
        assert!(join_primary_instance(false, false, None).unwrap());
    }

    #[test]
    fn tui_flag_bypasses_primary_forwarding_while_renderer_keeps_ipc() {
        let tui = parse_args_values(["--tui", "note.txt"].into_iter().map(Into::into)).unwrap();
        assert!(
            !join_primary_instance(false, tui.new_window || tui.restore_window.is_some() || tui.tui, None).unwrap()
        );
        for args in [vec!["--renderer", "cpu", "note.txt"], vec!["--renderer=gpu", "note.txt"]] {
            let parsed = parse_args_values(args.into_iter().map(Into::into)).unwrap();
            let independent = parsed.new_window || parsed.restore_window.is_some() || parsed.tui;
            assert!(!independent);
            assert!(join_primary_instance(false, independent, None).unwrap());
        }
        assert!(recoverable_gui_start_failure(&kwil_ui_gpu::GuiStartReason::Admission(
            kwil_view_model::visual_rows::WrapError::Admission("test")
        )));
        assert!(!recoverable_gui_start_failure(&kwil_ui_gpu::GuiStartReason::UnstartedRequired));
    }

    #[test]
    fn restored_windows_validate_identity_and_bypass_primary_forwarding() {
        let args = parse_args_values(["--restore-window", "window-123-4-5"].into_iter().map(Into::into)).unwrap();
        assert_eq!(args.restore_window.as_deref(), Some("window-123-4-5"));
        assert!(!join_primary_instance(false, args.new_window || args.restore_window.is_some(), None).unwrap());
        for arguments in [
            vec!["--restore-window", "../session"],
            vec!["--restore-window"],
            vec!["--new-window", "--restore-window", "window-123"],
        ] {
            assert!(parse_args_values(arguments.into_iter().map(Into::into)).is_err());
        }
    }

    #[test]
    fn command_line_registration_is_an_explicit_flag_and_documented_in_help() {
        let args = parse_args_values(["--register-command-line"].into_iter().map(Into::into)).unwrap();
        assert!(args.register_command_line && !args.unregister_file_types && args.files.is_empty());
        assert!(!parse_args_values(std::iter::empty()).unwrap().register_command_line, "never on by default");
        let literal = parse_args_values(["--".into(), "--register-command-line".into()].into_iter()).unwrap();
        assert!(!literal.register_command_line && literal.files.len() == 1, "a file name is not a flag");
        for text in ["--register-command-line", "your user PATH", "Win+R", "--unregister-file-types"] {
            assert!(HELP.contains(text), "HELP must mention {text}");
        }
    }

    #[test]
    fn kw90_wait_needs_a_file_stays_literal_after_dashes_and_is_documented_for_git() {
        let error = parse_args_values(["--wait"].into_iter().map(Into::into)).err().unwrap();
        assert!(error.contains("--wait needs at least one file"), "{error}");
        let args = parse_args_values(["--wait", "COMMIT_EDITMSG"].into_iter().map(Into::into)).unwrap();
        assert!(args.wait && args.files.len() == 1);
        assert!(!parse_args_values(["file.txt"].into_iter().map(Into::into)).unwrap().wait, "never on by default");
        let error = parse_args_values(["--wait", "--new-window", "a.txt"].into_iter().map(Into::into)).err().unwrap();
        assert!(error.contains("--new-window"), "{error}");
        let literal = parse_args_values(["--", "--wait"].into_iter().map(Into::into)).unwrap();
        assert!(!literal.wait && literal.files.len() == 1, "a file name is not a flag");
        for text in ["--wait", "core.editor", "kwil --wait"] {
            assert!(HELP.contains(text), "HELP must mention {text}");
        }
    }

    #[test]
    fn new_window_flag_is_distinct_from_a_literal_file_name() {
        let args = parse_args_values(["--new-window".into(), "file.txt".into()].into_iter()).unwrap();
        assert!(args.new_window);
        assert_eq!(args.files.len(), 1);
        let literal = parse_args_values(["--".into(), "--new-window".into()].into_iter()).unwrap();
        assert_eq!(literal.files.len(), 1);
    }

    #[test]
    fn initial_delivery_does_not_reoffer_cancelled_binary_and_preserves_cli_locations() {
        use kwil_core_workspace::instance::{OpenFile, OpenFiles};
        use kwil_view_model::{
            Workspace,
            document_worker::binary_offer::Choice,
            workspace_document::{DocumentSearchBinding, DocumentShutdownReason, DocumentShutdownStatus},
        };
        for binary in [true, false] {
            let root = std::env::temp_dir().join(format!(
                "kwil-initial-delivery-{}-{}-{binary}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            let first = root.join("first.bin");
            let later = root.join("later.txt");
            std::fs::write(&first, if binary { b"header\0binary\x01\n".as_slice() } else { b"first\nsecond\n" })
                .unwrap();
            std::fs::write(&later, b"one\nsecond\nthird\n").unwrap();
            let requests = OpenFiles {
                files: vec![
                    OpenFile { path: first.clone(), line: Some(2), column: Some(3) },
                    OpenFile { path: later.clone(), line: Some(2), column: Some(3) },
                ],
                wait: None,
            };
            let view =
                initial_argument_view(&FileArgument { path: first.clone(), line: Some(2), column: Some(3) }).unwrap();
            let mut workspace = Workspace::new(view).unwrap();
            workspace.set_rows(3);
            let original = workspace.active_id();
            let (sender, receiver) = std::sync::mpsc::channel();
            let budget = AllocationBudget::default();
            let mut transport = workspace
                .start_bounded_document_worker_at(Some(root.join("state")), &budget, move || {
                    sender.send(()).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "fixture closed"))
                })
                .unwrap();
            await_initial(&mut workspace, &mut transport, &receiver, |w| {
                if binary { w.binary_offer().is_some() } else { w.editor().is_some() }
            });
            if !binary {
                assert_eq!(workspace.editor().unwrap().primary_cursor().head, 8, "first CLI position is applied once");
            }
            let remaining = remaining_initial_files(&requests, 1);
            assert_eq!(remaining.files, requests.files[1..]);
            // A folder has no view of its own on any system, so it stays with
            // the arguments that the document worker opens.
            let folder = FileArgument { path: root.clone(), line: None, column: None };
            assert!(initial_argument_view(&folder).is_err() && root.is_dir());
            assert_eq!(remaining_initial_files(&requests, 0).files, requests.files);
            let (open, inbox) = kwil_view_model::document_worker::external_open_channel(|| Ok(()));
            initial_delivery(remaining)(open);
            if binary {
                let offer = workspace.binary_offer().unwrap();
                workspace.resolve_binary_offer(offer.ticket, Choice::Cancel, 3).unwrap();
                await_initial(&mut workspace, &mut transport, &receiver, |w| {
                    !w.binary_offer_pending(original) && w.editor().is_some()
                });
            }
            for request in inbox.drain() {
                workspace.open_files(request).unwrap();
            }
            await_initial(&mut workspace, &mut transport, &receiver, |w| {
                w.editor().is_some_and(|e| e.document().path() == Some(later.as_path()))
            });
            assert_eq!(workspace.editor().unwrap().primary_cursor().head, 6, "later CLI line/column is preserved");
            if binary {
                assert!(
                    workspace.session().tabs().iter().all(|tab| tab.path.as_ref() != Some(&first)),
                    "Cancel must not reoffer initial file"
                );
                // A genuine later open of that same native path remains valid.
                workspace
                    .open_files(OpenFiles {
                        files: vec![OpenFile { path: first, line: None, column: None }],
                        wait: None,
                    })
                    .unwrap();
                await_initial(&mut workspace, &mut transport, &receiver, |w| w.binary_offer().is_some());
                let offer = workspace.binary_offer().unwrap();
                assert_ne!(offer.ticket.document(), original);
                workspace.resolve_binary_offer(offer.ticket, Choice::Cancel, 3).unwrap();
                await_initial(&mut workspace, &mut transport, &receiver, |w| {
                    !w.binary_offer_pending(offer.ticket.document())
                });
            }
            await_initial(&mut workspace, &mut transport, &receiver, |w| !w.search_replacement_pending());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            std::thread::scope(|scope| {
                scope
                    .spawn(move || {
                        let ControlFlow::Continue(mut shutdown) = workspace.into_document_shutdown(transport) else {
                            panic!("original initial-delivery transport must bind shutdown")
                        };
                        shutdown.bind_search_sources(DocumentSearchBinding::NoSearchWorker).unwrap();
                        loop {
                            match shutdown.settle_until(deadline) {
                                Ok(DocumentShutdownStatus::Complete) => break,
                                Ok(DocumentShutdownStatus::SourcesReleased) => {}
                                Err(DocumentShutdownReason::Transport(
                                    kwil_view_model::document_worker::DocumentResultSettlementReason::ThreadExitPending,
                                )) => {
                                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                                    assert!(!remaining.is_zero(), "same initial-delivery exit deadline");
                                    std::thread::park_timeout(std::time::Duration::from_millis(1).min(remaining));
                                }
                                other => panic!("initial-delivery shutdown: {other:?}"),
                            }
                        }
                    })
                    .join()
                    .unwrap();
            });
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn cold_start_binary_waits_for_worker_choice_without_text_interpretation() {
        let path = std::env::temp_dir().join(format!(
            "kwil-startup-binary-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::write(&path, [0, 1, 0xfe, 0xff, 0x41]).unwrap();
        let mut view = initial_view(&path).expect("binary startup reaches the checked document worker");
        assert_eq!(view.file().unwrap().kind().unwrap(), kwil_core_text::FileKind::Binary);
        assert_eq!(
            view.file().unwrap().read_range(0..view.file().unwrap().len()).unwrap().as_ref(),
            [0, 1, 0xfe, 0xff, 0x41]
        );
        view.set_rows(2);
        assert!(view.editor().is_none());
        assert!(
            view.line(0).unwrap_or_default().is_empty(),
            "unclassified physical bytes cannot reach the paintable preview"
        );
        drop(view);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cold_start_utf32_keeps_text_detection_and_worker_owned_decoding() {
        let path = std::env::temp_dir().join(format!(
            "kwil-startup-utf32-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::write(&path, [0, 0, 0xfe, 0xff, 0, 0, 0, 0x41]).unwrap();
        let mut view = initial_view(&path).expect("UTF-32 startup retains the checked worker input");
        view.set_rows(2);
        assert_eq!(view.file().unwrap().kind().unwrap(), kwil_core_text::FileKind::Text);
        let detected = kwil_core_text::encoding::EncodedFile::new(view.file().unwrap().clone()).unwrap();
        assert_eq!(detected.detection().encoding, kwil_core_text::encoding::Encoding::UTF32_BE);
        assert_eq!(detected.detection().bom_len, 4);
        assert!(view.editor().is_none());
        assert!(view.line(0).unwrap_or_default().is_empty(), "startup cannot publish undecoded physical bytes");
        drop(detected);
        drop(view);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn renderer_cli_accepts_all_modes_and_rejects_ambiguous_or_missing_values() {
        use kwil_ui_gpu::RenderBackend;
        for (name, mode) in [("auto", RenderBackend::Auto), ("cpu", RenderBackend::Cpu), ("gpu", RenderBackend::Gpu)] {
            let parsed = parse_args_values(["--renderer", name].into_iter().map(std::ffi::OsString::from)).unwrap();
            assert_eq!(parsed.renderer, Some(mode));
            let parsed =
                parse_args_values([format!("--renderer={name}")].into_iter().map(std::ffi::OsString::from)).unwrap();
            assert_eq!(parsed.renderer, Some(mode));
        }
        for args in [
            vec!["--renderer"],
            vec!["--renderer", "other"],
            vec!["--renderer=GPU"],
            vec!["--renderer=cpu", "--renderer=gpu"],
            vec!["--tui", "--renderer=cpu"],
        ] {
            assert!(parse_args_values(args.into_iter().map(std::ffi::OsString::from)).is_err());
        }
        let literal = parse_args_values(["--", "--renderer"].into_iter().map(std::ffi::OsString::from)).unwrap();
        assert!(literal.renderer.is_none());
        assert_eq!(literal.files.len(), 1);
    }
    #[test]
    fn hidden_terminal_missing_empty_and_relative_roots_fail_closed() {
        for root in [None, Some(std::path::Path::new("")), Some(std::path::Path::new("relative"))] {
            assert!(validate_hidden_tui_root(true, root).is_err());
        }
        assert!(validate_hidden_tui_root(false, None).is_ok());
        assert!(validate_hidden_tui_root(true, Some(&std::env::temp_dir())).is_ok());
    }
}
