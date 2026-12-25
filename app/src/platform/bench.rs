//! Stand-ins for the test bench. The program is built for Linux only to be
//! tried out there: a tone takes the place of the sound card, a folder the
//! place of the icon beside the clock, and so on. All of it is off unless the
//! bench asks for it, and none of it exists in a release build.
use super::{TrayAct, TrayTexts};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use vitro_core::audio::{PlayBuffer, CHANNELS, RATE};
use vitro_core::session::AudioSource;

fn asked(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name).filter(|v| !v.is_empty())
    } else {
        None
    }
}

// ───────────────────────────── sound ─────────────────────────────

pub fn tone_wanted() -> bool {
    asked("VITRO_BENCH_TONE").is_some()
}

/// A steady tone: 440 Hz on the left, 1000 Hz on the right.
struct Tone {
    at: u64,
    since: Instant,
}

impl AudioSource for Tone {
    fn read(&mut self, out: &mut Vec<i16>) -> io::Result<()> {
        std::thread::sleep(Duration::from_millis(10));
        let due = self.since.elapsed().as_micros() as u64 * RATE as u64 / 1_000_000;
        while self.at < due {
            let t = self.at as f32 / RATE as f32;
            out.push(((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16);
            out.push(((t * 1000.0 * std::f32::consts::TAU).sin() * 8000.0) as i16);
            self.at += 1;
        }
        Ok(())
    }
}

pub fn open_tone() -> io::Result<Box<dyn AudioSource>> {
    if tone_wanted() {
        Ok(Box::new(Tone { at: 0, since: Instant::now() }))
    } else {
        Err(io::Error::other("no sound capture on this system"))
    }
}

/// "Plays" the sound at its real pace; VITRO_BENCH_WAV names a file that
/// receives what would have been heard (16-bit stereo, 48 kHz, no header).
pub fn start_player(buffer: Arc<Mutex<PlayBuffer>>, stop: Arc<AtomicBool>) -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    let mut file = asked("VITRO_BENCH_WAV").and_then(|f| std::fs::OpenOptions::new().create(true).append(true).open(f).ok());
    std::thread::spawn(move || {
        let chunk = RATE as usize / 100 * CHANNELS;
        let mut pcm = vec![0i16; chunk];
        let start = Instant::now();
        let mut played = 0u64;
        while !stop.load(Ordering::SeqCst) {
            let due = start.elapsed().as_millis() as u64 / 10;
            while played < due {
                buffer.lock().unwrap().pull(&mut pcm);
                if let Some(f) = &mut file {
                    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                    let _ = f.write_all(&bytes);
                }
                played += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    true
}

// ─────────────────────── the icon beside the clock ───────────────────────

static TRAY: OnceLock<PathBuf> = OnceLock::new();

/// VITRO_BENCH_TRAY names a folder: a file "open" or "exit" put there is a
/// click on the icon, and notices are written to "notes.txt".
pub fn start_tray(texts: Box<dyn Fn() -> TrayTexts + Send>, act: Box<dyn Fn(TrayAct) + Send>) {
    let Some(dir) = asked("VITRO_BENCH_TRAY").map(PathBuf::from) else { return };
    let _ = std::fs::create_dir_all(&dir);
    if TRAY.set(dir.clone()).is_err() {
        return;
    }
    std::thread::spawn(move || {
        let t = texts();
        let _ = std::fs::write(dir.join("menu.txt"), format!("{}\n{}\n{}\n", t.tip, t.open, t.exit));
        loop {
            for (name, what) in [("open", TrayAct::Open), ("exit", TrayAct::Exit)] {
                if std::fs::remove_file(dir.join(name)).is_ok() {
                    act(what);
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

static TRAY_ON: AtomicBool = AtomicBool::new(false);

pub fn tray_enable(on: bool) {
    TRAY_ON.store(on, Ordering::SeqCst);
}

pub fn tray_alive() -> bool {
    TRAY.get().is_some() && TRAY_ON.load(Ordering::SeqCst)
}

pub fn tray_notify(title: &str, text: &str) {
    if let Some(dir) = TRAY.get() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("notes.txt")) {
            let _ = writeln!(f, "{title} | {text}");
        }
    }
}

// ───────────────────────────── the rest ─────────────────────────────

/// VITRO_BENCH_PICK lists the files the "dialog" returns, separated by colons.
pub fn pick_files(_title: &str) -> Vec<PathBuf> {
    asked("VITRO_BENCH_PICK").map(|v| std::env::split_paths(&v).collect()).unwrap_or_default()
}

/// VITRO_BENCH_DROP names a file: paths written to it, one per line, are
/// files "dropped" onto the window. The file is removed once it is read.
pub fn drops() -> Vec<PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let Some(file) = FILE.get_or_init(|| asked("VITRO_BENCH_DROP").map(PathBuf::from)) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let _ = std::fs::remove_file(file);
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect()
}

/// Not protection at all: it only lets the bench exercise the code around it.
pub fn protect(secret: &str) -> Option<String> {
    cfg!(debug_assertions).then(|| format!("bench{}", crate::config::hex(secret.as_bytes())))
}

pub fn unprotect(kept: &str) -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    String::from_utf8(crate::config::unhex_vec(kept.strip_prefix("bench")?)?).ok()
}

pub fn local_offset_minutes() -> i32 {
    static OFFSET: OnceLock<i32> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        let out = std::process::Command::new("date").arg("+%z").output().ok();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        // "+0130" or "-0500".
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() == 4 {
            sign * (digits[..2].parse::<i32>().unwrap_or(0) * 60 + digits[2..].parse::<i32>().unwrap_or(0))
        } else {
            0
        }
    })
}
