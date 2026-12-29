//! Times single actions in the wrapped view of the real, cloaked window and
//! counts the repaints they cause. `wrap-input.txt` gets one line per action
//! and a summary.
use super::*;
use crate::HostKey;
use std::{collections::BTreeMap, io::Write as _, time::Instant};
use winit::{
    event::{DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent},
    keyboard::{Key, NamedKey},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Wrap {
    /// Gives the window the size of `KWIL_WRAP_WINDOW` (`5120x2880-8`: physical
    /// pixels, then the zoom steps), if there is one.
    Window,
    /// Scrolls to the middle of the file and waits there.
    Middle,
    Idle,
    Press,
    DragStep,
    Release,
    Letter,
    Down,
    Up,
    Right,
    End,
    Wheel,
    LetterEscape,
    /// Writes what the action before it caused.
    Settle,
    /// Drags over many rows without a pause and reports the selection.
    DragFrom,
    DragOver(usize),
    DragDone,
    /// Whatever was painted row by row equals a full repaint.
    Check(usize),
    Summary,
}

const ROUNDS: usize = 6;
const DRAG_ROW: usize = 2;
const DRAG_ROWS: usize = 18;
const QUIET_MS: u64 = 270;
/// A letter is on screen within a frame of a 60 Hz monitor, in any window. The
/// colours of a very large page follow later.
const LETTER_MS: f64 = 16.0;

#[derive(Default)]
pub(super) struct Probe {
    action: Option<(Wrap, Instant, usize, Option<u64>)>,
    /// Milliseconds to the last present, presents and full repaints.
    seen: BTreeMap<String, Vec<(f64, usize, usize)>>,
    /// Milliseconds to the first present after a letter.
    letters: Vec<f64>,
    round: usize,
}

pub(super) fn steps() -> Vec<(u64, Step)> {
    let step = |ms, wrap| (ms, Step::Wrap(wrap));
    let mut steps = vec![(1800, Step::DismissSetup), step(1000, Wrap::Window), step(1500, Wrap::Middle)];
    steps.extend([step(1500, Wrap::Idle), step(1500, Wrap::Settle)]);
    for round in 0..ROUNDS {
        for action in [
            Wrap::Press,
            Wrap::DragStep,
            Wrap::Release,
            Wrap::Letter,
            Wrap::Down,
            Wrap::Up,
            Wrap::Right,
            Wrap::End,
            Wrap::Wheel,
        ] {
            steps.extend([step(30, action), step(QUIET_MS, Wrap::Settle)]);
        }
        steps.push(step(10, Wrap::Check(round)));
    }
    for pause in [8, 2] {
        steps.push(step(200, Wrap::DragFrom));
        steps.extend((1..=DRAG_ROWS).map(|row| step(pause, Wrap::DragOver(row))));
        steps.extend([step(pause, Wrap::DragDone), step(100, Wrap::Check(ROUNDS))]);
    }
    for _ in 0..ROUNDS {
        steps.extend([step(30, Wrap::LetterEscape), step(QUIET_MS, Wrap::Settle)]);
    }
    steps.extend([step(10, Wrap::Check(ROUNDS + 1)), step(100, Wrap::Summary), (100, Step::End)]);
    steps
}

fn log(dir: Option<&Path>, line: &str) {
    println!("{line}");
    let Some(dir) = dir else { return };
    let path = dir.join("wrap-input.txt");
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(file, "{line}").unwrap();
}
fn send(app: &mut App, el: &ActiveEventLoop, event: WindowEvent) {
    let id = app.gfx.as_ref().unwrap().window.id();
    winit::application::ApplicationHandler::window_event(app, el, id, event);
}
fn point(app: &mut App, el: &ActiveEventLoop, row: usize, column: usize) {
    let (cw, ch) = app.grid();
    let body = app.body_area();
    let x = body.x + app.text_start_px(cw) + column * cw + 1;
    let position = winit::dpi::PhysicalPosition::new(x as f64, (body.y + row * ch + ch / 2) as f64);
    send(app, el, WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position });
}
fn button(app: &mut App, el: &ActiveEventLoop, state: ElementState) {
    send(app, el, WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left });
}
fn key(app: &mut App, el: &ActiveEventLoop, key: Key, text: Option<&str>) {
    app.key_after_settings(Some(el), &HostKey { logical_key: key, text, repeat: false });
}
fn top(app: &App) -> Option<u64> {
    app.wrap_page().map(|page| page.anchor.source_byte)
}

pub(super) fn step(app: &mut App, el: &ActiveEventLoop, dir: Option<&Path>, wrap: Wrap) {
    let round = app.metrics.wrap.round;
    // The pointer moves before the clock starts; a plain move is not measured.
    if wrap == Wrap::Press {
        point(app, el, 4 + round, 3 + round);
    }
    if !matches!(wrap, Wrap::Window | Wrap::Settle | Wrap::Check(_) | Wrap::Summary) {
        let before = top(app);
        app.metrics.wrap.action = Some((wrap, Instant::now(), app.metrics.times.len(), before));
    }
    match wrap {
        Wrap::Window => {
            let Ok(window) = std::env::var("KWIL_WRAP_WINDOW") else { return };
            let (size, zoom) = window.split_once('-').unwrap_or((&window, "0"));
            let (width, height) = size.split_once('x').expect("width x height");
            let number = |text: &str| text.parse::<u32>().expect("number");
            let size = winit::dpi::PhysicalSize::new(number(width), number(height));
            let _ = app.gfx.as_ref().unwrap().window.request_inner_size(size);
            for _ in 0..number(zoom) {
                app.dispatch_zoom("view.zoomOut");
            }
        }
        Wrap::Idle => {
            let page = app.wrap_page().expect("a page in this window");
            let (geometry, rows) = (page.key.geometry, page.rows().len());
            let shown: usize = (0..rows).map(|row| page.atoms(row).iter().count()).sum();
            let (width, height) = app.size;
            let line = format!(
                "window {width} x {height}, {} x {} cells, {rows} rows, {shown} characters, page of {} KB",
                geometry.columns,
                geometry.rows,
                page.retained_bytes() / 1024
            );
            log(dir, &line);
        }
        Wrap::Middle => {
            let len = app.view.editor().unwrap().document().buffer().len();
            app.scroll_bar(true, len / 2);
        }
        Wrap::Press => button(app, el, ElementState::Pressed),
        Wrap::DragStep => point(app, el, 10 + round, 5),
        Wrap::Release => button(app, el, ElementState::Released),
        Wrap::Letter => key(app, el, Key::Character("x".into()), Some("x")),
        Wrap::Down => key(app, el, Key::Named(NamedKey::ArrowDown), None),
        Wrap::Up => key(app, el, Key::Named(NamedKey::ArrowUp), None),
        Wrap::Right => key(app, el, Key::Named(NamedKey::ArrowRight), None),
        Wrap::End => key(app, el, Key::Named(NamedKey::End), None),
        Wrap::Wheel => {
            let delta = MouseScrollDelta::LineDelta(0.0, -1.0);
            send(app, el, WindowEvent::MouseWheel { device_id: DeviceId::dummy(), delta, phase: TouchPhase::Moved });
            app.metrics.wrap.round = (round + 1) % ROUNDS;
        }
        Wrap::LetterEscape => {
            key(app, el, Key::Character("y".into()), Some("y"));
            key(app, el, Key::Named(NamedKey::Escape), None);
        }
        Wrap::Settle => {
            let Some((action, at, from, before)) = app.metrics.wrap.action.take() else { return };
            let presents = &app.metrics.times[from..];
            let ms: Vec<_> = presents.iter().map(|(time, ..)| (*time - at).as_secs_f64() * 1000.0).collect();
            let full = presents.iter().filter(|(_, full, _)| *full).count();
            let pixels: u64 = presents.iter().map(|(.., pixels)| pixels).sum();
            let shown: Vec<_> = ms.iter().map(|ms| format!("{ms:.1}")).collect();
            let (after, notice) = (top(app), app.view.notice().to_owned());
            let kept = app.wrap.budget().retained_bytes() / 1024;
            log(
                dir,
                &format!(
                    "{action:?}: presents at [{}] ms, {full} full, {pixels} px, top {before:?} -> {after:?}, {kept} KB kept, notice {notice:?}",
                    shown.join(" ")
                ),
            );
            if matches!(action, Wrap::LetterEscape) {
                app.metrics.wrap.letters.extend(ms.first());
            }
            let entry = (ms.last().copied().unwrap_or(0.0), ms.len(), full);
            app.metrics.wrap.seen.entry(format!("{action:?}")).or_default().push(entry);
        }
        Wrap::DragFrom => {
            point(app, el, DRAG_ROW, 1);
            button(app, el, ElementState::Pressed);
        }
        Wrap::DragOver(row) => point(app, el, DRAG_ROW + row, 6),
        Wrap::DragDone => {
            button(app, el, ElementState::Released);
            let cursor = app.view.editor().unwrap().primary_cursor().clone();
            let row = |byte| Some(app.wrap_page()?.source_to_screen(byte, Default::default())?.row);
            let line = format!(
                "drag over {DRAG_ROWS} rows from row {DRAG_ROW}: selected {:?}..{:?}, notice {:?}",
                row(cursor.anchor),
                row(cursor.head),
                app.view.notice()
            );
            log(dir, &line);
        }
        Wrap::Check(round) => {
            // A full repaint drops the colours of rows whose new ones are still
            // being worked out; the rows on screen keep them.
            let page = app.wrap_page().zip(app.wrap.context_for_paint());
            let coloured = page.zip(app.highlighting.as_ref());
            if !coloured.is_some_and(|((page, context), host)| host.prepared_complete(&app.view, page, context)) {
                log(dir, &format!("round {round}: not compared, the colours are still on their way"));
                return;
            }
            let ch = app.ch();
            let (width, partial) = (app.size.0, app.gfx.as_ref().unwrap().pixels.clone());
            app.pending.full = true;
            app.render();
            let full = &app.gfx.as_ref().unwrap().pixels;
            let top = app.body_area().y;
            let mut rows: Vec<_> = (0..full.len())
                .filter(|&at| partial[at] != full[at])
                .map(|at| (at / width).saturating_sub(top) / ch)
                .collect();
            rows.dedup();
            assert!(rows.is_empty(), "round {round}: text rows {rows:?} differ from a full repaint");
            log(dir, &format!("round {round}: the window equals a full repaint"));
        }
        Wrap::Summary => {
            for (name, mut seen) in std::mem::take(&mut app.metrics.wrap.seen) {
                seen.sort_by(|a, b| a.0.total_cmp(&b.0));
                let (median, last) = (seen[seen.len() / 2].0, seen[seen.len() - 1].0);
                let presents: Vec<_> = seen.iter().map(|(_, presents, _)| presents).collect();
                let full: usize = seen.iter().map(|(.., full)| full).sum();
                log(
                    dir,
                    &format!(
                        "SUMMARY {name}: last present median {median:.1} ms, worst {last:.1} ms, presents {presents:?}, full {full}"
                    ),
                );
            }
            let mut letters = std::mem::take(&mut app.metrics.wrap.letters);
            letters.sort_by(f64::total_cmp);
            let median = letters[letters.len() / 2];
            log(dir, &format!("SUMMARY letter on screen after {median:.1} ms"));
            assert!(cfg!(debug_assertions) || median < LETTER_MS, "a letter takes {median:.1} ms");
        }
    }
}
