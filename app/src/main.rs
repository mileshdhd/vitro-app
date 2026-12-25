//! Vitro: remote control of one computer from another, in one window.
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
#[cfg(all(test, windows))]
mod auto_browser_test;
mod backend;
mod computers;
mod config;
#[cfg(all(test, windows))]
mod covered_browser_test;
mod direct;
mod files_ui;
mod home;
mod i18n;
mod icon;
mod journal;
mod keys;
#[cfg(windows)]
mod native_window;
mod network_menu;
mod phones;
mod platform;
mod protected;
mod recent;
mod service;
mod spaces;
#[cfg(all(test, windows))]
mod team_test;
mod theme;
mod view;
#[cfg(windows)]
mod vpn;
#[cfg(windows)]
mod vpn_adapter;
#[cfg(windows)]
mod vpn_ui;
#[cfg(windows)]
mod vpn_window;
mod widgets;
#[cfg(windows)]
mod window_awake;
#[cfg(windows)]
mod window_capture;
#[cfg(windows)]
mod window_input;

use backend::Backend;
use eframe::egui;
use platform::{TrayAct, TrayTexts};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

/// Date and time in UTC, without pulling in a calendar library.
fn clock() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Writes a line to the log file in the settings folder.
pub fn log(line: String) {
    let line = format!("{} {line}", clock());
    if cfg!(debug_assertions) {
        eprintln!("{line}");
    }
    if let Some(file) = LOG.get() {
        if let Ok(mut file) = file.lock() {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn open_log(path: &std::path::Path) {
    // The log starts afresh once it has grown past half a megabyte.
    let big = std::fs::metadata(path).map(|m| m.len() > 512 * 1024).unwrap_or(false);
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true);
    if big {
        options.truncate(true);
    } else {
        options.append(true);
    }
    if let Ok(file) = options.open(path) {
        let _ = LOG.set(Mutex::new(file));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Renderer {
    OpenGl,
    Direct3d,
}

/// What this start of the program is for.
#[derive(Clone, PartialEq)]
enum Mode {
    /// The program a person opens.
    Window,
    /// The Windows service: keeps the helper below running.
    Service,
    /// The helper of the service: lets others in, has no window. The
    /// numbers name the two signals the service handed it: the one that
    /// tells it to end, and the one it asks for Ctrl+Alt+Del with.
    Agent {
        stop: usize,
        sas: usize,
    },
    /// Sets the service up from the settings in the named folder. `sid` is
    /// the account that may read the service's journal, `key` the mark of
    /// the settings that are passed on.
    InstallService {
        dir: PathBuf,
        sid: String,
        key: String,
    },
    RemoveService,
}

struct Args {
    renderer: Option<Renderer>,
    minimized: bool,
    data_dir: Option<PathBuf>,
    mode: Mode,
}

fn parse_args() -> Args {
    let mut args = Args { renderer: None, minimized: false, data_dir: std::env::var_os("VITRO_DATA_DIR").map(PathBuf::from), mode: Mode::Window };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--gl" => args.renderer = Some(Renderer::OpenGl),
            "--dx" => args.renderer = Some(Renderer::Direct3d),
            "--minimized" => args.minimized = true,
            "--data-dir" => args.data_dir = it.next().map(PathBuf::from),
            "--service" => args.mode = Mode::Service,
            "--agent" => args.mode = Mode::Agent { stop: 0, sas: 0 },
            "--signals" => {
                let value = it.next().unwrap_or_default();
                if let (Mode::Agent { stop, sas }, Some((a, b))) = (&mut args.mode, value.split_once(':')) {
                    (*stop, *sas) = (a.parse().unwrap_or(0), b.parse().unwrap_or(0));
                }
            }
            "--install-service" => {
                args.mode = Mode::InstallService { dir: it.next().map(PathBuf::from).unwrap_or_default(), sid: String::new(), key: String::new() }
            }
            "--for" | "--key" => {
                let value = it.next().unwrap_or_default();
                if let Mode::InstallService { sid, key, .. } = &mut args.mode {
                    *(if a == "--for" { sid } else { key }) = value;
                }
            }
            "--remove-service" => args.mode = Mode::RemoveService,
            _ => {}
        }
    }
    args
}

fn run(renderer: Renderer, backend: Arc<Backend>, minimized: bool) -> Result<(), String> {
    let icon = egui::IconData { rgba: icon::render(128), width: 128, height: 128 };
    let viewport = egui::ViewportBuilder::default()
        .with_title("Vitro")
        .with_app_id("vitro")
        .with_inner_size([1000.0, 680.0])
        .with_min_inner_size([700.0, 520.0])
        .with_icon(icon);
    let options = eframe::NativeOptions {
        viewport,
        renderer: match renderer {
            Renderer::OpenGl => eframe::Renderer::Glow,
            Renderer::Direct3d => eframe::Renderer::Wgpu,
        },
        centered: true,
        ..Default::default()
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let b = backend.clone();
        eframe::run_native("Vitro", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, b, minimized)))))
    }));
    // A window that failed half-way must not stay attached.
    backend.attach(None);
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("the window stopped with an internal error".into()),
    }
}

/// Starts the program again with another renderer. The window is what was
/// asked for, so the new copy shows it at once.
fn restart_with(flag: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let args: Vec<String> = std::env::args().skip(1).filter(|a| a != "--gl" && a != "--dx" && a != "--minimized").collect();
    std::process::Command::new(exe).args(args).arg(flag).spawn().is_ok()
}

enum Cmd {
    Open,
    Exit,
}

/// The icon beside the clock: opens the window again and ends the program.
fn start_tray(backend: &Arc<Backend>, tx: mpsc::Sender<Cmd>) {
    let (b, lang) = (backend.clone(), backend.lang.clone());
    let b2 = backend.clone();
    platform::start_tray(
        Box::new(move || {
            let tr = i18n::tr(backend::lang_of(&lang));
            let tip = match b.host.active() {
                Some(a) => format!("Vitro · {}", i18n::active_line(tr, &a.peer, &a.from)),
                None => format!("Vitro · {}", tr.tray_waiting),
            };
            TrayTexts { open: tr.tray_open.to_string(), exit: tr.tray_exit.to_string(), tip }
        }),
        Box::new(move |act| match act {
            TrayAct::Open => match b2.window() {
                Some(_) => platform::show_own_window(),
                None => {
                    let _ = tx.send(Cmd::Open);
                }
            },
            TrayAct::Exit => {
                b2.exiting.store(true, Ordering::SeqCst);
                b2.host.stop_room();
                if let Some(ctx) = b2.window() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx.request_repaint();
                }
                let _ = tx.send(Cmd::Exit);
                // A window that does not draw (minimized, say) may not hear
                // the request: the program ends all the same.
                let b3 = b2.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    log("closing without the window's consent".into());
                    b3.shutdown();
                    #[cfg(windows)]
                    native_window::drain();
                    platform::tray_remove();
                    std::process::exit(0);
                });
            }
        }),
    );
}

fn main() {
    #[cfg(windows)]
    platform::win::misc::system_libraries_only();
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--vpn-window")) {
        vpn_window::run_window();
        return;
    }
    let args = parse_args();
    if args.mode != Mode::Window {
        #[cfg(windows)]
        std::process::exit(platform::win::service::main(&args.mode));
        #[cfg(not(windows))]
        return;
    }
    let store = config::Store::new(args.data_dir);
    let settings = store.load();
    let tr = i18n::tr(settings.lang);
    let guard = match platform::single_instance(&store.dir) {
        platform::Instance::First(file) => file,
        platform::Instance::Second => {
            // Starting the program twice shows the window that is already there.
            if !platform::show_running(&store.dir) {
                platform::message("Vitro", tr.already_running);
            }
            return;
        }
    };
    open_log(&store.log_file());
    std::panic::set_hook(Box::new(|info| log(format!("internal error: {info}"))));

    // OpenGL first; Direct3D 12 (Windows) or whatever else the system has as the spare.
    let renderer = args.renderer.unwrap_or(Renderer::OpenGl);
    let name = if renderer == Renderer::OpenGl { "OpenGL" } else { "wgpu" };
    #[cfg(windows)]
    if renderer == Renderer::Direct3d {
        vpn_window::use_direct3d();
    }
    log(format!("Vitro {} starting, renderer {name}", vitro_core::version()));
    let log_path = store.log_file();
    let backend = Backend::start(store, &settings, platform::Native::new(false));
    let (tx, rx) = mpsc::channel();
    start_tray(&backend, tx);

    // Started with the system, the program goes straight beside the clock.
    let mut open = !(args.minimized && settings.tray);
    let mut first = true;
    'run: loop {
        if open {
            let result = run(renderer, backend.clone(), first && args.minimized && !settings.tray);
            // The closed window is taken off the screen here, not when the program ends.
            platform::pump_messages();
            if let Err(e) = result {
                log(format!("the window could not be shown with {name}: {e}"));
                if first {
                    backend.shutdown();
                    drop(guard);
                    let spare = args.renderer.is_none() && restart_with("--dx");
                    if !spare {
                        platform::message("Vitro", &format!("{} {}", tr.no_window, log_path.display()));
                    }
                    return;
                }
                platform::message("Vitro", &format!("{} {}", tr.no_window, log_path.display()));
            }
            first = false;
        }
        // Closing the window leaves the program running beside the clock,
        // as long as the icon is there to open it again.
        let mut s = backend.settings();
        if backend.exiting.load(Ordering::SeqCst) || !s.tray || !(platform::tray_alive() || !open) {
            break;
        }
        if open && !s.tray_hint_shown {
            let tr = i18n::tr(s.lang);
            platform::tray_notify(tr.tray_hint_title, tr.tray_hint);
            s.tray_hint_shown = true;
            backend.store.save(&s);
            backend.apply(&s);
        }
        log("waiting beside the clock".into());
        while rx.try_recv().is_ok() {}
        let mut tended: Option<Instant> = None;
        open = loop {
            platform::pump_messages();
            if backend.exiting.load(Ordering::SeqCst) {
                break 'run;
            }
            if tended.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                backend.beside_the_clock();
                tended = Some(Instant::now());
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Cmd::Open) => break true,
                Ok(Cmd::Exit) | Err(RecvTimeoutError::Disconnected) => break 'run,
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
    }
    backend.host.stop_room();
    backend.shutdown();
    #[cfg(windows)]
    native_window::drain();
    platform::tray_remove();
    log("closed".into());
    drop(guard);
    // Background threads (the sign, the icon) do not hold the program back.
    std::process::exit(0);
}
