//! The record of who connected to this computer and who tried to: a file
//! beside the settings, one line per event. It is written by the part that
//! lets others in, whether or not the window is open.
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use vitro_core::hostsvc::HostEvent;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Started,
    Ended,
    Wrong,
    Declined,
    /// A computer may come in without a question from now on.
    Trusted,
    Locked,
    Rotated,
    /// A file arrived at this computer during a session.
    FileIn,
    /// A file was taken from this computer during a session.
    FileOut,
}

impl Kind {
    /// What tells who was here and what they did, as opposed to the noise
    /// strangers can make at will.
    fn about_a_session(self) -> bool {
        !matches!(self, Kind::Wrong | Kind::Locked | Kind::Rotated)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Seconds since 1970.
    pub t: u64,
    pub kind: Kind,
    /// The address the other computer called from, if known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_server: bool,
    /// The name the other computer gave itself.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub peer: String,
    /// How long the session or the lock lasted.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub secs: u64,
    /// The name of the file that came or was taken.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Files that came to this computer and files taken from it in the session.
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub files_in: u32,
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub files_out: u32,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero32(n: &u32) -> bool {
    *n == 0
}

impl Entry {
    pub fn blank(t: u64, kind: Kind) -> Entry {
        Entry { t, kind, from: String::new(), via_server: false, peer: String::new(), secs: 0, name: String::new(), files_in: 0, files_out: 0 }
    }

    pub fn of(event: &HostEvent, t: u64) -> Entry {
        let blank = Entry::blank(t, Kind::Rotated);
        match event {
            HostEvent::Started { peer, from, via_server } => {
                Entry { kind: Kind::Started, from: from.clone(), via_server: *via_server, peer: peer.clone(), ..blank }
            }
            HostEvent::Ended { peer, from, via_server, secs, files_in, files_out } => Entry {
                kind: Kind::Ended,
                from: from.clone(),
                via_server: *via_server,
                peer: peer.clone(),
                secs: *secs,
                files_in: *files_in,
                files_out: *files_out,
                ..blank
            },
            HostEvent::File { name, taken } => Entry { kind: if *taken { Kind::FileOut } else { Kind::FileIn }, name: name.clone(), ..blank },
            HostEvent::WrongPassword { from, via_server } => Entry { kind: Kind::Wrong, from: from.clone(), via_server: *via_server, ..blank },
            HostEvent::Declined { from, via_server } => Entry { kind: Kind::Declined, from: from.clone(), via_server: *via_server, ..blank },
            HostEvent::Trusted { name, from } => Entry { kind: Kind::Trusted, from: from.clone(), peer: name.clone(), ..blank },
            HostEvent::Locked { secs } => Entry { kind: Kind::Locked, secs: *secs, ..blank },
            HostEvent::Rotated => blank,
        }
    }
}

/// The file grows to about this size and is then cut down: the newest
/// records of sessions stay up to half of it, the newest of everything else
/// up to a quarter. Wrong passwords, which any stranger can produce by the
/// hundred, therefore never push out the record of who was really here.
const MOST_BYTES: u64 = 256 * 1024;

/// The lines of an overgrown journal that are kept.
fn cut_down(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut keep = vec![false; lines.len()];
    let (mut sessions, mut rest) = (MOST_BYTES as usize / 2, MOST_BYTES as usize / 4);
    for (i, line) in lines.iter().enumerate().rev() {
        let Ok(entry) = serde_json::from_str::<Entry>(line) else { continue };
        let room = if entry.kind.about_a_session() { &mut sessions } else { &mut rest };
        if *room > line.len() {
            *room -= line.len() + 1;
            keep[i] = true;
        } else {
            *room = 0;
        }
    }
    let mut out = String::new();
    for (line, _) in lines.iter().zip(&keep).filter(|(_, k)| **k) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub struct Journal {
    path: PathBuf,
    /// Size and age of the file when it was last looked at, for a journal
    /// that another process writes.
    looked: Mutex<Option<(u64, Option<std::time::SystemTime>)>>,
    writing: Mutex<()>,
    /// Grows with every entry, so the window knows when to read again.
    pub version: AtomicU64,
}

impl Journal {
    pub fn new(path: PathBuf) -> Journal {
        Journal { path, looked: Mutex::new(None), writing: Mutex::new(()), version: AtomicU64::new(1) }
    }

    /// Notices what another process wrote: the version grows when the file
    /// is not what it was at the last look.
    pub fn watch(&self) {
        let now = std::fs::metadata(&self.path).ok().map(|m| (m.len(), m.modified().ok())).unwrap_or((0, None));
        let mut looked = self.looked.lock().unwrap();
        if *looked != Some(now) {
            if looked.is_some() {
                self.version.fetch_add(1, Ordering::SeqCst);
            }
            *looked = Some(now);
        }
    }

    pub fn add(&self, entry: &Entry) {
        let Ok(line) = serde_json::to_string(entry) else { return };
        let _guard = self.writing.lock().unwrap();
        if std::fs::metadata(&self.path).map(|m| m.len() > MOST_BYTES).unwrap_or(false) {
            if let Ok(text) = std::fs::read_to_string(&self.path) {
                let _ = std::fs::write(&self.path, cut_down(&text));
            }
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(file, "{line}");
        }
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    /// Everything on record, oldest first. Lines that cannot be read are skipped.
    pub fn read(&self) -> Vec<Entry> {
        let _guard = self.writing.lock().unwrap();
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    pub fn clear(&self) {
        let _guard = self.writing.lock().unwrap();
        let _ = std::fs::remove_file(&self.path);
        self.version.fetch_add(1, Ordering::SeqCst);
    }
}

/// What happened since the journal was last looked at.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct News {
    /// Sessions that began.
    pub sessions: usize,
    pub wrong: usize,
    /// The newest session among them: who and when.
    pub last: Option<Entry>,
}

pub fn news(entries: &[Entry], seen: u64) -> News {
    let mut n = News::default();
    for e in entries.iter().filter(|e| e.t > seen) {
        match e.kind {
            Kind::Started => {
                n.sessions += 1;
                n.last = Some(e.clone());
            }
            // The end of a session always knows the name of the other computer.
            Kind::Ended => {
                if let Some(last) = n.last.as_mut().filter(|last| last.kind == Kind::Started && last.from == e.from) {
                    *last = Entry { t: last.t, ..e.clone() };
                }
            }
            Kind::Wrong => n.wrong += 1,
            _ => {}
        }
    }
    n
}

/// Year, month, day, hour, minute of a moment `offset_min` minutes east of UTC.
pub fn civil(secs: u64, offset_min: i32) -> (i64, u32, u32, u32, u32) {
    let s = secs as i64 + offset_min as i64 * 60;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m as u32, d as u32, (rem / 3600) as u32, (rem % 3600 / 60) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_kept_and_summed_up() {
        let path = std::env::temp_dir().join(format!("vitro-journal-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let j = Journal::new(path.clone());
        let v0 = j.version.load(Ordering::SeqCst);
        let events = [
            (100, HostEvent::WrongPassword { from: "203.0.113.5".into(), via_server: false }),
            (200, HostEvent::Started { peer: "office".into(), from: "198.51.100.7".into(), via_server: true }),
            (230, HostEvent::File { name: "report.docx".into(), taken: true }),
            (260, HostEvent::Ended { peer: "office".into(), from: "198.51.100.7".into(), via_server: true, secs: 60, files_in: 0, files_out: 1 }),
            (300, HostEvent::WrongPassword { from: "203.0.113.5".into(), via_server: false }),
            (301, HostEvent::Locked { secs: 60 }),
            (302, HostEvent::Rotated),
            (400, HostEvent::Declined { from: String::new(), via_server: true }),
            (450, HostEvent::Trusted { name: "office".into(), from: "198.51.100.7".into() }),
        ];
        for (t, e) in &events {
            j.add(&Entry::of(e, *t));
        }
        assert_eq!(j.version.load(Ordering::SeqCst), v0 + 9);
        let all = j.read();
        assert_eq!(all.len(), 9);
        assert_eq!(all[8], Entry { peer: "office".into(), from: "198.51.100.7".into(), ..Entry::blank(450, Kind::Trusted) });
        assert_eq!(all[2], Entry { name: "report.docx".into(), ..Entry::blank(230, Kind::FileOut) });
        let ended =
            Entry { from: "198.51.100.7".into(), via_server: true, peer: "office".into(), secs: 60, files_out: 1, ..Entry::blank(260, Kind::Ended) };
        assert_eq!(all[3], ended);
        // Rubbish in the file does not hide the rest, nor does a kind of
        // record a later version may add.
        let more = b"not json\n{\"t\":460,\"kind\":\"something new\"}\n{\"t\":500,\"kind\":\"started\"}\n";
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(more).unwrap();
        assert_eq!(j.read().len(), 10);

        let n = news(&all, 0);
        assert_eq!((n.sessions, n.wrong), (1, 2));
        let last = n.last.unwrap();
        assert_eq!((last.t, last.peer.as_str(), last.secs, last.via_server), (200, "office", 60, true));
        // Looked at up to the session: only what came later is news.
        let n = news(&all, 260);
        assert_eq!((n.sessions, n.wrong, n.last), (0, 1, None));
        assert_eq!(news(&all, 400), News::default(), "what the owner did is no news");
        j.clear();
        assert!(j.read().is_empty());
    }

    #[test]
    fn the_file_does_not_grow_without_end() {
        let path = std::env::temp_dir().join(format!("vitro-journal-big-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let j = Journal::new(path.clone());
        let e = HostEvent::WrongPassword { from: "203.0.113.5".into(), via_server: false };
        for t in 0..6000u64 {
            j.add(&Entry::of(&e, t));
        }
        assert!(std::fs::metadata(&path).unwrap().len() < MOST_BYTES + 4096);
        let all = j.read();
        assert_eq!(all.last().unwrap().t, 5999, "the newest entries are the ones that stay");
        assert!(all.len() > 500 && all.len() < 6000);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wrong_passwords_do_not_push_out_the_record_of_sessions() {
        let path = std::env::temp_dir().join(format!("vitro-journal-flood-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let j = Journal::new(path.clone());
        // Someone was here, and took a file.
        j.add(&Entry::of(&HostEvent::Started { peer: String::new(), from: "198.51.100.7".into(), via_server: false }, 10));
        j.add(&Entry::of(&HostEvent::File { name: "accounts.xlsx".into(), taken: true }, 20));
        let ended = HostEvent::Ended { peer: "stranger".into(), from: "198.51.100.7".into(), via_server: false, secs: 50, files_in: 0, files_out: 1 };
        j.add(&Entry::of(&ended, 60));
        // Then a flood of wrong passwords, many times the size of the file.
        let wrong = HostEvent::WrongPassword { from: "203.0.113.5".into(), via_server: false };
        for t in 100..30_100u64 {
            j.add(&Entry::of(&wrong, t));
        }
        assert!(std::fs::metadata(&path).unwrap().len() < MOST_BYTES + 4096);
        let all = j.read();
        let kinds: Vec<Kind> = all.iter().take(3).map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Started, Kind::FileOut, Kind::Ended], "the session is still on record, in its place");
        assert_eq!(all.last().unwrap().t, 30_099);
        let n = news(&all, 0);
        assert_eq!(n.sessions, 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn dates_are_worked_out_without_a_calendar_library() {
        assert_eq!(civil(0, 0), (1970, 1, 1, 0, 0));
        assert_eq!(civil(1_795_177_260, 0), (2026, 11, 20, 12, 21));
        assert_eq!(civil(1_795_177_260, 60), (2026, 11, 20, 13, 21));
        assert_eq!(civil(1_709_251_199, 0), (2024, 2, 29, 23, 59), "a leap day");
        assert_eq!(civil(1_709_251_199, 180), (2024, 3, 1, 2, 59));
        assert_eq!(civil(3600, -300), (1969, 12, 31, 20, 0));
    }
}
