//! One remote-control session: the host side that shares the screen and takes
//! input, and the viewer side that shows the picture and sends input.
use crate::audio;
use crate::codec::{decode_rects, Encoder};
use crate::crypto::{channel, Keys, Role, SecureReader, SecureWriter};
use crate::files::{self, Home, Inbox};
use crate::msg::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A screen picture in BGRA, rows packed without gaps.
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
}

/// Where the pointer of the controlled computer is and what it looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// A number that stands for the pointer's look; 0 while it is not shown.
    pub shape: u64,
    /// Position across the shown screen, 0..=65535.
    pub x: u16,
    pub y: u16,
}

/// A pointer picture: RGBA, not premultiplied, with the point that clicks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorImage {
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    pub rgba: Vec<u8>,
}

pub trait ScreenSource: Send {
    /// The current screen picture, or `None` if there is nothing new. A
    /// source that can tell when the screen changes may wait up to `wait`
    /// for that to happen.
    fn capture(&mut self, wait: Duration) -> io::Result<Option<Frame<'_>>>;
    /// True if `capture` waits for changes itself. False means every call
    /// takes a whole new picture, so the caller has to pace the calls.
    fn waits(&self) -> bool {
        false
    }
    /// True while the screen cannot be seen for a reason that passes by
    /// itself: the computer is locked or shows a system prompt.
    fn hidden(&self) -> bool {
        false
    }
    /// The monitors of this computer; empty if that cannot be told.
    fn monitors(&mut self) -> Vec<MonitorInfo> {
        Vec::new()
    }
    /// Which of them `capture` shows.
    fn monitor(&self) -> usize {
        0
    }
    fn select_monitor(&mut self, _index: usize) {}
    fn pointer(&mut self) -> Option<Pointer> {
        None
    }
    /// The picture for a `Pointer::shape` seen a moment ago.
    fn pointer_image(&mut self, _shape: u64) -> Option<CursorImage> {
        None
    }
}

pub trait InputSink: Send {
    fn mouse_move(&mut self, x: u16, y: u16);
    fn button(&mut self, button: u8, down: bool);
    fn wheel(&mut self, dx: i16, dy: i16);
    fn key(&mut self, code: u16, down: bool);
    fn text(&mut self, text: &str);
    fn release_all(&mut self);
    /// Files that lie on this computer are dropped at a place, as if they
    /// were let go of there with the mouse. True if the program at that
    /// place was given them. Only the window of a room can do this.
    fn drop_files(&mut self, _x: u16, _y: u16, _paths: &[std::path::PathBuf]) -> bool {
        false
    }
}

pub trait ClipboardPort: Send {
    fn set(&mut self, text: &str);
    /// The clipboard text if it changed since the previous call.
    fn changed(&mut self) -> Option<String>;
}

pub trait AudioSource: Send {
    /// Waits a little (some hundredths of a second at most) and appends the
    /// sound captured meanwhile as 48 kHz stereo. An error ends the capture.
    fn read(&mut self, out: &mut Vec<i16>) -> io::Result<()>;
}

/// What the operating system provides to the side that is controlled.
pub trait Platform: Send + Sync {
    fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>>;
    fn open_input(&self) -> io::Result<Box<dyn InputSink>>;
    fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>>;
    /// Called on the thread that will read the sound.
    fn open_audio(&self) -> io::Result<Box<dyn AudioSource>> {
        Err(io::Error::other("no sound capture on this system"))
    }
    /// `FEAT_*` bits told to the viewer.
    fn features(&self) -> u32 {
        0
    }
    /// Presses Ctrl+Alt+Del. False if this computer cannot do that.
    fn sas(&self) -> bool {
        false
    }
    /// Prepares the calling thread for work with files on behalf of the
    /// person signed in at this computer and tells where their folders are.
    /// `None` while files must not be touched.
    fn files_enter(&self) -> Option<Home> {
        None
    }
    /// A quick check before each file operation.
    fn files_allowed(&self) -> bool {
        false
    }
    /// A number that changes when another person signs in at this computer:
    /// work with files then starts anew, on that person's behalf.
    fn files_epoch(&self) -> u64 {
        0
    }
}

/// Closes the network connection from any thread.
#[derive(Clone)]
pub struct Closer(pub(crate) Arc<dyn Fn() + Send + Sync>);

impl Closer {
    pub fn close(&self) {
        (self.0)()
    }
}

/// The currently selected path can change as a QUIC connection warms up
/// or the user switches networks. Query the connection instead of guessing
/// from the format of the address.
#[derive(Clone, Debug)]
pub enum Link {
    Tcp,
    #[cfg(feature = "internet")]
    Auto(iroh::endpoint::Connection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    Direct,
    Relayed,
    Pending,
}

impl Link {
    pub fn path(&self) -> PathKind {
        match self {
            Self::Tcp => PathKind::Direct,
            #[cfg(feature = "internet")]
            Self::Auto(conn) => {
                let paths = conn.paths();
                let Some(p) = paths.iter().find(|p| p.is_selected()) else {
                    return PathKind::Pending;
                };
                if p.is_ip() {
                    PathKind::Direct
                } else if p.is_relay() {
                    PathKind::Relayed
                } else {
                    PathKind::Pending
                }
            }
        }
    }
}

/// An authenticated, encrypted connection.
pub struct Conn {
    pub link: Link,
    pub reader: SecureReader,
    pub writer: SecureWriter,
    pub closer: Closer,
}

pub fn secure_tcp(stream: TcpStream, keys: &Keys, role: Role) -> io::Result<Conn> {
    let r = stream.try_clone()?;
    let c = stream.try_clone()?;
    let (reader, writer) = channel(keys, role, Box::new(r), Box::new(stream));
    Ok(Conn {
        link: Link::Tcp,
        reader,
        writer,
        closer: Closer(Arc::new(move || {
            let _ = c.shutdown(Shutdown::Both);
        })),
    })
}

/// Picture presets the viewer can pick: (best JPEG quality, lowest under load).
pub fn quality_range(preset: u8) -> (u8, u8) {
    match preset {
        0 => (45, 25),
        2 => (84, 50),
        _ => (66, 35),
    }
}

/// The sending half of a connection, shared by the threads of a session.
/// Pictures, sound and answers go first; pieces of files wait for a gap.
struct Outbox {
    writer: Mutex<SecureWriter>,
    urgent: AtomicUsize,
}

impl Outbox {
    fn send(&self, m: &Msg) -> io::Result<()> {
        self.urgent.fetch_add(1, Ordering::SeqCst);
        let mut w = self.writer.lock().unwrap();
        self.urgent.fetch_sub(1, Ordering::SeqCst);
        w.send(&m.encode())
    }

    fn send_bulk(&self, m: &Msg) -> io::Result<()> {
        while self.urgent.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.writer.lock().unwrap().send(&m.encode())
    }
}

// ───────────────────────────── host side ─────────────────────────────

/// The longest the host loop sits still, so that it notices everything else
/// (the pointer, the clipboard, a request to stop) in good time.
const SLICE: Duration = Duration::from_millis(8);
/// The longest sleep of a session that has to look at the screen itself: a key
/// or a click shortens its wait for the next look.
const HEAR_INPUT: Duration = Duration::from_millis(3);
/// How soon after a key or a click the screen is worth a look: programs
/// need a moment to draw their answer.
const AFTER_INPUT: Duration = Duration::from_millis(6);
/// The most pictures a second that a viewer can ask for.
pub const MAX_FPS: u8 = 120;
/// Keep enough pictures in flight for the measured round trip and at
/// most one more tick of jitter. A slow link should skip captures rather
/// than play a long queue of stale changes after a drag or scroll.
pub(crate) fn frame_window(best_ms: f32, interval: Duration) -> u32 {
    let frame_ms = interval.as_secs_f32() * 1000.0;
    let slack = frame_ms.min(24.0);
    // The queue may hold what eight pictures at 60 a second hold: above
    // that rate the same stretch of time is more pictures.
    let most = ((133_334 / interval.as_micros().max(1)) as u32).max(8);
    (((best_ms + slack) / frame_ms).ceil() as u32).clamp(2, most)
}

#[test]
fn frame_queue_is_short_for_interactive_use() {
    let interval = Duration::from_micros(16_666);
    assert_eq!(frame_window(5.0, interval), 2);
    assert_eq!(frame_window(45.0, interval), 4);
    assert_eq!(frame_window(750.0, interval), 8);
    // Slower rates keep their eight pictures.
    assert_eq!(frame_window(750.0, Duration::from_micros(66_666)), 8);
    // At 120 a second the same round trip needs twice the pictures.
    let fast = Duration::from_micros(8_333);
    assert_eq!(frame_window(2.0, fast), 2);
    assert_eq!(frame_window(45.0, fast), 7);
    assert_eq!(frame_window(100.0, fast), 14);
    assert_eq!(frame_window(750.0, fast), 16);
}
/// Files sent to the viewer at the same time.
const MAX_SENDING: usize = 4;

struct Flow {
    sent: VecDeque<(u32, Instant)>,
    acked: u32,
    /// Fastest send-to-acknowledge time seen lately, in milliseconds.
    best_ms: f32,
    best_since: Instant,
    /// A key or button went down or up: the screen is about to change.
    poked: Option<Instant>,
}

struct HostShared {
    flow: Mutex<Flow>,
    wake: Condvar,
    quality: AtomicU8,
    fps: AtomicU8,
    refresh: AtomicBool,
    /// The monitor the viewer asked for; 255 = no request.
    monitor: AtomicU8,
    sound: AtomicBool,
    /// Where the viewer last put the pointer: x in the high half, y in the low.
    last_mouse: AtomicU32,
    stop: Arc<AtomicBool>,
    tally: Arc<Tally>,
    on_file: Option<OnFile>,
}

impl HostShared {
    fn poke(&self) {
        self.flow.lock().unwrap().poked = Some(Instant::now());
        self.wake.notify_all();
    }

    /// A file has arrived here or has been taken from here.
    fn file_moved(&self, name: &str, taken: bool) {
        let count = if taken { &self.tally.files_out } else { &self.tally.files_in };
        count.fetch_add(1, Ordering::Relaxed);
        let named = self.tally.files_in.load(Ordering::Relaxed) + self.tally.files_out.load(Ordering::Relaxed);
        if named <= FILES_NAMED {
            if let Some(tell) = &self.on_file {
                tell(clean_name(name, 120), taken);
            }
        }
    }
}

/// What a session counts for the record of the computer that is controlled.
#[derive(Default)]
pub struct Tally {
    /// Files that arrived at this computer.
    pub files_in: AtomicU32,
    /// Files that were taken from it, in full or in part.
    pub files_out: AtomicU32,
}

/// Hears the name of each file that arrived (`false`) or was taken (`true`).
pub type OnFile = Arc<dyn Fn(String, bool) + Send + Sync>;

pub struct HostOptions {
    pub host_name: String,
    /// Upper limit for frames per second whatever the viewer asks for.
    pub max_fps: u8,
    pub tally: Arc<Tally>,
    pub on_file: Option<OnFile>,
}

/// File names a session reports one by one; beyond that only the count grows.
const FILES_NAMED: u32 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// The viewer said goodbye.
    PeerLeft,
    /// Stopped from this side.
    Stopped,
    /// The connection broke or the screen could not be captured.
    Failed,
}

/// Runs a session on the host until it ends. Blocks the calling thread.
#[allow(clippy::too_many_arguments)]
pub fn run_host_session(
    conn: Conn,
    mut source: Box<dyn ScreenSource>,
    sink: Box<dyn InputSink>,
    clipboard: Option<Box<dyn ClipboardPort>>,
    platform: Arc<dyn Platform>,
    opts: HostOptions,
    stop: Arc<AtomicBool>,
    on_peer_name: Box<dyn FnOnce(String) + Send>,
) -> EndReason {
    let Conn { reader, writer, closer, link } = conn;
    let out = Arc::new(Outbox { writer: Mutex::new(writer), urgent: AtomicUsize::new(0) });
    let clipboard = clipboard.map(|c| Arc::new(Mutex::new(c)));
    let shared = Arc::new(HostShared {
        flow: Mutex::new(Flow { sent: VecDeque::new(), acked: 0, best_ms: 50.0, best_since: Instant::now(), poked: None }),
        wake: Condvar::new(),
        quality: AtomicU8::new(1),
        fps: AtomicU8::new(30),
        refresh: AtomicBool::new(false),
        monitor: AtomicU8::new(255),
        sound: AtomicBool::new(false),
        last_mouse: AtomicU32::new(u32::MAX),
        stop: stop.clone(),
        tally: opts.tally.clone(),
        on_file: opts.on_file.clone(),
    });
    let peer_left = Arc::new(AtomicBool::new(false));

    let reader_thread = {
        let (shared, out, clipboard, peer_left, closer, platform) =
            (shared.clone(), out.clone(), clipboard.clone(), peer_left.clone(), closer.clone(), platform.clone());
        std::thread::spawn(move || {
            // Whatever happens in there, the session must not be left hanging.
            let read = std::panic::AssertUnwindSafe(|| host_reader(reader, sink, &shared, &out, clipboard, platform, on_peer_name, &peer_left));
            let _ = std::panic::catch_unwind(read);
            shared.stop.store(true, Ordering::SeqCst);
            shared.wake.notify_all();
            closer.close();
        })
    };

    let send = |m: Msg| -> io::Result<()> { out.send(&m) };
    let mut enc = Encoder::new();
    let mut next_id = 1u32;
    let mut announced = (0usize, 0usize);
    let mut last_change = Instant::now();
    let mut last_clip = Instant::now();
    let (mut q_hi, mut q_lo) = quality_range(1);
    let mut preset = 1u8;
    let mut q = q_hi;
    let mut waited = Duration::ZERO;
    let mut second = Instant::now();
    let mut hidden = false;
    // The earliest moment for the next picture, which keeps the frame rate.
    let mut next_frame = Instant::now();
    // For a screen that has to be asked: when it was last asked.
    let mut asked_at: Option<Instant> = None;
    let mut monitors_at: Option<Instant> = None;
    let mut monitors_told: (usize, Vec<MonitorInfo>) = (usize::MAX, Vec::new());
    let mut shapes: HashMap<u64, u32> = HashMap::new();
    let mut shape_shown: Option<u64> = None;
    let mut pointer_told: Option<(u16, u16)> = None;
    let mut pointer_at = Instant::now();
    let mut audio: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)> = None;
    let mut relayed = false;
    let mut check_path = Instant::now();

    let result: io::Result<()> = (|| {
        send(Msg::Info { features: platform.features() })?;
        while !stop.load(Ordering::SeqCst) {
            let fps = shared.fps.load(Ordering::Relaxed).clamp(1, opts.max_fps.max(1));
            let interval = Duration::from_micros(1_000_000 / fps as u64);
            let p = shared.quality.load(Ordering::Relaxed);
            if p != preset {
                preset = p;
                (q_hi, q_lo) = quality_range(p);
                q = q_hi;
            }

            // ── Things that go on whether or not the picture changes ──
            let wanted = shared.monitor.swap(255, Ordering::SeqCst);
            if wanted != 255 && wanted as usize != source.monitor() {
                source.select_monitor(wanted as usize);
                enc.force_full();
                monitors_at = None;
                shape_shown = None;
            }
            if monitors_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                monitors_at = Some(Instant::now());
                let mut list = source.monitors();
                list.truncate(MAX_MONITORS);
                let now = (source.monitor(), list);
                if now != monitors_told && !now.1.is_empty() {
                    send(Msg::Monitors { current: now.0 as u8, list: now.1.clone() })?;
                    monitors_told = now;
                }
            }
            if let Some(ptr) = source.pointer() {
                if shape_shown != Some(ptr.shape) {
                    shape_shown = Some(ptr.shape);
                    let id = match shapes.get(&ptr.shape) {
                        _ if ptr.shape == 0 => 0,
                        Some(id) => *id,
                        None => match source.pointer_image(ptr.shape).filter(valid_cursor) {
                            Some(image) => {
                                if shapes.len() >= 200 {
                                    shapes.clear();
                                }
                                // Numbers are never used twice, so the viewer may keep what it has.
                                let id = ptr.shape as u32 ^ (ptr.shape >> 32) as u32;
                                let id = if id == 0 || shapes.values().any(|v| *v == id) { next_free(&shapes) } else { id };
                                shapes.insert(ptr.shape, id);
                                let CursorImage { width, height, hot_x, hot_y, rgba } = image;
                                send(Msg::CursorShape { id, width, height, hot_x, hot_y, rgba })?;
                                id
                            }
                            None => 0,
                        },
                    };
                    send(Msg::Cursor { id })?;
                }
                // The pointer went somewhere the viewer did not send it:
                // someone at this computer is moving the mouse.
                let last = shared.last_mouse.load(Ordering::Relaxed);
                let (vx, vy) = ((last >> 16) as i32, (last & 0xffff) as i32);
                let apart = last == u32::MAX || (ptr.x as i32 - vx).abs() > 500 || (ptr.y as i32 - vy).abs() > 500;
                if apart && pointer_told != Some((ptr.x, ptr.y)) && pointer_at.elapsed() > Duration::from_millis(30) {
                    pointer_told = Some((ptr.x, ptr.y));
                    pointer_at = Instant::now();
                    send(Msg::Pointer { x: ptr.x, y: ptr.y })?;
                }
            }
            if let Some(clip) = &clipboard {
                if last_clip.elapsed() > Duration::from_millis(400) {
                    last_clip = Instant::now();
                    let changed = clip.lock().unwrap().changed();
                    if let Some(text) = changed {
                        if text.len() <= 1_000_000 {
                            send(Msg::Clipboard { text })?;
                        }
                    }
                }
            }
            let want_sound = shared.sound.load(Ordering::SeqCst);
            if audio.as_ref().is_some_and(|(_, t)| t.is_finished()) || (!want_sound && audio.is_some()) {
                if let Some((off, _)) = audio.take() {
                    off.store(true, Ordering::SeqCst);
                }
                if want_sound {
                    // The capture ended by itself: it was reported, do not try again.
                    shared.sound.store(false, Ordering::SeqCst);
                }
            } else if want_sound && audio.is_none() {
                let off = Arc::new(AtomicBool::new(false));
                let (platform, out, shared, off2) = (platform.clone(), out.clone(), shared.clone(), off.clone());
                audio = Some((off, std::thread::spawn(move || host_audio(&*platform, &out, &shared, &off2))));
            }

            // Relay throughput is limited. Bound the backlog while the
            // path is relayed, then restore normal pacing on direct UDP.
            if Instant::now() >= check_path {
                relayed = link.path() == PathKind::Relayed;
                check_path = Instant::now() + Duration::from_millis(250);
            }

            // ── Flow control: never queue pictures the network cannot carry ──
            let in_flight;
            let poked;
            {
                let mut flow = shared.flow.lock().unwrap();
                let allowed = if relayed { 2 } else { frame_window(flow.best_ms, interval) };
                if (next_id - 1).saturating_sub(flow.acked) >= allowed {
                    let t = Instant::now();
                    flow = shared.wake.wait_timeout(flow, Duration::from_millis(40)).unwrap().0;
                    waited += t.elapsed();
                    drop(flow);
                    continue;
                }
                in_flight = (next_id - 1).saturating_sub(flow.acked);
                poked = flow.poked;
            }
            if second.elapsed() >= Duration::from_secs(1) {
                // Lower the picture quality while the link is the bottleneck.
                if waited > Duration::from_millis(300) {
                    q = q.saturating_sub(8).max(q_lo);
                } else if waited < Duration::from_millis(40) {
                    q = (q + 4).min(q_hi);
                }
                waited = Duration::ZERO;
                second = Instant::now();
            }

            // ── Pacing ──
            let now = Instant::now();
            if now < next_frame {
                // Nothing can end this wait sooner, so it is a plain sleep.
                // A plain sleep is exact, while a wait with a time limit ends
                // on a tick of the system clock, about every 16 ms on
                // Windows: that alone would hold the rate under 64 pictures
                // a second.
                std::thread::sleep((next_frame - now).min(SLICE));
                continue;
            }
            let waits = source.waits();
            if !waits {
                // Each look at such a screen costs a whole picture, so it is
                // looked at once per frame time. After a key or a click a
                // change is both likely and awaited: then it is looked at a
                // few times more often, until the change shows or a frame
                // time has passed.
                let due = asked_at.is_none_or(|t| now >= t + interval);
                let again = asked_at.map_or(now, |t| t + interval / 3);
                let soon = poked.map(|t| (t + AFTER_INPUT).max(again));
                if !due && soon.is_none_or(|t| now < t) {
                    let until = asked_at.map_or(now, |t| t + interval);
                    let until = soon.map_or(until, |t| until.min(t));
                    // Exact sleeps again, short enough to hear of a key soon.
                    std::thread::sleep(until.saturating_duration_since(now).clamp(Duration::from_millis(1), HEAR_INPUT));
                    continue;
                }
                asked_at = Some(now);
            }

            let mut sent_now = false;
            if let Some(frame) = source.capture(if waits { SLICE } else { Duration::ZERO })? {
                if (frame.width, frame.height) != announced {
                    if frame.width == 0 || frame.height == 0 || frame.width > u16::MAX as usize || frame.height > u16::MAX as usize {
                        return Err(io::Error::other("unusable screen size"));
                    }
                    announced = (frame.width, frame.height);
                    send(Msg::Screen { width: frame.width as u32, height: frame.height as u32, host_name: opts.host_name.clone() })?;
                    enc.force_full();
                }
                if shared.refresh.swap(false, Ordering::SeqCst) {
                    enc.force_full();
                }
                let rects = enc.encode(frame.data, frame.width, frame.height, q);
                if !rects.is_empty() {
                    let at = Instant::now();
                    shared.flow.lock().unwrap().sent.push_back((next_id, at));
                    send(Msg::Frame { id: next_id, rects })?;
                    // A write blocked by a full socket also signals overload,
                    // even if the acknowledgement queue never fills.
                    waited += at.elapsed().saturating_sub(interval);
                    next_id += 1;
                    last_change = at;
                    // The next picture may follow one frame time after this
                    // one. After a quiet spell the clock starts anew, so the
                    // first change is shown at once and the second right
                    // behind it.
                    next_frame = at.max(next_frame + interval).min(at + interval);
                    sent_now = true;
                }
            }
            // The awaited change came, or it is not coming.
            if let Some(t) = poked {
                if sent_now || now.saturating_duration_since(t) > interval {
                    let mut flow = shared.flow.lock().unwrap();
                    if flow.poked == poked {
                        flow.poked = None;
                    }
                }
            }
            // The viewer is told when the screen cannot be seen, and when it is back.
            if source.hidden() != hidden {
                hidden = !hidden;
                send(Msg::Hidden { hidden })?;
            }
            // When the screen is calm, re-send blurry areas in sharp quality.
            if !sent_now && in_flight == 0 && enc.pending_refine() && last_change.elapsed() > Duration::from_millis(220) {
                let rects = enc.refine(if relayed { 128_000 } else { 520_000 });
                if !rects.is_empty() {
                    shared.flow.lock().unwrap().sent.push_back((next_id, Instant::now()));
                    send(Msg::Frame { id: next_id, rects })?;
                    next_id += 1;
                }
            }
        }
        Ok(())
    })();
    let failed = result.is_err();

    let left = peer_left.load(Ordering::SeqCst);
    if !left {
        let _ = send(Msg::Bye { reason: if failed { BYE_ERROR } else { BYE_HOST_STOPPED } });
    }
    stop.store(true, Ordering::SeqCst);
    if let Some((off, t)) = audio.take() {
        off.store(true, Ordering::SeqCst);
        let _ = t.join();
    }
    closer.close();
    let _ = reader_thread.join();
    if left {
        EndReason::PeerLeft
    } else if failed {
        EndReason::Failed
    } else {
        EndReason::Stopped
    }
}

fn valid_cursor(c: &CursorImage) -> bool {
    let (w, h) = (c.width as usize, c.height as usize);
    w > 0 && h > 0 && w <= MAX_CURSOR && h <= MAX_CURSOR && c.rgba.len() == w * h * 4
}

fn next_free(shapes: &HashMap<u64, u32>) -> u32 {
    (1..).find(|n| !shapes.values().any(|v| v == n)).unwrap_or(1)
}

/// Captures the sound of this computer and sends it, until told to stop.
fn host_audio(platform: &dyn Platform, out: &Outbox, shared: &HostShared, off: &AtomicBool) {
    let opened = platform.open_audio().ok().zip(audio::Encoder::new(audio::bitrate(shared.quality.load(Ordering::Relaxed))));
    let Some((mut source, mut enc)) = opened else {
        let _ = out.send(&Msg::Notice { code: NOTE_NO_SOUND });
        return;
    };
    let mut preset = shared.quality.load(Ordering::Relaxed);
    let mut pcm = Vec::new();
    let mut packets = Vec::new();
    while !off.load(Ordering::SeqCst) && !shared.stop.load(Ordering::SeqCst) {
        pcm.clear();
        if source.read(&mut pcm).is_err() {
            let _ = out.send(&Msg::Notice { code: NOTE_NO_SOUND });
            return;
        }
        let p = shared.quality.load(Ordering::Relaxed);
        if p != preset {
            preset = p;
            enc.set_bitrate(audio::bitrate(p));
        }
        // Sound that could not be sent in time is of no use later: after a
        // stall only the newest second is kept.
        let most = audio::RATE as usize * audio::CHANNELS;
        let from = pcm.len().saturating_sub(most);
        enc.push(&pcm[from - from % audio::CHANNELS..], &mut packets);
        for data in packets.drain(..) {
            if out.send(&Msg::Audio { data }).is_err() {
                return;
            }
        }
    }
}

/// Work with files, handed from the reading thread to a thread of its own.
enum FileJob {
    Offer { id: u32, name: String, size: u64 },
    Data { id: u32, data: Vec<u8> },
    End { id: u32, ok: bool },
    List { path: String },
}

fn host_files(jobs: Receiver<FileJob>, platform: &dyn Platform, out: &Outbox, shared: &HostShared) {
    let mut home: Option<Home> = None;
    let mut inbox = Inbox::new();
    let mut epoch = platform.files_epoch();
    let refuse = |id: u32| {
        let _ = out.send(&Msg::FileDone { id, ok: false, path: String::new() });
    };
    for job in jobs {
        // Another person has signed in: nothing goes on in the folders of
        // the one before, and unfinished files are dropped.
        let now = platform.files_epoch();
        if now != epoch {
            epoch = now;
            home = None;
            inbox = Inbox::new();
        }
        // Whose folders these are is settled when files are first touched.
        let fresh = matches!(job, FileJob::Offer { .. } | FileJob::List { .. });
        if fresh && !platform.files_allowed() {
            let _ = out.send(&Msg::Notice { code: NOTE_FILES_OFF });
            match job {
                FileJob::Offer { id, .. } => refuse(id),
                FileJob::List { path } => {
                    let _ = out.send(&Msg::FsListing { path, parent: String::new(), ok: false, entries: Vec::new() });
                }
                _ => {}
            }
            continue;
        }
        if fresh && home.is_none() {
            home = platform.files_enter();
        }
        match job {
            FileJob::Offer { id, name, size } => {
                let started = home.as_ref().and_then(|h| inbox.offer(&h.inbox, id, &name, size).ok());
                if started.is_none() {
                    refuse(id);
                }
            }
            FileJob::Data { id, data } => {
                if inbox.data(id, &data).is_err() {
                    refuse(id);
                }
            }
            FileJob::End { id, ok } => match inbox.end(id, ok) {
                Some(Ok(path)) => {
                    shared.file_moved(&path.file_name().unwrap_or_default().to_string_lossy(), false);
                    let _ = out.send(&Msg::FileDone { id, ok: true, path: path.display().to_string() });
                }
                Some(Err(_)) => refuse(id),
                None => {}
            },
            FileJob::List { path } => {
                let listed = home.as_ref().and_then(|h| files::list(&path, h).ok());
                let msg = match listed {
                    Some((parent, entries)) => Msg::FsListing { path, parent, ok: true, entries },
                    None => Msg::FsListing { path, parent: String::new(), ok: false, entries: Vec::new() },
                };
                let _ = out.send(&msg);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn host_reader(
    mut reader: SecureReader,
    mut sink: Box<dyn InputSink>,
    shared: &Arc<HostShared>,
    out: &Arc<Outbox>,
    clipboard: Option<Arc<Mutex<Box<dyn ClipboardPort>>>>,
    platform: Arc<dyn Platform>,
    on_peer_name: Box<dyn FnOnce(String) + Send>,
    peer_left: &AtomicBool,
) {
    let mut on_peer_name = Some(on_peer_name);
    // Files are written by a thread of their own, so that a slow disk or a
    // folder on the network does not hold up the mouse and the keyboard.
    let mut jobs: Option<SyncSender<FileJob>> = None;
    let mut job = |j: FileJob| {
        let tx = jobs.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel(16);
            let (platform, out, shared) = (platform.clone(), out.clone(), shared.clone());
            std::thread::spawn(move || host_files(rx, &*platform, &out, &shared));
            tx
        });
        let _ = tx.send(j);
    };
    // Files on their way to the viewer, by number, with their stop switches.
    let sending: Arc<Mutex<HashMap<u32, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    loop {
        let msg = match reader.recv().and_then(|b| Msg::decode(&b)) {
            Ok(m) => m,
            Err(_) => break,
        };
        match msg {
            Msg::Hello { name } => {
                if let Some(f) = on_peer_name.take() {
                    f(clean_name(&name, 64));
                }
            }
            Msg::Ack { id } => {
                let mut flow = shared.flow.lock().unwrap();
                // Only pictures that were sent can be acknowledged.
                if flow.sent.back().is_none_or(|(newest, _)| id > *newest) {
                    continue;
                }
                while let Some((sid, at)) = flow.sent.front().copied() {
                    if sid > id {
                        break;
                    }
                    flow.sent.pop_front();
                    if sid == id {
                        let ms = at.elapsed().as_secs_f32() * 1000.0;
                        if ms < flow.best_ms || flow.best_since.elapsed() > Duration::from_secs(10) {
                            flow.best_ms = ms;
                            flow.best_since = Instant::now();
                        }
                    }
                }
                flow.acked = flow.acked.max(id);
                drop(flow);
                shared.wake.notify_all();
            }
            Msg::Ping { t } => {
                if out.send(&Msg::Pong { t }).is_err() {
                    break;
                }
            }
            Msg::Mouse { x, y } => {
                shared.last_mouse.store((x as u32) << 16 | y as u32, Ordering::Relaxed);
                sink.mouse_move(x, y)
            }
            Msg::Button { button, down } => {
                sink.button(button, down);
                shared.poke();
            }
            Msg::Wheel { dx, dy } => {
                sink.wheel(dx, dy);
                shared.poke();
            }
            Msg::Key { code, down } => {
                sink.key(code, down);
                shared.poke();
            }
            Msg::Text { text } => {
                if text.len() <= 4096 {
                    sink.text(&text);
                    shared.poke();
                }
            }
            Msg::ReleaseAll => sink.release_all(),
            Msg::Clipboard { text } => {
                if let Some(c) = &clipboard {
                    if text.len() <= 1_000_000 {
                        c.lock().unwrap().set(&text);
                    }
                }
            }
            Msg::Settings { quality, fps } => {
                shared.quality.store(quality.min(2), Ordering::Relaxed);
                shared.fps.store(fps.clamp(1, MAX_FPS), Ordering::Relaxed);
            }
            Msg::Refresh => shared.refresh.store(true, Ordering::SeqCst),
            Msg::SelectMonitor { index } => {
                if (index as usize) < MAX_MONITORS {
                    shared.monitor.store(index, Ordering::SeqCst);
                    shared.wake.notify_all();
                }
            }
            Msg::Sas => {
                if !platform.sas() && out.send(&Msg::Notice { code: NOTE_NO_SAS }).is_err() {
                    break;
                }
            }
            Msg::Sound { on } => shared.sound.store(on, Ordering::SeqCst),
            Msg::FileOffer { id, name, size } => job(FileJob::Offer { id, name, size }),
            Msg::FileData { id, data } => job(FileJob::Data { id, data }),
            Msg::FileEnd { id, ok } => job(FileJob::End { id, ok }),
            Msg::FsList { path } => job(FileJob::List { path }),
            Msg::FsGet { id, path } => {
                let mut map = sending.lock().unwrap();
                if map.len() >= MAX_SENDING || map.contains_key(&id) {
                    let _ = out.send(&Msg::FileEnd { id, ok: false });
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                map.insert(id, cancel.clone());
                drop(map);
                let (platform, out, shared, sending) = (platform.clone(), out.clone(), shared.clone(), sending.clone());
                std::thread::spawn(move || {
                    // The thread takes the rights of the person signed in
                    // here before it opens anything.
                    let allowed = platform.files_allowed() && platform.files_enter().is_some();
                    let result = if allowed {
                        let stop = &shared.stop;
                        let mut gone = false;
                        let mut began = false;
                        let sent = files::local_path(&path).and_then(|local| {
                            files::send_file(
                                &local,
                                id,
                                &cancel,
                                &mut |m| {
                                    if stop.load(Ordering::SeqCst) {
                                        return Err(io::Error::other("the session ended"));
                                    }
                                    began |= matches!(m, Msg::FileData { .. });
                                    out.send_bulk(&m).inspect_err(|_| gone = true)
                                },
                                &mut |_, _| {},
                            )
                        });
                        // Whatever went of the file counts as taken.
                        if began || sent.is_ok() {
                            shared.file_moved(&Path::new(&path).file_name().unwrap_or_default().to_string_lossy(), true);
                        }
                        sent.map_err(|e| (e, gone))
                    } else {
                        let _ = out.send(&Msg::Notice { code: NOTE_FILES_OFF });
                        Err((io::Error::other("files are off"), false))
                    };
                    // A file that could not even be opened was never offered:
                    // the viewer still has to hear that it will not come.
                    if let Err((_, false)) = result {
                        let _ = out.send(&Msg::FileEnd { id, ok: false });
                    }
                    sending.lock().unwrap().remove(&id);
                });
            }
            Msg::FileDone { id, ok, .. } => {
                // The viewer does not want the rest of this file.
                if !ok {
                    if let Some(c) = sending.lock().unwrap().get(&id) {
                        c.store(true, Ordering::SeqCst);
                    }
                }
            }
            Msg::Bye { .. } => {
                peer_left.store(true, Ordering::SeqCst);
                break;
            }
            // Messages only a host may send are ignored when a viewer sends them.
            Msg::Screen { .. }
            | Msg::Frame { .. }
            | Msg::Pong { .. }
            | Msg::Hidden { .. }
            | Msg::Monitors { .. }
            | Msg::CursorShape { .. }
            | Msg::Cursor { .. }
            | Msg::Pointer { .. }
            | Msg::Audio { .. }
            | Msg::FsListing { .. }
            | Msg::Info { .. }
            | Msg::Notice { .. } => {}
        }
    }
    for c in sending.lock().unwrap().values() {
        c.store(true, Ordering::SeqCst);
    }
    // Never leave a key or button held down on the controlled computer.
    sink.release_all();
}

// ──────────────────────────── viewer side ────────────────────────────

/// A decoded piece of the remote screen, RGBA.
pub struct Patch {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub enum ViewerEvent {
    Screen {
        width: usize,
        height: usize,
        host_name: String,
    },
    Patches(Vec<Patch>),
    /// The host cannot see its screen for now (`true`) or sees it again.
    Hidden(bool),
    Monitors {
        current: usize,
        list: Vec<MonitorInfo>,
    },
    CursorShape {
        id: u32,
        image: CursorImage,
    },
    /// The pointer there looks like the picture with this number; 0 = not shown.
    Cursor(u32),
    /// Someone at the host moved the pointer.
    Pointer {
        x: u16,
        y: u16,
    },
    Info {
        features: u32,
    },
    Notice(u8),
    Listing {
        path: String,
        parent: String,
        ok: bool,
        entries: Vec<FsEntry>,
    },
    Clipboard(String),
    /// The session is over; the byte says why (`BYE_*`), `None` for a lost link.
    Closed(Option<u8>),
}

#[derive(Default)]
pub struct ViewerStats {
    /// Round trip to the host and back, microseconds (0 = not measured yet).
    pub rtt_us: AtomicU32,
    pub frames: AtomicU32,
    pub bytes: AtomicU64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferState {
    Running,
    /// Done; the text says where the file is now.
    Saved(String),
    Failed,
}

/// A file on its way, for the list the viewer shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub id: u32,
    /// To the other computer (`true`) or from it.
    pub up: bool,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub state: TransferState,
}

#[derive(Default)]
struct Transfers {
    list: Vec<Transfer>,
    cancels: HashMap<u32, Arc<AtomicBool>>,
    /// Files asked from the host and not yet offered by it.
    wanted: HashSet<u32>,
    next_id: u32,
    /// Bumped on every change, so the window knows when to draw again.
    version: u64,
}

impl Transfers {
    fn update(&mut self, id: u32, up: bool, f: impl FnOnce(&mut Transfer)) {
        if let Some(t) = self.list.iter_mut().find(|t| t.id == id && t.up == up) {
            f(t);
            self.version += 1;
        }
    }
}

/// What the reading thread has for the window. The thread never waits for
/// the window with anything but pictures, so sound and files keep going
/// while the window is minimised and draws nothing.
struct EventQueue {
    state: Mutex<Queued>,
    room: Condvar,
}

#[derive(Default)]
struct Queued {
    /// Events in order; a picture carries the number to acknowledge.
    list: VecDeque<(ViewerEvent, Option<u32>)>,
    pictures: usize,
    /// Memory held by the events that are not pictures of the screen.
    bytes: usize,
}

/// Roughly the memory an event holds while it waits for the window.
fn weight(event: &ViewerEvent) -> usize {
    match event {
        ViewerEvent::Clipboard(text) => text.len(),
        ViewerEvent::CursorShape { image, .. } => image.rgba.len(),
        ViewerEvent::Listing { path, parent, entries, .. } => {
            path.len() + parent.len() + entries.iter().map(|e| e.name.len() + e.path.len() + 32).sum::<usize>()
        }
        _ => 0,
    }
}

/// Pictures that may wait for the window. A legacy host sends up to forty
/// without hearing back, so only a broken one ever gets here; it is then
/// simply not read from until the window catches up.
const MAX_QUEUED_PICTURES: usize = 48;
/// Other events that may wait for the window. Far more than an honest host
/// produces; beyond this the session is given up.
const MAX_QUEUED_EVENTS: usize = 4096;

impl EventQueue {
    /// False if the event cannot be taken and the session should end.
    fn push(&self, event: ViewerEvent, ack: Option<u32>, closed: &AtomicBool) -> bool {
        let mut q = self.state.lock().unwrap();
        if ack.is_some() {
            while q.pictures >= MAX_QUEUED_PICTURES {
                if closed.load(Ordering::SeqCst) {
                    return false;
                }
                q = self.room.wait_timeout(q, Duration::from_millis(100)).unwrap().0;
            }
            q.pictures += 1;
        } else {
            // Of some things only the newest is of any use.
            let newest_only = matches!(
                (q.list.back(), &event),
                (Some((ViewerEvent::Pointer { .. }, _)), ViewerEvent::Pointer { .. })
                    | (Some((ViewerEvent::Cursor(_), _)), ViewerEvent::Cursor(_))
                    | (Some((ViewerEvent::Clipboard(_), _)), ViewerEvent::Clipboard(_))
            );
            if newest_only {
                if let Some((old, _)) = q.list.pop_back() {
                    q.bytes = q.bytes.saturating_sub(weight(&old));
                }
            }
            let full = q.list.len() >= MAX_QUEUED_EVENTS || q.bytes + weight(&event) > MAX_QUEUED_BYTES;
            if full && !matches!(event, ViewerEvent::Closed(_)) {
                return false;
            }
            q.bytes += weight(&event);
        }
        q.list.push_back((event, ack));
        true
    }

    fn take(&self) -> VecDeque<(ViewerEvent, Option<u32>)> {
        let mut q = self.state.lock().unwrap();
        q.pictures = 0;
        q.bytes = 0;
        let list = std::mem::take(&mut q.list);
        drop(q);
        self.room.notify_all();
        list
    }
}

enum Out {
    Now(Msg),
    /// A piece of a file waits in the slow lane.
    Bulk,
}

pub struct ViewerSession {
    pub link: Link,
    tx: Sender<Out>,
    bulk: SyncSender<Msg>,
    events: Arc<EventQueue>,
    pub stats: Arc<ViewerStats>,
    /// Decoded sound of the other computer, waiting to be played.
    pub sound: Arc<Mutex<audio::PlayBuffer>>,
    transfers: Arc<Mutex<Transfers>>,
    inbox: Arc<Mutex<Inbox>>,
    notify: Arc<dyn Fn() + Send + Sync>,
    closer: Closer,
    closed: Arc<AtomicBool>,
}

impl ViewerSession {
    /// `notify` is called from a worker thread whenever new events are ready.
    /// Files asked from the other computer are saved into `downloads`.
    pub fn start(conn: Conn, my_name: String, downloads: PathBuf, notify: Arc<dyn Fn() + Send + Sync>) -> ViewerSession {
        let Conn { reader, writer, closer, link } = conn;
        let (tx, rx) = mpsc::channel::<Out>();
        let (bulk, bulk_rx) = mpsc::sync_channel::<Msg>(1);
        let events = Arc::new(EventQueue { state: Mutex::new(Queued::default()), room: Condvar::new() });
        let stats = Arc::new(ViewerStats::default());
        let closed = Arc::new(AtomicBool::new(false));
        let sound = Arc::new(Mutex::new(audio::PlayBuffer::new()));
        let transfers = Arc::new(Mutex::new(Transfers { next_id: 1, ..Default::default() }));
        let inbox = Arc::new(Mutex::new(Inbox::new()));
        let started = Instant::now();

        let _ = tx.send(Out::Now(Msg::Hello { name: my_name }));
        {
            let (closer, closed) = (closer.clone(), closed.clone());
            std::thread::spawn(move || {
                viewer_writer(writer, rx, bulk_rx, started);
                closed.store(true, Ordering::SeqCst);
                closer.close();
            });
        }
        {
            let (tx, stats, closer, closed, notify, events) =
                (tx.clone(), stats.clone(), closer.clone(), closed.clone(), notify.clone(), events.clone());
            let ctx = ReaderCtx { sound: sound.clone(), transfers: transfers.clone(), inbox: inbox.clone(), downloads, closed: closed.clone() };
            std::thread::spawn(move || {
                let why = viewer_reader(reader, &tx, &events, &stats, &*notify, started, &ctx);
                closed.store(true, Ordering::SeqCst);
                // Whatever was still on its way will not arrive.
                {
                    let mut t = ctx.transfers.lock().unwrap();
                    for c in t.cancels.values() {
                        c.store(true, Ordering::SeqCst);
                    }
                    for x in t.list.iter_mut().filter(|x| x.state == TransferState::Running) {
                        x.state = TransferState::Failed;
                    }
                    t.version += 1;
                }
                events.push(ViewerEvent::Closed(why), None, &closed);
                notify();
                closer.close();
            });
        }
        ViewerSession { link, tx, bulk, events, stats, sound, transfers, inbox, notify, closer, closed }
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.tx.send(Out::Now(msg));
    }

    /// Events that arrived since the previous call. Taking a picture here
    /// is what tells the host that it was shown: a window that stops asking
    /// stops the flow of pictures, and nothing else.
    pub fn poll(&self) -> Vec<ViewerEvent> {
        let mut out = Vec::new();
        for (event, ack) in self.events.take() {
            if let Some(id) = ack {
                self.stats.frames.fetch_add(1, Ordering::Relaxed);
                let _ = self.tx.send(Out::Now(Msg::Ack { id }));
            }
            out.push(event);
        }
        out
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Sends a file of this computer to the other one. Returns the number
    /// the transfer goes by in `transfers`.
    pub fn upload(&self, path: PathBuf) -> u32 {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let cancel = Arc::new(AtomicBool::new(false));
        let id = {
            let mut t = self.transfers.lock().unwrap();
            let id = t.next_id;
            t.next_id += 1;
            t.list.push(Transfer { id, up: true, name, size, done: 0, state: TransferState::Running });
            t.cancels.insert(id, cancel.clone());
            t.version += 1;
            id
        };
        let (tx, bulk, transfers, notify) = (self.tx.clone(), self.bulk.clone(), self.transfers.clone(), self.notify.clone());
        std::thread::spawn(move || {
            let mut last = Instant::now();
            let sent = files::send_file(
                &path,
                id,
                &cancel,
                &mut |m| {
                    // The slow lane holds one piece; the writer takes it when
                    // nothing more pressing waits.
                    bulk.send(m).map_err(|_| io::Error::other("the session ended"))?;
                    tx.send(Out::Bulk).map_err(|_| io::Error::other("the session ended"))
                },
                &mut |done, _| {
                    if last.elapsed() > Duration::from_millis(100) {
                        last = Instant::now();
                        transfers.lock().unwrap().update(id, true, |t| t.done = done);
                        notify();
                    }
                },
            );
            let mut t = transfers.lock().unwrap();
            t.cancels.remove(&id);
            // Sent in full: the other side now says where it put the file.
            t.update(id, true, |t| match sent {
                Ok(()) => t.done = t.size,
                Err(_) => t.state = TransferState::Failed,
            });
            drop(t);
            notify();
        });
        id
    }

    /// Asks the other computer for the file at `path` there.
    pub fn download(&self, path: String, name: String, size: u64) -> u32 {
        let id = {
            let mut t = self.transfers.lock().unwrap();
            let id = t.next_id;
            t.next_id += 1;
            t.list.push(Transfer { id, up: false, name, size, done: 0, state: TransferState::Running });
            t.wanted.insert(id);
            t.version += 1;
            id
        };
        self.send(Msg::FsGet { id, path });
        id
    }

    /// Stops a transfer that is still running.
    pub fn cancel(&self, id: u32, up: bool) {
        let mut t = self.transfers.lock().unwrap();
        if up {
            // A file that has gone in full cannot be called back.
            let Some(c) = t.cancels.get(&id) else { return };
            c.store(true, Ordering::SeqCst);
        } else {
            t.wanted.remove(&id);
            self.inbox.lock().unwrap().cancel(id);
            self.send(Msg::FileDone { id, ok: false, path: String::new() });
        }
        t.update(id, up, |t| {
            if t.state == TransferState::Running {
                t.state = TransferState::Failed;
            }
        });
    }

    /// The files that are or were on their way, and a number that changes
    /// whenever the list does.
    pub fn transfers(&self) -> (u64, Vec<Transfer>) {
        let t = self.transfers.lock().unwrap();
        (t.version, t.list.clone())
    }

    /// Takes finished transfers off the list.
    pub fn forget_finished(&self) {
        let mut t = self.transfers.lock().unwrap();
        t.list.retain(|x| x.state == TransferState::Running);
        t.version += 1;
    }

    /// Says goodbye and closes the connection.
    pub fn close(&self) {
        let _ = self.tx.send(Out::Now(Msg::Bye { reason: BYE_USER }));
        let closer = self.closer.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            closer.close();
        });
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.events.room.notify_all();
        self.closer.close();
    }
}

fn viewer_writer(mut writer: SecureWriter, rx: Receiver<Out>, bulk: Receiver<Msg>, started: Instant) {
    const PING_EVERY: Duration = Duration::from_secs(2);
    let mut held: Option<Msg> = None;
    let mut last_ping = Instant::now();
    // Pieces of files whose turn has been announced.
    let mut bulk_due = 0usize;
    loop {
        // A ping goes out every two seconds whatever else is being sent: the
        // host answers each one, so both sides notice a dead link.
        let msg = if last_ping.elapsed() >= PING_EVERY {
            last_ping = Instant::now();
            Msg::Ping { t: started.elapsed().as_micros() as u64 }
        } else if let Some(m) = held.take() {
            m
        } else {
            // What the person does goes first; a piece of a file is sent
            // only when nothing else waits.
            let next = match rx.try_recv() {
                Ok(o) => Some(o),
                Err(mpsc::TryRecvError::Disconnected) => return,
                Err(mpsc::TryRecvError::Empty) if bulk_due > 0 => None,
                Err(mpsc::TryRecvError::Empty) => match rx.recv_timeout(PING_EVERY.saturating_sub(last_ping.elapsed())) {
                    Ok(o) => Some(o),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            match next {
                Some(Out::Now(m)) => m,
                Some(Out::Bulk) => {
                    bulk_due += 1;
                    continue;
                }
                None => {
                    bulk_due -= 1;
                    match bulk.try_recv() {
                        Ok(m) => m,
                        Err(_) => continue,
                    }
                }
            }
        };
        // Of several queued pointer moves only the last one matters.
        let msg = if let Msg::Mouse { .. } = msg {
            let mut last = msg;
            loop {
                match rx.try_recv() {
                    Ok(Out::Now(m @ Msg::Mouse { .. })) => last = m,
                    Ok(Out::Now(other)) => {
                        held = Some(other);
                        break;
                    }
                    Ok(Out::Bulk) => bulk_due += 1,
                    Err(_) => break,
                }
            }
            last
        } else {
            msg
        };
        let bye = matches!(msg, Msg::Bye { .. });
        if writer.send(&msg.encode()).is_err() || bye {
            return;
        }
    }
}

struct ReaderCtx {
    sound: Arc<Mutex<audio::PlayBuffer>>,
    transfers: Arc<Mutex<Transfers>>,
    inbox: Arc<Mutex<Inbox>>,
    downloads: PathBuf,
    closed: Arc<AtomicBool>,
}

/// The largest remote screen a viewer takes on, in pixels: beyond an 8K
/// monitor there is only waste of memory.
const MAX_SCREEN_PIXELS: usize = 40_000_000;
/// The longest clipboard text and folder listing a viewer takes from a host.
const MAX_CLIPBOARD_BYTES: usize = 1_000_000;
const MAX_LISTING_BYTES: usize = 4 * 1024 * 1024;
/// Text and pictures of pointers that may wait for the window, in bytes.
const MAX_QUEUED_BYTES: usize = 48 * 1024 * 1024;

fn viewer_reader(
    mut reader: SecureReader,
    tx: &Sender<Out>,
    events: &EventQueue,
    stats: &ViewerStats,
    notify: &(dyn Fn() + Send + Sync),
    started: Instant,
    ctx: &ReaderCtx,
) -> Option<u8> {
    let mut size = (0usize, 0usize);
    let mut decoder: Option<audio::Decoder> = None;
    let mut pcm = Vec::new();
    let mut shapes: HashSet<u32> = HashSet::new();
    let mut progress_at = Instant::now();
    let send = |m: Msg| {
        let _ = tx.send(Out::Now(m));
    };
    send(Msg::Ping { t: started.elapsed().as_micros() as u64 });
    loop {
        let buf = match reader.recv() {
            Ok(b) => b,
            Err(_) => return None,
        };
        stats.bytes.store(reader.received, Ordering::Relaxed);
        let msg = match Msg::decode(&buf) {
            Ok(m) => m,
            Err(_) => return Some(BYE_ERROR),
        };
        let event = match msg {
            Msg::Screen { width, height, host_name } => {
                let (w, h) = (width as usize, height as usize);
                if w == 0 || h == 0 || w > 16384 || h > 16384 || w * h > MAX_SCREEN_PIXELS {
                    return Some(BYE_ERROR);
                }
                size = (w, h);
                ViewerEvent::Screen { width: w, height: h, host_name: clean_name(&host_name, 64) }
            }
            Msg::Frame { id, rects } => {
                let fits = |r: &EncRect| r.w > 0 && r.h > 0 && r.x as usize + r.w as usize <= size.0 && r.y as usize + r.h as usize <= size.1;
                // An honest host sends every part of the screen once at
                // most; more than that is an attempt on this computer's memory.
                let area: usize = rects.iter().map(|r| r.w as usize * r.h as usize).sum();
                if !rects.iter().all(fits) || area > size.0 * size.1 * 2 {
                    return Some(BYE_ERROR);
                }
                let decoded = match decode_rects(&rects) {
                    Ok(d) => d,
                    Err(_) => return Some(BYE_ERROR),
                };
                let patches = rects
                    .iter()
                    .zip(decoded)
                    .map(|(r, rgba)| Patch { x: r.x as usize, y: r.y as usize, w: r.w as usize, h: r.h as usize, rgba })
                    .collect();
                // The acknowledgement goes out when the window takes the
                // picture: while it is not drawing, the host hears nothing
                // and stops sending pictures.
                if !events.push(ViewerEvent::Patches(patches), Some(id), &ctx.closed) {
                    return None;
                }
                notify();
                continue;
            }
            Msg::Pong { t } => {
                let now = started.elapsed().as_micros() as u64;
                stats.rtt_us.store(now.saturating_sub(t).clamp(1, u32::MAX as u64) as u32, Ordering::Relaxed);
                continue;
            }
            Msg::Hidden { hidden } => ViewerEvent::Hidden(hidden),
            Msg::Monitors { current, list } => ViewerEvent::Monitors { current: current as usize, list },
            Msg::CursorShape { id, width, height, hot_x, hot_y, rgba } => {
                // A host that keeps inventing pointers is not a reason to run out of memory.
                if shapes.len() >= 512 || id == 0 {
                    continue;
                }
                shapes.insert(id);
                ViewerEvent::CursorShape { id, image: CursorImage { width, height, hot_x: hot_x.min(width - 1), hot_y: hot_y.min(height - 1), rgba } }
            }
            Msg::Cursor { id } => ViewerEvent::Cursor(id),
            Msg::Pointer { x, y } => ViewerEvent::Pointer { x, y },
            Msg::Audio { data } => {
                if decoder.is_none() {
                    decoder = audio::Decoder::new();
                }
                if let Some(d) = &mut decoder {
                    pcm.clear();
                    if d.decode(&data, &mut pcm) {
                        ctx.sound.lock().unwrap().push(&pcm);
                    }
                }
                continue;
            }
            Msg::Info { features } => ViewerEvent::Info { features },
            Msg::Notice { code } => ViewerEvent::Notice(code),
            Msg::FsListing { path, parent, ok, mut entries } => {
                if buf.len() > MAX_LISTING_BYTES {
                    continue;
                }
                entries.truncate(files::MAX_ENTRIES);
                ViewerEvent::Listing { path, parent, ok, entries }
            }
            Msg::Clipboard { text } => {
                if text.len() > MAX_CLIPBOARD_BYTES {
                    continue;
                }
                ViewerEvent::Clipboard(text)
            }
            Msg::FileOffer { id, name, size } => {
                // Only files this side asked for are taken, under the name
                // the person saw and chose, and not far larger than listed.
                let mut t = ctx.transfers.lock().unwrap();
                let asked = t.list.iter().find(|x| x.id == id && !x.up).map(|x| (x.name.clone(), x.size));
                let (name, listed) = asked.unwrap_or((name, size));
                let too_large = size > listed.saturating_mul(2).saturating_add(64 << 20);
                if !t.wanted.remove(&id) || too_large {
                    t.update(id, false, |t| t.state = TransferState::Failed);
                    drop(t);
                    send(Msg::FileDone { id, ok: false, path: String::new() });
                    notify();
                    continue;
                }
                match ctx.inbox.lock().unwrap().offer(&ctx.downloads, id, &name, size) {
                    Ok(shown) => t.update(id, false, |t| {
                        t.name = shown;
                        t.size = size;
                    }),
                    Err(_) => {
                        t.update(id, false, |t| t.state = TransferState::Failed);
                        send(Msg::FileDone { id, ok: false, path: String::new() });
                    }
                }
                drop(t);
                notify();
                continue;
            }
            Msg::FileData { id, data } => {
                let got = ctx.inbox.lock().unwrap().data(id, &data);
                match got {
                    Ok(Some(done)) => {
                        if progress_at.elapsed() > Duration::from_millis(100) {
                            progress_at = Instant::now();
                            ctx.transfers.lock().unwrap().update(id, false, |t| t.done = done);
                            notify();
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        ctx.transfers.lock().unwrap().update(id, false, |t| t.state = TransferState::Failed);
                        send(Msg::FileDone { id, ok: false, path: String::new() });
                        notify();
                    }
                }
                continue;
            }
            Msg::FileEnd { id, ok } => {
                let ended = ctx.inbox.lock().unwrap().end(id, ok);
                let mut t = ctx.transfers.lock().unwrap();
                // The end of a file that was asked for but never offered:
                // the host could not open it.
                let never_came = t.wanted.remove(&id);
                match ended {
                    Some(Ok(path)) => t.update(id, false, |t| {
                        t.done = t.size;
                        t.state = TransferState::Saved(path.display().to_string());
                    }),
                    Some(Err(_)) => t.update(id, false, |t| t.state = TransferState::Failed),
                    None if never_came => t.update(id, false, |t| t.state = TransferState::Failed),
                    None => {}
                }
                drop(t);
                notify();
                continue;
            }
            Msg::FileDone { id, ok, path } => {
                // The host's word on a file sent to it.
                let mut t = ctx.transfers.lock().unwrap();
                if !ok {
                    if let Some(c) = t.cancels.get(&id) {
                        c.store(true, Ordering::SeqCst);
                    }
                }
                t.update(id, true, |t| {
                    t.state = if ok { TransferState::Saved(clean_name(&path, 400)) } else { TransferState::Failed };
                });
                drop(t);
                notify();
                continue;
            }
            Msg::Bye { reason } => return Some(reason),
            _ => continue,
        };
        if !events.push(event, None, &ctx.closed) {
            return Some(BYE_ERROR);
        }
        notify();
    }
}
