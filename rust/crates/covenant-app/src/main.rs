//! Covenant — native command bar.
//!
//! Bootstrap order follows `src/main/index.ts` (see
//! `docs/rust-port/01-main-ipc-audit.md` §0), adapted to a single process:
//!
//! 1. parse the command line, install `tracing`;
//! 2. resolve and create the user-data directory (shared with Electron);
//! 3. read `config.json` and the startup snapshots of the stores;
//! 4. start the multi-thread tokio runtime that owns every I/O;
//! 5. create the Slint window, apply the palette, size it and park it
//!    bottom-centred;
//! 6. wire the command bus, the 16 ms drain timer and the UI callbacks;
//! 7. run the Slint event loop, then shut the runtime down.
//!
//! The window attributes (`no-frame`, `always-on-top`, `transparent`) are
//! declared on the `MainWindow` component in `crates/covenant-ui/ui/app.slint`;
//! the winit backend applies them when the window is created.

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]
// View-model fields are written by the dispatcher today and read by the
// surfaces that land next (tasks, notes, paste, conversations); the
// `ipc_map` table is consumed by tests and the parity report.
#![allow(dead_code)]

mod bus;
mod chat_backend;
mod commands;
mod ipc_map;
mod monitor;
mod search;
mod startup;
mod state;
mod view;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use covenant_store::{ConfigStore, DomainStore, NotesStore, PasteStore, StorePaths};
use covenant_ui::MainWindow;
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Timer, TimerMode};

use crate::bus::{CancellationRegistry, CommandBus, UiBatch, UiEffect, UiInbox, UiSink};
use crate::commands::{Dispatcher, Services};
use crate::monitor::WorkArea;
use crate::state::AppState;

fn main() {
    let started = Instant::now();
    if let Err(error) = run(started) {
        eprintln!("covenant: {error:#}");
        std::process::exit(1);
    }
}

fn run(started: Instant) -> anyhow::Result<()> {
    // 1. Command line + logging.
    let options = match startup::parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{}", startup::USAGE);
            std::process::exit(2);
        }
    };
    if options.help {
        println!("{}", startup::USAGE);
        return Ok(());
    }
    startup::init_tracing(options.trace.as_deref());
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting Covenant");

    // 2. User data (Electron-compatible, `--user-data` wins over the env).
    let paths = match options.user_data {
        Some(directory) => StorePaths::from_root(directory),
        None => StorePaths::resolve()?,
    };
    paths.ensure()?;
    tracing::info!(root = %paths.root().display(), "user data resolved");

    // 3. Config + startup snapshots. Reading here is deliberate: like the
    // Electron main process, the first frame needs the palette and the lists.
    let config_store = Arc::new(ConfigStore::new(&paths));
    let config = config_store.read()?;
    let domain = Arc::new(DomainStore::new(&paths));
    let document = match domain.document() {
        Ok(document) => document,
        Err(error) => {
            tracing::warn!(%error, "could not read preprompts.json; starting empty");
            Default::default()
        }
    };
    let notes_store = Arc::new(NotesStore::new(&paths));
    let notes = notes_store.list().unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read the notes index");
        Vec::new()
    });
    let paste_store = Arc::new(PasteStore::new(&paths));
    let paste = paste_store.entries().unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read the paste index");
        Vec::new()
    });

    // 4. Worker runtime: every store call and every network call runs here.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("covenant-worker")
        .build()?;

    // 5. Window: palette first so the first frame is already themed.
    let ui = covenant_ui::new_main_window()?;
    covenant_ui::apply_theme(
        &ui,
        Some(config.theme_gradient.as_str()),
        f64::from(config.texture_intensity),
    );
    covenant_ui::apply_code_theme(&ui, Some(config.theme_gradient.as_str()));

    let area = monitor::primary_work_area();
    let size = covenant_ui::window_geometry((area.width, area.height));
    let (x, y) = monitor::bottom_centered(size, area);
    ui.window()
        .set_size(LogicalSize::new(size.0 as f32, size.1 as f32));
    ui.window()
        .set_position(LogicalPosition::new(x as f32, y as f32));

    // 6. Bus + worker.
    let (bus, command_rx) = CommandBus::channel();
    let (sink, ui_rx) = UiSink::channel();
    let cancellation = Arc::new(CancellationRegistry::default());
    let backend = chat_backend::default_backend();
    tracing::info!(backend = backend.name(), "chat backend");
    let services = Arc::new(Services::new(&paths, backend, cancellation));
    let dispatcher = Dispatcher::new(services, sink);
    let worker = runtime.spawn(dispatcher.run(command_rx));

    // 7. UI-thread state, callbacks, 16 ms tick.
    let state = Rc::new(RefCell::new(AppState::new(config, document, notes, paste)));
    view::wire(&ui, &bus, &state);
    // Prime the key badges; the dispatcher answers with `ConfigEvent::KeyStatus`.
    let _ = bus.send(covenant_core::protocol::AppCommand::Config(
        covenant_core::protocol::ConfigCommand::KeyStatus,
    ));

    let inbox = Rc::new(RefCell::new(UiInbox::new(ui_rx)));
    let typing_phase = Rc::new(Cell::new(0i32));
    let logical_width = Rc::new(Cell::new(size.0 as f32));
    let rendered = Rc::new(Cell::new(false));
    let tick = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let state = Rc::clone(&state);
        let inbox = Rc::clone(&inbox);
        let bus = bus.clone();
        let typing_phase = Rc::clone(&typing_phase);
        let logical_width = Rc::clone(&logical_width);
        let rendered = Rc::clone(&rendered);
        tick.start(
            TimerMode::Repeated,
            Duration::from_millis(bus::UI_TICK_MS),
            move || {
                let Some(ui) = ui_weak.upgrade() else {
                    return;
                };
                let batch = match inbox.try_borrow_mut() {
                    Ok(mut inbox) => inbox.drain(),
                    Err(_) => return,
                };
                if batch.closed {
                    let _ = slint::quit_event_loop();
                    return;
                }
                let has_toast = state
                    .try_borrow()
                    .map(|state| state.toast.is_some())
                    .unwrap_or(false);
                if batch.is_empty() && !has_toast && rendered.get() {
                    return;
                }
                rendered.set(true);
                apply_effects(&ui, &batch, area, &logical_width);
                if let Ok(mut state) = state.try_borrow_mut() {
                    for event in batch.events {
                        state.apply_event(event);
                    }
                    for local in batch.local {
                        state.apply_local(local);
                    }
                    state.tick(Instant::now());
                    if state.busy() {
                        let phase = (typing_phase.get() + 1) % 3;
                        typing_phase.set(phase);
                        ui.set_typing_phase(phase);
                    }
                    view::render(&ui, &mut state);
                }
                view::flush(&state, &bus);
            },
        );
    }

    // 8. `--bench-startup`: report the first frame, then exit.
    if options.bench_startup {
        spawn_bench_report(&ui, started);
    }

    // 9. Event loop.
    let result = ui.run();
    tick.stop();
    worker.abort();
    runtime.shutdown_timeout(Duration::from_millis(250));
    result?;
    Ok(())
}

/// Applies the window side effects drained from the bus.
fn apply_effects(ui: &MainWindow, batch: &UiBatch, area: WorkArea, logical_width: &Cell<f32>) {
    for effect in &batch.effects {
        match effect {
            UiEffect::Show => {
                if let Err(error) = ui.show() {
                    tracing::warn!(%error, "could not show the window");
                }
                ui.window().request_redraw();
            }
            UiEffect::Hide => {
                if let Err(error) = ui.hide() {
                    tracing::warn!(%error, "could not hide the window");
                }
            }
            UiEffect::SetPinned(pinned) => {
                // TODO(platform): always-on-top is already declared on the
                // component; toggling it needs the winit window accessor.
                tracing::debug!(pinned, "pin state changed");
            }
            UiEffect::SetContentHeight(height) => {
                let height = (*height).max(160) as f32;
                ui.window()
                    .set_size(LogicalSize::new(logical_width.get(), height));
                let (x, y) =
                    monitor::bottom_centered((logical_width.get() as u32, height as u32), area);
                ui.window()
                    .set_position(LogicalPosition::new(x as f32, y as f32));
            }
            UiEffect::SetInteractiveRegions(regions) => {
                // TODO(platform): Windows hit-testing (`WM_NCHITTEST`) and the
                // macOS click-through toggle belong to covenant-platform.
                tracing::debug!(count = regions.len(), "interactive regions updated");
            }
            UiEffect::OpenSettings => {
                tracing::warn!("settings window requested but not ported");
            }
            UiEffect::CloseSettings => {}
            UiEffect::Minimize => {
                ui.window().set_minimized(true);
            }
            UiEffect::StartDrag => {
                // TODO(winit): `Window::drag_window()`.
            }
            UiEffect::Quit => {
                let _ = slint::quit_event_loop();
            }
            UiEffect::ApplyTheme {
                gradient,
                texture_intensity,
            } => {
                covenant_ui::apply_theme(ui, Some(gradient.as_str()), *texture_intensity);
                covenant_ui::apply_code_theme(ui, Some(gradient.as_str()));
            }
        }
    }
}

/// Registers the first-frame measurement (`RenderingNotifier` when the backend
/// supports it, one-shot timer otherwise) and prints the JSON report.
fn spawn_bench_report(ui: &MainWindow, started: Instant) {
    let boot = Instant::now();
    let reported = Rc::new(Cell::new(false));
    let notifier = {
        let reported = Rc::clone(&reported);
        ui.window().set_rendering_notifier(move |state, _api| {
            if state == slint::RenderingState::AfterRendering && !reported.replace(true) {
                print_bench(started, boot);
                let _ = slint::quit_event_loop();
            }
        })
    };
    if notifier.is_err() {
        // The software renderer has no notifier; report after one frame budget.
        let reported = Rc::clone(&reported);
        Timer::single_shot(Duration::from_millis(bus::UI_TICK_MS), move || {
            if !reported.replace(true) {
                print_bench(started, boot);
                let _ = slint::quit_event_loop();
            }
        });
    }
    ui.window().request_redraw();
}

fn print_bench(started: Instant, boot: Instant) {
    let report = startup::bench_report(started, boot, startup::read_rss_bytes());
    match serde_json::to_string(&report) {
        Ok(json) => println!("{json}"),
        Err(error) => eprintln!("covenant: could not serialize the bench report: {error}"),
    }
}
