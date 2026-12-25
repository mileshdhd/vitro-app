//! Network side of attended app spaces. This protocol never gives a packet
//! to the native desktop dispatcher. Connections enter here after the host
//! verifies a separate room password and approves the participant.
use crate::{
    codec,
    files::{Home, Inbox},
    msg::Msg,
    room::{self, Command, Picture, Room, Snapshot, CAPS, CAP_FILES, MAX_CATALOG},
    session::{Closer, Conn, Link, Platform},
    wire::bad,
};
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, SyncSender},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const STATE: u8 = 1;
const IMAGE: u8 = 2;
const ACTION: u8 = 3;
const INPUT: u8 = 4;
const ACK: u8 = 5;
const HEARTBEAT: u8 = 6;
const GHOST: u8 = 7;
/// A file that a guest dropped on its window. Only between a host and a
/// guest that both told [`CAP_FILES`]: version 0.10 ends the connection on it.
const FILE: u8 = 8;
// What a packet of a file is. From the guest: the offer, a piece, the end.
// From the host: how much has arrived, and what became of the file.
const F_OFFER: u8 = 1;
const F_PIECE: u8 = 2;
const F_END: u8 = 3;
const F_HAVE: u8 = 4;
const F_DONE: u8 = 5;
/// One piece of a file. Small, so that a key press never waits long behind one.
const PIECE: usize = 16 * 1024;
/// How far a guest sends ahead of the word that the pieces are written.
/// It bounds what a slow link has to carry before the next move of the mouse.
const AHEAD: u64 = 6 * PIECE as u64;
/// The files of one drop.
pub const MAX_DROP: usize = 32;
const PULSE: Duration = Duration::from_secs(2);
const VIEW_BYTES: usize = 6 * 1024 * 1024;
const COMMAND_BYTES: usize = 8192;
// The largest packet of a guest: a piece of a file with its head.
const GUEST_BYTES: usize = PIECE + 64;
// The state of a room with the long list of programs and windows.
const STATE_BYTES: usize = 24 * 1024;

fn sequence(buf: &[u8]) -> io::Result<u64> {
    Ok(u64::from_le_bytes(buf.get(1..9).ok_or_else(|| bad("missing revision"))?.try_into().unwrap()))
}

/// Either network worker or the room owner can end a connection. Interrupt
/// both halves once, including a writer stalled on a slow network.
#[derive(Clone)]
struct Disconnected {
    closed: Arc<AtomicBool>,
    interrupt: Closer,
}

impl Disconnected {
    fn new(link: Link, closer: Closer) -> Self {
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let interrupt = Closer(Arc::new(move || {
            if !flag.swap(true, Ordering::AcqRel) {
                match &link {
                    Link::Tcp => closer.close(),
                    // Rooms have no final desktop Bye to flush. Interrupt the
                    // QUIC connection directly without the desktop grace period.
                    #[cfg(feature = "internet")]
                    Link::Auto(conn) => {
                        conn.close(0u8.into(), b"done");
                    }
                }
            }
        }));
        Self { closed, interrupt }
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Drop for Disconnected {
    fn drop(&mut self) {
        self.interrupt.close();
    }
}

struct Leave(Arc<Room>, u64);
impl Drop for Leave {
    fn drop(&mut self) {
        self.0.remove(self.1);
    }
}

/// The way of a room to the folders of this computer.
#[derive(Clone)]
pub struct Door {
    /// Says whether files may be taken now and where they go.
    pub platform: Arc<dyn Platform>,
    /// Hears the name of every file that has arrived.
    pub arrived: Arc<dyn Fn(String) + Send + Sync>,
}

/// What became of a file that a guest sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It did not arrive whole or could not be written.
    Failed = 0,
    /// It lies in the folder for received files.
    Kept = 1,
    /// The person at the host does not take files.
    Refused = 3,
}

/// Packets for one member that do not come from the loop that sends the
/// pictures. That loop owns the connection and sends them on.
type Replies = Arc<Mutex<VecDeque<Vec<u8>>>>;

fn file_packet(kind: u8, id: u32, body: &[u8]) -> Vec<u8> {
    let mut packet = vec![FILE, kind];
    packet.extend(id.to_le_bytes());
    packet.extend(body);
    packet
}

/// The head of an offer: the view it was dropped on, the place, how many
/// files of the same drop follow, the size. The name comes after it.
struct Offer {
    revision: u64,
    at: (u16, u16),
    left: u16,
    size: u64,
    name: String,
}

impl Offer {
    const HEAD: usize = 22;

    fn encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(Self::HEAD + self.name.len());
        body.extend(self.revision.to_le_bytes());
        body.extend(self.at.0.to_le_bytes());
        body.extend(self.at.1.to_le_bytes());
        body.extend(self.left.to_le_bytes());
        body.extend(self.size.to_le_bytes());
        body.extend(self.name.as_bytes());
        body
    }

    fn decode(body: &[u8]) -> Option<Self> {
        let head = body.get(..Self::HEAD)?;
        let word = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]);
        let name = std::str::from_utf8(&body[Self::HEAD..]).ok()?;
        if name.is_empty() || name.len() > 1024 {
            return None;
        }
        Some(Self {
            revision: u64::from_le_bytes(head[..8].try_into().unwrap()),
            at: (word(8), word(10)),
            left: word(12),
            size: u64::from_le_bytes(head[14..22].try_into().unwrap()),
            name: name.to_owned(),
        })
    }
}

/// Writes the files of one member, on a thread of its own: a slow disk does
/// not hold up the mouse and the keyboard of that member.
fn take_files(room: Arc<Room>, member: u64, door: Door, packets: mpsc::Receiver<Vec<u8>>, replies: Replies) {
    let say = |packet: Vec<u8>| {
        let mut waiting = replies.lock().unwrap();
        // Of the progress of one file only the newest word is worth sending.
        if packet[1] == F_HAVE && waiting.back().is_some_and(|last| last[..6] == packet[..6]) {
            waiting.pop_back();
        }
        waiting.push_back(packet);
        drop(waiting);
        room::changed();
    };
    let mut inbox = Inbox::new();
    let mut home: Option<Home> = None;
    // Where each file that is on its way was dropped.
    let mut coming: HashMap<u32, Offer> = HashMap::new();
    // The files of one drop that have arrived, until the last of them has.
    let mut together: Vec<PathBuf> = Vec::new();
    // The drop is complete: its files go to the program at the place of the
    // drop. True if the program was given them.
    let give = |together: &mut Vec<PathBuf>, offer: &Offer| {
        if offer.left != 0 {
            return false;
        }
        let paths = std::mem::take(together);
        !paths.is_empty()
            && room.drop_files(member, offer.revision, offer.at, paths).is_some_and(|heard| heard.recv_timeout(Duration::from_secs(4)) == Ok(true))
    };
    let done =
        |id: u32, outcome: Outcome, given: bool, place: &str| file_packet(F_DONE, id, &[&[outcome as u8, given as u8], place.as_bytes()].concat());
    for packet in packets {
        let Some((&kind, rest)) = packet.get(1..).and_then(|p| p.split_first()) else { continue };
        let Some((id, body)) = rest.split_first_chunk::<4>().map(|(id, body)| (u32::from_le_bytes(*id), body)) else { continue };
        match kind {
            F_OFFER => {
                let Some(offer) = Offer::decode(body) else { continue };
                let outcome = if !door.platform.files_allowed() {
                    Outcome::Refused
                } else {
                    // Whose folders these are is settled when a file first comes.
                    if home.is_none() {
                        home = door.platform.files_enter();
                    }
                    match home.as_ref().map(|h| inbox.offer(&h.inbox, id, &offer.name, offer.size)) {
                        Some(Ok(_)) => Outcome::Kept,
                        _ => Outcome::Failed,
                    }
                };
                if outcome == Outcome::Kept {
                    coming.insert(id, offer);
                } else {
                    // Nothing more comes of this file. If it was the last of
                    // its drop, the others go to the program now.
                    let given = give(&mut together, &offer);
                    say(done(id, outcome, given, ""));
                }
            }
            F_PIECE => match inbox.data(id, body) {
                Ok(Some(have)) => say(file_packet(F_HAVE, id, &have.to_le_bytes())),
                // A piece of a file that was refused or has failed.
                Ok(None) => {}
                Err(_) => {
                    if let Some(offer) = coming.remove(&id) {
                        let given = give(&mut together, &offer);
                        say(done(id, Outcome::Failed, given, ""));
                    }
                }
            },
            F_END => {
                let Some(offer) = coming.remove(&id) else { continue };
                let (outcome, place) = match inbox.end(id, body.first() == Some(&1)) {
                    Some(Ok(path)) => {
                        (door.arrived)(path.file_name().unwrap_or_default().to_string_lossy().into_owned());
                        if together.len() >= MAX_DROP {
                            together.remove(0);
                        }
                        together.push(path.clone());
                        (Outcome::Kept, path.display().to_string())
                    }
                    _ => (Outcome::Failed, String::new()),
                };
                let given = give(&mut together, &offer);
                say(done(id, outcome, given, &place));
            }
            _ => {}
        }
    }
}

fn controls(
    room: Arc<Room>,
    id: u64,
    mut reader: crate::crypto::SecureReader,
    ack: Arc<AtomicU32>,
    done: Disconnected,
    door: Option<(Door, Replies)>,
) -> io::Result<()> {
    // The thread that writes the files of this member, once one has come.
    let mut files: Option<SyncSender<Vec<u8>>> = None;
    while !done.closed() {
        let buf = reader.recv_limited(GUEST_BYTES)?;
        let tag = buf.first().copied();
        if tag != Some(FILE) && buf.len() > COMMAND_BYTES {
            return Err(bad("oversize room packet"));
        }
        match tag {
            Some(FILE) => {
                // Only a guest that was told so sends files, and it never
                // sends more ahead than the queue holds.
                let Some((door, replies)) = door.as_ref().filter(|_| room.takes_files(id)) else {
                    return Err(bad("unexpected room file"));
                };
                let writer = files.get_or_insert_with(|| {
                    let (tx, rx) = mpsc::sync_channel(64);
                    let (room, door, replies) = (room.clone(), door.clone(), replies.clone());
                    thread::spawn(move || take_files(room, id, door, rx, replies));
                    tx
                });
                writer.try_send(buf).map_err(|_| bad("too much of a file at once"))?;
            }
            Some(HEARTBEAT) => {}
            Some(ACK) if buf.len() == 5 => {
                ack.fetch_max(u32::from_le_bytes(buf[1..].try_into().unwrap()), Ordering::Relaxed);
                // The sender may have the next picture waiting for this.
                room::changed();
            }
            Some(ACTION) => {
                let rev = sequence(&buf)?;
                let cmd: Command = serde_json::from_slice(&buf[9..]).map_err(|_| bad("invalid room action"))?;
                room.command_at(id, rev, cmd);
            }
            Some(INPUT) => {
                let rev = sequence(&buf)?;
                room.input(id, rev, Msg::decode(&buf[9..])?);
            }
            _ => return Err(bad("unexpected room packet")),
        }
    }
    Ok(())
}

// The two canvases need independent delta histories, but the connection is
// ordered so one cumulative ACK window bounds both streams together.
struct Track {
    tag: u8,
    encoder: codec::Encoder,
    seq: Option<u64>,
    encode_at: Instant,
    still: Instant,
    last_sent: u32,
}

impl Track {
    fn new(tag: u8) -> Self {
        let now = Instant::now();
        Self { tag, encoder: codec::Encoder::new(), seq: None, encode_at: now, still: now, last_sent: 0 }
    }

    fn update(&mut self, room: &Room, s: &Snapshot, next: u32, via: bool, idle: bool, pace: &Pace) -> Option<Vec<u8>> {
        let overlay = self.tag == GHOST;
        // Give the foreground the full frame rate and all idle refinement
        // bandwidth. The translucent layer only sends lower-rate changes.
        // The foreground follows the rate of the capture on a direct link
        // (a little less, so that a new picture is never a moment too early)
        // and the quality that the link has shown to carry in time.
        let (pause, quality) = match (overlay, via) {
            (false, false) => (room::frame_interval().saturating_sub(Duration::from_millis(3)).max(Duration::from_millis(5)), pace.quality),
            (false, true) => (Duration::from_millis(40), pace.quality),
            (true, false) => (Duration::from_millis(96), 60),
            (true, true) => (Duration::from_millis(180), 42),
        };
        let current = || if overlay { room.ghost_frame(s.me, s.revision) } else { room.frame(s.me, s.revision) };
        let f = current()?;
        let mut rects = Vec::new();
        if self.seq != Some(f.seq) {
            // Only a picture that was looked at starts the pause before the
            // next one. A look that finds nothing new costs nothing, so the
            // first picture after a quiet moment never waits.
            self.encode_at = Instant::now() + pause;
            self.seq = Some(f.seq);
            rects = self.encoder.encode(&f.data, f.width, f.height, quality);
        }
        if !rects.is_empty() {
            self.still = Instant::now();
        } else if !overlay && idle && self.still.elapsed() > Duration::from_millis(300) && self.encoder.pending_refine() {
            self.encode_at = Instant::now() + pause;
            rects = self.encoder.refine(if via || pace.quality < 60 { 96_000 } else { 240_000 });
        }
        if rects.is_empty() {
            return None;
        }
        let mut data = vec![self.tag];
        data.extend(s.revision.to_le_bytes());
        data.extend((f.width as u16).to_le_bytes());
        data.extend((f.height as u16).to_le_bytes());
        data.extend(Msg::Frame { id: next, rects }.encode());
        // Consent or visibility may have changed during compression. Never
        // advance the ACK window for a packet we didn't send.
        current()?;
        Some(data)
    }

    // True if the space has a picture that this track has not looked at.
    fn has_news(&self, room: &Room, s: &Snapshot) -> bool {
        let f = if self.tag == GHOST { room.ghost_frame(s.me, s.revision) } else { room.frame(s.me, s.revision) };
        f.is_some_and(|f| self.seq != Some(f.seq))
    }
}

/// The picture quality that the link carries in time. A picture that takes
/// long to be confirmed makes the next ones smaller; quick confirmations let
/// the quality rise again. Sharp detail follows when the picture stands still.
struct Pace {
    quality: u8,
    relayed: bool,
    flight: VecDeque<(u32, Instant, usize)>,
    /// Fastest send-to-confirm time seen lately, in milliseconds, and when.
    best: Option<(f32, Instant)>,
}

impl Pace {
    const BEST: u8 = 78;
    const BEST_RELAYED: u8 = 66;
    const WORST: u8 = 30;

    fn new() -> Self {
        Self { quality: Self::BEST, relayed: false, flight: VecDeque::new(), best: None }
    }

    /// How many pictures may be on their way at once. Two are enough when
    /// the answer comes within a frame time. A longer way needs more, or the
    /// rate falls to two pictures per round trip: 50 a second at 40 ms.
    /// The fastest round trip counts, so a link that is merely full, and
    /// answers late for that reason, does not get a longer queue.
    fn window(&self) -> u32 {
        match self.best {
            Some((ms, _)) if !self.relayed => crate::session::frame_window(ms, room::frame_interval()),
            _ => 2,
        }
    }

    fn sent(&mut self, id: u32, at: Instant, bytes: usize) {
        self.flight.push_back((id, at, bytes));
    }

    fn confirmed(&mut self, acked: u32, relayed: bool) {
        if relayed && !self.relayed {
            // A relay of the public network is slow: start low, as before.
            self.quality = self.quality.min(52);
        }
        self.relayed = relayed;
        while let Some(&(id, at, bytes)) = self.flight.front() {
            if id > acked {
                break;
            }
            self.flight.pop_front();
            let took = at.elapsed();
            let ms = took.as_secs_f32() * 1000.0;
            // A way that became longer shows after ten seconds at the latest.
            if self.best.is_none_or(|(best, since)| ms < best || since.elapsed() > Duration::from_secs(10)) {
                self.best = Some((ms, Instant::now()));
            }
            self.measured(took, bytes);
        }
        self.quality = self.quality.min(if relayed { Self::BEST_RELAYED } else { Self::BEST });
    }

    fn measured(&mut self, took: Duration, bytes: usize) {
        // A small packet says nothing about what the link can carry.
        if bytes < 12_000 {
            return;
        }
        if took > Duration::from_millis(220) {
            let step = if took > Duration::from_millis(500) { 14 } else { 7 };
            self.quality = self.quality.saturating_sub(step).max(Self::WORST);
        } else if took < Duration::from_millis(80) {
            self.quality = (self.quality + 2).min(Self::BEST);
        }
    }
}

/// True if nothing but the pointers of the members differs.
fn only_pointers_moved(a: &Snapshot, b: &Snapshot) -> bool {
    let still = |s: &Snapshot| {
        let mut s = s.clone();
        s.people.iter_mut().for_each(|p| p.cursor = None);
        s
    };
    still(a) == still(b)
}

pub(crate) fn serve(conn: Conn, room: Arc<Room>, id: u64, door: Option<Door>) {
    let Conn { reader, mut writer, closer, link } = conn;
    let done = Disconnected::new(link.clone(), closer);
    if !room.attach(id, done.interrupt.clone()) {
        return;
    }
    let _leave = Leave(room.clone(), id);
    let end = done.clone();
    let ack = Arc::new(AtomicU32::new(0));
    let r = room.clone();
    let a = ack.clone();
    let replies: Replies = Arc::default();
    let door = door.map(|door| (door, replies.clone()));
    thread::spawn(move || {
        let _ = controls(r, id, reader, a, end, door);
        // Let the sender notice the end at once.
        room::changed();
    });
    let mut prev = None;
    let mut last = Instant::now();
    let mut main = Track::new(IMAGE);
    let mut ghost = Track::new(GHOST);
    let mut frame_id = 0u32;
    let mut pace = Pace::new();
    let mut seen = 0u64;
    // The list of programs that the member has, as last sent.
    let mut listed: Option<Vec<room::Program>> = None;
    'stream: while !done.closed() {
        // Word about the files of this member.
        loop {
            let Some(packet) = replies.lock().unwrap().pop_front() else { break };
            if writer.send(&packet).is_err() {
                break 'stream;
            }
        }
        let Some(s) = room.snapshot(id) else {
            break;
        };
        if prev.as_ref() != Some(&s) || last.elapsed() >= PULSE {
            if prev.as_ref().map(|p: &Snapshot| p.revision) != Some(s.revision) {
                main = Track::new(IMAGE);
                ghost = Track::new(GHOST);
            }
            // A moving pointer of a colleague changes the state many times a
            // second. That alone is told at most thirty times a second.
            let hurry = prev.as_ref().is_none_or(|p| !only_pointers_moved(p, &s));
            if hurry || last.elapsed() >= Duration::from_millis(33) {
                let mut data = vec![STATE];
                // A member of this version keeps a list that did not change.
                let short = (listed.as_ref() == Some(&s.programs) && !s.programs.is_empty() && room.modern(id)).then(|| Snapshot {
                    programs: Vec::new(),
                    same_programs: true,
                    ..s.clone()
                });
                if serde_json::to_writer(&mut data, short.as_ref().unwrap_or(&s)).is_err() || writer.send(&data).is_err() {
                    break;
                }
                listed = Some(s.programs.clone());
                last = Instant::now();
                prev = Some(s.clone());
            }
        }
        let acked = ack.load(Ordering::Relaxed);
        if acked > frame_id {
            break;
        }
        let via = link.path() == crate::session::PathKind::Relayed;
        pace.confirmed(acked, via);
        // Prefer a fresh foreground frame. If one is already in flight,
        // a due overlay may take the other slot, never both.
        let tracks = if main.last_sent > acked { [&mut ghost, &mut main] } else { [&mut main, &mut ghost] };
        // The moment at which a picture that waits for its turn may go.
        let mut turn: Option<Instant> = None;
        let window = pace.window();
        for track in tracks {
            if frame_id - acked >= window {
                continue;
            }
            if track.tag == GHOST && (s.ghost.is_none() || track.last_sent > acked) {
                continue;
            }
            if Instant::now() < track.encode_at {
                if track.has_news(&room, &s) {
                    turn = Some(turn.map_or(track.encode_at, |t| t.min(track.encode_at)));
                }
                continue;
            }
            let Some(next) = frame_id.checked_add(1) else {
                break 'stream;
            };
            if let Some(data) = track.update(&room, &s, next, via, frame_id == acked, &pace) {
                let at = Instant::now();
                if writer.send(&data).is_err() {
                    break 'stream;
                }
                pace.sent(next, at, data.len());
                frame_id = next;
                track.last_sent = next;
            }
        }
        let wait = turn.map(|t| t.saturating_duration_since(Instant::now()));
        match wait {
            // A picture waits for the end of its pause, a few milliseconds
            // away. A plain sleep ends on time; a wait with a time limit is
            // rounded up to the 16 ms tick of the Windows clock.
            Some(wait) if wait < Duration::from_millis(16) => thread::sleep(wait),
            // Sleep until a space has a new picture, a member acts or the
            // viewer confirms a picture. The time limit serves the
            // sharpening of a still picture and the heartbeat of the state.
            _ => {
                room::wait_change(&mut seen, Duration::from_millis(16));
            }
        }
    }
}

/// A part of the picture, ready for the screen: RGBA, row by row.
pub struct Patch {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// What a window needs to bring its copy of the picture up to date.
pub struct Update {
    /// The number of the picture that the parts lead to.
    pub seq: u64,
    pub width: usize,
    pub height: usize,
    /// True if `parts` is one part that holds the whole picture. The window
    /// has no usable copy then and starts a new one.
    pub whole: bool,
    pub parts: Vec<Patch>,
}

/// The tiles of a picture that changed, as a grid of [`codec::TILE`] squares.
#[derive(Default)]
pub struct Marks {
    cols: usize,
    rows: usize,
    tiles: Vec<bool>,
    any: bool,
}

impl Marks {
    fn fit(&mut self, width: usize, height: usize) {
        let (cols, rows) = (width.div_ceil(codec::TILE), height.div_ceil(codec::TILE));
        if (cols, rows) != (self.cols, self.rows) {
            *self = Self { cols, rows, tiles: vec![false; cols * rows], any: false };
        }
    }

    fn clear(&mut self) {
        self.tiles.fill(false);
        self.any = false;
    }

    fn add(&mut self, x: usize, y: usize, width: usize, height: usize) {
        if width == 0 || height == 0 {
            return;
        }
        for row in y / codec::TILE..((y + height).div_ceil(codec::TILE)).min(self.rows) {
            for col in x / codec::TILE..((x + width).div_ceil(codec::TILE)).min(self.cols) {
                self.tiles[row * self.cols + col] = true;
                self.any = true;
            }
        }
    }

    /// The tiles in which two pictures of the same size differ. `None` if
    /// the sizes differ: nothing of the old picture is of use then.
    pub fn between(old: &Picture, new: &Picture) -> Option<Self> {
        if (old.width, old.height) != (new.width, new.height) || old.data.len() != new.data.len() || new.data.len() != new.width * new.height * 4 {
            return None;
        }
        let mut marks = Self::default();
        marks.fit(new.width, new.height);
        let stride = new.width * 4;
        for (y, (a, b)) in old.data.chunks_exact(stride).zip(new.data.chunks_exact(stride)).enumerate() {
            if a == b {
                continue;
            }
            let row = y / codec::TILE * marks.cols;
            for (col, (a, b)) in a.chunks(codec::TILE * 4).zip(b.chunks(codec::TILE * 4)).enumerate() {
                if a != b {
                    marks.tiles[row + col] = true;
                    marks.any = true;
                }
            }
        }
        Some(marks)
    }

    // A few rectangles that cover all marked tiles: runs of tiles in a row,
    // joined with the equal run in the row above. In tiles: x, y, w, h.
    fn regions(&self) -> Vec<[usize; 4]> {
        let mut out: Vec<[usize; 4]> = Vec::new();
        let mut above: Vec<usize> = Vec::new();
        for row in 0..self.rows {
            let mut here = Vec::new();
            let mut col = 0;
            while col < self.cols {
                if !self.tiles[row * self.cols + col] {
                    col += 1;
                    continue;
                }
                let start = col;
                while col < self.cols && self.tiles[row * self.cols + col] {
                    col += 1;
                }
                match above.iter().copied().find(|&i| out[i][0] == start && out[i][2] == col - start) {
                    Some(i) => {
                        out[i][3] += 1;
                        here.push(i);
                    }
                    None => {
                        here.push(out.len());
                        out.push([start, row, col - start, 1]);
                    }
                }
            }
            above = here;
        }
        // Many small parts cost a window more than one that spans them.
        if out.len() > 24 {
            let x0 = out.iter().map(|r| r[0]).min().unwrap();
            let y0 = out.iter().map(|r| r[1]).min().unwrap();
            let x1 = out.iter().map(|r| r[0] + r[2]).max().unwrap();
            let y1 = out.iter().map(|r| r[1] + r[3]).max().unwrap();
            out = vec![[x0, y0, x1 - x0, y1 - y0]];
        }
        out
    }

    /// The marked parts of `picture` (BGRA), ready for the screen.
    pub fn cut(&self, picture: &Picture) -> Vec<Patch> {
        self.regions()
            .into_iter()
            .map(|[col, row, cols, rows]| {
                let (x, y) = (col * codec::TILE, row * codec::TILE);
                cut(picture, x, y, (cols * codec::TILE).min(picture.width - x), (rows * codec::TILE).min(picture.height - y))
            })
            .collect()
    }
}

fn cut(picture: &Picture, x: usize, y: usize, width: usize, height: usize) -> Patch {
    let mut rgba = vec![0; width * height * 4];
    let lines = picture.data.chunks_exact(picture.width * 4).skip(y);
    for (to, line) in rgba.chunks_exact_mut(width * 4).zip(lines) {
        for (to, from) in to.chunks_exact_mut(4).zip(line[x * 4..(x + width) * 4].chunks_exact(4)) {
            to.copy_from_slice(&[from[2], from[1], from[0], 255]);
        }
    }
    Patch { x, y, width, height, rgba }
}

/// The whole of `picture` (BGRA) as one part for the screen.
pub fn whole(picture: &Picture) -> Patch {
    cut(picture, 0, 0, picture.width, picture.height)
}

#[derive(Default)]
struct Latest {
    snapshot: Option<Snapshot>,
    // The whole picture (BGRA). The window does not copy all of it for every
    // change: it takes the tiles marked below.
    frame: Option<Picture>,
    ghost: Option<Arc<Picture>>,
    marks: Marks,
    // The number of the picture that a window must show already for the
    // marked tiles to be all that it lacks. `None`: it needs the whole.
    since: Option<u64>,
}

struct Decoded {
    id: u32,
    width: usize,
    height: usize,
    parts: Vec<Patch>,
}

fn decode_frame(buf: &[u8]) -> io::Result<Decoded> {
    if buf.len() < 13 {
        return Err(bad("empty space frame"));
    }
    let w = u16::from_le_bytes([buf[9], buf[10]]) as usize;
    let h = u16::from_le_bytes([buf[11], buf[12]]) as usize;
    if w == 0 || h == 0 || w > 1920 || h > 1200 {
        return Err(bad("oversize space frame"));
    }
    let Msg::Frame { id, rects } = Msg::decode(&buf[13..])? else {
        return Err(bad("expected space picture"));
    };
    if rects.is_empty() || rects.len() > 2048 {
        return Err(bad("bad region count"));
    }
    let mut remaining = w * h;
    for r in &rects {
        if r.x as usize + r.w as usize > w || r.y as usize + r.h as usize > h {
            return Err(bad("outside space"));
        }
        remaining = remaining.checked_sub(r.w as usize * r.h as usize).ok_or_else(|| bad("too many pixels"))?;
    }
    let pixels = codec::decode_rects(&rects)?;
    let parts = rects
        .iter()
        .zip(pixels)
        .map(|(r, rgba)| Patch { x: r.x as usize, y: r.y as usize, width: r.w as usize, height: r.h as usize, rgba })
        .collect();
    Ok(Decoded { id, width: w, height: h, parts })
}

fn blank(width: usize, height: usize) -> Picture {
    Picture { seq: 0, width, height, data: vec![0; width * height * 4] }
}

fn paint(canvas: &mut Picture, parts: &[Patch]) {
    let w = canvas.width;
    for part in parts {
        for (j, row) in part.rgba.chunks_exact(4 * part.width).enumerate() {
            let pos = ((part.y + j) * w + part.x) * 4;
            for (to, src) in canvas.data[pos..pos + row.len()].chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                to.copy_from_slice(&[src[2], src[1], src[0], 255]);
            }
        }
    }
}

fn apply_frame(buf: &[u8], canvas: &mut Option<Arc<Picture>>) -> io::Result<u32> {
    let frame = decode_frame(buf)?;
    if canvas.as_ref().is_none_or(|c| c.width != frame.width || c.height != frame.height) {
        *canvas = Some(Arc::new(blank(frame.width, frame.height)));
    }
    let dst = Arc::make_mut(canvas.as_mut().unwrap());
    paint(dst, &frame.parts);
    dst.seq = frame.id as u64;
    Ok(frame.id)
}

// The foreground picture changes up to 120 times a second. Decode outside
// the lock, paint the parts into the kept picture and mark their tiles. The
// window then takes only what changed since its last look.
fn apply_main(buf: &[u8], latest: &Mutex<Latest>) -> io::Result<u32> {
    let frame = decode_frame(buf)?;
    let mut guard = latest.lock().unwrap();
    let l = &mut *guard;
    let fresh = l.frame.as_ref().is_none_or(|c| c.width != frame.width || c.height != frame.height);
    if fresh {
        l.frame = Some(blank(frame.width, frame.height));
        l.marks.fit(frame.width, frame.height);
        l.marks.clear();
        l.since = None;
    }
    let canvas = l.frame.as_mut().unwrap();
    if !fresh && !l.marks.any {
        l.since = Some(canvas.seq);
    }
    paint(canvas, &frame.parts);
    canvas.seq = frame.id as u64;
    for part in &frame.parts {
        l.marks.add(part.x, part.y, part.width, part.height);
    }
    Ok(frame.id)
}

fn validate_programs(snapshot: &mut Snapshot) -> io::Result<()> {
    // The catalog belongs to the recipient. Loading, error and window
    // describe the *viewed* app, which could belong to a different member.
    if snapshot.programs.len() > MAX_CATALOG || (!snapshot.native && !snapshot.programs.is_empty()) {
        return Err(bad("invalid room program list"));
    }
    let mut ids = [0u64; MAX_CATALOG];
    let mut active = false;
    for (i, program) in snapshot.programs.iter_mut().enumerate() {
        if program.id == 0 || ids[..i].contains(&program.id) || (program.active && (active || !program.running)) {
            return Err(bad("invalid room program"));
        }
        ids[i] = program.id;
        active |= program.active;
        program.name = crate::msg::clean_name(&program.name, 96);
        if program.name.is_empty() {
            return Err(bad("unnamed room program"));
        }
    }
    Ok(())
}

/// A file on its way from a guest to the host of a room, for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sending {
    pub id: u32,
    /// Files that were dropped together have the same number.
    pub drop: u32,
    pub name: String,
    pub size: u64,
    /// How much of it the host has written.
    pub have: u64,
    pub state: Sent,
    /// Where the host put the file, as a path on that computer.
    pub place: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Running,
    /// The file lies in the folder for received files of the host.
    Kept,
    /// The same, and the program in the window was given it.
    Given,
    /// The person at the host does not take files.
    Refused,
    Failed,
}

#[derive(Default)]
struct Uploads {
    next: u32,
    drops: u32,
    list: Vec<Sending>,
}

/// The files of this guest and a signal for the threads that send them.
#[derive(Default)]
struct Shelf {
    state: Mutex<Uploads>,
    news: Condvar,
    /// One drop goes at a time: the host collects the files of a drop by
    /// their order, so those of two drops must not mix.
    turn: Mutex<()>,
}

impl Shelf {
    /// What the host says about a file.
    fn heard(&self, packet: &[u8]) -> io::Result<()> {
        let (&kind, rest) = packet.get(1..).and_then(|p| p.split_first()).ok_or_else(|| bad("short file packet"))?;
        let (id, body) = rest.split_first_chunk::<4>().map(|(id, body)| (u32::from_le_bytes(*id), body)).ok_or_else(|| bad("short file packet"))?;
        let mut s = self.state.lock().unwrap();
        // A file that this window no longer lists is of no interest.
        let Some(at) = s.list.iter().position(|f| f.id == id) else { return Ok(()) };
        match kind {
            F_HAVE => {
                let have = u64::from_le_bytes(body.try_into().map_err(|_| bad("bad file progress"))?);
                let f = &mut s.list[at];
                f.have = have.min(f.size);
            }
            F_DONE => {
                let (&[outcome, given], place) = body.split_first_chunk::<2>().ok_or_else(|| bad("bad file result"))?;
                let place = crate::msg::clean_name(std::str::from_utf8(place).map_err(|_| bad("bad file place"))?, 400);
                let f = &mut s.list[at];
                f.state = match outcome {
                    1 => Sent::Kept,
                    3 => Sent::Refused,
                    _ => Sent::Failed,
                };
                if f.state == Sent::Kept {
                    f.have = f.size;
                    f.place = place;
                }
                // The program took what arrived of this drop.
                let drop = f.drop;
                if given == 1 {
                    s.list.iter_mut().filter(|f| f.drop == drop && f.state == Sent::Kept).for_each(|f| f.state = Sent::Given);
                }
            }
            _ => return Err(bad("unexpected file packet")),
        }
        drop(s);
        self.news.notify_all();
        Ok(())
    }

    fn set(&self, id: u32, state: Sent) {
        if let Some(f) = self.state.lock().unwrap().list.iter_mut().find(|f| f.id == id && f.state == Sent::Running) {
            f.state = state;
        }
        self.news.notify_all();
    }
}

/// What the writer of a guest sends: a packet that goes now, or the next
/// piece of a file, which waits in a lane of its own.
enum Out {
    Now(Vec<u8>),
    Piece,
}

/// The slow lane for the pieces of files. It holds one piece; the writer
/// takes it when its turn comes, between the packets of the mouse and the
/// keyboard, so a file never holds them up for longer than a piece.
#[derive(Clone)]
struct Lane {
    slot: SyncSender<Vec<u8>>,
    turn: SyncSender<Out>,
}

impl Lane {
    fn send(&self, packet: Vec<u8>) -> io::Result<()> {
        let ended = || io::Error::other("the room connection ended");
        self.slot.send(packet).map_err(|_| ended())?;
        self.turn.send(Out::Piece).map_err(|_| ended())
    }
}

/// Sends one file of a drop and waits for the word of the host about it.
fn send_file(path: &std::path::Path, id: u32, offer: Offer, shelf: &Shelf, lane: &Lane, ended: &AtomicBool) -> io::Result<()> {
    use std::io::Read;
    let size = offer.size;
    let opened = std::fs::File::open(path);
    // The host hears of every file of a drop, also of one that cannot be
    // read: it gives the others to the program when the last one is over.
    lane.send(file_packet(F_OFFER, id, &offer.encode()))?;
    let mut file = match opened {
        Ok(file) => file,
        Err(e) => {
            lane.send(file_packet(F_END, id, &[0]))?;
            return Err(e);
        }
    };
    // True while the host still wants the file; waits for room to send in.
    let wanted = |sent: u64, most: Duration| -> io::Result<bool> {
        let until = Instant::now() + most;
        let mut s = shelf.state.lock().unwrap();
        loop {
            let Some(f) = s.list.iter().find(|f| f.id == id) else { return Ok(false) };
            if f.state != Sent::Running {
                return Ok(false);
            }
            if ended.load(Ordering::Acquire) {
                return Err(io::Error::other("the room connection ended"));
            }
            if sent.saturating_sub(f.have) < AHEAD {
                return Ok(true);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::other("the host stopped answering"));
            }
            s = shelf.news.wait_timeout(s, left.min(Duration::from_millis(250))).unwrap().0;
        }
    };
    let mut sent = 0u64;
    let mut buf = vec![0u8; PIECE];
    let read: io::Result<bool> = (|| {
        while sent < size {
            if !wanted(sent, Duration::from_secs(60))? {
                return Ok(false);
            }
            let n = file.read(&mut buf[..PIECE.min((size - sent) as usize)])?;
            if n == 0 {
                return Err(io::Error::other("the file became shorter"));
            }
            lane.send(file_packet(F_PIECE, id, &buf[..n]))?;
            sent += n as u64;
        }
        Ok(true)
    })();
    // The host always hears the end of a file that it was offered.
    lane.send(file_packet(F_END, id, &[u8::from(matches!(read, Ok(true)))]))?;
    if !read? {
        return Ok(());
    }
    // The host writes the last pieces, gives the files to the program and
    // answers. Until then the file counts as on its way.
    let until = Instant::now() + Duration::from_secs(60);
    let mut s = shelf.state.lock().unwrap();
    while s.list.iter().any(|f| f.id == id && f.state == Sent::Running) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || ended.load(Ordering::Acquire) {
            return Err(io::Error::other("no word about the file"));
        }
        s = shelf.news.wait_timeout(s, left.min(Duration::from_millis(250))).unwrap().0;
    }
    Ok(())
}

fn receive(
    mut reader: crate::crypto::SecureReader,
    latest: Arc<Mutex<Latest>>,
    tx: SyncSender<Out>,
    end: Disconnected,
    notify: Arc<dyn Fn() + Send + Sync>,
    shelf: Arc<Shelf>,
) -> io::Result<()> {
    let mut overlay = None;
    let mut ghost_id = None;
    let mut rev = None;
    let mut greeted = false;
    // The list of programs as the host sent it last, already checked.
    let mut listed: Option<Vec<room::Program>> = None;
    while !end.closed() {
        let buf = reader.recv_limited(VIEW_BYTES)?;
        match buf.first().copied() {
            Some(STATE) if buf.len() < STATE_BYTES => {
                let mut snapshot: Snapshot = serde_json::from_slice(&buf[1..]).map_err(|_| bad("bad roster"))?;
                if std::mem::take(&mut snapshot.same_programs) {
                    // Only a host that we greeted leaves the list out.
                    if !greeted || !snapshot.programs.is_empty() {
                        return Err(bad("unexpected short roster"));
                    }
                    snapshot.programs = listed.clone().ok_or_else(|| bad("no list of programs to keep"))?;
                }
                if snapshot.caps != 0 && !greeted {
                    // The host is of this version. Tell it that we are too.
                    greeted = true;
                    let mut hello = vec![ACTION];
                    hello.extend(snapshot.revision.to_le_bytes());
                    serde_json::to_writer(&mut hello, &Command::Hello(CAPS)).map_err(|_| bad("room greeting"))?;
                    tx.try_send(Out::Now(hello)).map_err(|_| bad("space queue closed"))?;
                }
                if snapshot.people.len() > 7
                    || !snapshot.people.iter().any(|p| p.id == snapshot.me)
                    || !snapshot.people.iter().any(|p| p.id == snapshot.viewing)
                {
                    return Err(bad("missing member"));
                }
                for p in &mut snapshot.people {
                    p.name = crate::msg::clean_name(&p.name, 32);
                    p.color = p.color.min(6);
                }
                validate_programs(&mut snapshot)?;
                listed = Some(snapshot.programs.clone());
                // Capture can fail without the member changing spaces. Drop
                // stale pixels and reject images until a visible app returns.
                let visible = snapshot.app.is_some() && !snapshot.error && !snapshot.minimized;
                if !visible {
                    snapshot.ghost = None;
                }
                if snapshot.ghost.is_some_and(|id| {
                    snapshot.viewing != snapshot.me || id == snapshot.me || !snapshot.people.iter().any(|p| p.id == id && p.shared && p.viewing == id)
                }) {
                    return Err(bad("invalid room overlay"));
                }
                let mut l = latest.lock().unwrap();
                if ghost_id != snapshot.ghost || rev != Some(snapshot.revision) {
                    ghost_id = snapshot.ghost;
                    overlay = None;
                    l.ghost = None;
                }
                if !visible || rev != Some(snapshot.revision) {
                    rev = visible.then_some(snapshot.revision);
                    l.frame = None;
                }
                l.snapshot = Some(snapshot);
            }
            Some(tag @ (IMAGE | GHOST)) if Some(sequence(&buf)?) == rev => {
                if tag == GHOST && ghost_id.is_none() {
                    return Err(bad("unexpected room overlay"));
                }
                let id = if tag == IMAGE {
                    apply_main(&buf, &latest)?
                } else {
                    let id = apply_frame(&buf, &mut overlay)?;
                    latest.lock().unwrap().ghost = overlay.clone();
                    id
                };
                let mut ack = vec![ACK];
                ack.extend(id.to_le_bytes());
                tx.try_send(Out::Now(ack)).map_err(|_| bad("space queue closed"))?;
            }
            // Only a host that we greeted speaks of files.
            Some(FILE) if greeted => shelf.heard(&buf)?,
            _ => return Err(bad("unexpected space update")),
        }
        // The window draws the news now, not at its next tick.
        notify();
    }
    Ok(())
}

/// On the viewer, keep only the latest fully reconstructed image and
/// bounded controls. Neither a slow relay nor a stalled UI builds a backlog.
pub struct Remote {
    latest: Arc<Mutex<Latest>>,
    tx: SyncSender<Out>,
    lane: Lane,
    shelf: Arc<Shelf>,
    notify: Arc<dyn Fn() + Send + Sync>,
    done: Disconnected,
    pub link: Link,
}
impl Remote {
    pub fn start(conn: Conn) -> Self {
        Self::start_with(conn, Arc::new(|| {}))
    }

    /// `notify` is called from a network thread each time the state or a
    /// picture is new, and once more when the connection ends.
    pub fn start_with(conn: Conn, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let Conn { reader, mut writer, closer, link } = conn;
        let (tx, rx) = mpsc::sync_channel::<Out>(160);
        let (slot, pieces) = mpsc::sync_channel::<Vec<u8>>(1);
        let latest = Arc::new(Mutex::new(Latest::default()));
        let shelf = Arc::new(Shelf::default());
        let done = Disconnected::new(link.clone(), closer);
        let end = done.clone();
        let sending = done.clone();
        let (lt, resp, files, tell) = (latest.clone(), tx.clone(), shelf.clone(), notify.clone());
        thread::spawn(move || {
            let _ = receive(reader, lt, resp, end, tell.clone(), files.clone());
            // The threads that send files hear of the end, and so does the window.
            files.news.notify_all();
            tell();
        });
        thread::spawn(move || {
            while !sending.closed() {
                let sent = match rx.recv_timeout(PULSE) {
                    Ok(Out::Now(bytes)) => writer.send(&bytes),
                    Ok(Out::Piece) => match pieces.try_recv() {
                        Ok(piece) => writer.send(&piece),
                        Err(_) => Ok(()),
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => writer.send(&[HEARTBEAT]),
                    Err(_) => break,
                };
                if sent.is_err() {
                    break;
                }
            }
        });
        let lane = Lane { slot, turn: tx.clone() };
        Self { latest, tx, lane, shelf, notify, done, link }
    }
    pub fn closed(&self) -> bool {
        self.done.closed()
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.latest.lock().unwrap().snapshot.clone()
    }
    /// A copy of the whole picture. A window that draws every picture uses
    /// [`Remote::update`], which copies only what changed.
    pub fn frame(&self, revision: u64) -> Option<Arc<Picture>> {
        let data = self.latest.lock().unwrap();
        if data.snapshot.as_ref()?.revision != revision {
            return None;
        }
        data.frame.clone().map(Arc::new)
    }

    /// What changed since the picture number `have` that the caller shows
    /// (`None` if it shows nothing). One window per connection may ask.
    pub fn update(&self, revision: u64, have: Option<u64>) -> Option<Update> {
        let mut guard = self.latest.lock().unwrap();
        let l = &mut *guard;
        let canvas = l.frame.as_ref().filter(|_| l.snapshot.as_ref().is_some_and(|s| s.revision == revision))?;
        if have == Some(canvas.seq) {
            return None;
        }
        let whole = have.is_none() || have != l.since;
        let parts = if whole { vec![self::whole(canvas)] } else { l.marks.cut(canvas) };
        l.marks.clear();
        l.since = Some(canvas.seq);
        Some(Update { seq: canvas.seq, width: canvas.width, height: canvas.height, whole, parts })
    }

    pub fn ghost_frame(&self, revision: u64) -> Option<Arc<Picture>> {
        let data = self.latest.lock().unwrap();
        let snapshot = data.snapshot.as_ref()?;
        if self.closed() || snapshot.revision != revision || snapshot.ghost.is_none() {
            return None;
        }
        data.ghost.clone()
    }
    fn transmit(&self, tag: u8, revision: u64, data: Vec<u8>) {
        if data.len() > COMMAND_BYTES - 32 {
            return;
        }
        let mut bytes = vec![tag];
        bytes.extend(revision.to_le_bytes());
        bytes.extend(data);
        if self.tx.try_send(Out::Now(bytes)).is_err() {
            self.done.interrupt.close();
        }
    }

    /// True if the host of this room takes files that are dropped on the
    /// window. A host of version 0.10 does not.
    pub fn takes_files(&self) -> bool {
        self.latest.lock().unwrap().snapshot.as_ref().is_some_and(|s| s.caps & CAP_FILES != 0)
    }

    /// Sends files of this computer to the host, for the program in the
    /// window of the view `revision`, dropped at the place `at`. They go one
    /// after another; [`Remote::sending`] tells how far they are. False if
    /// the host does not take files or these are not files that can go.
    pub fn send_files(&self, revision: u64, at: (u16, u16), paths: Vec<PathBuf>) -> bool {
        if !self.takes_files() || self.closed() || paths.is_empty() || paths.len() > MAX_DROP {
            return false;
        }
        // The list shows all files of the drop at once, also those that wait.
        let files: Vec<(u32, PathBuf, String, u64)> = {
            let mut s = self.shelf.state.lock().unwrap();
            s.drops += 1;
            let drop = s.drops;
            paths
                .into_iter()
                .map(|path| {
                    s.next += 1;
                    let id = s.next;
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    s.list.push(Sending { id, drop, name: name.clone(), size, have: 0, state: Sent::Running, place: String::new() });
                    (id, path, name, size)
                })
                .collect()
        };
        // Only the flag: a copy of the whole guard would end the connection
        // when this thread is done.
        let (shelf, lane, ended, notify) = (self.shelf.clone(), self.lane.clone(), self.done.closed.clone(), self.notify.clone());
        thread::spawn(move || {
            let _turn = shelf.turn.lock().unwrap_or_else(|e| e.into_inner());
            let count = files.len();
            for (i, (id, path, name, size)) in files.into_iter().enumerate() {
                let offer = Offer { revision, at, left: (count - 1 - i) as u16, size, name };
                if send_file(&path, id, offer, &shelf, &lane, &ended).is_err() {
                    shelf.set(id, Sent::Failed);
                }
                notify();
            }
        });
        true
    }

    /// The files that were sent from this window, the oldest first.
    pub fn sending(&self) -> Vec<Sending> {
        self.shelf.state.lock().unwrap().list.clone()
    }

    /// Forgets the files that are no longer on their way.
    pub fn forget_sent(&self) {
        self.shelf.state.lock().unwrap().list.retain(|f| f.state == Sent::Running);
    }
    pub fn command(&self, cmd: Command) {
        if let Some(s) = self.snapshot() {
            self.command_at(s.revision, cmd);
        }
    }
    pub fn command_at(&self, revision: u64, cmd: Command) {
        if let Ok(body) = serde_json::to_vec(&cmd) {
            self.transmit(ACTION, revision, body);
        }
    }
    pub fn input(&self, revision: u64, msg: Msg) {
        self.transmit(INPUT, revision, msg.encode());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_list_is_bounded_and_independent_from_the_viewed_app() {
        use crate::room::Program;
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        let mut s = room.snapshot(guest).unwrap();
        validate_programs(&mut s).unwrap();
        s.programs = (1..=crate::room::MAX_PROGRAMS as u64)
            .map(|id| Program { id, name: format!(" App\n{id}\u{202e} "), running: id <= 2, active: id == 1, window: false })
            .collect();
        s.viewing = room.owner();
        s.loading = true;
        validate_programs(&mut s).unwrap();
        assert_eq!(s.programs[0].name, "App1");
        s.loading = false;
        s.error = true;
        s.programs[0].name = "Ж".repeat(150);
        validate_programs(&mut s).unwrap();
        assert_eq!(s.programs[0].name.chars().count(), 96);
        let cases: [fn(&mut Snapshot); 7] = [
            |s| s.programs[0].id = 0,
            |s| s.programs[1].id = 1,
            |s| s.programs[0].running = false,
            |s| s.programs[1].active = true,
            |s| s.programs[0].name = " \n\u{202e}".into(),
            |s| s.native = false,
            |s| s.programs.extend((100..120).map(|id| Program { id, name: "extra".into(), running: false, active: false, window: true })),
        ];
        for modify in cases {
            let mut invalid = s.clone();
            modify(&mut invalid);
            assert!(validate_programs(&mut invalid).is_err());
        }
    }

    #[test]
    fn slow_confirmations_lower_the_quality_and_quick_ones_restore_it() {
        let mut pace = Pace::new();
        assert_eq!(pace.quality, Pace::BEST);
        let slow = |pace: &mut Pace, id: u32, bytes: usize, relayed: bool| {
            pace.sent(id, Instant::now() - Duration::from_millis(600), bytes);
            pace.confirmed(id, relayed);
        };
        slow(&mut pace, 1, 80_000, false);
        assert!(pace.quality < Pace::BEST);
        for id in 2..20 {
            slow(&mut pace, id, 80_000, false);
        }
        assert_eq!(pace.quality, Pace::WORST);
        // One confirmation covers all pictures up to its number.
        for id in 20..24 {
            pace.sent(id, Instant::now(), 80_000);
        }
        pace.confirmed(23, false);
        assert!(pace.flight.is_empty());
        for id in 24..80 {
            pace.sent(id, Instant::now(), 80_000);
            pace.confirmed(id, false);
        }
        assert_eq!(pace.quality, Pace::BEST);
        // A small packet says nothing about what the link can carry.
        slow(&mut pace, 80, 900, false);
        assert_eq!(pace.quality, Pace::BEST);
        // A public relay starts low and never gets the best quality.
        pace.confirmed(80, true);
        assert_eq!(pace.quality, 52);
        for id in 81..140 {
            pace.sent(id, Instant::now(), 80_000);
            pace.confirmed(id, true);
        }
        assert_eq!(pace.quality, Pace::BEST_RELAYED);
    }

    #[test]
    fn changed_tiles_become_a_few_parts_that_cover_them() {
        let old = blank(200, 150);
        let mut new = old.clone();
        let mut dot = |x: usize, y: usize| new.data[(y * 200 + x) * 4..][..4].copy_from_slice(&[10, 20, 30, 255]);
        // Two tiles side by side, one below the first, and the cut-off
        // tiles at the right edge down to the far corner.
        dot(70, 3);
        dot(130, 60);
        dot(100, 100);
        dot(195, 70);
        dot(199, 149);
        let marks = Marks::between(&old, &new).unwrap();
        let parts = marks.cut(&new);
        let places: Vec<_> = parts.iter().map(|p| (p.x, p.y, p.width, p.height)).collect();
        assert_eq!(places, [(64, 0, 128, 64), (64, 64, 64, 64), (192, 64, 8, 86)]);
        assert!(parts.iter().all(|p| p.rgba.len() == p.width * p.height * 4));
        // BGRA in the picture, RGBA for the screen.
        let corner = &parts[2];
        assert_eq!(corner.rgba[((149 - corner.y) * corner.width + 199 - corner.x) * 4..][..4], [30, 20, 10, 255]);
        assert!(Marks::between(&old, &old).unwrap().cut(&old).is_empty());
        assert!(Marks::between(&old, &blank(100, 150)).is_none());
        // Tiles that form a block come as one part.
        let mut block = old.clone();
        for (x, y) in [(70, 3), (130, 60), (100, 100), (190, 70)] {
            block.data[(y * 200 + x) * 4] = 7;
        }
        let parts = Marks::between(&old, &block).unwrap().cut(&block);
        assert_eq!(parts.iter().map(|p| (p.x, p.y, p.width, p.height)).collect::<Vec<_>>(), [(64, 0, 128, 128)]);
        // Many scattered changes come as one part that spans them.
        let mut scattered = blank(1920, 1200);
        let plain = scattered.clone();
        for i in 0..40 {
            let (x, y) = (i % 10 * 192 + 5, i / 10 * 256 + 5);
            scattered.data[(y * 1920 + x) * 4] = 9;
        }
        let parts = Marks::between(&plain, &scattered).unwrap().cut(&scattered);
        assert_eq!(parts.iter().map(|p| (p.x, p.y, p.width, p.height)).collect::<Vec<_>>(), [(0, 0, 1792, 832)]);
    }

    #[test]
    fn closing_a_connection_interrupts_both_workers_only_once() {
        let closes = Arc::new(AtomicU32::new(0));
        let calls = closes.clone();
        let reader = Disconnected::new(
            Link::Tcp,
            Closer(Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed);
            })),
        );
        let writer = reader.clone();
        let owner = reader.interrupt.clone();
        owner.close();
        assert!(reader.closed() && writer.closed());
        drop(reader);
        drop(writer);
        owner.close();
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }
}
