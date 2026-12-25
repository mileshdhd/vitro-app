//! Settings kept between runs, in a small JSON file.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use vitro_core::code;
use vitro_core::crypto::{random_bytes, DeviceKey};
use vitro_core::hostsvc::Access;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    Dark,
    Light,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Ru,
    En,
}

/// A permanent password in the only form the program needs: a verifier.
/// With it the program can check a password; nobody can connect with it,
/// and the password itself is not stored anywhere.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct Permanent {
    pub salt: String,
    pub iters: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub w0: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pk: String,
    /// How version 0.1 kept it: a value that was enough to connect. It is
    /// turned into a verifier when the settings are read and never written back.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub secret: String,
}

impl Permanent {
    pub fn from_access(a: &Access) -> Permanent {
        Permanent { salt: hex(&a.salt), iters: a.iters, w0: hex(&a.w0), pk: hex(&a.pk), secret: String::new() }
    }

    pub fn access(&self) -> Option<Access> {
        let salt = unhex(&self.salt)?;
        if !self.secret.is_empty() {
            return Some(Access::from_master(salt, self.iters, &unhex(&self.secret)?));
        }
        Some(Access { salt, iters: self.iters, w0: unhex(&self.w0)?, pk: unhex(&self.pk)? })
    }
}

/// A computer this one has connected to.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct Recent {
    pub code: String,
    pub name: String,
    /// When the last session began, in seconds since 1970.
    #[serde(skip_serializing_if = "is_zero")]
    pub last: u64,
    /// The password, if the person asked to remember it: protected by
    /// Windows for this user account. Empty otherwise.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// The person allowed the relay for this code once and for all.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

pub const MAX_RECENT: usize = 12;
/// The frame rates that the settings offer.
pub const FRAME_RATES: [u8; 4] = [15, 30, 60, 120];

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub id: String,
    pub owner: String,
    /// Owner-entered address for an existing manual port forwarding rule.
    pub external_address: String,
    /// Kept separate from the obsolete internet_enabled flag. Do not
    /// re-enable public infrastructure by migrating an older installation.
    #[serde(skip_serializing)]
    pub auto_p2p: bool,
    /// Explicit selection of the interactive direct listener. In particular,
    /// never open an additional port on an existing Windows service install
    /// just because its earlier version had Auto-P2P switched off.
    pub vitro_direct: bool,
    /// Separate, explicit permission for attended P2P alongside the Windows
    /// service. Never turn a legacy outgoing-only preference into a listener.
    #[serde(skip)]
    pub window_p2p: bool,
    /// Controls the interactive host independently of outgoing calls.
    pub accept_incoming: bool,
    /// The permanent code: Auto-P2P stays on after a session and comes back
    /// with the program, so that its code never changes. An explicit choice
    /// of its own, not derived from anything an earlier version kept.
    pub p2p_always: bool,
    pub internet_region: Option<usize>,
    /// Independent secret protected by Windows for this user.
    pub internet_identity: String,
    /// The key by which the computers that this one connects to know it.
    /// Another secret protected in the same way.
    pub device_key: String,
    pub theme: Theme,
    pub lang: Lang,
    pub member_name: String,
    pub ghost_opacity: u8,
    pub allow_control_requests: bool,
    /// Team work: every guest may work in any window that the owner has
    /// open, without a question for each. The owner switched it on.
    pub team_full_access: bool,
    pub port: u16,
    pub upnp: bool,
    pub manual_forward: bool,
    pub stun: bool,
    pub server: String,
    pub server_key: String,
    pub permanent: Option<Permanent>,
    // A legacy ask_before=false must not silently disable approval on
    // private addresses after upgrading. Store future choices separately.
    #[serde(rename = "confirm_lan")]
    pub ask_before: bool,
    pub autostart: bool,
    /// 0 economy, 1 balanced, 2 sharp.
    pub quality: u8,
    /// Pictures a second: what this computer asks of the one it controls,
    /// and the most that its own rooms capture.
    pub fps: u8,
    /// Send real key presses instead of typed characters.
    pub raw_keys: bool,
    pub recent: Vec<Recent>,
    pub advanced_open: bool,
    /// Closing the window keeps the program running beside the clock.
    pub tray: bool,
    /// The hint about that has been shown.
    pub tray_hint_shown: bool,
    /// Pass the sound of the controlled computer to the one that controls it.
    pub sound: bool,
    /// Keep the clipboards of the two computers in step.
    pub clipboard: bool,
    /// Let files travel between the two computers.
    pub files: bool,
    /// Keep a small picture of each recent computer's screen.
    pub thumbs: bool,
    /// The connection journal has been looked at up to this moment
    /// (seconds since 1970).
    pub journal_seen: u64,
    /// The permanent password was taken over from version 0.1 and the
    /// person has not been told yet what that means.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub old_password_notice: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            id: code::new_id(),
            owner: hex(&random_bytes::<16>()),
            external_address: String::new(),
            auto_p2p: false,
            vitro_direct: false,
            window_p2p: false,
            accept_incoming: true,
            p2p_always: false,
            internet_region: None,
            internet_identity: String::new(),
            device_key: String::new(),
            theme: Theme::Dark,
            lang: Lang::Ru,
            member_name: String::new(),
            ghost_opacity: 35,
            allow_control_requests: true,
            team_full_access: false,
            port: code::DEFAULT_PORT,
            upnp: true,
            manual_forward: false,
            stun: false,
            server: String::new(),
            server_key: String::new(),
            permanent: None,
            ask_before: true,
            autostart: false,
            quality: 1,
            fps: 60,
            raw_keys: false,
            recent: Vec::new(),
            advanced_open: false,
            tray: false,
            tray_hint_shown: false,
            sound: true,
            clipboard: true,
            files: true,
            thumbs: true,
            journal_seen: 0,
            old_password_notice: false,
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

/// A secret of 32 bytes that Windows protects for this user.
fn kept_secret(kept: &str) -> Option<[u8; 32]> {
    crate::platform::unprotect(Some(kept).filter(|k| !k.is_empty())?).and_then(|s| unhex::<32>(&s))
}

/// Seconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Why a permanent password is not good enough, if it is not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Weak {
    Short,
    /// Long enough, and among the first ones anybody would try.
    Common,
}

/// The shortest permanent password that is taken.
pub const MIN_PERMANENT: usize = 10;

/// A permanent password guards the computer day and night, and whoever finds
/// the address may try a couple of hundred passwords a day against it, for
/// as long as they like. The check is deliberately simple: length, and the
/// patterns every list of passwords begins with.
pub fn password_weakness(password: &str) -> Option<Weak> {
    let chars: Vec<char> = password.chars().collect();
    if chars.len() < MIN_PERMANENT {
        return Some(Weak::Short);
    }
    let lower = password.to_lowercase();
    let distinct = {
        let mut c = chars.clone();
        c.sort_unstable();
        c.dedup();
        c.len()
    };
    // One or two different characters; digits only and short; a run up or
    // down the alphabet or the digits ("12345678", "abcdefgh").
    let only_digits = chars.iter().all(|c| c.is_ascii_digit());
    let steps: Vec<i32> = chars.windows(2).map(|w| w[1] as i32 - w[0] as i32).collect();
    let run = steps.iter().all(|s| *s == 1) || steps.iter().all(|s| *s == -1);
    if distinct <= 2 || (only_digits && chars.len() < 14) || run {
        return Some(Weak::Common);
    }
    // Rows of the keyboard and the words such lists are made of, with the
    // usual digits and signs around them taken off.
    const ROWS: [&str; 6] = ["qwertyuiop", "asdfghjkl", "zxcvbnm", "йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю"];
    const WORDS: [&str; 28] = [
        "password",
        "passw0rd",
        "parol",
        "пароль",
        "qwerty",
        "йцукен",
        "admin",
        "administrator",
        "админ",
        "letmein",
        "welcome",
        "iloveyou",
        "monkey",
        "dragon",
        "master",
        "login",
        "football",
        "princess",
        "sunshine",
        "superman",
        "computer",
        "vitro",
        "anydesk",
        "remote",
        "desktop",
        "windows",
        "internet",
        "привет",
    ];
    let core: String = lower.trim_matches(|c: char| !c.is_alphabetic()).to_string();
    let in_row = |s: &str| s.chars().count() >= 5 && ROWS.iter().any(|row| row.contains(s) || row.chars().rev().collect::<String>().contains(s));
    if !core.is_empty() && (WORDS.contains(&core.as_str()) || in_row(&core)) {
        return Some(Weak::Common);
    }
    if in_row(&lower) || lower.starts_with("1q2w3e") || lower.starts_with("q1w2e3") || lower.starts_with("1qaz2wsx") {
        return Some(Weak::Common);
    }
    None
}

impl Settings {
    pub fn accepts_tcp(&self) -> bool {
        self.accept_incoming && !self.auto_p2p
    }

    pub fn accepts_p2p(&self) -> bool {
        self.accept_incoming && self.auto_p2p
    }

    pub fn window_receives_p2p(&self, standalone: bool, room: bool) -> bool {
        if standalone {
            self.accepts_p2p()
        } else {
            self.auto_p2p && (self.window_p2p || self.p2p_always || room)
        }
    }

    /// The settings in a file, repaired where needed. `None` if there is no
    /// such file or it does not hold settings.
    pub fn from_file(path: &std::path::Path) -> Option<Settings> {
        let mut s: Settings = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        s.sanitize();
        Some(s)
    }

    pub fn endpoint_identity(&mut self) -> [u8; 32] {
        if let Some(key) = kept_secret(&self.internet_identity) {
            return key;
        }
        let key = random_bytes::<32>();
        self.internet_identity = crate::platform::protect(&hex(&key)).unwrap_or_default();
        key
    }

    /// The key by which other computers know this one. `None` where it could
    /// not be kept: a new key every time would only fill their lists.
    pub fn device_key(&mut self) -> Option<DeviceKey> {
        if let Some(seed) = kept_secret(&self.device_key) {
            return Some(DeviceKey::from_seed(&seed));
        }
        let seed = random_bytes::<32>();
        self.device_key = crate::platform::protect(&hex(&seed))?;
        Some(DeviceKey::from_seed(&seed))
    }

    pub fn permanent_access(&self) -> Option<Access> {
        self.permanent.as_ref()?.access()
    }

    pub fn set_permanent(&mut self, password: &str) {
        self.permanent = Some(Permanent::from_access(&Access::from_password(password)));
    }

    /// Repairs values a hand-edited or damaged file may contain.
    fn sanitize(&mut self) {
        self.stun = false;
        // A legacy P2P-only receiver did not opt in to publishing a TCP
        // listener. Keep reception off until its owner chooses a route.
        if self.auto_p2p && !self.vitro_direct && !self.p2p_always {
            self.accept_incoming = false;
        }
        self.auto_p2p = self.p2p_always && self.accept_incoming;
        self.window_p2p = self.auto_p2p;
        if self.id.len() != 9 || !self.id.bytes().all(|b| b.is_ascii_digit()) {
            self.id = code::new_id();
        }
        if unhex::<16>(&self.owner).is_none() {
            self.owner = hex(&random_bytes::<16>());
        }
        if self.port == 0 {
            self.port = code::DEFAULT_PORT;
        }
        self.quality = self.quality.min(2);
        self.ghost_opacity = self.ghost_opacity.min(85);
        self.member_name = vitro_core::msg::clean_name(&self.member_name, 22);
        if !FRAME_RATES.contains(&self.fps) {
            self.fps = 30;
        }
        // A password stored by version 0.1 becomes a verifier here; the old
        // value is gone from the file with the next save. Whoever copied
        // the file before that could still connect with it, and only a new
        // password ends that: the person is told once.
        if self.permanent.as_ref().is_some_and(|p| !p.secret.is_empty()) {
            self.old_password_notice = true;
        }
        self.permanent = match self.permanent.as_ref().map(|p| p.access()) {
            Some(Some(a)) if (1_000..=2_000_000).contains(&a.iters) => Some(Permanent::from_access(&a)),
            _ => None,
        };
        self.recent.retain(|r| !r.code.is_empty() && r.code.chars().count() <= 300);
        for r in &mut self.recent {
            r.name = r.name.chars().filter(|c| !c.is_control()).take(64).collect();
        }
        self.recent.truncate(MAX_RECENT);
    }

    /// Puts a computer at the head of the recent ones. An older entry with
    /// the same name is the same computer under a code that has since changed
    /// (an address that moved), so it gives way, and what was kept for it
    /// (a password, if any) moves over.
    pub fn remember(&mut self, code: &str, name: &str) {
        let mut entry = Recent { code: code.to_string(), name: name.to_string(), last: now(), ..Default::default() };
        // Two Internet peers can pick identical Windows computer names.
        // Never move a saved password between such entries by display name.
        let internet = |s: &str| {
            s.len() == 12
                || matches!(
                    code::parse_target(s),
                    Ok(code::Target::Direct(_) | code::Target::Direct6(_) | code::Target::Dual(..) | code::Target::Address(..))
                )
        };
        let same = |r: &Recent| r.code == code || (!name.is_empty() && r.name == name && !internet(code) && !internet(&r.code));
        if let Some(old) = self.recent.iter().find(|r| same(r)) {
            entry.password = old.password.clone();
            entry.relay = old.relay && old.code == code;
            if entry.name.is_empty() {
                entry.name = old.name.clone();
            }
        }
        self.recent.retain(|r| !same(r));
        self.recent.insert(0, entry);
        self.recent.truncate(MAX_RECENT);
    }

    pub fn forget(&mut self, code: &str) {
        self.recent.retain(|r| r.code != code);
    }
}

pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn new(custom: Option<PathBuf>) -> Store {
        let dir = custom.unwrap_or_else(|| {
            if let Ok(appdata) = std::env::var("APPDATA") {
                PathBuf::from(appdata).join("Vitro")
            } else if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
                PathBuf::from(xdg).join("vitro")
            } else {
                PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config").join("vitro")
            }
        });
        let _ = std::fs::create_dir_all(&dir);
        Store { dir }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    pub fn log_file(&self) -> PathBuf {
        self.dir.join("vitro.log")
    }

    pub fn journal_file(&self) -> PathBuf {
        self.dir.join("journal.jsonl")
    }

    /// Where the small picture of a recent computer's screen is kept.
    pub fn thumb_file(&self, code: &str) -> PathBuf {
        // Codes are digits or an address somebody typed: only what is safe
        // in a file name is kept, and a check sum tells apart what that merges.
        let safe: String = code.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').take(60).collect();
        let sum = code.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        self.dir.join("thumbs").join(format!("{safe}-{:08x}.jpg", sum as u32))
    }

    pub fn load(&self) -> Settings {
        Settings::from_file(&self.file()).unwrap_or_else(|| {
            let mut s = Settings::default();
            s.sanitize();
            s
        })
    }

    pub fn save(&self, s: &Settings) {
        if let Ok(text) = serde_json::to_string_pretty(s) {
            let tmp = self.dir.join("config.json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, self.file());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::crypto::master_key;

    #[test]
    fn direct_settings_ignore_old_public_services() {
        let mut s: Settings = serde_json::from_str(r#"{"internet_enabled":true,"stun":true,"server":"old.invalid","tray":true}"#).unwrap();
        s.sanitize();
        assert!(s.tray && s.upnp && !s.auto_p2p);
        let old = crate::service::network_key(&s);
        s.server.clear();
        s.stun = false;
        assert_eq!(old, crate::service::network_key(&s));
    }

    #[test]
    fn relay_consent_never_survives_a_restart() {
        let mut legacy: Settings = serde_json::from_str(r#"{"internet_enabled":true,"ask_before":false}"#).unwrap();
        legacy.sanitize();
        assert!(legacy.ask_before && legacy.accepts_tcp() && !legacy.accepts_p2p());
        let mut side: Settings = serde_json::from_str(r#"{"auto_p2p":true}"#).unwrap();
        assert!(!side.window_receives_p2p(false, false));
        assert!(side.window_receives_p2p(false, true));
        side.window_p2p = true;
        assert!(side.window_receives_p2p(false, false));
        side.sanitize();
        assert!(!side.window_receives_p2p(false, true));
        assert!(!side.accepts_tcp() && !side.accepts_p2p() && !side.window_p2p);
        for auto_p2p in [false, true] {
            let settings = Settings { accept_incoming: false, auto_p2p, ..Default::default() };
            let mut back: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            back.sanitize();
            assert!(!back.auto_p2p);
            assert!(!back.accepts_tcp() && !back.accepts_p2p());
            back.accept_incoming = true;
            assert!(back.accepts_tcp() && !back.accepts_p2p());
        }
    }

    #[test]
    fn online_code_keeps_an_independent_identity_after_opt_in() {
        let mut s: Settings = serde_json::from_str(r#"{"tray":true}"#).unwrap();
        assert!(!s.auto_p2p && s.tray);
        assert!(!s.stun);
        let identity = s.endpoint_identity();
        s.auto_p2p = true;
        let text = serde_json::to_string(&s).unwrap();
        assert!(!text.contains(&hex(&identity)));
        let mut reloaded: Settings = serde_json::from_str(&text).unwrap();
        assert!(!reloaded.auto_p2p);
        #[cfg(windows)]
        assert_eq!(identity, reloaded.endpoint_identity());
        reloaded.internet_identity = "corrupt".to_string();
        assert_ne!(identity, reloaded.endpoint_identity());
    }

    #[test]
    fn a_permanent_code_comes_back_by_its_own_switch_only() {
        let restarted = |s: &Settings| {
            let mut back: Settings = serde_json::from_str(&serde_json::to_string(s).unwrap()).unwrap();
            back.sanitize();
            back
        };
        // With a door of its own and beside the Windows service.
        let doors = [true, false];
        let mut s = Settings { auto_p2p: true, p2p_always: true, ..Default::default() };
        let back = restarted(&s);
        assert!(doors.iter().all(|&own| s.window_receives_p2p(own, false) && back.window_receives_p2p(own, false)));
        assert!(!back.accepts_tcp(), "no second way in is opened along with it");
        // Reception as a whole is off: nothing listens, but the choice stays.
        s.accept_incoming = false;
        s.auto_p2p = false;
        let back = restarted(&s);
        assert!(back.p2p_always && !back.accepts_tcp());
        assert!(doors.iter().all(|&own| !back.window_receives_p2p(own, false)));
        // What an earlier version kept about Auto-P2P does not switch it on.
        let mut legacy: Settings = serde_json::from_str(r#"{"auto_p2p":true,"vitro_direct":true}"#).unwrap();
        legacy.sanitize();
        assert!(!legacy.p2p_always && doors.iter().all(|&own| !legacy.window_receives_p2p(own, false)));
    }

    #[test]
    fn this_computer_has_a_key_of_its_own_that_only_it_can_read() {
        let mut s = Settings::default();
        let key = s.device_key().map(|k| k.public());
        assert_eq!(key.is_some(), crate::platform::can_protect(), "a key that cannot be kept is not shown to anybody");
        if key.is_none() {
            return;
        }
        assert_ne!(s.device_key, s.internet_identity);
        assert_ne!(key, Some(DeviceKey::from_seed(&s.endpoint_identity()).public()), "the code and the key have nothing in common");
        let mut back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.device_key().map(|k| k.public()), key);
        back.device_key = "corrupt".into();
        assert_ne!(back.device_key().map(|k| k.public()), key);
    }

    #[test]
    fn a_relay_allowed_for_good_belongs_to_one_code() {
        let mut s = Settings::default();
        s.remember("123456789012", "PC");
        assert!(!s.recent[0].relay);
        s.recent[0].relay = true;
        s.remember("123456789012", "NEW NAME");
        assert!(s.recent[0].relay, "the same computer once more");
        s.remember("210987654321", "NEW NAME");
        assert!(!s.recent[0].relay && s.recent[1].relay);
        s.forget("123456789012");
        s.remember("123456789012", "PC");
        assert!(!s.recent[0].relay, "struck off the list, it has to be asked about again");
    }

    #[test]
    fn a_name_is_not_enough_to_inherit_a_saved_internet_password() {
        let mut s = Settings::default();
        let code = code::internet_code("12.34.56.78:47047".parse().unwrap());
        let number = code.as_str();
        assert!(matches!(code::parse_target(number), Ok(code::Target::Direct(_))));
        s.remember(number, "PC");
        s.recent[0].password = "kept".into();
        s.remember("123456789", "PC");
        assert_eq!(s.recent.len(), 2);
        assert!(s.recent[0].password.is_empty());
        s.remember(number, "PC");
        assert_eq!(&s.recent[0].password, "kept");
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vitro-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn direct_is_opt_in_and_never_enables_a_directory_even_with_stale_flags() {
        let mut s: Settings = serde_json::from_str(r#"{"auto_p2p":false}"#).unwrap();
        assert!(!s.vitro_direct);
        s.vitro_direct = true;
        s.auto_p2p = true;
        s.window_p2p = true;
        s.sanitize();
        assert!(!s.auto_p2p && !s.window_p2p);
        assert!(s.accepts_tcp());
        for standalone in [true, false] {
            assert!(!s.window_receives_p2p(standalone, true));
            assert!(!s.window_receives_p2p(standalone, false));
        }
        s.accept_incoming = false;
        let loaded: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(loaded.vitro_direct && !loaded.accepts_tcp() && !loaded.accepts_p2p());
    }

    #[test]
    fn settings_survive_a_round_trip_and_rubbish_is_repaired() {
        let dir = temp("config");
        let store = Store::new(Some(dir.clone()));
        let mut s = store.load();
        assert_eq!(s.id.len(), 9);
        s.set_permanent("сложный пароль");
        s.server = "example.org".into();
        s.remember("111111111", "office");
        s.remember("222222222", "home");
        s.recent[1].password = "kept".into();
        s.remember("123456789", "office");
        assert_eq!(s.recent.iter().map(|r| r.code.as_str()).collect::<Vec<_>>(), ["123456789", "222222222"]);
        assert_eq!(s.recent[0].password, "kept", "what was kept for a computer follows it to its new code");
        assert!(s.recent[0].last > 1_700_000_000);
        store.save(&s);
        let back = store.load();
        assert_eq!(back, s);
        // What is kept of the password is a verifier of it and nothing more.
        let a = back.permanent_access().unwrap();
        assert!(a == Access::from_master(a.salt, a.iters, &master_key("сложный пароль", &a.salt, a.iters)));
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(!text.contains("secret") && !text.contains(&hex(&master_key("сложный пароль", &a.salt, a.iters))));

        std::fs::write(dir.join("config.json"), r#"{"id":"12","port":0,"fps":7,"quality":9,"owner":"zz"}"#).unwrap();
        let fixed = store.load();
        assert_eq!(fixed.id.len(), 9);
        assert_eq!((fixed.port, fixed.fps, fixed.quality), (code::DEFAULT_PORT, 30, 2));
        for (fps, kept) in [(15, 15), (30, 30), (60, 60), (120, 120), (90, 30), (144, 30), (0, 30)] {
            std::fs::write(dir.join("config.json"), format!(r#"{{"fps":{fps}}}"#)).unwrap();
            assert_eq!(store.load().fps, kept, "a frame rate of {fps} in the file");
        }
        assert!(unhex::<16>(&fixed.owner).is_some());
        assert!(!fixed.tray && fixed.ask_before && fixed.sound && fixed.clipboard, "missing settings keep their defaults");
        let old = serde_json::from_str::<Settings>(r#"{"tray":true,"ask_before":false,"fps":30}"#).unwrap();
        assert!(old.tray && old.ask_before && old.fps == 30, "restore LAN approval but preserve unrelated preferences");
        let mut chosen = old;
        chosen.ask_before = false;
        let updated: Settings = serde_json::from_str(&serde_json::to_string(&chosen).unwrap()).unwrap();
        assert!(!updated.ask_before, "an explicit LAN choice in this version is remembered");
        std::fs::write(dir.join("config.json"), "not json at all").unwrap();
        assert_eq!(store.load().port, code::DEFAULT_PORT);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_password_kept_by_version_0_1_is_turned_into_a_verifier() {
        let dir = temp("migrate");
        let store = Store::new(Some(dir.clone()));
        let salt = [5u8; 16];
        let old = master_key("old password", &salt, 100_000);
        let file = format!(
            r#"{{"id":"123456789","permanent":{{"salt":"{}","secret":"{}","iters":100000}},"recent":[{{"code":"987654321","name":"pc"}}]}}"#,
            hex(&salt),
            hex(&old)
        );
        std::fs::write(dir.join("config.json"), file).unwrap();
        let s = store.load();
        let a = s.permanent_access().expect("the password is still set");
        assert!(a == Access::from_master(salt, 100_000, &old), "and it is the same password");
        assert!(s.old_password_notice, "the person is told what that means");
        assert_eq!(s.recent, [Recent { code: "987654321".into(), name: "pc".into(), ..Default::default() }]);
        store.save(&s);
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(!text.contains(&hex(&old)) && !text.contains("secret"), "the value that was enough to connect is gone from the file");
        let again = store.load();
        assert_eq!(again.permanent, s.permanent);
        assert!(again.old_password_notice, "until the window has shown it");
        // A damaged entry is dropped and not guessed at.
        std::fs::write(dir.join("config.json"), r#"{"permanent":{"salt":"00","iters":5}}"#).unwrap();
        assert!(store.load().permanent.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_first_passwords_anyone_would_try_are_refused() {
        for p in ["1234567", "коротко", "k7m2x9qd", "x9!Lm2#pQ"] {
            assert_eq!(password_weakness(p), Some(Weak::Short), "{p}");
        }
        for p in [
            "1234567890",
            "0987654321",
            "1111111111",
            "aaaaaaaaaa",
            "ababababab",
            "abcdefghij",
            "password!!",
            "Password12",
            "password123",
            "qwertyuiop",
            "QWERTY12345",
            "йцукенгшщз",
            "1q2w3e4r5t",
            "admin12345",
            "2024202420",
            "8800555353535",
            "!!password!!",
            "asdfghjkl1",
            "Пароль12345",
            "administrator",
        ] {
            assert_eq!(password_weakness(p), Some(Weak::Common), "{p}");
        }
        for p in ["k7m2x9qdp4", "correct horse battery", "Синий-Трамвай-42", "x9!Lm2#pQw", "мой кот ест рыбу", "31415926535897"]
        {
            assert_eq!(password_weakness(p), None, "{p}");
        }
        // What the program makes up itself passes its own check.
        for _ in 0..50 {
            let made = code::strong_password();
            assert_eq!((made.len(), password_weakness(&made)), (14, None), "{made}");
        }
    }

    #[test]
    fn pictures_of_recent_computers_get_safe_file_names() {
        let store = Store::new(Some(temp("thumbs")));
        let a = store.thumb_file("123456789");
        assert!(a.file_name().unwrap().to_string_lossy().starts_with("123456789-"));
        let b = store.thumb_file("..\\..\\evil/../x:1");
        let name = b.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.contains(['\\', '/', ':']) && b.parent() == a.parent(), "{name}");
        assert_ne!(store.thumb_file("a/b"), store.thumb_file("ab"));
        let _ = std::fs::remove_dir_all(&store.dir);
    }
}
