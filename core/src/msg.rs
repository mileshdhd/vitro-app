//! Messages exchanged inside an encrypted session.
use crate::wire::{bad, Rd, Wr};
use std::io;

pub const CODEC_LZ4: u8 = 1;
pub const CODEC_JPEG: u8 = 2;

/// A rectangle of the screen in encoded form.
#[derive(Clone, Debug, PartialEq)]
pub struct EncRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub codec: u8,
    pub data: Vec<u8>,
}

/// One monitor of the controlled computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// One line of a folder listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEntry {
    pub name: String,
    /// The full path on the computer that listed it.
    pub path: String,
    pub dir: bool,
    pub size: u64,
}

pub const BTN_LEFT: u8 = 0;
pub const BTN_RIGHT: u8 = 1;
pub const BTN_MIDDLE: u8 = 2;
pub const BTN_BACK: u8 = 3;
pub const BTN_FORWARD: u8 = 4;

pub const BYE_USER: u8 = 0;
pub const BYE_HOST_STOPPED: u8 = 1;
pub const BYE_ERROR: u8 = 2;

/// What the controlled computer can do, told once at the start.
/// It runs as a Windows service: the lock screen and system prompts are
/// shown and can be controlled, Ctrl+Alt+Del can be sent.
pub const FEAT_SERVICE: u32 = 1;
pub const FEAT_AUDIO: u32 = 2;
pub const FEAT_FILES: u32 = 4;

/// Ctrl+Alt+Del was asked for but this computer cannot send it.
pub const NOTE_NO_SAS: u8 = 1;
/// Files cannot be touched right now (nobody is signed in, or the screen is locked).
pub const NOTE_FILES_OFF: u8 = 2;
/// The sound of this computer cannot be captured.
pub const NOTE_NO_SOUND: u8 = 3;

/// The largest pointer picture, pixels along one side.
pub const MAX_CURSOR: usize = 256;
pub const MAX_MONITORS: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    // host -> client
    /// Size of the shared screen; sent first and again when it changes.
    Screen {
        width: u32,
        height: u32,
        host_name: String,
    },
    Frame {
        id: u32,
        rects: Vec<EncRect>,
    },
    Pong {
        t: u64,
    },
    /// The host cannot see its own screen for now (it is locked or shows a
    /// system prompt), or can see it again.
    Hidden {
        hidden: bool,
    },
    /// The monitors of the host and which of them is shown.
    Monitors {
        current: u8,
        list: Vec<MonitorInfo>,
    },
    /// A pointer picture the viewer has not seen yet (RGBA, not premultiplied).
    CursorShape {
        id: u32,
        width: u16,
        height: u16,
        hot_x: u16,
        hot_y: u16,
        rgba: Vec<u8>,
    },
    /// The pointer now looks like the picture with this number; 0 = not shown.
    Cursor {
        id: u32,
    },
    /// Someone at the host moved the pointer there (0..=65535 across the screen).
    Pointer {
        x: u16,
        y: u16,
    },
    /// One packet of sound (Opus, 48 kHz stereo).
    Audio {
        data: Vec<u8>,
    },
    /// Answer to `FsList`. `parent` is empty at the starting points.
    FsListing {
        path: String,
        parent: String,
        ok: bool,
        entries: Vec<FsEntry>,
    },
    /// What this host can do (`FEAT_*`).
    Info {
        features: u32,
    },
    /// Something the viewer should tell the person (`NOTE_*`).
    Notice {
        code: u8,
    },
    // both directions
    Clipboard {
        text: String,
    },
    Bye {
        reason: u8,
    },
    /// A file is coming.
    FileOffer {
        id: u32,
        name: String,
        size: u64,
    },
    FileData {
        id: u32,
        data: Vec<u8>,
    },
    /// The sender has sent everything (`ok`) or gave up.
    FileEnd {
        id: u32,
        ok: bool,
    },
    /// From the receiving side: the file is saved at `path`, or (`ok` false)
    /// it is not wanted any more and the sender should stop.
    FileDone {
        id: u32,
        ok: bool,
        path: String,
    },
    // client -> host
    Hello {
        name: String,
    },
    Ack {
        id: u32,
    },
    Ping {
        t: u64,
    },
    /// Pointer position, 0..=65535 across the shared screen.
    Mouse {
        x: u16,
        y: u16,
    },
    Button {
        button: u8,
        down: bool,
    },
    /// Wheel movement in units of 1/120 of a notch.
    Wheel {
        dx: i16,
        dy: i16,
    },
    /// A key by its Windows virtual-key code.
    Key {
        code: u16,
        down: bool,
    },
    /// Text to type as characters, whatever the keyboard layout there.
    Text {
        text: String,
    },
    /// Picture settings chosen by the viewer.
    Settings {
        quality: u8,
        fps: u8,
    },
    /// Ask for the whole screen again.
    Refresh,
    /// Release every key and button that may be held down.
    ReleaseAll,
    /// Show another monitor.
    SelectMonitor {
        index: u8,
    },
    /// Press Ctrl+Alt+Del there.
    Sas,
    /// Send the sound of the host, or stop sending it.
    Sound {
        on: bool,
    },
    /// List a folder of the host; an empty path lists the starting points.
    FsList {
        path: String,
    },
    /// Send the file at `path`; it comes as a `FileOffer` with this number.
    FsGet {
        id: u32,
        path: String,
    },
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Msg::Screen { width, height, host_name } => {
                let mut w = Wr::new(0x01);
                w.u32(*width).u32(*height).str(host_name);
                w.0
            }
            Msg::Frame { id, rects } => {
                let size: usize = rects.iter().map(|r| r.data.len() + 13).sum();
                let mut w = Wr(Vec::with_capacity(size + 9));
                w.u8(0x02).u32(*id).u32(rects.len() as u32);
                for r in rects {
                    w.u16(r.x).u16(r.y).u16(r.w).u16(r.h).u8(r.codec).bytes(&r.data);
                }
                w.0
            }
            Msg::Pong { t } => {
                let mut w = Wr::new(0x03);
                w.u64(*t);
                w.0
            }
            Msg::Hidden { hidden } => vec![0x06, *hidden as u8],
            Msg::Monitors { current, list } => {
                let mut w = Wr::new(0x07);
                w.u8(*current).u8(list.len() as u8);
                for m in list {
                    w.u32(m.width).u32(m.height).u8(m.primary as u8);
                }
                w.0
            }
            Msg::CursorShape { id, width, height, hot_x, hot_y, rgba } => {
                let mut w = Wr(Vec::with_capacity(rgba.len() + 20));
                w.u8(0x08).u32(*id).u16(*width).u16(*height).u16(*hot_x).u16(*hot_y).bytes(rgba);
                w.0
            }
            Msg::Cursor { id } => {
                let mut w = Wr::new(0x09);
                w.u32(*id);
                w.0
            }
            Msg::Pointer { x, y } => {
                let mut w = Wr::new(0x0A);
                w.u16(*x).u16(*y);
                w.0
            }
            Msg::Audio { data } => {
                let mut w = Wr(Vec::with_capacity(data.len() + 5));
                w.u8(0x0B).bytes(data);
                w.0
            }
            Msg::FsListing { path, parent, ok, entries } => {
                let mut w = Wr::new(0x0C);
                w.str(path).str(parent).u8(*ok as u8).u32(entries.len() as u32);
                for e in entries {
                    w.str(&e.name).str(&e.path).u8(e.dir as u8).u64(e.size);
                }
                w.0
            }
            Msg::Info { features } => {
                let mut w = Wr::new(0x0D);
                w.u32(*features);
                w.0
            }
            Msg::Notice { code } => vec![0x0E, *code],
            Msg::Clipboard { text } => {
                let mut w = Wr::new(0x04);
                w.str(text);
                w.0
            }
            Msg::Bye { reason } => vec![0x05, *reason],
            Msg::FileOffer { id, name, size } => {
                let mut w = Wr::new(0x20);
                w.u32(*id).str(name).u64(*size);
                w.0
            }
            Msg::FileData { id, data } => {
                let mut w = Wr(Vec::with_capacity(data.len() + 9));
                w.u8(0x21).u32(*id).bytes(data);
                w.0
            }
            Msg::FileEnd { id, ok } => {
                let mut w = Wr::new(0x22);
                w.u32(*id).u8(*ok as u8);
                w.0
            }
            Msg::FileDone { id, ok, path } => {
                let mut w = Wr::new(0x23);
                w.u32(*id).u8(*ok as u8).str(path);
                w.0
            }
            Msg::Hello { name } => {
                let mut w = Wr::new(0x10);
                w.str(name);
                w.0
            }
            Msg::Ack { id } => {
                let mut w = Wr::new(0x11);
                w.u32(*id);
                w.0
            }
            Msg::Ping { t } => {
                let mut w = Wr::new(0x12);
                w.u64(*t);
                w.0
            }
            Msg::Mouse { x, y } => {
                let mut w = Wr::new(0x13);
                w.u16(*x).u16(*y);
                w.0
            }
            Msg::Button { button, down } => vec![0x14, *button, *down as u8],
            Msg::Wheel { dx, dy } => {
                let mut w = Wr::new(0x15);
                w.i16(*dx).i16(*dy);
                w.0
            }
            Msg::Key { code, down } => {
                let mut w = Wr::new(0x16);
                w.u16(*code).u8(*down as u8);
                w.0
            }
            Msg::Text { text } => {
                let mut w = Wr::new(0x17);
                w.str(text);
                w.0
            }
            Msg::Settings { quality, fps } => vec![0x18, *quality, *fps],
            Msg::Refresh => vec![0x19],
            Msg::ReleaseAll => vec![0x1A],
            Msg::SelectMonitor { index } => vec![0x1B, *index],
            Msg::Sas => vec![0x1C],
            Msg::Sound { on } => vec![0x1D, *on as u8],
            Msg::FsList { path } => {
                let mut w = Wr::new(0x1E);
                w.str(path);
                w.0
            }
            Msg::FsGet { id, path } => {
                let mut w = Wr::new(0x1F);
                w.u32(*id).str(path);
                w.0
            }
        }
    }

    pub fn decode(buf: &[u8]) -> io::Result<Msg> {
        let mut r = Rd::new(buf);
        let m = match r.u8()? {
            0x01 => Msg::Screen { width: r.u32()?, height: r.u32()?, host_name: r.str()? },
            0x02 => {
                let id = r.u32()?;
                let n = r.u32()? as usize;
                if n > 100_000 {
                    return Err(bad("too many rectangles"));
                }
                let mut rects = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    rects.push(EncRect { x: r.u16()?, y: r.u16()?, w: r.u16()?, h: r.u16()?, codec: r.u8()?, data: r.bytes()?.to_vec() });
                }
                Msg::Frame { id, rects }
            }
            0x03 => Msg::Pong { t: r.u64()? },
            0x04 => Msg::Clipboard { text: r.str()? },
            0x05 => Msg::Bye { reason: r.u8()? },
            0x06 => Msg::Hidden { hidden: r.u8()? != 0 },
            0x07 => {
                let current = r.u8()?;
                let n = r.u8()? as usize;
                if n > MAX_MONITORS {
                    return Err(bad("too many monitors"));
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(MonitorInfo { width: r.u32()?, height: r.u32()?, primary: r.u8()? != 0 });
                }
                Msg::Monitors { current, list }
            }
            0x08 => {
                let (id, width, height, hot_x, hot_y) = (r.u32()?, r.u16()?, r.u16()?, r.u16()?, r.u16()?);
                let rgba = r.bytes()?;
                let (w, h) = (width as usize, height as usize);
                if w == 0 || h == 0 || w > MAX_CURSOR || h > MAX_CURSOR || rgba.len() != w * h * 4 {
                    return Err(bad("bad pointer picture"));
                }
                Msg::CursorShape { id, width, height, hot_x, hot_y, rgba: rgba.to_vec() }
            }
            0x09 => Msg::Cursor { id: r.u32()? },
            0x0A => Msg::Pointer { x: r.u16()?, y: r.u16()? },
            0x0B => Msg::Audio { data: r.bytes()?.to_vec() },
            0x0C => {
                let (path, parent, ok) = (r.str()?, r.str()?, r.u8()? != 0);
                let n = r.u32()? as usize;
                if n > 2 * crate::files::MAX_ENTRIES {
                    return Err(bad("too many entries"));
                }
                let mut entries = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    entries.push(FsEntry { name: r.str()?, path: r.str()?, dir: r.u8()? != 0, size: r.u64()? });
                }
                Msg::FsListing { path, parent, ok, entries }
            }
            0x0D => Msg::Info { features: r.u32()? },
            0x0E => Msg::Notice { code: r.u8()? },
            0x10 => Msg::Hello { name: r.str()? },
            0x11 => Msg::Ack { id: r.u32()? },
            0x12 => Msg::Ping { t: r.u64()? },
            0x13 => Msg::Mouse { x: r.u16()?, y: r.u16()? },
            0x14 => Msg::Button { button: r.u8()?, down: r.u8()? != 0 },
            0x15 => Msg::Wheel { dx: r.i16()?, dy: r.i16()? },
            0x16 => Msg::Key { code: r.u16()?, down: r.u8()? != 0 },
            0x17 => Msg::Text { text: r.str()? },
            0x18 => Msg::Settings { quality: r.u8()?, fps: r.u8()? },
            0x19 => Msg::Refresh,
            0x1A => Msg::ReleaseAll,
            0x1B => Msg::SelectMonitor { index: r.u8()? },
            0x1C => Msg::Sas,
            0x1D => Msg::Sound { on: r.u8()? != 0 },
            0x1E => Msg::FsList { path: r.str()? },
            0x1F => Msg::FsGet { id: r.u32()?, path: r.str()? },
            0x20 => Msg::FileOffer { id: r.u32()?, name: r.str()?, size: r.u64()? },
            0x21 => Msg::FileData { id: r.u32()?, data: r.bytes()?.to_vec() },
            0x22 => Msg::FileEnd { id: r.u32()?, ok: r.u8()? != 0 },
            0x23 => Msg::FileDone { id: r.u32()?, ok: r.u8()? != 0, path: r.str()? },
            _ => return Err(bad("unknown message")),
        };
        if !r.done() {
            return Err(bad("trailing bytes in message"));
        }
        Ok(m)
    }
}

/// Text from the other computer, made fit to show and to write into a log:
/// no control characters, no line breaks, a sensible length.
pub fn clean_name(name: &str, most: usize) -> String {
    name.chars().filter(|c| !c.is_control() && !is_hidden_mark(*c)).take(most).collect::<String>().trim().to_string()
}

/// Characters that show nothing and change how the text around them is
/// read: marks that turn the direction of writing (with them a name like
/// "photo[turn]gpj.exe" shows as "photoexe.jpg"), and other invisible ones.
/// The two joiners that Persian, Indic scripts and emoji need are left alone.
pub fn is_hidden_mark(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_round_trips() {
        let all = vec![
            Msg::Screen { width: 1920, height: 1080, host_name: "Офис".into() },
            Msg::Frame {
                id: 7,
                rects: vec![
                    EncRect { x: 1, y: 2, w: 3, h: 4, codec: CODEC_LZ4, data: vec![1, 2, 3] },
                    EncRect { x: 0, y: 0, w: 64, h: 64, codec: CODEC_JPEG, data: vec![] },
                ],
            },
            Msg::Pong { t: 99 },
            Msg::Hidden { hidden: true },
            Msg::Monitors {
                current: 1,
                list: vec![MonitorInfo { width: 2560, height: 1440, primary: true }, MonitorInfo { width: 1080, height: 1920, primary: false }],
            },
            Msg::CursorShape { id: 3, width: 2, height: 1, hot_x: 1, hot_y: 0, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8] },
            Msg::Cursor { id: 3 },
            Msg::Pointer { x: 1, y: 65535 },
            Msg::Audio { data: vec![9; 120] },
            Msg::FsListing {
                path: "C:\\Users".into(),
                parent: "C:\\".into(),
                ok: true,
                entries: vec![
                    FsEntry { name: "Документы".into(), path: "C:\\Users\\Документы".into(), dir: true, size: 0 },
                    FsEntry { name: "a.txt".into(), path: "C:\\Users\\a.txt".into(), dir: false, size: u64::MAX },
                ],
            },
            Msg::Info { features: FEAT_SERVICE | FEAT_FILES },
            Msg::Notice { code: NOTE_NO_SAS },
            Msg::Clipboard { text: "привет".into() },
            Msg::Bye { reason: BYE_USER },
            Msg::FileOffer { id: 1, name: "отчёт.pdf".into(), size: 1 << 40 },
            Msg::FileData { id: 1, data: vec![0, 255, 7] },
            Msg::FileEnd { id: 1, ok: true },
            Msg::FileDone { id: 1, ok: false, path: String::new() },
            Msg::Hello { name: "ноутбук".into() },
            Msg::Ack { id: 5 },
            Msg::Ping { t: 1 },
            Msg::Mouse { x: 65535, y: 0 },
            Msg::Button { button: BTN_RIGHT, down: true },
            Msg::Wheel { dx: -120, dy: 240 },
            Msg::Key { code: 0x41, down: false },
            Msg::Text { text: "Ё".into() },
            Msg::Settings { quality: 2, fps: 30 },
            Msg::Refresh,
            Msg::ReleaseAll,
            Msg::SelectMonitor { index: 2 },
            Msg::Sas,
            Msg::Sound { on: true },
            Msg::FsList { path: String::new() },
            Msg::FsGet { id: 4, path: "D:\\x.bin".into() },
        ];
        for m in all {
            assert_eq!(Msg::decode(&m.encode()).unwrap(), m);
        }
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(Msg::decode(&[]).is_err());
        assert!(Msg::decode(&[0x02, 1, 0, 0, 0, 255, 255, 255, 255]).is_err());
        assert!(Msg::decode(&[0x19, 0]).is_err());
        assert!(Msg::decode(&[0x04, 2, 0, 0, 0, 0xff, 0xfe]).is_err());
        // A pointer picture whose size does not match its data, or is huge.
        let bad_shape = Msg::CursorShape { id: 1, width: 2, height: 2, hot_x: 0, hot_y: 0, rgba: vec![0; 8] };
        assert!(Msg::decode(&bad_shape.encode()).is_err());
        let huge = Msg::CursorShape { id: 1, width: 300, height: 1, hot_x: 0, hot_y: 0, rgba: vec![0; 1200] };
        assert!(Msg::decode(&huge.encode()).is_err());
        assert!(Msg::decode(&[0x07, 0, 200]).is_err());
        assert!(Msg::decode(&[0x0C, 0, 0, 0, 0, 0, 0, 0, 0, 1, 255, 255, 255, 255]).is_err());
        // Every single byte as a message, and every truncation of a real one.
        for b in 0..=255u8 {
            let _ = Msg::decode(&[b]);
        }
        let real = Msg::FsListing {
            path: "p".into(),
            parent: "q".into(),
            ok: true,
            entries: vec![FsEntry { name: "n".into(), path: "p/n".into(), dir: false, size: 3 }],
        }
        .encode();
        for cut in 0..real.len() {
            assert!(Msg::decode(&real[..cut]).is_err());
        }
    }

    #[test]
    fn names_from_the_other_side_are_cleaned() {
        assert_eq!(clean_name("  Офис\r\n2026-01-01 session started\u{1b}[31m  ", 64), "Офис2026-01-01 session started[31m");
        assert_eq!(clean_name(&"x".repeat(100), 64).len(), 64);
    }
}
