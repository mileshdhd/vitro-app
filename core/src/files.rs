//! File transfer between the two computers: names that are safe to create,
//! receiving into a folder, reading a file out in pieces, listing folders.
use crate::msg::{FsEntry, Msg};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Size of the pieces a file travels in. Small enough for screen updates to
/// slip in between them.
pub const CHUNK: usize = 32 * 1024;
/// The largest piece accepted from the other side.
pub const MAX_CHUNK: usize = 1024 * 1024;
/// Files received at the same time.
pub const MAX_ACTIVE: usize = 8;
/// Entries of one folder that are listed; the rest is cut off.
pub const MAX_ENTRIES: usize = 4000;

/// Where files go and where browsing starts on a computer.
#[derive(Clone, Debug)]
pub struct Home {
    /// Folder for received files.
    pub inbox: PathBuf,
    /// Starting points for browsing: (shown name, path).
    pub roots: Vec<(String, PathBuf)>,
}

/// The folders of the person running the program, from the environment.
pub fn default_home() -> Home {
    let profile = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home_in(&profile)
}

/// The same for any profile folder.
pub fn home_in(profile: &Path) -> Home {
    let mut roots = Vec::new();
    for name in ["Desktop", "Downloads", "Documents", "Pictures", "Videos"] {
        let p = profile.join(name);
        if p.is_dir() {
            roots.push((name.to_string(), p));
        }
    }
    if roots.is_empty() {
        roots.push((profile.display().to_string(), profile.to_path_buf()));
    }
    if cfg!(windows) {
        for letter in b'C'..=b'Z' {
            let drive = format!("{}:\\", letter as char);
            if Path::new(&drive).is_dir() {
                roots.push((drive.clone(), PathBuf::from(drive)));
            }
        }
    } else {
        roots.push(("/".into(), PathBuf::from("/")));
    }
    let downloads = profile.join("Downloads");
    let base = if downloads.is_dir() { downloads } else { profile.to_path_buf() };
    Home { inbox: base.join("Vitro"), roots }
}

/// A file name that is safe to create in a folder, whatever was sent: no
/// folders, no characters a file system refuses, no device names, nothing
/// that Windows acts on before anyone opens it.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !crate::msg::is_hidden_mark(*c) && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    while clean.ends_with(['.', ' ']) {
        clean.pop();
    }
    let clean = clean.trim_start().to_string();
    let mut clean = if clean.is_empty() { "file".to_string() } else { clean };
    if is_device_name(&clean) {
        clean.insert(0, '_');
    }
    if clean.chars().count() > 180 {
        // Keep the ending, which tells what kind of file it is.
        let (stem, ext) = split_ext(&clean);
        let ext: String = ext.chars().take(20).collect();
        let stem: String = stem.chars().take(180 - ext.chars().count()).collect();
        clean = format!("{stem}{ext}");
    }
    if acts_unopened(&clean) {
        clean.push_str(".download");
    }
    clean
}

/// True for files that work as soon as their folder is on the screen. The
/// picture of a shortcut may be said to lie on a server of the sender:
/// Windows then signs in there and gives away the name and the password hash
/// of the person. Browsers rename such downloads in the same way.
fn acts_unopened(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
    name == "desktop.ini"
        || (ending.starts_with('{') && ending.ends_with('}'))
        || matches!(ending, "lnk" | "url" | "pif" | "scf" | "local" | "theme" | "library-ms" | "search-ms" | "searchconnector-ms")
}

/// True for the names Windows keeps for devices, with any ending: "CON",
/// "nul.txt", "COM1"…
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit())
}

/// The path of a file or folder on this computer as the other side may name
/// it: a full path on a local or mapped drive. Not allowed are network
/// paths ("\\\\server\\share": with them this computer would sign in to any
/// server the other side names), device paths, "..", and on Windows the
/// hidden streams of a file and device names.
pub fn local_path(path: &str) -> io::Result<PathBuf> {
    if path_is_local(path, cfg!(windows)) {
        Ok(PathBuf::from(path))
    } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "not a path on this computer"))
    }
}

fn path_is_local(path: &str, windows: bool) -> bool {
    let b = path.as_bytes();
    let sep = |c: u8| c == b'/' || (windows && c == b'\\');
    if path.contains('\0') || (b.len() >= 2 && sep(b[0]) && sep(b[1])) {
        return false;
    }
    let rest = if windows {
        if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b[2])) {
            return false;
        }
        &path[3..]
    } else {
        if !path.starts_with('/') {
            return false;
        }
        &path[1..]
    };
    rest.split(|c: char| c == '/' || (windows && c == '\\')).all(|part| part != ".." && !(windows && (part.contains(':') || is_device_name(part))))
}

/// Tells Windows that a file came from another computer, as a browser does
/// for a download: programs and documents with macros then open with the
/// caution due to them. Other systems have nothing of the kind.
fn mark_as_received(path: &Path) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// "photo.jpg" -> ("photo", ".jpg"); "archive" -> ("archive", "").
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// A path in `dir` for `name` that does not exist yet: "a.txt", "a (2).txt"…
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = split_ext(name);
    for n in 2..10_000 {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem} ({}){ext}", std::process::id()))
}

struct Incoming {
    file: File,
    part: PathBuf,
    dest: PathBuf,
    size: u64,
    got: u64,
}

/// The files that are being received.
#[derive(Default)]
pub struct Inbox {
    active: HashMap<u32, Incoming>,
}

impl Inbox {
    pub fn new() -> Inbox {
        Inbox::default()
    }

    /// Starts receiving a file into `dir`. Returns the name it will have.
    pub fn offer(&mut self, dir: &Path, id: u32, name: &str, size: u64) -> io::Result<String> {
        if self.active.len() >= MAX_ACTIVE || self.active.contains_key(&id) {
            return Err(io::Error::other("too many files at once"));
        }
        std::fs::create_dir_all(dir)?;
        let dest = unique_path(dir, &safe_name(name));
        let mut part = dest.clone().into_os_string();
        part.push(".vitro-part");
        let part = PathBuf::from(part);
        let file = File::create(&part)?;
        let shown = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.active.insert(id, Incoming { file, part, dest, size, got: 0 });
        Ok(shown)
    }

    /// Writes the next piece. Returns how much has arrived, or `None` for a
    /// file that is not being received. An error ends that file.
    pub fn data(&mut self, id: u32, data: &[u8]) -> io::Result<Option<u64>> {
        let Some(f) = self.active.get_mut(&id) else {
            return Ok(None);
        };
        let result = if data.len() > MAX_CHUNK || f.got + data.len() as u64 > f.size {
            Err(io::Error::other("more data than announced"))
        } else {
            f.file.write_all(data)
        };
        match result {
            Ok(()) => {
                f.got += data.len() as u64;
                Ok(Some(f.got))
            }
            Err(e) => {
                self.drop_file(id);
                Err(e)
            }
        }
    }

    /// The sender is done (`ok`) or gave up. Returns where the file is now.
    pub fn end(&mut self, id: u32, ok: bool) -> Option<io::Result<PathBuf>> {
        let f = self.active.remove(&id)?;
        let Incoming { mut file, part, dest, size, got } = f;
        if !ok || got != size {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Some(Err(io::Error::other("the transfer was not completed")));
        }
        let done = file.flush().and_then(|_| {
            drop(file);
            // Before the file gets the name people open it by.
            mark_as_received(&part);
            // Someone may have created a file with this name in the meantime.
            let dest = if dest.exists() {
                let dir = dest.parent().unwrap_or(Path::new("."));
                unique_path(dir, &dest.file_name().unwrap_or_default().to_string_lossy())
            } else {
                dest
            };
            std::fs::rename(&part, &dest).map(|_| dest)
        });
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        Some(done)
    }

    pub fn has(&self, id: u32) -> bool {
        self.active.contains_key(&id)
    }

    fn drop_file(&mut self, id: u32) {
        if let Some(f) = self.active.remove(&id) {
            drop(f.file);
            let _ = std::fs::remove_file(&f.part);
        }
    }

    /// Gives up on a file and removes what has arrived of it.
    pub fn cancel(&mut self, id: u32) {
        self.drop_file(id);
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // Half-received files are of no use to anyone.
        let ids: Vec<u32> = self.active.keys().copied().collect();
        for id in ids {
            self.drop_file(id);
        }
    }
}

/// Reads the file at `path` and hands it to `send` as an offer, pieces and an
/// end mark. `progress` hears how many bytes have gone. Blocks until done.
/// The other side always gets an end mark once the offer went out.
pub fn send_file(
    path: &Path,
    id: u32,
    cancel: &AtomicBool,
    send: &mut dyn FnMut(Msg) -> io::Result<()>,
    progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let size = meta.len();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
    send(Msg::FileOffer { id, name, size })?;
    let mut sent = 0u64;
    let mut buf = vec![0u8; CHUNK];
    let result = (|| -> io::Result<()> {
        while sent < size {
            if cancel.load(Ordering::SeqCst) {
                return Err(io::Error::other("cancelled"));
            }
            let want = CHUNK.min((size - sent) as usize);
            let n = file.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::other("the file became shorter"));
            }
            send(Msg::FileData { id, data: buf[..n].to_vec() })?;
            sent += n as u64;
            progress(sent, size);
        }
        Ok(())
    })();
    send(Msg::FileEnd { id, ok: result.is_ok() })?;
    result
}

/// What a folder holds, folders first. An empty `path` lists the starting
/// points of `home`.
pub fn list(path: &str, home: &Home) -> io::Result<(String, Vec<FsEntry>)> {
    if path.is_empty() {
        let entries = home.roots.iter().map(|(name, p)| FsEntry { name: name.clone(), path: p.display().to_string(), dir: true, size: 0 }).collect();
        return Ok((String::new(), entries));
    }
    let dir = local_path(path)?;
    let dir = dir.as_path();
    let mut entries = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        // Follows links, so a link to a folder opens like a folder.
        let Ok(meta) = std::fs::metadata(e.path()) else {
            continue;
        };
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        entries.push(FsEntry {
            name: e.file_name().to_string_lossy().to_string(),
            path: e.path().display().to_string(),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
        });
        if entries.len() >= MAX_ENTRIES {
            break;
        }
    }
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    // One level up; from a starting point or a drive, back to the starting points.
    let is_root = home.roots.iter().any(|(_, p)| p == dir);
    let parent = if is_root { String::new() } else { dir.parent().map(|p| p.display().to_string()).unwrap_or_default() };
    Ok((parent, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vitro-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_from_the_other_side_cannot_leave_the_folder() {
        assert_eq!(safe_name("report.pdf"), "report.pdf");
        assert_eq!(safe_name("..\\..\\Windows\\System32\\evil.dll"), "evil.dll");
        assert_eq!(safe_name("/etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\autoexec.bat"), "autoexec.bat");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("a<b>c:d\"e|f?g*h\u{7}.txt"), "abcdefgh.txt");
        assert_eq!(safe_name("name. . "), "name");
        assert_eq!(safe_name("con"), "_con");
        assert_eq!(safe_name("COM1.txt"), "_COM1.txt");
        assert_eq!(safe_name("comet.txt"), "comet.txt");
        assert_eq!(safe_name("отчёт за год.docx"), "отчёт за год.docx");
        // Marks that turn the direction of writing would show this name as
        // "photoexe.jpg"; without them it shows what it is.
        assert_eq!(safe_name("photo\u{202E}gpj.exe"), "photogpj.exe");
        assert_eq!(safe_name("a\u{200B}b\u{2066}c\u{FEFF}.txt"), "abc.txt");
        assert_eq!(safe_name("nul .txt"), "_nul .txt");
        // Windows acts on these while they only lie in an open folder.
        for name in ["фото.lnk", "Сайт.URL", "a.scf", "desktop.ini", "Документы.library-ms", "b.searchConnector-ms", "c.theme", "Vitro.exe.local"]
        {
            assert_eq!(safe_name(name), format!("{name}.download"));
        }
        assert_eq!(safe_name("отчёт.{00021401-0000-0000-C000-000000000046}"), "отчёт.{00021401-0000-0000-C000-000000000046}.download");
        assert_eq!(safe_name("a.lnk. "), "a.lnk.download");
        for name in ["a.lnk.download", "url", "lnk.txt", "мой desktop.ini.txt", "setup.exe"] {
            assert_eq!(safe_name(name), name);
        }
        let long = format!("{}.tar.gz", "я".repeat(400));
        let cut = safe_name(&long);
        assert!(cut.chars().count() <= 180 && cut.ends_with(".gz"));
    }

    #[test]
    fn only_paths_on_this_computer_may_be_named() {
        for ok in ["C:\\", "C:\\Users\\me\\Desktop", "d:/work/a.txt", "Z:\\share\\отчёт.docx", "C:\\a.b\\c.d.e", "C:\\con1\\comet.txt"] {
            assert!(path_is_local(ok, true), "{ok}");
        }
        for bad in [
            "",
            "\\\\server\\share\\a.txt",
            "//server/share",
            "\\\\?\\C:\\Windows",
            "\\\\.\\PhysicalDrive0",
            "\\/server/share",
            "C:",
            "C:a.txt",
            "a.txt",
            "\\Windows",
            "C:\\Users\\..\\Windows",
            "C:\\a.txt:hidden",
            "C:\\dir::$DATA",
            "C:\\dir\\NUL",
            "C:\\dir\\com1.txt",
            "C:\\dir\\CON\\x",
            "C:\\a\0b",
        ] {
            assert!(!path_is_local(bad, true), "{bad}");
        }
        for ok in ["/", "/home/me", "/home/me/a:b.txt", "/tmp/nul", "/home/me/back\\slash"] {
            assert!(path_is_local(ok, false), "{ok}");
        }
        for bad in ["", "//server/share", "relative/path", "/home/../etc", "/a/..", "C:\\Windows"] {
            assert!(!path_is_local(bad, false), "{bad}");
        }
        assert!(local_path(if cfg!(windows) { "\\\\server\\share" } else { "//server/share" }).is_err());
    }

    #[test]
    fn a_file_arrives_whole_and_never_replaces_another() {
        let dir = temp("in");
        std::fs::write(dir.join("a.txt"), b"old").unwrap();
        let mut inbox = Inbox::new();
        assert_eq!(inbox.offer(&dir, 1, "sub/a.txt", 10).unwrap(), "a (2).txt");
        assert_eq!(inbox.data(1, b"hello").unwrap(), Some(5));
        assert!(!dir.join("a (2).txt").exists(), "not there until it is complete");
        assert_eq!(inbox.data(1, b"world").unwrap(), Some(10));
        assert_eq!(inbox.data(9, b"x").unwrap(), None);
        let path = inbox.end(1, true).unwrap().unwrap();
        assert_eq!(path, dir.join("a (2).txt"));
        assert_eq!(std::fs::read(&path).unwrap(), b"helloworld");
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"old");
        // More than announced, a short file and a sender that gave up leave nothing behind.
        inbox.offer(&dir, 2, "b.bin", 3).unwrap();
        assert!(inbox.data(2, b"toolong").is_err());
        assert!(inbox.end(2, true).is_none());
        inbox.offer(&dir, 3, "c.bin", 3).unwrap();
        inbox.data(3, b"ab").unwrap();
        assert!(inbox.end(3, true).unwrap().is_err());
        inbox.offer(&dir, 4, "d.bin", 3).unwrap();
        assert!(inbox.end(4, false).unwrap().is_err());
        inbox.offer(&dir, 5, "e.bin", 3).unwrap();
        drop(inbox);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["a (2).txt", "a.txt"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_is_read_out_in_pieces_and_put_together_again() {
        let dir = temp("out");
        let body: Vec<u8> = (0..CHUNK * 2 + 777).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(dir.join("big.bin"), &body).unwrap();
        let mut msgs = Vec::new();
        let mut seen = 0u64;
        send_file(&dir.join("big.bin"), 7, &AtomicBool::new(false), &mut |m| Ok(msgs.push(m)), &mut |done, _| seen = done).unwrap();
        assert_eq!(seen, body.len() as u64);
        assert_eq!(msgs.len(), 5, "offer, three pieces, end");
        let mut inbox = Inbox::new();
        let into = dir.join("received");
        for m in msgs {
            match m {
                Msg::FileOffer { id, name, size } => {
                    inbox.offer(&into, id, &name, size).unwrap();
                }
                Msg::FileData { id, data } => {
                    inbox.data(id, &data).unwrap();
                }
                Msg::FileEnd { id, ok } => {
                    assert!(ok);
                    assert_eq!(std::fs::read(inbox.end(id, ok).unwrap().unwrap()).unwrap(), body);
                }
                _ => unreachable!(),
            }
        }
        // A cancelled transfer still tells the other side that it ended.
        let mut msgs = Vec::new();
        let r = send_file(&dir.join("big.bin"), 8, &AtomicBool::new(true), &mut |m| Ok(msgs.push(m)), &mut |_, _| {});
        assert!(r.is_err());
        assert!(matches!(msgs.last(), Some(Msg::FileEnd { id: 8, ok: false })));
        assert!(send_file(&dir.join("missing"), 9, &AtomicBool::new(false), &mut |_| Ok(()), &mut |_, _| {}).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn folders_are_listed_with_a_way_back() {
        let dir = temp("list");
        std::fs::create_dir_all(dir.join("Zeta")).unwrap();
        std::fs::create_dir_all(dir.join("alpha")).unwrap();
        std::fs::write(dir.join("b.txt"), b"12345").unwrap();
        std::fs::write(dir.join("A.txt"), b"1").unwrap();
        let home = Home { inbox: dir.join("in"), roots: vec![("Start".into(), dir.clone())] };
        let (parent, roots) = list("", &home).unwrap();
        assert_eq!((parent.as_str(), roots.len(), roots[0].name.as_str(), roots[0].dir), ("", 1, "Start", true));
        let (parent, entries) = list(&roots[0].path, &home).unwrap();
        assert_eq!(parent, "", "from a starting point the way back leads to the starting points");
        let names: Vec<(&str, bool, u64)> = entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
        assert_eq!(names, [("alpha", true, 0), ("Zeta", true, 0), ("A.txt", false, 1), ("b.txt", false, 5)]);
        let (parent, entries) = list(&entries[0].path, &home).unwrap();
        assert_eq!(parent, dir.display().to_string());
        assert!(entries.is_empty());
        assert!(list(&dir.join("nope").display().to_string(), &home).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
