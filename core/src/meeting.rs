//! Network side of attended app spaces. This protocol never gives a packet
//! to the native desktop dispatcher. Connections enter here after the host
//! verifies a separate room password and approves the participant.
use crate::{
    codec,
    msg::Msg,
    room::{Command, Picture, Room, Snapshot, MAX_PROGRAMS},
    session::{Closer, Conn, Link},
    wire::bad,
};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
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
const PULSE: Duration = Duration::from_secs(2);
const VIEW_BYTES: usize = 6 * 1024 * 1024;
const COMMAND_BYTES: usize = 8192;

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

fn controls(room: Arc<Room>, id: u64, mut reader: crate::crypto::SecureReader, ack: Arc<AtomicU32>, done: Disconnected) -> io::Result<()> {
    while !done.closed() {
        let buf = reader.recv_limited(COMMAND_BYTES)?;
        match buf.first().copied() {
            Some(HEARTBEAT) => {}
            Some(ACK) if buf.len() == 5 => {
                ack.fetch_max(u32::from_le_bytes(buf[1..].try_into().unwrap()), Ordering::Relaxed);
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

    fn update(&mut self, room: &Room, s: &Snapshot, next: u32, via: bool, idle: bool) -> Option<Vec<u8>> {
        let overlay = self.tag == GHOST;
        // Give the foreground the full frame rate and all idle refinement
        // bandwidth. The translucent layer only sends lower-rate changes.
        let (ms, quality) = match (overlay, via) {
            (false, false) => (30, 78),
            (false, true) => (64, 52),
            (true, false) => (96, 60),
            (true, true) => (180, 42),
        };
        self.encode_at = Instant::now() + Duration::from_millis(ms);
        let current = || if overlay { room.ghost_frame(s.me, s.revision) } else { room.frame(s.me, s.revision) };
        let f = current()?;
        let mut rects = Vec::new();
        if self.seq != Some(f.seq) {
            self.seq = Some(f.seq);
            rects = self.encoder.encode(&f.data, f.width, f.height, quality);
        }
        if !rects.is_empty() {
            self.still = Instant::now();
        } else if !overlay && idle && self.still.elapsed() > Duration::from_millis(300) && self.encoder.pending_refine() {
            rects = self.encoder.refine(if via { 96_000 } else { 240_000 });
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
}

pub(crate) fn serve(conn: Conn, room: Arc<Room>, id: u64) {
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
    thread::spawn(move || {
        let _ = controls(r, id, reader, a, end);
    });
    let mut prev = None;
    let mut last = Instant::now();
    let mut main = Track::new(IMAGE);
    let mut ghost = Track::new(GHOST);
    let mut frame_id = 0u32;
    'stream: while !done.closed() {
        let Some(s) = room.snapshot(id) else {
            break;
        };
        if prev.as_ref() != Some(&s) || last.elapsed() >= PULSE {
            if prev.as_ref().map(|p: &Snapshot| p.revision) != Some(s.revision) {
                main = Track::new(IMAGE);
                ghost = Track::new(GHOST);
            }
            let mut data = vec![STATE];
            if serde_json::to_writer(&mut data, &s).is_err() || writer.send(&data).is_err() {
                break;
            }
            last = Instant::now();
            prev = Some(s.clone());
        }
        let acked = ack.load(Ordering::Relaxed);
        if acked > frame_id {
            break;
        }
        // Prefer a fresh foreground frame. If one is already in flight,
        // a due overlay may take the other slot, never both.
        let tracks = if main.last_sent > acked { [&mut ghost, &mut main] } else { [&mut main, &mut ghost] };
        for track in tracks {
            if frame_id - acked >= 2 || Instant::now() < track.encode_at {
                continue;
            }
            if track.tag == GHOST && (s.ghost.is_none() || track.last_sent > acked) {
                continue;
            }
            let Some(next) = frame_id.checked_add(1) else {
                break 'stream;
            };
            let via = link.path() == crate::session::PathKind::Relayed;
            if let Some(data) = track.update(&room, &s, next, via, frame_id == acked) {
                if writer.send(&data).is_err() {
                    break 'stream;
                }
                frame_id = next;
                track.last_sent = next;
            }
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[derive(Default)]
struct Latest {
    snapshot: Option<Snapshot>,
    frame: Option<Arc<Picture>>,
    ghost: Option<Arc<Picture>>,
}

fn apply_frame(buf: &[u8], canvas: &mut Option<Arc<Picture>>) -> io::Result<u32> {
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
    if canvas.as_ref().is_none_or(|c| c.width != w || c.height != h) {
        *canvas = Some(Arc::new(Picture { seq: 0, width: w, height: h, data: vec![0; w * h * 4] }));
    }
    let dst = Arc::make_mut(canvas.as_mut().unwrap());
    for rect in &rects {
        let rgba = codec::decode_rect(rect)?;
        for (j, row) in rgba.chunks_exact(4 * rect.w as usize).enumerate() {
            let pos = ((rect.y as usize + j) * w + rect.x as usize) * 4;
            for (to, src) in dst.data[pos..pos + row.len()].chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                to.copy_from_slice(&[src[2], src[1], src[0], 255]);
            }
        }
    }
    dst.seq = id as u64;
    Ok(id)
}

fn validate_programs(snapshot: &mut Snapshot) -> io::Result<()> {
    // The catalog belongs to the recipient. Loading, error and window
    // describe the *viewed* app, which could belong to a different member.
    if snapshot.programs.len() > MAX_PROGRAMS || (!snapshot.native && !snapshot.programs.is_empty()) {
        return Err(bad("invalid room program list"));
    }
    let mut ids = [0u64; MAX_PROGRAMS];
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

fn receive(mut reader: crate::crypto::SecureReader, latest: Arc<Mutex<Latest>>, tx: SyncSender<Vec<u8>>, end: Disconnected) -> io::Result<()> {
    let mut canvas = None;
    let mut overlay = None;
    let mut ghost_id = None;
    let mut rev = None;
    while !end.closed() {
        let buf = reader.recv_limited(VIEW_BYTES)?;
        match buf.first().copied() {
            Some(STATE) if buf.len() < COMMAND_BYTES => {
                let mut snapshot: Snapshot = serde_json::from_slice(&buf[1..]).map_err(|_| bad("bad roster"))?;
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
                    canvas = None;
                    l.frame = None;
                }
                l.snapshot = Some(snapshot);
            }
            Some(tag @ (IMAGE | GHOST)) if Some(sequence(&buf)?) == rev => {
                if tag == GHOST && ghost_id.is_none() {
                    return Err(bad("unexpected room overlay"));
                }
                let dst = if tag == IMAGE { &mut canvas } else { &mut overlay };
                let id = apply_frame(&buf, dst)?;
                {
                    let mut l = latest.lock().unwrap();
                    if tag == IMAGE {
                        l.frame = dst.clone();
                    } else {
                        l.ghost = dst.clone();
                    }
                }
                let mut ack = vec![ACK];
                ack.extend(id.to_le_bytes());
                tx.try_send(ack).map_err(|_| bad("space queue closed"))?;
            }
            _ => return Err(bad("unexpected space update")),
        }
    }
    Ok(())
}

/// On the viewer, keep only the latest fully reconstructed image and
/// bounded controls. Neither a slow relay nor a stalled UI builds a backlog.
pub struct Remote {
    latest: Arc<Mutex<Latest>>,
    tx: SyncSender<Vec<u8>>,
    done: Disconnected,
    pub link: Link,
}
impl Remote {
    pub fn start(conn: Conn) -> Self {
        let Conn { reader, mut writer, closer, link } = conn;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(160);
        let latest = Arc::new(Mutex::new(Latest::default()));
        let done = Disconnected::new(link.clone(), closer);
        let end = done.clone();
        let sending = done.clone();
        let (lt, resp) = (latest.clone(), tx.clone());
        thread::spawn(move || {
            let _ = receive(reader, lt, resp, end);
        });
        thread::spawn(move || {
            while !sending.closed() {
                match rx.recv_timeout(PULSE) {
                    Ok(bytes) => {
                        if writer.send(&bytes).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if writer.send(&[HEARTBEAT]).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Self { latest, tx, done, link }
    }
    pub fn closed(&self) -> bool {
        self.done.closed()
    }
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.latest.lock().unwrap().snapshot.clone()
    }
    pub fn frame(&self, revision: u64) -> Option<Arc<Picture>> {
        let data = self.latest.lock().unwrap();
        if data.snapshot.as_ref()?.revision != revision {
            return None;
        }
        data.frame.clone()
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
        if self.tx.try_send(bytes).is_err() {
            self.done.interrupt.close();
        }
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
        s.programs =
            (1..=MAX_PROGRAMS as u64).map(|id| Program { id, name: format!(" App\n{id}\u{202e} "), running: id <= 2, active: id == 1 }).collect();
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
            |s| s.programs.push(Program { id: 100, name: "extra".into(), running: false, active: false }),
        ];
        for modify in cases {
            let mut invalid = s.clone();
            modify(&mut invalid);
            assert!(validate_programs(&mut invalid).is_err());
        }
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
