//! The part of a computer that lets others in: checks the password, counts
//! wrong attempts, allows one session at a time and runs it.
use crate::code;
use crate::crypto::{accept_mode, host_reject, Caller, HsError, Role, ST_BUSY, ST_LOCKED};
use crate::devices::{unix_now, Book, Card, Key};
use crate::msg::{Msg, BYE_ERROR};
use crate::relay::{self, RelayError};
use crate::session::{run_host_session, Conn, EndReason, HostOptions};
use crate::transport::{AcceptWait, Transport};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The password that is valid right now, in the form the host keeps it: it
/// can check a password with it, and nobody can connect with it.
pub use crate::crypto::Verifier as Access;
pub use crate::session::Platform;

// ───────────────────────── wrong-password guard ─────────────────────────

const WINDOW: Duration = Duration::from_secs(600);
const PER_ADDRESS_LIMIT: usize = 5;
const TOTAL_LIMIT: usize = 20;
const FIRST_LOCK: u64 = 60;
const LONGEST_LOCK: u64 = 900;
/// After this long without a lock the next one is short again.
const CALM: Duration = Duration::from_secs(3600);
/// Passwords one address may have under check at the same moment.
const PER_ADDRESS_AT_ONCE: usize = 2;
/// Wrong passwords after which a one-time password is replaced.
const ROTATE_AFTER: u32 = 10;
/// Wrong passwords from everyone together in a day. Whoever spreads guesses
/// thinly enough never trips the ten-minute limits; this one caps a year of
/// guessing at a number that finds no password worth the name.
const DAY: Duration = Duration::from_secs(24 * 3600);
const DAY_LIMIT: usize = 200;
/// A one-time password nobody used is replaced after this long.
const ONE_TIME_AGE: Duration = Duration::from_secs(24 * 3600);
/// After the person here said no, nobody is asked about for this long.
const DECLINE_PAUSE: Duration = Duration::from_secs(30);
/// How long the question stays on show before silence counts as a no.
const ASK_WAIT: Duration = Duration::from_secs(30);
/// Callers that may be before the password check at the same time, in all
/// and from one address.
const CALLS_AT_ONCE: usize = 24;
const CALLS_PER_ADDRESS: usize = 4;

struct Bucket {
    fails: VecDeque<Instant>,
    /// Passwords that are being checked right now.
    pending: usize,
    locked_until: Option<Instant>,
    lock_secs: u64,
}

impl Bucket {
    fn new() -> Self {
        Bucket { fails: VecDeque::new(), pending: 0, locked_until: None, lock_secs: FIRST_LOCK }
    }
    fn locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|t| now < t)
    }
    fn forget_old(&mut self, now: Instant) {
        while self.fails.front().is_some_and(|t| now.duration_since(*t) > WINDOW) {
            self.fails.pop_front();
        }
    }
    /// True if one more password may be taken for checking: the limit must
    /// hold even if every password under check turns out wrong.
    fn has_room(&mut self, now: Instant, limit: usize) -> bool {
        self.forget_old(now);
        self.fails.len() + self.pending < limit
    }
    /// Counts a wrong password. Returns the length of the lock it caused.
    fn fail(&mut self, now: Instant, limit: usize) -> Option<u64> {
        self.forget_old(now);
        self.fails.push_back(now);
        if self.fails.len() < limit {
            return None;
        }
        if self.locked_until.is_some_and(|t| now.saturating_duration_since(t) > CALM) {
            self.lock_secs = FIRST_LOCK;
        }
        let secs = self.lock_secs;
        self.locked_until = Some(now + Duration::from_secs(secs));
        self.lock_secs = (secs * 2).min(LONGEST_LOCK);
        self.fails.clear();
        Some(secs)
    }
    fn idle(&self, now: Instant) -> bool {
        self.pending == 0 && !self.locked(now) && self.fails.back().is_none_or(|t| now.duration_since(*t) > WINDOW)
    }
}

/// What the guard says to someone who wants to try a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Go,
    /// Too many wrong passwords: nobody (or not this address) is let in for a while.
    Locked,
    /// Enough passwords are being checked already; come again in a moment.
    Busy,
}

/// How a password check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Right,
    Wrong,
    /// It never came to a check (the connection broke, the wrong program called).
    Nothing,
}

/// Counts wrong passwords: five from one address, or twenty in all, within
/// ten minutes close the door for a minute; each further lock is twice as
/// long, up to fifteen minutes. A password under check counts as wrong until
/// it proves right, so that many connections at once do not buy extra tries.
///
/// Besides, no more than two hundred wrong passwords are taken in a day.
/// Addresses that proved the password since the program started are not
/// held back by what strangers do: they answer only for their own slips.
pub struct Guard {
    per_address: HashMap<IpAddr, Bucket>,
    total: Bucket,
    /// Wrong passwords of the last day, from everyone.
    day: VecDeque<Instant>,
    /// Addresses that proved the password, the latest last.
    known: VecDeque<IpAddr>,
}

impl Default for Guard {
    fn default() -> Self {
        Guard { per_address: HashMap::new(), total: Bucket::new(), day: VecDeque::new(), known: VecDeque::new() }
    }
}

impl Guard {
    fn day_is_spent(&mut self, now: Instant) -> bool {
        while self.day.front().is_some_and(|t| now.duration_since(*t) > DAY) {
            self.day.pop_front();
        }
        self.day.len() + self.total.pending >= DAY_LIMIT
    }

    pub fn begin(&mut self, from: IpAddr, now: Instant) -> Entry {
        let known = self.known.contains(&from);
        if self.per_address.get(&from).is_some_and(|b| b.locked(now)) {
            return Entry::Locked;
        }
        if !known && (self.total.locked(now) || self.day_is_spent(now)) {
            return Entry::Locked;
        }
        if self.per_address.len() > 500 {
            self.per_address.retain(|_, b| !b.idle(now));
        }
        if !known && !self.total.has_room(now, TOTAL_LIMIT) {
            return Entry::Busy;
        }
        let b = self.per_address.entry(from).or_insert_with(Bucket::new);
        if b.pending >= PER_ADDRESS_AT_ONCE || !b.has_room(now, PER_ADDRESS_LIMIT) {
            return Entry::Busy;
        }
        b.pending += 1;
        self.total.pending += 1;
        Entry::Go
    }

    /// Must follow every `begin` that said `Go`. Returns the number of
    /// seconds for which this wrong password closed the door to everyone.
    pub fn end(&mut self, from: IpAddr, now: Instant, outcome: Outcome) -> Option<u64> {
        self.total.pending = self.total.pending.saturating_sub(1);
        if let Some(b) = self.per_address.get_mut(&from) {
            b.pending = b.pending.saturating_sub(1);
        }
        match outcome {
            Outcome::Right => {
                // Whoever knows the password is forgiven earlier slips.
                if let Some(b) = self.per_address.get_mut(&from) {
                    b.fails.clear();
                    b.lock_secs = FIRST_LOCK;
                }
                if !from.is_unspecified() {
                    self.known.retain(|a| *a != from);
                    self.known.push_back(from);
                    if self.known.len() > 32 {
                        self.known.pop_front();
                    }
                }
                None
            }
            Outcome::Wrong => {
                // A wrong password from an address that used to know it is
                // a stranger's as likely as the owner's slip: no more favours.
                self.known.retain(|a| *a != from);
                self.day.push_back(now);
                self.per_address.entry(from).or_insert_with(Bucket::new).fail(now, PER_ADDRESS_LIMIT);
                self.total.fail(now, TOTAL_LIMIT)
            }
            Outcome::Nothing => None,
        }
    }

    /// Time left until anyone may try again, if the door is closed for all.
    pub fn locked_for(&self, now: Instant) -> Option<Duration> {
        let short = self.total.locked_until.filter(|t| now < *t).map(|t| t - now);
        // With the day's count full, the door opens when the oldest of
        // these wrong passwords is a day old.
        let full = self.day.iter().filter(|t| now.duration_since(**t) <= DAY).count() >= DAY_LIMIT;
        let long = self.day.front().filter(|_| full).map(|t| (*t + DAY).saturating_duration_since(now));
        short.max(long)
    }
}

// ───────────────────────────── host state ─────────────────────────────

#[derive(Clone, Debug)]
pub struct ActiveInfo {
    pub link: crate::session::Link,
    /// The name the other computer gave itself.
    pub peer: String,
    /// The address it connected from. For a connection through the
    /// rendezvous server this is what the server said, and may be empty.
    pub from: String,
    pub via_server: bool,
    pub since: Instant,
}

/// A device that connected with a key of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KnownBy {
    Phone([u8; 65]),
    Computer(Key),
}

struct Active {
    device: Option<KnownBy>,
    info: ActiveInfo,
    stop: Arc<AtomicBool>,
}

/// A caller the person here is asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub id: u64,
    /// The address the call came from. It may be empty for a call through
    /// the rendezvous server. For anything else than a viewer there is a word
    /// in front that says what: "room:", "screen:", "device:".
    pub from: String,
    /// The computer that calls, if it showed its card.
    pub computer: Option<Card>,
    /// "Always" is an answer, too: the computer comes in without a question
    /// from then on.
    pub lasting: bool,
}

impl Question {
    /// A phone is taken in for good or not at all.
    pub fn is_phone(&self) -> bool {
        self.from.starts_with("device:")
    }
}

struct Ask {
    question: Question,
    reply: SyncSender<Answer>,
}

/// What came of asking the person here about a caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Yes,
    /// Yes, and without a question from now on.
    Always,
    /// The person said no, or did not answer in time.
    No,
    /// Nobody was asked: another question was on show, or a no was just said.
    NotAsked,
}

/// Callers that have not finished yet.
#[derive(Default)]
struct Calls {
    total: usize,
    per_address: HashMap<IpAddr, usize>,
}

/// A caller's place among the calls; given back when it is dropped, also
/// when the thread that holds it ends badly.
pub(crate) struct Place {
    st: Arc<HostState>,
    from: IpAddr,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut calls = self.st.calls.lock().unwrap_or_else(|e| e.into_inner());
        calls.total = calls.total.saturating_sub(1);
        if let Some(n) = calls.per_address.get_mut(&self.from) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                calls.per_address.remove(&self.from);
            }
        }
    }
}

/// Things the person at this computer may want to know about later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// The password was right and a session began. `peer` is the name of a
    /// computer that showed its card, and empty for everybody else.
    Started {
        peer: String,
        from: String,
        via_server: bool,
    },
    /// `files_in` and `files_out` count the files that came to this computer
    /// and the files that were taken from it.
    Ended {
        peer: String,
        from: String,
        via_server: bool,
        secs: u64,
        files_in: u32,
        files_out: u32,
    },
    /// A file arrived here (`taken == false`) or was taken from here.
    File {
        name: String,
        taken: bool,
    },
    WrongPassword {
        from: String,
        via_server: bool,
    },
    /// The password was right, and the person here said no or did not answer.
    Declined {
        from: String,
        via_server: bool,
    },
    /// Too many wrong passwords: nobody is let in for this many seconds.
    Locked {
        secs: u64,
    },
    /// The one-time password was replaced after many wrong ones.
    Rotated,
    /// The person here said "always" to a caller: this computer comes in
    /// without a question from now on.
    Trusted {
        name: String,
        from: String,
    },
}

/// What a session reports while it runs.
pub use crate::session::Tally;

type Callback = Box<dyn Fn() + Send + Sync>;
type Logger = Box<dyn Fn(String) + Send + Sync>;
type Events = Box<dyn Fn(HostEvent) + Send + Sync>;

/// Implemented only by the interactive desktop. Never enroll a phone in
/// the system helper or via a legacy rendezvous service.
pub trait DeviceTrust: Send + Sync {
    fn trusted(&self, public: &[u8; 65]) -> bool;
    fn remember(&self, public: &[u8; 65]) -> bool;
    fn forget(&self, public: &[u8; 65]) -> bool;
}

pub fn device_fingerprint(public: &[u8; 65]) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(public);
    let mut id: String = hash[..5].iter().map(|b| format!("{b:02X}")).collect();
    id.insert(5, '-');
    id
}

struct DeviceAdmission {
    key: [u8; 65],
    enroll: bool,
}

/// A device that proved its key, for the last look before its session.
enum Visitor {
    Phone(DeviceAdmission),
    /// `always`: the person here has just said so.
    Computer {
        card: Card,
        always: bool,
    },
}

struct Door {
    devices: Option<Arc<dyn DeviceTrust>>,
    /// The computers that connected before. Kept by the interactive desktop
    /// only: the system helper has nobody to say "always".
    book: Option<Arc<Book>>,
    access: Access,
    /// True while a permanent password is in force and the one-time one is not.
    permanent: bool,
    one_time: String,
    /// Wrong passwords since the one-time password was last replaced.
    wrong: u32,
    /// Goes up whenever something else begins to open the door, so that a
    /// password proved against an earlier state can be told apart.
    generation: u64,
    /// When the one-time password was made.
    made: Instant,
}

struct Hosted {
    room: Arc<crate::room::Room>,
    access: Access,
    cancelled: AtomicBool,
}

pub struct HostState {
    hosted: Mutex<Option<Arc<Hosted>>>,
    visiting: AtomicBool,
    door: Mutex<Door>,
    guard: Mutex<Guard>,
    active: Mutex<Option<Active>>,
    ask: Mutex<Option<Ask>>,
    // Offers are accepted exclusively by a foreground-capable UI.
    offers_disabled: AtomicBool,
    offered: Mutex<Option<Conn>>,
    next_ask: AtomicU64,
    /// When the person here last said no to a caller.
    declined: Mutex<Option<Instant>>,
    calls: Mutex<Calls>,
    /// Ask the person at this computer before letting anyone in.
    pub ask_before: AtomicBool,
    /// Take no direct calls from this very computer. For the helper of the
    /// Windows service, which works with the rights of the system: a program
    /// running here must not be able to borrow those rights by calling in.
    pub refuse_own: AtomicBool,
    pub max_fps: AtomicU8,
    pub host_name: String,
    notify: Callback,
    log: Logger,
    events: Events,
}

impl HostState {
    /// Starts with a fresh one-time password.
    pub fn new(host_name: String, notify: Callback, log: Logger, events: Events) -> Arc<HostState> {
        let one_time = code::new_password();
        Arc::new(HostState {
            hosted: Mutex::new(None),
            visiting: AtomicBool::new(false),
            door: Mutex::new(Door {
                devices: None,
                book: None,
                access: Access::from_password(&one_time),
                permanent: false,
                one_time,
                wrong: 0,
                generation: 0,
                made: Instant::now(),
            }),
            guard: Mutex::new(Guard::default()),
            active: Mutex::new(None),
            ask: Mutex::new(None),
            offers_disabled: AtomicBool::new(true),
            offered: Mutex::new(None),
            next_ask: AtomicU64::new(1),
            declined: Mutex::new(None),
            calls: Mutex::new(Calls::default()),
            ask_before: AtomicBool::new(false),
            refuse_own: AtomicBool::new(false),
            max_fps: AtomicU8::new(crate::session::MAX_FPS),
            host_name,
            notify,
            log,
            events,
        })
    }

    pub fn room(&self) -> Option<Arc<crate::room::Room>> {
        self.hosted.lock().unwrap().as_ref().map(|h| h.room.clone())
    }

    /// Never reuse personal credentials for collaborative spaces. A room
    /// is explicitly started from the foreground window and ends with it.
    pub fn start_room(&self, room: Arc<crate::room::Room>) -> Option<String> {
        let password = code::strong_password();
        let access = Access::from_password(&password);
        self.receive_offers(false);
        let mut hosted = self.hosted.lock().unwrap();
        if hosted.is_some() || self.visiting.load(Ordering::SeqCst) || self.active().is_some() || self.pending_ask().is_some() {
            return None;
        }
        self.new_one_time();
        *hosted = Some(Arc::new(Hosted { room, access, cancelled: AtomicBool::new(false) }));
        Some(password)
    }

    pub fn stop_room(&self) {
        let mut hosted = self.hosted.lock().unwrap();
        if let Some(h) = hosted.take() {
            h.cancelled.store(true, Ordering::SeqCst);
            h.room.stop();
            self.new_one_time();
        }
    }

    /// During a room visit this computer cannot grant desktop access.
    pub fn visiting_room(&self, enabled: bool) -> bool {
        if enabled {
            self.receive_offers(false);
        }
        let hosted = self.hosted.lock().unwrap();
        if enabled && (hosted.is_some() || self.active().is_some() || self.pending_ask().is_some()) {
            return false;
        }
        if self.visiting.swap(enabled, Ordering::SeqCst) != enabled {
            self.new_one_time();
        }
        true
    }

    pub fn enable_device_trust(&self, store: Arc<dyn DeviceTrust>) {
        let mut door = self.door.lock().unwrap();
        if door.permanent && !self.refuse_own.load(Ordering::SeqCst) {
            door.devices = Some(store);
            door.generation += 1;
        }
    }

    /// Serialize revocation with final admission. Invalidate in-flight
    /// handshakes so a delayed approval cannot recreate a removed grant.
    pub fn revoke_device(&self, key: &[u8; 65]) -> bool {
        self.revoke(KnownBy::Phone(*key), |door| door.devices.as_ref().is_some_and(|d| d.forget(key)))
    }

    fn revoke(&self, whose: KnownBy, forget: impl FnOnce(&Door) -> bool) -> bool {
        let active = self.active.lock().unwrap();
        let mut door = self.door.lock().unwrap();
        let removed = forget(&door);
        door.generation += 1;
        if let Some(a) = active.as_ref().filter(|a| a.device == Some(whose)) {
            a.stop.store(true, Ordering::SeqCst);
        }
        removed
    }

    /// From now on this computer remembers who connected, and its person may
    /// let some of them in without a question.
    pub fn enable_book(&self, book: Arc<Book>) {
        if !self.refuse_own.load(Ordering::SeqCst) {
            self.door.lock().unwrap().book = Some(book);
        }
    }

    /// The person here says "always" about a computer from the list. It
    /// counts along with a permanent password only. Refused while somebody
    /// is connected: they could be the one who pressed the button.
    pub fn trust_computer(&self, key: &Key) -> bool {
        let active = self.active.lock().unwrap();
        let door = self.door.lock().unwrap();
        let free = active.is_none() && !self.visiting.load(Ordering::SeqCst);
        free && door.permanent && door.book.as_ref().is_some_and(|b| b.trust(key))
    }

    /// Takes the "always" back and ends the session of this computer if it
    /// is connected. With `forget` it goes from the list, too. False if that
    /// could not be saved: it holds until the program ends.
    pub fn revoke_computer(&self, key: &Key, forget: bool) -> bool {
        self.revoke(KnownBy::Computer(*key), |door| door.book.as_ref().is_some_and(|b| if forget { b.forget(key) } else { b.distrust(key) }))
    }

    /// Puts a permanent password in force, or with `None` goes back to a
    /// one-time password: a new one, not the one that was on show before.
    pub fn set_permanent(&self, access: Option<Access>) {
        match access {
            Some(a) => {
                let mut door = self.door.lock().unwrap();
                door.devices = None;
                door.access = a;
                door.permanent = true;
                door.wrong = 0;
                door.generation += 1;
            }
            None => {
                let was = {
                    let mut door = self.door.lock().unwrap();
                    door.devices = None;
                    door.generation += 1;
                    std::mem::replace(&mut door.permanent, false)
                };
                if was {
                    self.new_one_time();
                }
            }
        }
    }

    /// The one-time password to show. It opens the door only while no
    /// permanent password is in force.
    pub fn one_time(&self) -> String {
        self.door.lock().unwrap().one_time.clone()
    }

    /// Replaces the one-time password.
    pub fn new_one_time(&self) {
        let one_time = code::new_password();
        let access = Access::from_password(&one_time);
        let mut door = self.door.lock().unwrap();
        door.one_time = one_time;
        door.wrong = 0;
        door.made = Instant::now();
        door.generation += 1;
        if !door.permanent {
            door.access = access;
        }
    }

    /// A session is over. Whoever was connected saw this screen, the
    /// one-time password on it included, whichever it was by then: the next
    /// caller needs a new one. A permanent password is its owner's business.
    fn session_over(&self) {
        let one_time = !self.door.lock().unwrap().permanent;
        if one_time {
            self.new_one_time();
        }
    }

    /// A one-time password has done its work once a caller who knew it was
    /// turned away by the person here: whoever comes next needs a new one.
    /// `generation` tells which password that was.
    fn used_up(&self, generation: u64) {
        let stale = {
            let door = self.door.lock().unwrap();
            !door.permanent && door.generation == generation
        };
        if stale {
            self.new_one_time();
            (self.notify)();
        }
    }

    /// Housekeeping for the loops that wait for callers: a one-time
    /// password that has been on show for a day is replaced.
    pub fn tick(&self) {
        self.tick_at(Instant::now())
    }

    fn tick_at(&self, now: Instant) {
        let old = {
            let door = self.door.lock().unwrap();
            !door.permanent && now.saturating_duration_since(door.made) > ONE_TIME_AGE
        };
        if old && self.active.lock().unwrap().is_none() && self.ask.lock().unwrap().is_none() {
            self.new_one_time();
            (self.notify)();
        }
    }

    /// Who is connected right now, if anyone.
    pub fn active(&self) -> Option<ActiveInfo> {
        self.active.lock().unwrap().as_ref().map(|a| a.info.clone())
    }

    /// Ends the running session from this side.
    pub fn stop_session(&self) {
        if let Some(a) = self.active.lock().unwrap().as_ref() {
            a.stop.store(true, Ordering::SeqCst);
        }
    }

    /// The request that is waiting for a yes or no, if any.
    pub fn question(&self) -> Option<Question> {
        self.ask.lock().unwrap().as_ref().map(|a| a.question.clone())
    }

    /// Its number and where it came from.
    pub fn pending_ask(&self) -> Option<(u64, String)> {
        self.question().map(|q| (q.id, q.from))
    }

    /// Answers the request with this number. An answer to a request that
    /// is no longer on show is dropped: the yes meant for one caller must
    /// not let in another who turned up a moment later.
    pub fn answer_ask(&self, id: u64, allow: bool) {
        self.answer(id, if allow { Answer::Yes } else { Answer::No });
    }

    /// Only the distinct, local "Trust" action can authorize future use.
    pub fn approve_device(&self, id: u64) {
        let active = self.active.lock().unwrap();
        let free = active.is_none() && !self.visiting.load(Ordering::SeqCst);
        self.answer(id, if free { Answer::Always } else { Answer::No });
    }

    fn answer(&self, id: u64, answer: Answer) {
        let mut ask = self.ask.lock().unwrap();
        if ask.as_ref().is_some_and(|a| a.question.id == id) {
            if let Some(a) = ask.take() {
                // "Always" counts only where it was on offer, and a phone is
                // not let in by a plain yes.
                let fits = match answer {
                    Answer::Yes => !a.question.is_phone(),
                    Answer::Always => a.question.is_phone() || a.question.lasting,
                    _ => true,
                };
                let _ = a.reply.send(if fits { answer } else { Answer::No });
            }
        }
    }

    pub fn receive_offers(&self, enabled: bool) {
        self.offers_disabled.store(!enabled, Ordering::SeqCst);
        if !enabled {
            if let Some(conn) = self.offered.lock().unwrap().take() {
                conn.closer.close();
            }
        }
    }
    pub fn take_offer(&self) -> Option<Conn> {
        self.offered.lock().unwrap().take()
    }
    pub fn locked_for(&self) -> Option<Duration> {
        self.guard.lock().unwrap().locked_for(Instant::now())
    }

    fn confirm(&self, from: &str, internet: Option<&AtomicBool>) -> Answer {
        self.confirm_caller(from, None, false, internet)
    }

    /// The same for a caller that may have shown its card, and with
    /// `lasting` for one the person here may say "always" to.
    fn confirm_caller(&self, from: &str, computer: Option<Card>, lasting: bool, internet: Option<&AtomicBool>) -> Answer {
        if internet.is_none() && !self.ask_before.load(Ordering::SeqCst) {
            return Answer::Yes;
        }
        // Whoever was just turned away does not get to ask again at once.
        if self.declined.lock().unwrap().is_some_and(|t| t.elapsed() < DECLINE_PAUSE) {
            return Answer::NotAsked;
        }
        let (tx, rx) = sync_channel(1);
        let id = self.next_ask.fetch_add(1, Ordering::SeqCst);
        let question = Question { id, from: from.to_string(), computer, lasting };
        {
            // A viewer must never get to click Trust for a second connection.
            // Serialize showing the question with taking the desktop.
            let active = (lasting || question.is_phone()).then(|| self.active.lock().unwrap());
            if active.as_ref().is_some_and(|a| a.is_some()) {
                return Answer::NotAsked;
            }
            let mut ask = self.ask.lock().unwrap();
            if ask.is_some() {
                return Answer::NotAsked; // one question at a time
            }
            *ask = Some(Ask { question, reply: tx });
        }
        (self.notify)();
        let until = Instant::now() + ASK_WAIT;
        let answer = loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || cancelled(internet) {
                break Answer::No;
            }
            let wait = if internet.is_some() { left.min(Duration::from_millis(150)) } else { left };
            match rx.recv_timeout(wait) {
                Ok(answer) => break answer,
                // The question was withdrawn: somebody else came in.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Answer::NotAsked,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            }
        };
        {
            let mut ask = self.ask.lock().unwrap();
            if ask.as_ref().is_some_and(|a| a.question.id == id) {
                *ask = None;
            }
        }
        if answer == Answer::No && !cancelled(internet) {
            *self.declined.lock().unwrap() = Some(Instant::now());
        }
        (self.notify)();
        answer
    }

    /// Takes a place for a caller, if there is one left.
    pub(crate) fn admit(self: &Arc<Self>, from: IpAddr) -> Option<Place> {
        let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let mine = calls.per_address.get(&from).copied().unwrap_or(0);
        if calls.total >= CALLS_AT_ONCE || mine >= CALLS_PER_ADDRESS {
            return None;
        }
        calls.total += 1;
        *calls.per_address.entry(from).or_insert(0) += 1;
        Some(Place { st: self.clone(), from })
    }

    /// Counts a wrong password; replaces a one-time password that has been
    /// tried too often. This runs whether or not any window is open.
    fn wrong_password(&self) {
        let rotate = {
            let mut door = self.door.lock().unwrap();
            door.wrong += 1;
            door.wrong >= ROTATE_AFTER && !door.permanent
        };
        if rotate {
            self.new_one_time();
            (self.log)("the one-time password was replaced after wrong attempts".into());
            (self.events)(HostEvent::Rotated);
        }
    }
}

/// Time a caller has before the password is proved: for each step, and for
/// everything it has to send taken together, however it slices it. A real
/// program answers in milliseconds; whoever dawdles only holds a place.
const STEP_READ: Duration = Duration::from_secs(8);
const STEP_WRITE: Duration = Duration::from_secs(10);
const ALL_READS: Duration = Duration::from_secs(15);
/// The same for a caller that is only told to go away.
const REJECT_READS: Duration = Duration::from_secs(3);

/// A connection whose reads share one allowance of time.
struct Hurried<'a, S> {
    stream: &'a mut S,
    left: Duration,
}

impl<S: Transport> io::Read for Hurried<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left < Duration::from_millis(1) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.read_limit(self.left.min(STEP_READ))?;
        let began = Instant::now();
        let got = self.stream.read(buf);
        self.left = self.left.saturating_sub(began.elapsed());
        got
    }
}

impl<S: Transport> io::Write for Hurried<'_, S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn reject(stream: &mut impl Transport, status: u8) {
    let _ = host_reject(&mut Hurried { stream, left: REJECT_READS }, status);
}

/// Handles one incoming connection from start to end. Blocks. `from` is
/// where the viewer is; with `via_server` that is the server's word (or the
/// server's own address if it did not say).
pub fn serve_connection(stream: TcpStream, from: IpAddr, via_server: bool, st: &Arc<HostState>, platform: &Arc<dyn Platform>) {
    tcp_session(stream, from, via_server, st, platform, &AtomicBool::new(false), &ListenerScope::Any)
}

fn tcp_session(
    stream: TcpStream,
    from: IpAddr,
    via_server: bool,
    st: &Arc<HostState>,
    platform: &Arc<dyn Platform>,
    stop: &AtomicBool,
    scope: &ListenerScope,
) {
    let _ = stream.set_nodelay(true);
    let web = match from {
        IpAddr::V4(ip) => !ip.is_private() && !ip.is_loopback() && !ip.is_link_local(),
        IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unique_local() && !ip.is_unicast_link_local(),
    };
    serve_stream(stream, from, via_server, st, platform, stop, web && !via_server, scope);
}

/// An attended connection is cancelled if its listener stops.
fn cancelled(internet: Option<&AtomicBool>) -> bool {
    internet.is_some_and(|flag| flag.load(Ordering::SeqCst))
}

#[derive(Clone)]
#[cfg_attr(not(feature = "internet"), allow(dead_code))]
pub(crate) enum ListenerScope {
    Any,
    Desktop,
    Room(Arc<crate::room::Room>),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn serve_stream(
    mut stream: impl Transport,
    from: IpAddr,
    via_server: bool,
    st: &Arc<HostState>,
    platform: &Arc<dyn Platform>,
    stop: &AtomicBool,
    attended: bool,
    scope: &ListenerScope,
) {
    if stream.write_limit(STEP_WRITE).is_err() || stop.load(Ordering::SeqCst) {
        return;
    }
    if st.active.lock().unwrap().is_some() || st.visiting.load(Ordering::SeqCst) {
        return reject(&mut stream, ST_BUSY);
    }
    st.tick();
    let entry = st.guard.lock().unwrap().begin(from, Instant::now());
    match entry {
        Entry::Go => {}
        Entry::Locked => return reject(&mut stream, ST_LOCKED),
        Entry::Busy => return reject(&mut stream, ST_BUSY),
    }
    let (hosted, access, generation, book) = {
        let hosted = st.hosted.lock().unwrap();
        let wrong_scope = match scope {
            ListenerScope::Any => false,
            ListenerScope::Desktop => hosted.is_some(),
            ListenerScope::Room(r) => r.stopped() || hosted.as_ref().is_none_or(|h| !Arc::ptr_eq(&h.room, r)),
        };
        if wrong_scope || st.visiting.load(Ordering::SeqCst) || (hosted.is_some() && via_server) {
            drop(hosted);
            st.guard.lock().unwrap().end(from, Instant::now(), Outcome::Nothing);
            return reject(&mut stream, ST_BUSY);
        }
        let door = st.door.lock().unwrap();
        let access = hosted.as_ref().map_or_else(|| door.access.clone(), |h| h.access.clone());
        (hosted.clone(), access, door.generation, door.book.clone().filter(|_| hosted.is_none()))
    };
    let from_text = if from.is_unspecified() && attended {
        "Vitro P2P".to_string()
    } else if from.is_unspecified() {
        String::new()
    } else {
        from.to_string()
    };
    let origin = if via_server { format!("{from} (through the server)") } else { from_text.clone() };
    // Whether the person here was really asked and said no (or kept silent).
    let refused = std::cell::Cell::new(false);
    let mut receiving = false;
    let mut device = false;
    let mut computer = None;
    let mut hurried = Hurried { stream: &mut stream, left: ALL_READS };
    let result = accept_mode(&mut hurried, &access, hosted.is_some(), book.is_some(), &mut |caller| {
        let sharing = matches!(caller, Caller::Sharer);
        if let Some(h) = &hosted {
            // Only the private name/approval exchange can follow. No
            // workspace is allocated or streamed until the owner accepts.
            return !sharing && !h.cancelled.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst);
        }
        let permanent = {
            let door = st.door.lock().unwrap();
            if stop.load(Ordering::SeqCst) || door.generation != generation {
                return false;
            }
            door.permanent
        };
        let answer = match caller {
            Caller::Phone => {
                // Only the encrypted device proof may follow. Desktop access
                // still requires a verified signature and a local grant.
                device = true;
                return true;
            }
            Caller::Sharer => {
                if via_server || st.offers_disabled.load(Ordering::SeqCst) || st.offered.lock().unwrap().is_some() {
                    return false;
                }
                receiving = true;
                st.confirm(&format!("screen:{from_text}"), Some(&st.offers_disabled))
            }
            Caller::Viewer(card) => {
                // "Always" goes with a password that stays the same.
                let lasting = permanent && card.is_some();
                let trusted = lasting && book.as_ref().zip(card.as_ref()).is_some_and(|(book, card)| book.trusts(&card.key));
                let answer = if trusted {
                    Answer::Yes
                } else {
                    let ask = attended || st.ask_before.load(Ordering::SeqCst);
                    st.confirm_caller(&from_text, card.clone(), lasting, ask.then_some(stop))
                };
                computer = card.map(|card| Visitor::Computer { card, always: answer == Answer::Always });
                answer
            }
        };
        match answer {
            Answer::Yes | Answer::Always => {
                !stop.load(Ordering::SeqCst)
                    && (!sharing || !st.offers_disabled.load(Ordering::SeqCst))
                    && st.door.lock().unwrap().generation == generation
            }
            Answer::No => {
                refused.set(true);
                false
            }
            Answer::NotAsked => false,
        }
    });
    let outcome = match &result {
        Ok(_) | Err(HsError::Declined) => Outcome::Right,
        Err(HsError::BadPassword) => Outcome::Wrong,
        Err(_) => Outcome::Nothing,
    };
    let locked = st.guard.lock().unwrap().end(from, Instant::now(), outcome);
    let keys = match result {
        Ok(k) => k,
        Err(HsError::BadPassword) => {
            (st.log)(format!("wrong password from {origin}"));
            (st.events)(HostEvent::WrongPassword { from: from_text, via_server });
            if let Some(secs) = locked {
                (st.log)(format!("too many wrong passwords: closed for {secs} s"));
                (st.events)(HostEvent::Locked { secs });
            }
            if hosted.is_none() {
                st.wrong_password();
            }
            (st.notify)();
            return;
        }
        Err(HsError::Declined) => {
            (st.log)(format!("connection from {origin} was not allowed"));
            (st.events)(HostEvent::Declined { from: from_text, via_server });
            // Someone unwelcome knows this password. (A caller that was not
            // even asked about, because another question was on show, is no
            // reason to take the password away from the one being asked about.)
            if refused.get() {
                st.used_up(generation);
            }
            return;
        }
        Err(e) => {
            (st.log)(format!("connection from {origin} dropped: {e}"));
            return;
        }
    };

    if stream.read_limit(Duration::from_secs(30)).is_err() || stream.write_limit(Duration::from_secs(30)).is_err() {
        return;
    }
    let Ok(conn) = stream.secure(&keys, Role::Host) else {
        return;
    };
    if stop.load(Ordering::SeqCst) {
        return;
    }
    if let Some(h) = hosted {
        let mut conn = conn;
        let Ok(bytes) = conn.reader.recv_limited(192) else { return };
        let Ok(name) = std::str::from_utf8(&bytes) else { return };
        let name = crate::msg::clean_name(name, 32);
        if name.is_empty() || h.cancelled.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst) {
            return;
        }
        if h.room.snapshot(h.room.owner()).is_none_or(|s| s.people.len() >= 7) || st.pending_ask().is_some() {
            let _ = conn.writer.send(&[ST_BUSY]);
            return;
        }
        if st.confirm(&format!("room:{name}"), Some(&h.cancelled)) != Answer::Yes || h.cancelled.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst)
        {
            let _ = conn.writer.send(&[crate::crypto::ST_DECLINED]);
            return;
        }
        let Some(id) = h.room.join(&name) else {
            let _ = conn.writer.send(&[ST_BUSY]);
            return;
        };
        if conn.writer.send(&[crate::crypto::ST_OK]).is_err() {
            h.room.remove(id);
            return;
        }
        (st.log)(format!("room member {id} admitted"));
        (st.notify)();
        // Return the bounded pre-authentication slot when the participant
        // goes live. All established members count against the room cap.
        let st = st.clone();
        // Files that a guest drops on its window go where the files of a
        // desktop session go, under the same switch, and into the journal.
        let told = st.clone();
        let door =
            crate::meeting::Door { platform: platform.clone(), arrived: Arc::new(move |name| (told.events)(HostEvent::File { name, taken: false })) };
        std::thread::spawn(move || {
            crate::meeting::serve(conn, h.room.clone(), id, Some(door));
            (st.log)(format!("room member {id} left"));
            (st.notify)();
        });
        return;
    }
    if receiving {
        {
            let mut slot = st.offered.lock().unwrap();
            if st.offers_disabled.load(Ordering::SeqCst)
                || slot.is_some()
                || st.door.lock().unwrap().generation != generation
                || st.active().is_some()
            {
                return;
            }
            *slot = Some(conn);
        }
        st.used_up(generation);
        (st.notify)();
        return;
    }
    if device {
        let mut conn = conn;
        let ready = {
            let door = st.door.lock().unwrap();
            !via_server && !st.refuse_own.load(Ordering::SeqCst) && door.generation == generation && door.permanent && door.devices.is_some()
        };
        // Consume the bounded proof before answering even on unsupported
        // hosts, so a close cannot race the caller's first write.
        let Ok(proof) = conn.reader.recv_limited(154) else { return };
        if !ready {
            let _ = conn.writer.send(&[crate::crypto::ST_VERSION]);
            return;
        }
        let Some(request) = verify_device(&proof, &keys) else {
            let _ = conn.writer.send(&[crate::crypto::ST_BAD_PASSWORD]);
            return;
        };
        let code = device_fingerprint(&request.key);
        if request.enroll {
            if stop.load(Ordering::SeqCst)
                || st.active().is_some()
                || st.room().is_some()
                || st.visiting.load(Ordering::SeqCst)
                || st.confirm(&format!("device:{code}"), Some(stop)) != Answer::Always
            {
                let _ = conn.writer.send(&[crate::crypto::ST_DECLINED]);
                (st.events)(HostEvent::Declined { from: from_text, via_server });
                return;
            }
        }
        if stop.load(Ordering::SeqCst) {
            return;
        }
        share_session(conn, format!("Android {code} · {from_text}"), false, Some(generation), st, platform, Some(Visitor::Phone(request)));
        return;
    }
    share_session(conn, from_text, via_server, Some(generation), st, platform, computer);
}

/// Run only after the local user explicitly chose to grant control and
/// the remote viewer authenticated and accepted the offer.
pub fn share_outgoing(conn: Conn, peer: String, st: &Arc<HostState>, platform: &Arc<dyn Platform>) {
    share_session(conn, peer, false, None, st, platform, None);
}

fn verify_device(proof: &[u8], keys: &crate::crypto::Keys) -> Option<DeviceAdmission> {
    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
    if !(74..=138).contains(&proof.len()) || proof[0] > 1 || proof[1] != 4 {
        return None;
    }
    let key: [u8; 65] = proof[1..66].try_into().ok()?;
    let enroll = proof[0] == 1;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key).verify(&keys.device_challenge(&key, enroll), &proof[66..]).ok()?;
    Some(DeviceAdmission { key, enroll })
}

fn share_session(
    mut conn: Conn,
    from_text: String,
    via_server: bool,
    generation: Option<u64>,
    st: &Arc<HostState>,
    platform: &Arc<dyn Platform>,
    visitor: Option<Visitor>,
) {
    let origin = if via_server { format!("{from_text} (through the server)") } else { from_text.clone() };
    let stop = Arc::new(AtomicBool::new(false));
    let since = Instant::now();
    let peer = match &visitor {
        Some(Visitor::Computer { card, .. }) => card.name.clone(),
        _ => String::new(),
    };
    let mut trusted_now = false;
    {
        let hosted = st.hosted.lock().unwrap();
        let mut active = st.active.lock().unwrap();
        let mut ask = st.ask.lock().unwrap();
        if hosted.is_some() || st.visiting.load(Ordering::SeqCst) || active.is_some() || ask.as_ref().is_some_and(|a| a.question.is_phone()) {
            return; // another viewer got in a moment earlier
        }
        // The password was replaced while this caller was proving the old
        // one: what it proved no longer opens the door.
        let door = st.door.lock().unwrap();
        if generation.is_some_and(|g| door.generation != g) {
            (st.log)(format!("connection from {origin} dropped: the password changed meanwhile"));
            return;
        }
        let device = match &visitor {
            Some(Visitor::Phone(phone)) => {
                let ok = door.permanent
                    && door.devices.as_ref().is_some_and(|store| if phone.enroll { store.remember(&phone.key) } else { store.trusted(&phone.key) });
                if !ok {
                    drop((door, ask, active, hosted));
                    let _ = conn.writer.send(&[crate::crypto::ST_BAD_PASSWORD]);
                    (st.events)(HostEvent::Declined { from: from_text, via_server });
                    return;
                }
                Some(KnownBy::Phone(phone.key))
            }
            Some(Visitor::Computer { card, always }) => {
                let noted = door.book.as_ref().is_some_and(|book| book.note(card, &from_text, *always, unix_now()));
                trusted_now = noted && *always;
                if !noted {
                    // It was let in for this time all the same.
                    (st.log)(format!("the computer from {origin} could not be noted"));
                }
                Some(KnownBy::Computer(card.key))
            }
            None => None,
        };
        // Whoever comes in must not get to answer "always" for another.
        if ask.as_ref().is_some_and(|a| a.question.lasting) {
            *ask = None;
        }
        *active = Some(Active {
            device,
            info: ActiveInfo { link: conn.link.clone(), peer: peer.clone(), from: from_text.clone(), via_server, since },
            stop: stop.clone(),
        });
    }
    (st.log)(format!("session started from {origin}"));
    if trusted_now {
        (st.events)(HostEvent::Trusted { name: peer.clone(), from: from_text.clone() });
    }
    (st.events)(HostEvent::Started { peer, from: from_text.clone(), via_server });
    (st.notify)();

    let tally = Arc::new(Tally::default());
    let run = || -> io::Result<EndReason> {
        if let Some(Visitor::Phone(_)) = &visitor {
            conn.writer.send(&[crate::crypto::ST_OK])?;
        }
        let opened = platform.open_screen().and_then(|s| platform.open_input().map(|i| (s, i)));
        let (source, sink) = match opened {
            Ok(x) => x,
            Err(e) => {
                let _ = conn.writer.send(&Msg::Bye { reason: BYE_ERROR }.encode());
                conn.closer.close();
                return Err(e);
            }
        };
        let st2 = st.clone();
        let on_name: Box<dyn FnOnce(String) + Send> = Box::new(move |name| {
            if let Some(a) = st2.active.lock().unwrap().as_mut() {
                a.info.peer = name;
            }
            (st2.notify)();
        });
        let st3 = st.clone();
        let on_file: Arc<dyn Fn(String, bool) + Send + Sync> = Arc::new(move |name, taken| (st3.events)(HostEvent::File { name, taken }));
        let opts = HostOptions {
            host_name: st.host_name.clone(),
            max_fps: st.max_fps.load(Ordering::Relaxed),
            tally: tally.clone(),
            on_file: Some(on_file),
        };
        Ok(run_host_session(conn, source, sink, platform.open_clipboard(), platform.clone(), opts, stop, on_name))
    };
    // Whatever goes wrong in a session, this computer must be free for the
    // next one and the record must say that the session is over.
    let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    // Keep the host busy until the previous one-time password is retired.
    // Otherwise a new call can read the stale password after seeing idle.
    st.session_over();
    let peer = st.active.lock().unwrap_or_else(|e| e.into_inner()).take().map(|a| a.info.peer).unwrap_or_default();
    match end {
        Ok(Ok(r)) => (st.log)(format!("session from {origin} ended: {r:?}")),
        Ok(Err(e)) => (st.log)(format!("session from {origin} failed: {e}")),
        Err(_) => (st.log)(format!("session from {origin} stopped with an internal error")),
    }
    (st.events)(HostEvent::Ended {
        peer,
        from: from_text,
        via_server,
        secs: since.elapsed().as_secs(),
        files_in: tally.files_in.load(Ordering::Relaxed),
        files_out: tally.files_out.load(Ordering::Relaxed),
    });
    (st.notify)();
}

fn spawn_connection(
    stream: TcpStream,
    from: IpAddr,
    st: &Arc<HostState>,
    platform: &Arc<dyn Platform>,
    stop: Arc<AtomicBool>,
    scope: &ListenerScope,
) {
    // Too many at once, in all or from this address: dropped unanswered.
    let Some(place) = st.admit(from) else { return };
    let (st, platform, scope) = (st.clone(), platform.clone(), scope.clone());
    std::thread::spawn(move || {
        tcp_session(stream, from, false, &st, &platform, &stop, &scope);
        drop(place);
    });
}

/// Accepts direct connections until `stop` is set. Blocks.
pub fn run_listener(listener: TcpListener, st: Arc<HostState>, platform: Arc<dyn Platform>, stop: Arc<AtomicBool>) {
    listen(listener, st, platform, stop, ListenerScope::Any);
}

/// A temporary port must never switch to desktop access or a subsequent
/// room, even if the host changes while an accepted socket is being handed off.
pub fn run_room_listener(
    listener: TcpListener,
    st: Arc<HostState>,
    platform: Arc<dyn Platform>,
    stop: Arc<AtomicBool>,
    room: Arc<crate::room::Room>,
) {
    listen(listener, st, platform, stop, ListenerScope::Room(room));
}

fn listen(listener: TcpListener, st: Arc<HostState>, platform: Arc<dyn Platform>, stop: Arc<AtomicBool>, scope: ListenerScope) {
    let _ = listener.set_nonblocking(true);
    let mut ready = AcceptWait::new(&listener);
    let mut ticked = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        if ticked.elapsed() > Duration::from_secs(20) {
            ticked = Instant::now();
            st.tick();
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                if st.refuse_own.load(Ordering::SeqCst) && from_this_computer(&stream, peer.ip()) {
                    continue;
                }
                let _ = stream.set_nonblocking(false);
                spawn_connection(stream, peer.ip(), &st, &platform, stop.clone(), &scope);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready.wait(),
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
}

/// True for a call that started on this computer: it comes from the
/// loopback address, or from the very address it arrived at.
fn from_this_computer(stream: &TcpStream, peer: IpAddr) -> bool {
    let canon = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    let peer = canon(peer);
    peer.is_loopback() || stream.local_addr().is_ok_and(|here| canon(here.ip()) == peer)
}

#[derive(Clone, Debug, PartialEq)]
pub enum RelayStatus {
    Connecting,
    Online,
    Error(RelayError),
}

/// Keeps this computer registered on a rendezvous server and serves the
/// viewers it sends, until `stop` is set. Blocks.
#[allow(clippy::too_many_arguments)]
pub fn run_relay(
    server: String,
    key: String,
    id: String,
    owner: [u8; 16],
    st: Arc<HostState>,
    platform: Arc<dyn Platform>,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<RelayStatus>>,
) {
    let set = |s: RelayStatus| {
        let mut cur = status.lock().unwrap();
        if *cur != s {
            *cur = s;
            drop(cur);
            (st.notify)();
        }
    };
    let mut delay = 2u64;
    while !stop.load(Ordering::SeqCst) {
        match relay::register(&server, &key, &id, &owner) {
            Ok(mut reg) => {
                delay = 2;
                set(RelayStatus::Online);
                (st.log)(format!("registered on {server} as {id}"));
                let close = reg.closer();
                let (stop2, done) = (stop.clone(), Arc::new(AtomicBool::new(false)));
                let done2 = done.clone();
                let watcher = std::thread::spawn(move || {
                    while !stop2.load(Ordering::SeqCst) && !done2.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    close();
                });
                while let Ok((token, viewer)) = reg.next_incoming() {
                    // Too many at once, in all or from this viewer's
                    // address: not picked up.
                    let told = viewer.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                    let Some(place) = st.admit(told) else {
                        continue;
                    };
                    let (server, key, st, platform) = (server.clone(), key.clone(), st.clone(), platform.clone());
                    std::thread::spawn(move || {
                        if let Ok(stream) = relay::accept(&server, &key, &token) {
                            // Wrong passwords are counted against the viewer's
                            // address where the server tells it, so that one
                            // stranger does not lock out everyone who comes
                            // through the same server.
                            let from = viewer.or_else(|| stream.peer_addr().ok().map(|a| a.ip())).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
                            serve_connection(stream, from, true, &st, &platform);
                        }
                        drop(place);
                    });
                }
                done.store(true, Ordering::SeqCst);
                let _ = watcher.join();
                if !stop.load(Ordering::SeqCst) {
                    set(RelayStatus::Connecting);
                }
            }
            Err(e) => {
                set(RelayStatus::Error(e));
                (st.log)(format!("registration on {server} failed: {e:?}"));
            }
        }
        for _ in 0..delay * 10 {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        delay = (delay * 2).min(30);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, n))
    }

    #[test]
    fn closing_internet_withdraws_an_unanswered_request() {
        let st = HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(|_| {}));
        st.ask_before.store(false, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let (s, end) = (st.clone(), stop.clone());
        let t = std::thread::spawn(move || matches!(s.confirm("203.0.113.77", Some(&end)), Answer::No));
        let until = Instant::now() + Duration::from_secs(3);
        while st.pending_ask().is_none() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::SeqCst);
        assert!(t.join().unwrap());
        assert!(st.pending_ask().is_none());
        assert!(matches!(st.confirm("local", None), Answer::Yes));
    }

    /// One wrong password from `from` at `at`.
    fn wrong(g: &mut Guard, from: IpAddr, at: Instant) -> Option<u64> {
        assert_eq!(g.begin(from, at), Entry::Go);
        g.end(from, at, Outcome::Wrong)
    }

    fn open(g: &mut Guard, from: IpAddr, at: Instant) -> bool {
        match g.begin(from, at) {
            Entry::Go => {
                g.end(from, at, Outcome::Nothing);
                true
            }
            _ => false,
        }
    }

    #[test]
    fn five_wrong_passwords_lock_one_address_only() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        for i in 0..4 {
            wrong(&mut g, ip(1), t0 + Duration::from_secs(i));
            assert!(open(&mut g, ip(1), t0 + Duration::from_secs(i)));
        }
        wrong(&mut g, ip(1), t0 + Duration::from_secs(5));
        assert_eq!(g.begin(ip(1), t0 + Duration::from_secs(6)), Entry::Locked);
        assert!(open(&mut g, ip(2), t0 + Duration::from_secs(6)), "other addresses are not affected");
        assert!(open(&mut g, ip(1), t0 + Duration::from_secs(5 + 61)), "the first lock lasts a minute");
        // The next lock is twice as long.
        for i in 0..5 {
            wrong(&mut g, ip(1), t0 + Duration::from_secs(100 + i));
        }
        assert!(!open(&mut g, ip(1), t0 + Duration::from_secs(104 + 100)));
        assert!(open(&mut g, ip(1), t0 + Duration::from_secs(104 + 121)));
        // And after a calm hour a lock is short again.
        let later = t0 + Duration::from_secs(2 * 3600);
        for i in 0..5 {
            wrong(&mut g, ip(1), later + Duration::from_secs(i));
        }
        assert!(open(&mut g, ip(1), later + Duration::from_secs(4 + 61)));
    }

    #[test]
    fn old_failures_do_not_count_and_success_forgives() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        for i in 0..4 {
            wrong(&mut g, ip(1), t0 + Duration::from_secs(i));
        }
        wrong(&mut g, ip(1), t0 + Duration::from_secs(700)); // the first four are older than ten minutes
        assert!(open(&mut g, ip(1), t0 + Duration::from_secs(701)));
        assert_eq!(g.begin(ip(1), t0 + Duration::from_secs(702)), Entry::Go);
        g.end(ip(1), t0 + Duration::from_secs(702), Outcome::Right);
        for i in 0..4 {
            wrong(&mut g, ip(1), t0 + Duration::from_secs(710 + i));
        }
        assert!(open(&mut g, ip(1), t0 + Duration::from_secs(720)));
    }

    #[test]
    fn many_addresses_together_lock_everyone() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        let mut locked = None;
        for n in 0..20u8 {
            locked = wrong(&mut g, ip(n), t0);
        }
        assert_eq!(locked, Some(60), "the twentieth wrong password closes the door");
        assert_eq!(g.begin(ip(200), t0 + Duration::from_secs(1)), Entry::Locked);
        assert!(g.locked_for(t0 + Duration::from_secs(1)).is_some());
        assert!(open(&mut g, ip(200), t0 + Duration::from_secs(61)));
        assert!(g.locked_for(t0 + Duration::from_secs(61)).is_none());
    }

    #[test]
    fn connections_at_once_do_not_buy_extra_tries() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        // One address may have two passwords under check, not more.
        assert_eq!(g.begin(ip(1), t0), Entry::Go);
        assert_eq!(g.begin(ip(1), t0), Entry::Go);
        assert_eq!(g.begin(ip(1), t0), Entry::Busy);
        g.end(ip(1), t0, Outcome::Wrong);
        g.end(ip(1), t0, Outcome::Wrong);
        wrong(&mut g, ip(1), t0);
        // Three are wrong: two more may be tried, and only one fits beside a
        // check that is still under way.
        assert_eq!(g.begin(ip(1), t0), Entry::Go);
        assert_eq!(g.begin(ip(1), t0), Entry::Go);
        g.end(ip(1), t0, Outcome::Wrong);
        assert_eq!(g.begin(ip(1), t0), Entry::Busy, "four wrong and one under check: the fifth place is taken");
        assert_eq!(g.end(ip(1), t0, Outcome::Wrong), None);
        assert_eq!(g.begin(ip(1), t0), Entry::Locked);

        // The same holds for everyone together: twenty places, never more.
        let mut g = Guard::default();
        let mut going = Vec::new();
        for n in 0..40u8 {
            if g.begin(ip(n), t0) == Entry::Go {
                going.push(n);
            }
        }
        assert_eq!(going.len(), 20);
        // Calls that were dropped before a check free their places.
        for n in going {
            g.end(ip(n), t0, Outcome::Nothing);
        }
        assert!(open(&mut g, ip(99), t0));
    }

    fn state(events: Arc<Mutex<Vec<HostEvent>>>) -> Arc<HostState> {
        HostState::new("test".into(), Box::new(|| {}), Box::new(|_| {}), Box::new(move |e| events.lock().unwrap().push(e)))
    }

    #[test]
    fn a_one_time_password_is_replaced_after_ten_wrong_ones_without_any_window() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let st = state(events.clone());
        let first = st.one_time();
        for _ in 0..9 {
            st.wrong_password();
        }
        assert_eq!(st.one_time(), first);
        st.wrong_password();
        let second = st.one_time();
        assert_ne!(second, first);
        assert_eq!(*events.lock().unwrap(), [HostEvent::Rotated]);
        // The door now opens to the new password only.
        let v = st.door.lock().unwrap().access.clone();
        assert_eq!(crate::crypto::Verifier::from_master(v.salt, v.iters, &crate::crypto::master_key(&second, &v.salt, v.iters)).pk, v.pk);

        // A permanent password is never replaced behind its owner's back.
        let permanent = Access::from_password("a long permanent password");
        st.set_permanent(Some(permanent.clone()));
        for _ in 0..25 {
            st.wrong_password();
        }
        assert!(st.door.lock().unwrap().access == permanent);
        assert_eq!(st.one_time(), second);
        assert_eq!(events.lock().unwrap().len(), 1);
        // Back to a one-time password: a new one, and it is the one on show.
        st.set_permanent(None);
        let third = st.one_time();
        assert_ne!(third, second, "the password that was on show before the permanent one does not come back");
        assert!(opens(&st, &third) && !opens(&st, &second));
        // Saying "no permanent password" again changes nothing.
        st.set_permanent(None);
        assert_eq!(st.one_time(), third);
    }

    /// True if this password is the one the door opens to.
    fn opens(st: &HostState, password: &str) -> bool {
        let v = st.door.lock().unwrap().access.clone();
        crate::crypto::Verifier::from_master(v.salt, v.iters, &crate::crypto::master_key(password, &v.salt, v.iters)).pk == v.pk
    }

    fn generation(st: &HostState) -> u64 {
        st.door.lock().unwrap().generation
    }

    #[test]
    fn a_one_time_password_is_good_for_one_session_and_for_one_day() {
        let st = state(Arc::new(Mutex::new(Vec::new())));
        let first = st.one_time();
        let g = generation(&st);
        // A caller who knew it was turned away.
        st.used_up(g);
        let second = st.one_time();
        assert_ne!(second, first);
        assert!(opens(&st, &second) && !opens(&st, &first));
        // Another caller who had proved the first one is turned away later:
        // the newer password, which that caller never knew, stays.
        st.used_up(g);
        assert_eq!(st.one_time(), second);
        // A session ends: whoever was connected could read the password on
        // the screen, a newer one included, so there is a new one in any case.
        st.new_one_time();
        let shown_during_the_session = st.one_time();
        st.session_over();
        let second = st.one_time();
        assert_ne!(second, shown_during_the_session);
        assert!(opens(&st, &second) && !opens(&st, &shown_during_the_session));

        // Nobody used it for a day: replaced. Before that it stays.
        let now = Instant::now();
        st.tick_at(now + ONE_TIME_AGE - Duration::from_secs(60));
        assert_eq!(st.one_time(), second);
        st.tick_at(now + ONE_TIME_AGE + Duration::from_secs(60));
        let third = st.one_time();
        assert_ne!(third, second);
        assert!(opens(&st, &third));

        // A permanent password is its owner's business: neither a session
        // nor time replaces it.
        let permanent = Access::from_password("a long permanent password");
        st.set_permanent(Some(permanent.clone()));
        st.used_up(generation(&st));
        st.session_over();
        st.tick_at(now + ONE_TIME_AGE * 3);
        assert!(st.door.lock().unwrap().access == permanent);
        assert_eq!(st.one_time(), third);
    }

    #[test]
    fn whatever_changes_the_password_is_noticed_by_a_check_under_way() {
        let st = state(Arc::new(Mutex::new(Vec::new())));
        let g0 = generation(&st);
        st.new_one_time();
        let g1 = generation(&st);
        assert_ne!(g1, g0);
        st.set_permanent(Some(Access::from_password("a long permanent password")));
        let g2 = generation(&st);
        assert_ne!(g2, g1);
        st.set_permanent(Some(Access::from_password("another permanent password")));
        let g3 = generation(&st);
        assert_ne!(g3, g2);
        st.set_permanent(None);
        assert_ne!(generation(&st), g3);
    }

    #[test]
    fn a_day_takes_two_hundred_wrong_passwords_and_no_more() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        // Spread thinly enough for the ten-minute limits never to trip:
        // one wrong password every five minutes, each from a new address.
        let step = Duration::from_secs(300);
        // The owner connects from two places before the guessing starts.
        for n in [250, 251] {
            assert_eq!(g.begin(ip(n), t0), Entry::Go);
            g.end(ip(n), t0, Outcome::Right);
        }
        for i in 0..DAY_LIMIT {
            assert_eq!(wrong(&mut g, ip((i % 200) as u8), t0 + step * i as u32), None, "wrong password {i} tripped a short lock");
        }
        let now = t0 + step * DAY_LIMIT as u32;
        assert_eq!(g.begin(ip(201), now), Entry::Locked, "the day's count is full");
        let left = g.locked_for(now).expect("the door says for how long it is closed");
        assert!(left > Duration::from_secs(7 * 3600) && left < Duration::from_secs(8 * 3600), "closed for {left:?}");
        // Whoever proved the password is not held back by strangers,
        assert!(open(&mut g, ip(250), now));
        // until a wrong password comes from that address too.
        assert_eq!(wrong(&mut g, ip(251), now), None);
        assert_eq!(g.begin(ip(251), now), Entry::Locked);
        assert!(open(&mut g, ip(250), now));
        // A day after the first wrong passwords there is room again.
        let next_day = t0 + DAY + step * 2;
        assert!(open(&mut g, ip(201), next_day));
        assert!(g.locked_for(next_day).is_none());
    }

    #[test]
    fn the_short_lock_for_everyone_spares_those_who_proved_the_password() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        assert_eq!(g.begin(ip(250), t0), Entry::Go);
        g.end(ip(250), t0, Outcome::Right);
        for n in 0..20u8 {
            wrong(&mut g, ip(n), t0);
        }
        let now = t0 + Duration::from_secs(1);
        assert_eq!(g.begin(ip(200), now), Entry::Locked);
        assert!(open(&mut g, ip(250), now));
        // One wrong password from it, and it waits like everyone.
        wrong(&mut g, ip(250), now);
        assert_eq!(g.begin(ip(250), now), Entry::Locked);
    }

    #[test]
    fn an_answer_goes_to_the_question_it_was_given_to() {
        let st = state(Arc::new(Mutex::new(Vec::new())));
        st.ask_before.store(true, Ordering::SeqCst);
        let st2 = st.clone();
        let asking = std::thread::spawn(move || st2.confirm("203.0.113.9", None));
        let t = Instant::now();
        let (id, from) = loop {
            if let Some(q) = st.pending_ask() {
                break q;
            }
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(from, "203.0.113.9");
        // While one question is on show nobody else is asked about.
        assert!(st.confirm("203.0.113.10", None) == Answer::NotAsked);
        // A yes meant for another question changes nothing.
        st.answer_ask(id + 1, true);
        st.answer_ask(id.wrapping_sub(1), true);
        assert_eq!(st.pending_ask().map(|q| q.0), Some(id));
        st.answer_ask(id, false);
        assert!(asking.join().unwrap() == Answer::No);
        assert!(st.pending_ask().is_none());
        // After a no nobody is asked about for a while.
        assert!(st.confirm("203.0.113.9", None) == Answer::NotAsked);
        assert!(st.pending_ask().is_none());
    }

    #[test]
    fn callers_get_a_limited_number_of_places_and_give_them_back() {
        let st = state(Arc::new(Mutex::new(Vec::new())));
        let mine: Vec<Place> = (0..CALLS_PER_ADDRESS).map(|_| st.admit(ip(1)).expect("a place")).collect();
        assert!(st.admit(ip(1)).is_none(), "one address does not take more than its share");
        let mut others = Vec::new();
        for n in 0..(CALLS_AT_ONCE - CALLS_PER_ADDRESS) {
            others.push(st.admit(ip(10 + n as u8)).expect("a place for another address"));
        }
        assert!(st.admit(ip(200)).is_none(), "and all together no more than there are places");
        drop(mine);
        let _held = st.admit(ip(200)).expect("a place that was given back");
        // A place is given back even when its thread ends badly.
        let st2 = st.clone();
        let _ = std::thread::spawn(move || {
            let _place = st2.admit(ip(1)).expect("a place");
            panic!("the thread that held the place broke (expected in this test)");
        })
        .join();
        let again: Vec<Place> = (0..CALLS_PER_ADDRESS).filter_map(|_| st.admit(ip(1))).collect();
        assert_eq!(again.len(), CALLS_PER_ADDRESS - 1, "one is still held by the place for 200");
    }
}
