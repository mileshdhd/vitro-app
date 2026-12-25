//! An attended group of private app spaces. Native windows are assigned
//! locally by the host with a window-scoped factory. A guest can select an
//! approved program by ID. No wire command supplies a window handle, path,
//! executable, command line or factory.
use crate::msg::{clean_name, Msg, BTN_FORWARD};
use crate::session::{Closer, InputSink, Platform};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub type Factory = Arc<dyn Fn(bool) -> io::Result<Arc<dyn Platform>> + Send + Sync>;
/// Produces a fresh, single-use native application factory on each launch.
pub type ProgramFactory = Arc<dyn Fn() -> Factory + Send + Sync>;
/// How many programs a member of version 0.10 accepts in its list.
pub const MAX_PROGRAMS: usize = 6;
/// How many programs and windows a member of this version can be offered.
pub const MAX_CATALOG: usize = 24;
/// How many of them can be windows of the host. The rest stays free for
/// programs, so that an open-ended list of windows never pushes them out.
pub const MAX_WINDOWS: usize = MAX_CATALOG - MAX_PROGRAMS;
/// What this version can do beyond 0.10. A host tells it in every snapshot,
/// a guest answers with [`Command::Hello`]. Version 0.10 sends neither.
pub const CAPS: u32 = CAP_CATALOG | CAP_FILES;
/// The member accepts a list of [`MAX_CATALOG`] entries and sends the wheel
/// in units of 120 for a notch.
pub const CAP_CATALOG: u32 = 1;
/// A host with this takes files that a guest drops on its window, and a
/// guest with this is told what became of them.
pub const CAP_FILES: u32 = 2;

const OWNER: u64 = 1;
const MAX_PEOPLE: usize = 7;
const MAX_EVENTS: usize = 96;
const RESTART_INTERVAL: Duration = Duration::from_secs(1);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_COOLDOWN: Duration = Duration::from_secs(10);

// Pictures per second that a space captures at most. A window that does not
// change costs nothing at any rate.
static FRAME_RATE: AtomicU32 = AtomicU32::new(60);

/// The highest number of pictures per second for all spaces of this process.
pub fn set_frame_rate(fps: u32) {
    FRAME_RATE.store(fps.clamp(5, 120), Ordering::Relaxed);
}

pub fn frame_interval() -> Duration {
    Duration::from_micros(1_000_000 / u64::from(FRAME_RATE.load(Ordering::Relaxed).clamp(5, 120)))
}

// Everything that forwards pictures or state sleeps on this one signal and
// wakes the moment a space has a new picture, a member acts or a viewer
// confirms a picture. Nothing on the way of a picture waits for a clock.
struct Signal {
    count: Mutex<u64>,
    wake: Condvar,
}
static CHANGED: Signal = Signal { count: Mutex::new(0), wake: Condvar::new() };

/// Tells the waiting senders and windows that something in a room is new.
pub fn changed() {
    *CHANGED.count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.wake.notify_all();
}

/// Returns as soon as anything changed after the moment `seen` describes,
/// and after `limit` at the latest. True if something did change.
pub fn wait_change(seen: &mut u64, limit: Duration) -> bool {
    let mut count = CHANGED.count.lock().unwrap_or_else(|e| e.into_inner());
    if *count == *seen {
        count = CHANGED.wake.wait_timeout(count, limit).unwrap_or_else(|e| e.into_inner()).0;
    }
    let woke = *count != *seen;
    *seen = *count;
    woke
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub id: u64,
    pub name: String,
    pub color: u8,
    pub shared: bool,
    pub assigned: bool,
    pub viewing: u64,
    pub cursor: Option<(u16, u16)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub id: u64,
    pub name: String,
    pub running: bool,
    pub active: bool,
    /// True for a window that the host already has open. Otherwise the
    /// entry starts a separate window of a program for this member.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub window: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub me: u64,
    pub viewing: u64,
    pub people: Vec<Person>,
    pub app: Option<bool>,
    pub native: bool,
    /// True only when the primary view is a host-created guest window.
    #[serde(default)]
    pub automatic: bool,
    /// The recipient's own grants, independent of whose app they are visiting.
    #[serde(default)]
    pub programs: Vec<Program>,
    /// Title of the primary, authorized view only. Never part of the roster.
    pub window: Option<String>,
    pub minimized: bool,
    pub loading: bool,
    pub error: bool,
    pub revision: u64,
    /// A single read-only overlay, never composited into the shared app.
    pub ghost: Option<u64>,
    pub allow_control: bool,
    pub request: Option<u64>,
    pub pending: bool,
    pub controller: Option<u64>,
    pub can_request: bool,
    /// [`CAPS`] of the host. Zero from a host of version 0.10.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub caps: u32,
    /// Only on the wire, and only to a member that said [`Command::Hello`]:
    /// the list of programs is as in the snapshot before and was left out.
    /// A long list does not travel again with every move of a pointer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_programs: bool,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Open(bool),
    Close,
    Minimize(bool),
    Visit(u64),
    Share(bool),
    LeavePointer,
    Ghost(Option<u64>),
    AllowControl(bool),
    RequestControl,
    AnswerControl(u64, bool),
    ReleaseControl,
    UseProgram(u64),
    /// [`CAPS`] of a guest. Sent only to a host that told its own first,
    /// because a host of version 0.10 ends the connection on an unknown command.
    Hello(u32),
}

#[derive(Clone, Debug)]
pub struct Picture {
    pub seq: u64,
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Overlay {
    Auto,
    Selected(u64),
    Off,
}

/// Stored only on a space's owner. A space has at most one request or
/// one controller, and a request alone never authorizes app input.
#[derive(Clone, Copy)]
enum Control {
    Pending(u64, Instant),
    Granted(u64),
}

impl Control {
    fn guest(self) -> u64 {
        match self {
            Self::Pending(id, _) | Self::Granted(id) => id,
        }
    }
}

struct Grant {
    name: String,
    create: ProgramFactory,
    // The worker and application are lazy. Keep the same slot on close
    // so a rapid reopen cannot bypass its launch cooldown.
    space: Arc<Space>,
    // A window of the host itself. It is let go when the member looks at
    // something else; a started program stays open for the way back.
    window: bool,
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.space.stop();
    }
}

struct Member {
    person: Person,
    window: Option<String>,
    automatic: bool,
    grants: BTreeMap<u64, Grant>,
    active_program: Option<u64>,
    failed_program: Option<u64>,
    revision: u64,
    minimized: bool,
    space: Arc<Space>,
    connection: Option<Closer>,
    overlay: Overlay,
    ghost: Option<u64>,
    allow_control: bool,
    control: Option<Control>,
    retry_after: Option<Instant>,
    // What the program of this member said it can do. Zero for version 0.10.
    caps: u32,
}

impl Member {
    fn new(id: u64, name: &str, color: u8) -> Self {
        let name = clean_name(name, 32);
        let name = if name.is_empty() { format!("#{id}") } else { name };
        Self {
            person: Person { id, name, color, viewing: id, shared: false, assigned: false, cursor: None },
            window: None,
            automatic: false,
            grants: BTreeMap::new(),
            active_program: None,
            failed_program: None,
            revision: 1,
            minimized: false,
            space: Arc::new(Space::default()),
            connection: None,
            overlay: Overlay::Auto,
            ghost: None,
            allow_control: true,
            control: None,
            retry_after: None,
            caps: if id == OWNER { CAPS } else { 0 },
        }
    }

    fn invalidate(&mut self) {
        self.person.cursor = None;
        self.revision += 1;
        if self.person.viewing == self.person.id {
            self.space.release();
        }
    }

    fn visit(&mut self, target: u64) {
        self.invalidate();
        self.person.viewing = target;
        self.minimized = false;
    }

    fn home(&self) -> bool {
        self.person.id == self.person.viewing && !self.minimized
    }

    fn programs(&self) -> Vec<Program> {
        self.grants
            .iter()
            .map(|(&id, grant)| {
                let running = grant.space.can_share();
                Program { id, name: grant.name.clone(), running, active: running && self.active_program == Some(id), window: grant.window }
            })
            .collect()
    }

    fn catalog_limit(&self) -> usize {
        if self.caps & CAP_CATALOG != 0 {
            MAX_CATALOG
        } else {
            MAX_PROGRAMS
        }
    }

    fn controller(&self) -> Option<u64> {
        match self.control {
            Some(Control::Granted(id)) => Some(id),
            _ => None,
        }
    }

    fn request(&self) -> Option<u64> {
        match self.control {
            Some(Control::Pending(id, _)) => Some(id),
            _ => None,
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        self.space.stop();
    }
}

struct Roster {
    next_id: u64,
    next_program: u64,
    members: BTreeMap<u64, Member>,
}

impl Roster {
    /// Consent, including explicit overlays, belongs to a single assignment.
    /// This also works while the assignee is visiting another space.
    fn detach_window(&mut self, id: u64) {
        let m = self.members.get_mut(&id).unwrap();
        if let Some(program) = m.active_program.take() {
            // A parked Space remains owned by its grant only. Neither its
            // picture nor its input queue is reachable via the new view.
            m.space.release();
            m.space.set_visible(false);
            if m.grants.get(&program).is_some_and(|grant| grant.window) {
                // The host gets its own window back: no capture, no input.
                m.space.replace(None, true);
            }
            m.space = Arc::new(Space::default());
        }
        m.failed_program = None;
        m.person.shared = false;
        m.person.assigned = false;
        m.window = None;
        m.automatic = false;
        m.minimized = false;
        if m.person.viewing != id {
            m.visit(id);
        }
        for member in self.members.values_mut() {
            if let Overlay::Selected(source) = member.overlay {
                if source == id || member.person.id == id {
                    member.overlay = Overlay::Off;
                }
            }
        }
        self.withdraw(id);
    }

    fn unassign(&mut self, id: u64) {
        let Some(m) = self.members.get(&id) else { return };
        if m.person.assigned || m.space.failed() {
            m.space.replace(None, true);
            self.detach_window(id);
            self.reconcile(true);
        }
    }

    fn use_program(&mut self, id: u64, program: u64) {
        let Some(m) = self.members.get(&id) else { return };
        if id == OWNER || m.person.viewing != id || m.active_program == Some(program) || !m.grants.contains_key(&program) {
            return;
        }
        self.detach_window(id);
        let m = self.members.get_mut(&id).unwrap();
        let grant = &m.grants[&program];
        m.active_program = Some(program);
        m.window = Some(grant.name.clone());
        m.person.assigned = true;
        // A started program is closed when the member closes it. A window
        // of the host is only let go and stays open.
        m.automatic = !grant.window;
        m.space = grant.space.clone();
        if !m.space.can_share() {
            m.space.replace(Some(Launch::Program(grant.create.clone())), true);
        }
        self.reconcile(true);
    }

    /// Viewers never follow an owner into a different person's space.
    fn withdraw(&mut self, id: u64) {
        for m in self.members.values_mut() {
            if m.person.viewing == id {
                if m.person.id == id {
                    m.invalidate();
                } else {
                    m.visit(m.person.id);
                }
            }
        }
    }

    fn eligible(&self, owner: &Member, guest: u64) -> bool {
        owner.home()
            && owner.person.shared
            && owner.allow_control
            && guest != owner.person.id
            && self.members.get(&guest).is_some_and(|v| !v.minimized && v.person.viewing == owner.person.id)
            && owner.space.ready_app().is_some()
    }

    fn can_request(&self, me: &Member, owner: &Member) -> bool {
        owner.control.is_none() && me.retry_after.is_none_or(|until| Instant::now() >= until) && self.eligible(owner, me.person.id)
    }

    /// Invalidate both ends before input is accepted from the new party.
    /// The owner's queue is cleared and receives ReleaseAll before new input.
    fn set_control(&mut self, owner: u64, next: Option<Control>) {
        let Some(m) = self.members.get_mut(&owner) else { return };
        let Some(peer) = next.or(m.control) else { return };
        m.control = next;
        m.invalidate();
        if let Some(guest) = self.members.get_mut(&peer.guest()) {
            if next.is_none() {
                guest.retry_after = Some(Instant::now() + REQUEST_COOLDOWN);
            }
            guest.invalidate();
        }
    }

    fn overlay_for(&self, me: &Member, choice: Overlay) -> Option<u64> {
        if !me.home() || me.controller().is_some() || matches!(choice, Overlay::Off) {
            return None;
        }
        let app = me.space.ready_app()?;
        self.members.values().find_map(|source| {
            if source.person.id == me.person.id || !source.person.shared || !source.home() {
                return None;
            }
            let matches = match choice {
                Overlay::Auto => me.person.shared && source.space.ready_app() == Some(app),
                Overlay::Selected(id) => source.person.id == id && source.space.ready_app().is_some(),
                Overlay::Off => false,
            };
            matches.then_some(source.person.id)
        })
    }

    /// Recheck after roster changes and on reads. A window can disappear,
    /// a capture can fail or consent can time out without a network command.
    fn reconcile(&mut self, mut visibility_changed: bool) {
        let expired: Vec<_> = self.members.iter().filter_map(|(&id, m)| (m.person.assigned && m.space.failed()).then_some(id)).collect();
        for id in expired {
            let program = self.members[&id].active_program;
            self.detach_window(id);
            self.members.get_mut(&id).unwrap().failed_program = program;
            visibility_changed = true;
        }
        let mut updates = Vec::new();
        for (&id, m) in &self.members {
            let revoke =
                m.control.is_some_and(|c| matches!(c, Control::Pending(_, until) if Instant::now() >= until) || !self.eligible(m, c.guest()));
            let ghost = self.overlay_for(m, m.overlay);
            if revoke || ghost != m.ghost {
                updates.push((id, revoke, ghost));
            }
        }
        for (id, revoke, ghost) in updates {
            if revoke {
                self.set_control(id, None);
            }
            let m = self.members.get_mut(&id).unwrap();
            if ghost != m.ghost {
                m.ghost = ghost;
                m.invalidate();
                visibility_changed = true;
            }
        }
        if !visibility_changed {
            return;
        }
        for m in self.members.values() {
            let visible = self.members.values().any(|v| !v.minimized && (v.person.viewing == m.person.id || v.ghost == Some(m.person.id)));
            m.space.set_visible(visible);
        }
    }

    fn view(&self, id: u64) -> Option<(&Member, &Member)> {
        let me = self.members.get(&id)?;
        let target = self.members.get(&me.person.viewing)?;
        (id == target.person.id || target.person.shared).then_some((me, target))
    }
}

pub struct Room {
    roster: Mutex<Roster>,
    synthetic: Option<Factory>,
}

impl Room {
    pub fn new(owner: &str, factory: Factory) -> Arc<Self> {
        Self::create(owner, Some(factory))
    }

    pub fn native(owner: &str) -> Arc<Self> {
        Self::create(owner, None)
    }

    fn create(owner: &str, synthetic: Option<Factory>) -> Arc<Self> {
        let members = BTreeMap::from([(OWNER, Member::new(OWNER, owner, 0))]);
        Arc::new(Self { roster: Mutex::new(Roster { next_id: OWNER + 1, next_program: 1, members }), synthetic })
    }

    /// The host approves a program for one member, without launching it.
    /// IDs are room-wide, increasing, and never recycled on revoke or leave.
    pub fn allow_program(&self, id: u64, name: &str, factory: ProgramFactory) -> Option<u64> {
        self.grant(id, name, factory, false)
    }

    /// The host lets one member work in a window that the host has open.
    /// The factory must be bound to that exact window and must fail if the
    /// window is gone or in use by someone else. The member chooses the
    /// entry by its ID, like a program, and the window is let go again when
    /// the member chooses something else.
    pub fn allow_window(&self, id: u64, title: &str, factory: ProgramFactory) -> Option<u64> {
        self.grant(id, title, factory, true)
    }

    fn grant(&self, id: u64, name: &str, factory: ProgramFactory, window: bool) -> Option<u64> {
        if self.synthetic.is_some() || id == OWNER {
            return None;
        }
        // The whole list travels in every snapshot, so keep the titles short.
        let name = clean_name(name, if window { 48 } else { 96 });
        if name.is_empty() {
            return None;
        }
        let mut r = self.current();
        let m = r.members.get(&id)?;
        let same_kind = m.grants.values().filter(|grant| grant.window == window).count();
        let room_for_kind = if !window {
            MAX_PROGRAMS
        } else if m.caps & CAP_CATALOG != 0 {
            MAX_WINDOWS
        } else {
            MAX_PROGRAMS
        };
        if m.grants.len() >= m.catalog_limit() || same_kind >= room_for_kind || (m.person.assigned && m.active_program.is_none()) {
            return None;
        }
        let program = r.next_program;
        r.next_program = program.checked_add(1)?;
        r.members.get_mut(&id)?.grants.insert(program, Grant { name, create: factory, space: Arc::new(Space::default()), window });
        drop(r);
        changed();
        Some(program)
    }

    /// A window of the host got another title (another tab, another file).
    pub fn rename_program(&self, id: u64, program: u64, name: &str) {
        let name = clean_name(name, 48);
        let mut r = self.current();
        let Some(m) = r.members.get_mut(&id) else { return };
        let Some(grant) = m.grants.get_mut(&program).filter(|grant| grant.window && !name.is_empty() && grant.name != name) else { return };
        grant.name = name.clone();
        if m.active_program == Some(program) {
            m.window = Some(name);
        }
        drop(r);
        changed();
    }

    /// True if the program of this member is of this version: it takes the
    /// long list and understands what version 0.10 does not.
    pub fn modern(&self, id: u64) -> bool {
        self.current().members.get(&id).is_some_and(|m| m.caps & CAP_CATALOG != 0)
    }

    /// True if the program of this member sends files and reads the answers.
    pub fn takes_files(&self, id: u64) -> bool {
        self.current().members.get(&id).is_some_and(|m| m.caps & CAP_FILES != 0)
    }

    /// Files that already lie on this computer are dropped on the program
    /// that the member works in, at the place of the drop. The rules are
    /// those of the mouse and the keyboard: the member must look at that
    /// program now and be the one who operates it. The answer says whether
    /// the program was given the files; `None` if there is nobody to give
    /// them to.
    pub fn drop_files(&self, id: u64, revision: u64, at: (u16, u16), paths: Vec<PathBuf>) -> Option<mpsc::Receiver<bool>> {
        let mut r = self.current();
        let me = r.members.get_mut(&id)?;
        if me.revision != revision || me.minimized || paths.is_empty() {
            return None;
        }
        let (_, target) = r.view(id)?;
        if target.controller().unwrap_or(target.person.id) != id {
            return None;
        }
        target.space.enqueue_drop(at, paths)
    }

    /// Local host view. Remote snapshots only contain the recipient's list.
    pub fn programs(&self, id: u64) -> Vec<Program> {
        self.current().members.get(&id).map(Member::programs).unwrap_or_default()
    }

    pub fn revoke_program(&self, id: u64, program: u64) {
        let mut r = self.current();
        let Some(m) = r.members.get(&id) else { return };
        if m.active_program == Some(program) {
            r.unassign(id);
        }
        let m = r.members.get_mut(&id).unwrap();
        if m.failed_program == Some(program) {
            m.failed_program = None;
        }
        let grant = m.grants.remove(&program);
        drop(r);
        drop(grant);
    }

    pub fn clear_programs(&self, id: u64) {
        let mut r = self.current();
        let Some(m) = r.members.get(&id) else { return };
        if m.active_program.is_some() {
            r.unassign(id);
        }
        let m = r.members.get_mut(&id).unwrap();
        m.failed_program = None;
        let grants = std::mem::take(&mut m.grants);
        drop(r);
        drop(grants);
    }

    /// Host-only API. The factory must be scoped to the exact selected
    /// window and must fail if that window goes away. Creation is asynchronous.
    pub fn assign(&self, id: u64, title: &str, factory: Factory) -> bool {
        self.assign_window(id, title, factory, false)
    }

    /// An automatic window may fill an empty guest space only. Check at
    /// assignment time so a delayed launch cannot replace a manual choice.
    pub fn assign_automatic(&self, id: u64, title: &str, factory: Factory) -> bool {
        self.assign_window(id, title, factory, true)
    }

    fn assign_window(&self, id: u64, title: &str, factory: Factory, automatic: bool) -> bool {
        if self.synthetic.is_some() || (automatic && id == OWNER) {
            return false;
        }
        let mut r = self.current();
        let Some(existing) = r.members.get(&id) else { return false };
        if !existing.grants.is_empty() || (automatic && existing.person.assigned) {
            return false;
        }
        r.detach_window(id);
        let member = r.members.get_mut(&id).unwrap();
        let title = clean_name(title, 96);
        member.window = Some(if title.is_empty() { "Окно".to_owned() } else { title });
        member.automatic = automatic;
        member.person.assigned = true;
        member.space.replace(Some(Launch::App(false, factory)), true);
        r.reconcile(true);
        true
    }

    /// Withdraw a window without closing the actual host application.
    pub fn unassign(&self, id: u64) {
        if self.synthetic.is_none() {
            self.current().unassign(id);
        }
    }

    pub fn owner(&self) -> u64 {
        OWNER
    }

    /// Call only after authentication and individual approval. Colors may
    /// be recycled after a departure, but a stale ID never names a new user.
    pub fn join(&self, name: &str) -> Option<u64> {
        let mut r = self.roster.lock().unwrap();
        if r.members.is_empty() || r.members.len() >= MAX_PEOPLE {
            return None;
        }
        let color = (1..MAX_PEOPLE as u8).find(|&c| r.members.values().all(|m| m.person.color != c))?;
        let id = r.next_id;
        r.next_id = id.checked_add(1)?;
        r.members.insert(id, Member::new(id, name, color));
        Some(id)
    }

    /// Register the interruption handle before any network worker starts.
    /// A guest may already have been removed between approval and startup.
    pub(crate) fn attach(&self, id: u64, connection: Closer) -> bool {
        let mut r = self.roster.lock().unwrap();
        let Some(member) = r.members.get_mut(&id) else {
            return false;
        };
        if id == OWNER || member.connection.is_some() {
            return false;
        }
        member.connection = Some(connection);
        true
    }

    pub fn remove(&self, id: u64) {
        if id == OWNER {
            return self.stop();
        }
        // Drop members outside the lock. Closing a socket wakes workers
        // that can immediately try to leave this same room.
        let member = {
            let mut r = self.roster.lock().unwrap();
            let Some(member) = r.members.remove(&id) else {
                return;
            };
            r.withdraw(id);
            r.reconcile(true);
            member
        };
        drop(member);
    }

    pub fn stop(&self) {
        let members = std::mem::take(&mut self.roster.lock().unwrap().members);
        drop(members);
    }

    pub fn stopped(&self) -> bool {
        self.roster.lock().unwrap().members.is_empty()
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Roster> {
        let mut r = self.roster.lock().unwrap();
        r.reconcile(false);
        r
    }

    pub fn snapshot(&self, id: u64) -> Option<Snapshot> {
        let r = self.current();
        let (me, target) = r.view(id)?;
        let people = r
            .members
            .values()
            .map(|member| {
                let mut p = member.person.clone();
                if me.minimized || member.minimized || (p.viewing != me.person.viewing && Some(p.viewing) != me.ghost) {
                    p.cursor = None;
                }
                p
            })
            .collect();
        let can_request = r.can_request(me, target);
        let mut programs = me.programs();
        // A member of version 0.10 leaves the room over a longer list.
        programs.truncate(me.catalog_limit());
        let space = target.space.state.lock().unwrap();
        Some(Snapshot {
            me: id,
            viewing: target.person.id,
            people,
            app: space.app,
            native: self.synthetic.is_none(),
            automatic: target.automatic && !space.failed,
            programs,
            window: if space.failed { None } else { target.window.clone() },
            minimized: me.minimized,
            loading: space.app.is_some() && space.picture.is_none() && !space.failed,
            error: space.failed || target.failed_program.is_some(),
            revision: me.revision,
            ghost: me.ghost,
            allow_control: me.allow_control,
            request: me.request(),
            pending: target.request() == Some(id),
            controller: target.controller(),
            can_request,
            caps: CAPS,
            same_programs: false,
        })
    }

    pub fn command(&self, id: u64, cmd: Command) {
        self.dispatch(id, None, cmd);
    }

    /// Apply commands from a snapshot only while its view is current. A
    /// withdrawal always takes effect, even if another member just left.
    pub fn command_at(&self, id: u64, revision: u64, cmd: Command) {
        self.dispatch(id, Some(revision), cmd);
    }

    fn dispatch(&self, id: u64, revision: Option<u64>, cmd: Command) {
        self.apply(id, revision, cmd);
        changed();
    }

    fn apply(&self, id: u64, revision: Option<u64>, cmd: Command) {
        let mut r = self.current();
        if let Command::Hello(caps) = cmd {
            // Not tied to a view: it describes the program, not an action.
            if let Some(me) = r.members.get_mut(&id).filter(|_| id != OWNER) {
                me.caps = caps & CAPS;
            }
            return;
        }
        let Some((me, target)) = r.view(id) else { return };
        let revoke =
            matches!(cmd, Command::Share(false) | Command::AllowControl(false)) || (cmd == Command::ReleaseControl && id == me.person.viewing);
        if !revoke && revision.is_some_and(|rev| rev != me.revision) {
            return;
        }
        let viewing = me.person.viewing;
        match cmd {
            Command::UseProgram(program) => {
                if self.synthetic.is_none() {
                    r.use_program(id, program);
                }
                return;
            }
            Command::Open(_) if self.synthetic.is_none() => return,
            Command::Close if self.synthetic.is_none() => {
                if viewing == id && me.person.assigned {
                    r.unassign(id);
                }
                return;
            }
            Command::Visit(dest) if !r.members.get(&dest).is_some_and(|m| id == dest || m.person.shared) => return,
            Command::Ghost(Some(dest)) if r.overlay_for(me, Overlay::Selected(dest)).is_none() => return,
            Command::RequestControl => {
                if r.can_request(me, target) {
                    r.set_control(viewing, Some(Control::Pending(id, Instant::now() + REQUEST_TIMEOUT)));
                }
                return;
            }
            Command::AnswerControl(guest, yes) => {
                if me.request() == Some(guest) {
                    let grant = yes && r.eligible(me, guest);
                    r.set_control(id, grant.then_some(Control::Granted(guest)));
                }
                return;
            }
            Command::ReleaseControl => {
                if id == viewing || target.control.is_some_and(|c| c.guest() == id) {
                    r.set_control(viewing, None);
                }
                return;
            }
            _ => {}
        }
        let me = r.members.get_mut(&id).unwrap();
        match cmd {
            Command::Ghost(choice) => me.overlay = choice.map_or(Overlay::Off, Overlay::Selected),
            Command::AllowControl(on) => me.allow_control = on,
            Command::LeavePointer => {
                me.person.cursor = None;
                return;
            }
            Command::Visit(dest) if dest != me.person.viewing => me.visit(dest),
            Command::Share(on) if on != me.person.shared => {
                if on
                    && (me.person.viewing != id
                        || !me.space.can_share()
                        || (self.synthetic.is_none() && (!me.person.assigned || me.space.ready_app().is_none())))
                {
                    return;
                }
                me.person.shared = on;
                if !on {
                    r.withdraw(id);
                }
            }
            Command::Minimize(on) if me.minimized != on => {
                me.invalidate();
                me.minimized = on;
            }
            Command::Open(_) | Command::Close if me.person.viewing == id => {
                let app = if let Command::Open(web) = cmd { Some(web) } else { None };
                let Some(factory) = &self.synthetic else { return };
                if me.space.replace(app.map(|web| Launch::App(web, factory.clone())), false) {
                    // Consent applies to this instance only. A new app may
                    // start on a sign-in screen or contain private material.
                    me.person.shared = false;
                    me.minimized = false;
                    r.withdraw(id);
                } else if me.minimized && app.is_some() {
                    me.invalidate();
                    me.minimized = false;
                }
            }
            _ => return,
        }
        r.reconcile(true);
    }

    /// Visitors may point. Only the current operator may send input to the
    /// primary app. An overlay never receives input or changes that routing.
    pub fn input(&self, id: u64, revision: u64, msg: Msg) {
        let mut r = self.current();
        let Some(me) = r.members.get_mut(&id) else { return };
        if me.revision != revision || me.minimized {
            return;
        }
        if let Msg::Mouse { x, y } = &msg {
            me.person.cursor = Some((*x, *y));
            changed();
        }
        // Version 0.10 sends a third of a notch for a notch and the
        // horizontal direction reversed.
        let msg = match msg {
            Msg::Wheel { dx, dy } if me.caps & CAP_CATALOG == 0 => Msg::Wheel { dx: dx.saturating_neg().saturating_mul(3), dy: dy.saturating_mul(3) },
            other => other,
        };
        let Some((_, target)) = r.view(id) else { return };
        if target.controller().unwrap_or(target.person.id) != id {
            return;
        }
        match &msg {
            Msg::Mouse { .. } | Msg::Wheel { .. } | Msg::ReleaseAll => {}
            Msg::Button { button, .. } if *button <= BTN_FORWARD => {}
            Msg::Key { code, .. } if *code <= 255 => {}
            Msg::Text { text } if text.len() <= 4096 => {}
            _ => return,
        }
        target.space.enqueue(msg);
    }

    pub fn frame(&self, id: u64, revision: u64) -> Option<Arc<Picture>> {
        let r = self.current();
        let (me, target) = r.view(id)?;
        if me.revision != revision || me.minimized {
            return None;
        }
        let frame = target.space.state.lock().unwrap().picture.clone();
        frame
    }

    pub fn ghost_frame(&self, id: u64, revision: u64) -> Option<Arc<Picture>> {
        let r = self.current();
        let me = r.members.get(&id)?;
        if me.revision != revision || !me.home() {
            return None;
        }
        let target = r.members.get(&me.ghost?)?;
        if !target.person.shared || !target.home() || target.person.id == id {
            return None;
        }
        let frame = target.space.state.lock().unwrap().picture.clone();
        frame
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.roster.get_mut().unwrap_or_else(|e| e.into_inner()).members.clear();
    }
}

// The worker owns only its Space, never the Room. Platform construction,
// capture, input and teardown happen without roster or queue locks. One
// worker per opened space also serializes racing open/close operations.
#[derive(Default)]
struct Space {
    state: Mutex<Render>,
    // For the thread that opens the program and takes its pictures.
    wake: Condvar,
    // For the thread that delivers the mouse and the keyboard.
    input_wake: Condvar,
}

enum Launch {
    App(bool, Factory),
    Program(ProgramFactory),
}

#[derive(Default)]
struct Render {
    started: bool,
    stopped: bool,
    visible: bool,
    failed: bool,
    app: Option<bool>,
    native: bool,
    launch: Option<Launch>,
    next_launch: Option<Instant>,
    generation: u64,
    picture: Option<Arc<Picture>>,
    inputs: VecDeque<Msg>,
    drops: VecDeque<Dropped>,
}

/// Files to hand to the program of a space, and where the answer goes.
struct Dropped {
    at: (u16, u16),
    paths: Vec<PathBuf>,
    answer: mpsc::SyncSender<bool>,
}

impl Space {
    fn failed(&self) -> bool {
        self.state.lock().unwrap().failed
    }

    fn ready_app(&self) -> Option<bool> {
        let s = self.state.lock().unwrap();
        s.app.filter(|_| !s.failed && s.picture.is_some())
    }

    fn can_share(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.app.is_some() && !s.failed
    }

    fn replace(self: &Arc<Self>, launch: Option<Launch>, native: bool) -> bool {
        let mut s = self.state.lock().unwrap();
        let app = launch.as_ref().map(|launch| match launch {
            Launch::App(web, _) => *web,
            Launch::Program(_) => false,
        });
        if !native && s.app == app && !s.failed {
            return false;
        }
        s.generation += 1;
        s.app = app;
        s.native = native;
        s.launch = launch;
        s.failed = false;
        s.picture = None;
        s.inputs.clear();
        s.drops.clear();
        if !s.started && app.is_some() {
            let space = self.clone();
            s.started = std::thread::Builder::new().name("vitro-space".into()).spawn(move || space.worker()).is_ok();
            s.failed = !s.started;
            if s.failed {
                s.launch = None;
                if native {
                    s.app = None;
                }
            }
        }
        self.wake.notify_all();
        self.input_wake.notify_all();
        true
    }

    fn set_visible(&self, visible: bool) {
        let mut s = self.state.lock().unwrap();
        if s.visible != visible {
            s.visible = visible;
            self.wake.notify_all();
        }
    }

    fn stop(&self) {
        let mut s = self.state.lock().unwrap();
        s.stopped = true;
        s.launch = None;
        s.inputs.clear();
        s.drops.clear();
        s.picture = None;
        self.wake.notify_all();
        self.input_wake.notify_all();
    }

    fn release(&self) {
        let mut s = self.state.lock().unwrap();
        s.inputs.clear();
        if s.picture.is_some() {
            s.inputs.push_back(Msg::ReleaseAll);
            self.input_wake.notify_all();
        }
    }

    fn enqueue_drop(&self, at: (u16, u16), paths: Vec<PathBuf>) -> Option<mpsc::Receiver<bool>> {
        let mut s = self.state.lock().unwrap();
        if s.picture.is_none() || s.drops.len() >= 4 {
            return None;
        }
        let (answer, heard) = mpsc::sync_channel(1);
        s.drops.push_back(Dropped { at, paths, answer });
        self.input_wake.notify_all();
        Some(heard)
    }

    fn enqueue(&self, msg: Msg) {
        let mut s = self.state.lock().unwrap();
        if s.picture.is_none() {
            return;
        }
        if matches!((&msg, s.inputs.back()), (Msg::Mouse { .. }, Some(Msg::Mouse { .. }))) {
            s.inputs.pop_back();
        }
        // A program that is slow to scroll gets the turns of the wheel that
        // wait for it as one, and does not fall further behind with each.
        let msg = match (msg, s.inputs.back()) {
            (Msg::Wheel { dx, dy }, Some(&Msg::Wheel { dx: px, dy: py })) => {
                s.inputs.pop_back();
                Msg::Wheel { dx: dx.saturating_add(px).clamp(-3000, 3000), dy: dy.saturating_add(py).clamp(-3000, 3000) }
            }
            (msg, _) => msg,
        };
        if s.inputs.len() >= MAX_EVENTS {
            // Dropping a key-up alone would leave a key held in the app.
            s.inputs.clear();
            s.inputs.push_back(Msg::ReleaseAll);
        } else {
            s.inputs.push_back(msg);
        }
        self.input_wake.notify_all();
    }

    fn worker(&self) {
        loop {
            let (generation, launch) = {
                let mut s = self.state.lock().unwrap();
                loop {
                    if s.stopped {
                        return;
                    }
                    if let Some(launch) = &s.launch {
                        // A user can park a program while a reopen is still
                        // waiting. Do not start it in the background.
                        if matches!(launch, Launch::Program(_)) && !s.visible {
                            s = self.wake.wait(s).unwrap();
                            continue;
                        }
                        // Coalesce rapid close/open sequences. Only the
                        // latest request survives, and stop wakes us at once.
                        // Switching to a live slot never enters this path.
                        if !s.native || matches!(launch, Launch::Program(_)) {
                            let now = Instant::now();
                            if let Some(delay) = s.next_launch.and_then(|t| t.checked_duration_since(now)) {
                                s = self.wake.wait_timeout(s, delay).unwrap().0;
                                continue;
                            }
                            s.next_launch = Some(now + RESTART_INTERVAL);
                        }
                        // Take the window-specific factory exactly once.
                        // A lost window cannot be reopened by a retry.
                        break (s.generation, s.launch.take().unwrap());
                    }
                    if s.native {
                        // A detached or failed native assignment has no
                        // automatic restart path and needs no idle thread.
                        s.started = false;
                        return;
                    }
                    s = self.wake.wait(s).unwrap();
                }
            };
            // No host callback runs under a roster or space lock. Retain
            // the per-launch factory (and its window lease) until teardown.
            let run = || match launch {
                Launch::App(web, factory) => self.run_app(&factory, generation, web),
                Launch::Program(create) => {
                    let factory = create();
                    self.run_app(&factory, generation, false)
                }
            };
            if !matches!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)), Ok(Ok(()))) {
                let mut s = self.state.lock().unwrap();
                if s.generation == generation {
                    s.failed = true;
                    if s.native {
                        s.app = None;
                    }
                    s.picture = None;
                    s.inputs.clear();
                }
            }
        }
    }

    fn run_app(&self, factory: &Factory, generation: u64, web: bool) -> io::Result<()> {
        let current = move |s: &Render| !s.stopped && s.generation == generation;
        if !current(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let app = factory(web)?;
        if !current(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let mut screen = app.open_screen()?;
        if !current(&self.state.lock().unwrap()) {
            return Ok(());
        }
        let input = ActiveInput(app.open_input()?);
        // The mouse and the keyboard have a thread of their own. A click
        // does not wait for a picture, and a picture does not wait for a
        // program that is slow to answer a click.
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let typing =
                std::thread::Builder::new().name("vitro-space-input".into()).spawn_scoped(scope, || self.deliver_inputs(input, current, &over));
            let result = match typing {
                Ok(_) => self.take_pictures(screen.as_mut(), current, &over),
                Err(e) => Err(e),
            };
            let _state = self.state.lock().unwrap();
            over.store(true, Ordering::Release);
            self.input_wake.notify_all();
            result
        })
    }

    fn deliver_inputs(&self, mut input: ActiveInput, current: impl Fn(&Render) -> bool, over: &AtomicBool) {
        // Also after a panic of the receiving code: the pictures must not go
        // on for a window that no longer takes input.
        struct End<'a>(&'a Space, &'a AtomicBool);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                let _state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                self.1.store(true, Ordering::Release);
                self.0.wake.notify_all();
            }
        }
        let _end = End(self, over);
        enum Work {
            Input(Msg),
            Drop(Dropped),
        }
        loop {
            let work = {
                let mut s = self.state.lock().unwrap();
                loop {
                    if over.load(Ordering::Acquire) || !current(&s) {
                        return;
                    }
                    // The mouse and the keyboard go first: a drop follows
                    // the moves that led to its place.
                    if let Some(msg) = s.inputs.pop_front() {
                        break Work::Input(msg);
                    }
                    if let Some(drop) = s.drops.pop_front() {
                        break Work::Drop(drop);
                    }
                    s = self.input_wake.wait_timeout(s, Duration::from_secs(30)).unwrap().0;
                }
            };
            match work {
                Work::Input(msg) => deliver(input.0.as_mut(), msg),
                Work::Drop(Dropped { at, paths, answer }) => {
                    let _ = answer.try_send(input.0.drop_files(at.0, at.1, &paths));
                }
            }
        }
    }

    fn take_pictures(&self, screen: &mut dyn crate::session::ScreenSource, current: impl Fn(&Render) -> bool, over: &AtomicBool) -> io::Result<()> {
        // The earliest moment for the next picture. A picture that follows a
        // pause goes out at once; a stream of them keeps the chosen rate.
        let mut due = Instant::now();
        loop {
            {
                let mut s = self.state.lock().unwrap();
                loop {
                    if over.load(Ordering::Acquire) || !current(&s) {
                        return Ok(());
                    }
                    if s.visible {
                        break;
                    }
                    s = self.wake.wait_timeout(s, Duration::from_secs(30)).unwrap().0;
                }
            }
            // A plain sleep is exact on Windows; a wait with a time limit
            // is rounded up to the 16 ms tick of the system clock.
            let pause = due.saturating_duration_since(Instant::now());
            if !pause.is_zero() {
                std::thread::sleep(pause.min(Duration::from_millis(200)));
            }
            let interval = frame_interval();
            let started = Instant::now();
            // The source may wait this long for the program to draw
            // something new and returns at once when it has.
            match screen.capture(interval.clamp(Duration::from_millis(8), Duration::from_millis(40)))? {
                Some(frame) => {
                    let (width, height) = (frame.width, frame.height);
                    if width == 0
                        || height == 0
                        || width > 4096
                        || height > 4096
                        || width * height > 8_388_608
                        || frame.data.len() != width * height * 4
                    {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad workspace frame"));
                    }
                    // A stream of pictures keeps a steady clock, so the time
                    // that a capture takes does not lower the rate. After a
                    // pause the clock starts anew: the first change goes out
                    // at once and the second right behind it.
                    let now = Instant::now();
                    due = now.max(due + interval).min(now + interval);
                    static SEQ: AtomicU64 = AtomicU64::new(1);
                    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                    let picture = Arc::new(Picture { seq, width, height, data: frame.data.to_vec() });
                    let mut s = self.state.lock().unwrap();
                    if current(&s) {
                        s.picture = Some(picture);
                    }
                    drop(s);
                    changed();
                }
                // No busy loop around a source that answers at once.
                None => due = started + Duration::from_millis(4),
            }
        }
    }
}

/// Also release held buttons and keys on capture errors and cancellation.
struct ActiveInput(Box<dyn InputSink>);
impl Drop for ActiveInput {
    fn drop(&mut self) {
        self.0.release_all();
    }
}

fn deliver(sink: &mut dyn InputSink, msg: Msg) {
    match msg {
        Msg::Mouse { x, y } => sink.mouse_move(x, y),
        Msg::Button { button, down } => sink.button(button, down),
        Msg::Wheel { dx, dy } => sink.wheel(dx, dy),
        Msg::Key { code, down } => sink.key(code, down),
        Msg::Text { text } => sink.text(&text),
        Msg::ReleaseAll => sink.release_all(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{ClipboardPort, Frame, ScreenSource};
    use std::sync::atomic::AtomicUsize;

    fn eventually(mut condition: impl FnMut() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(5), "space worker did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[derive(Default)]
    struct Probe {
        opened: AtomicUsize,
        closed: AtomicUsize,
        actions: Mutex<Vec<(bool, Msg)>>,
    }

    struct App(bool, Arc<Probe>);
    struct Screen([u8; 4]);
    struct Sink(bool, Arc<Probe>);

    impl Platform for App {
        fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
            Ok(Box::new(Screen([u8::from(self.0), 0, 0, 255])))
        }
        fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
            Ok(Box::new(Sink(self.0, self.1.clone())))
        }
        fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
            panic!("workspaces must never open the desktop clipboard")
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            self.1.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl ScreenSource for Screen {
        fn capture(&mut self, _: Duration) -> io::Result<Option<Frame<'_>>> {
            Ok(Some(Frame { data: &self.0, width: 1, height: 1 }))
        }
    }

    impl Sink {
        fn record(&self, msg: Msg) {
            self.1.actions.lock().unwrap().push((self.0, msg));
        }
    }

    impl InputSink for Sink {
        fn mouse_move(&mut self, x: u16, y: u16) {
            self.record(Msg::Mouse { x, y });
        }
        fn button(&mut self, button: u8, down: bool) {
            self.record(Msg::Button { button, down });
        }
        fn wheel(&mut self, dx: i16, dy: i16) {
            self.record(Msg::Wheel { dx, dy });
        }
        fn key(&mut self, code: u16, down: bool) {
            self.record(Msg::Key { code, down });
        }
        fn text(&mut self, text: &str) {
            self.record(Msg::Text { text: text.to_owned() });
        }
        fn release_all(&mut self) {
            self.record(Msg::ReleaseAll);
        }
    }

    fn setup() -> (Arc<Room>, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let events = probe.clone();
        let room = Room::new(
            " Owner\n",
            Arc::new(move |web| {
                events.opened.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(App(web, events.clone())))
            }),
        );
        (room, probe)
    }

    fn revision(room: &Room, id: u64) -> u64 {
        room.snapshot(id).unwrap().revision
    }

    fn ready(room: &Room, id: u64, web: bool) -> u64 {
        room.command(id, Command::Open(web));
        let rev = revision(room, id);
        eventually(|| room.frame(id, rev).is_some_and(|p| p.data[0] == u8::from(web)));
        rev
    }

    fn cursor(room: &Room, viewer: u64, member: u64) -> Option<(u16, u16)> {
        room.snapshot(viewer).unwrap().people.into_iter().find(|p| p.id == member).unwrap().cursor
    }

    fn window_factory(marker: bool, probe: &Arc<Probe>) -> Factory {
        let events = probe.clone();
        Arc::new(move |web| {
            assert!(!web);
            events.opened.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(App(marker, events.clone())))
        })
    }

    fn assigned(room: &Room, id: u64, marker: bool) -> Snapshot {
        eventually(|| {
            room.snapshot(id).is_some_and(|s| {
                s.native
                    && s.app == Some(false)
                    && !s.loading
                    && !s.error
                    && room.frame(id, s.revision).is_some_and(|p| p.data[0] == u8::from(marker))
            })
        });
        room.snapshot(id).unwrap()
    }

    fn provider(marker: bool, probe: &Arc<Probe>) -> ProgramFactory {
        let probe = probe.clone();
        Arc::new(move || window_factory(marker, &probe))
    }

    #[test]
    fn program_grants_are_private_limited_and_never_reuse_an_id() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let other = room.join("other").unwrap();
        let make = || provider(false, &probe);
        let (synthetic, _) = setup();
        let synthetic_user = synthetic.join("guest").unwrap();
        assert!(synthetic.allow_program(synthetic_user, "test", make()).is_none());
        assert!(room.allow_program(OWNER, "test", make()).is_none());
        assert!(room.allow_program(999, "test", make()).is_none());
        assert!(room.allow_program(guest, "  \n", make()).is_none());
        let first = room.allow_program(guest, "  Private\napp\u{202e} ", make()).unwrap();
        let other_id = room.allow_program(other, "Other", make()).unwrap();
        assert!(other_id > first);
        for n in 1..MAX_PROGRAMS {
            room.allow_program(guest, &format!("Allowed {n}"), make()).unwrap();
        }
        assert!(room.allow_program(guest, "excess", make()).is_none());
        let catalog = room.programs(guest);
        assert_eq!(catalog.len(), MAX_PROGRAMS);
        assert_eq!(catalog[0].name, "Privateapp");
        assert!(catalog.iter().all(|p| !p.active && !p.running));
        let own = room.snapshot(guest).unwrap();
        assert_eq!(own.programs, catalog);
        let mut json = serde_json::to_value(&own).unwrap();
        assert_eq!(serde_json::from_value::<Snapshot>(json.clone()).unwrap(), own);
        json.as_object_mut().unwrap().remove("programs");
        assert!(serde_json::from_value::<Snapshot>(json).unwrap().programs.is_empty());
        for id in [OWNER, other] {
            let s = room.snapshot(id).unwrap();
            assert!(!serde_json::to_string(&s).unwrap().contains("Privateapp"));
            room.command(id, Command::UseProgram(first));
            assert_eq!(room.snapshot(id).unwrap(), s);
        }
        room.command(guest, Command::UseProgram(other_id));
        room.command(guest, Command::Minimize(true));
        // Minimize advances the view revision. An old click must not
        // start a window, nor can a fresh click use another member's grant.
        room.command_at(guest, own.revision, Command::UseProgram(first));
        room.command(guest, Command::UseProgram(other_id));
        assert!(room.snapshot(guest).unwrap().app.is_none());
        room.command(guest, Command::Minimize(false));
        assert!(!room.assign(guest, "manual", window_factory(false, &probe)));
        assert!(!room.assign_automatic(guest, "auto", window_factory(false, &probe)));
        assert_eq!(probe.opened.load(Ordering::SeqCst), 0);
        room.revoke_program(guest, first);
        let replacement = room.allow_program(guest, "replacement", make()).unwrap();
        assert!(replacement > catalog.last().unwrap().id);
        room.command(guest, Command::UseProgram(first));
        assert!(room.snapshot(guest).unwrap().app.is_none());
        room.clear_programs(guest);
        assert!(room.assign(guest, "manual", window_factory(false, &probe)));
        assigned(&room, guest, false);
        assert!(room.allow_program(guest, "blocked", make()).is_none());
        room.unassign(guest);
        assert!(room.assign_automatic(guest, "auto", window_factory(false, &probe)));
        assert!(room.allow_program(guest, "blocked", make()).is_none());
        room.remove(guest);
        let next = room.join("next").unwrap();
        assert!(room.programs(next).is_empty());
        assert!(room.allow_program(next, "next", make()).unwrap() > replacement);
    }

    #[test]
    fn windows_of_the_host_are_let_go_on_a_switch_and_keep_room_for_programs() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let old = room.join("old").unwrap();
        // Version 0.11 says what it can do. Version 0.10 says nothing, and
        // nobody can claim more than this version knows.
        room.command(guest, Command::Hello(u32::MAX));
        room.command(OWNER, Command::Hello(0));
        assert!(room.modern(guest) && !room.modern(old) && room.modern(OWNER));
        // Only a guest that knows of files may send them.
        assert!(room.takes_files(guest) && !room.takes_files(old));
        assert_eq!(room.snapshot(guest).unwrap().caps, CAPS);
        assert!(room.allow_window(OWNER, "own", provider(false, &probe)).is_none());
        // The whole list travels to the guest, so a long title is cut.
        let a = room.allow_window(guest, &"T".repeat(80), provider(false, &probe)).unwrap();
        let b = room.allow_window(guest, "B", provider(true, &probe)).unwrap();
        let app = room.allow_program(guest, "App", provider(false, &probe)).unwrap();
        let list = room.programs(guest);
        assert_eq!(list.iter().map(|p| (p.id, p.window, p.name.chars().count())).collect::<Vec<_>>(), [(a, true, 48), (b, true, 1), (app, false, 3)]);
        // Windows never take the places of the programs, nor the reverse.
        for n in 2..MAX_WINDOWS {
            room.allow_window(guest, &format!("W{n}"), provider(false, &probe)).unwrap();
        }
        assert!(room.allow_window(guest, "excess", provider(false, &probe)).is_none());
        for n in 1..MAX_PROGRAMS {
            room.allow_program(guest, &format!("P{n}"), provider(false, &probe)).unwrap();
        }
        assert!(room.allow_program(guest, "excess", provider(false, &probe)).is_none());
        assert_eq!(room.snapshot(guest).unwrap().programs.len(), MAX_CATALOG);
        // A member of version 0.10 would leave the room over a longer list.
        for n in 0..MAX_PROGRAMS {
            room.allow_window(old, &format!("W{n}"), provider(false, &probe)).unwrap();
        }
        assert!(room.allow_window(old, "excess", provider(false, &probe)).is_none());
        assert!(room.allow_program(old, "excess", provider(false, &probe)).is_none());
        assert_eq!(room.snapshot(old).unwrap().programs.len(), MAX_PROGRAMS);
        let wire = serde_json::to_string(&room.snapshot(old).unwrap()).unwrap();
        assert!(wire.contains("\"window\":true") && !wire.contains("same_programs"));

        room.command(guest, Command::UseProgram(a));
        let first = assigned(&room, guest, false);
        // The guest lets a window of the host go. It never closes it.
        assert!(!first.automatic && first.window.as_deref() == Some("T".repeat(48).as_str()));
        room.rename_program(guest, a, " Another\ntab ");
        room.rename_program(guest, app, "not a window");
        room.rename_program(guest, b, "");
        let renamed = room.snapshot(guest).unwrap();
        assert_eq!(renamed.window.as_deref(), Some("Anothertab"));
        assert_eq!(
            renamed.programs.iter().filter(|p| [a, b, app].contains(&p.id)).map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Anothertab", "B", "App"]
        );
        assert_eq!(probe.opened.load(Ordering::SeqCst), 1);

        // Another window: the host gets the first one back at once.
        room.command(guest, Command::UseProgram(b));
        let second = assigned(&room, guest, true);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert!(second.programs.iter().all(|p| p.running == (p.id == b) && p.active == (p.id == b)));
        // A started program stays open in the background, as before.
        room.command(guest, Command::UseProgram(app));
        let third = assigned(&room, guest, false);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
        assert!(third.automatic);
        room.command(guest, Command::UseProgram(a));
        let back = assigned(&room, guest, false);
        assert!(back.programs.iter().all(|p| p.running == (p.id == a || p.id == app) && p.active == (p.id == a)));
        assert_eq!((probe.opened.load(Ordering::SeqCst), probe.closed.load(Ordering::SeqCst)), (4, 2));
        // "Release" from the guest and a withdrawal by the host both let go.
        room.command(guest, Command::Close);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 3);
        assert!(room.snapshot(guest).unwrap().app.is_none() && room.programs(guest).iter().any(|p| p.id == a));
        room.command(guest, Command::UseProgram(b));
        assigned(&room, guest, true);
        room.revoke_program(guest, b);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 4);
        assert!(room.snapshot(guest).unwrap().app.is_none() && !room.programs(guest).iter().any(|p| p.id == b));
    }

    #[test]
    fn switching_programs_parks_the_old_app_and_revokes_visitors_control_and_overlays() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let visitor = room.join("visitor").unwrap();
        let a = room.allow_program(guest, "A", provider(false, &probe)).unwrap();
        let b = room.allow_program(guest, "B", provider(true, &probe)).unwrap();
        let own = room.allow_program(visitor, "personal", provider(false, &probe)).unwrap();
        assert!(room.assign(OWNER, "host", window_factory(false, &Arc::new(Probe::default()))));
        assigned(&room, OWNER, false);
        room.command(guest, Command::UseProgram(a));
        let before = assigned(&room, guest, false);
        room.command(guest, Command::UseProgram(a));
        assert_eq!(room.snapshot(guest).unwrap(), before);
        room.command(guest, Command::Share(true));
        room.command(OWNER, Command::Ghost(Some(guest)));
        let overlay = revision(&room, OWNER);
        assert!(room.ghost_frame(OWNER, overlay).is_some());
        room.command(visitor, Command::Visit(guest));
        assert_eq!(room.snapshot(visitor).unwrap().programs, room.programs(visitor));
        room.command(visitor, Command::UseProgram(own));
        assert_eq!(room.snapshot(visitor).unwrap().viewing, guest);
        room.command(visitor, Command::RequestControl);
        room.command(guest, Command::AnswerControl(visitor, true));
        let borrowed = room.snapshot(visitor).unwrap();
        assert_eq!(borrowed.controller, Some(visitor));
        // Consent delegates input to the shared app, even though it is not
        // in the visitor's launch list. It never delegates app selection.
        assert_eq!(borrowed.programs.len(), 1);
        assert_eq!(borrowed.programs[0].id, own);
        for command in [Command::UseProgram(b), Command::UseProgram(own), Command::Close] {
            room.command_at(visitor, borrowed.revision, command);
            assert_eq!(room.snapshot(visitor).unwrap(), borrowed);
        }
        room.input(visitor, borrowed.revision, Msg::Key { code: 65, down: true });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(on, msg)| !*on && matches!(msg, Msg::Key { code: 65, down: true })));
        let old_rev = revision(&room, guest);
        room.command_at(guest, old_rev, Command::UseProgram(b));
        let second = assigned(&room, guest, true);
        assert!(second.controller.is_none() && second.request.is_none() && second.automatic);
        assert!(second.people.iter().all(|p| !p.shared));
        assert_eq!(room.snapshot(visitor).unwrap().viewing, visitor);
        assert!(room.frame(visitor, borrowed.revision).is_none());
        assert!(room.ghost_frame(OWNER, overlay).is_none());
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        assert!(second.programs.iter().all(|p| p.running && p.active == (p.id == b)));
        {
            let r = room.roster.lock().unwrap();
            assert!(!r.members[&guest].grants[&a].space.state.lock().unwrap().visible);
        }
        room.command_at(guest, old_rev, Command::UseProgram(a));
        room.command_at(guest, old_rev, Command::Close);
        room.input(guest, old_rev, Msg::Text { text: "stale".into() });
        room.input(visitor, borrowed.revision, Msg::Text { text: "expired".into() });
        room.input(guest, second.revision, Msg::Text { text: "second".into() });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(on, msg)| *on && matches!(msg, Msg::Text{text} if text == "second")));
        room.command(guest, Command::Minimize(true));
        assert!(room.snapshot(guest).unwrap().minimized);
        room.command(guest, Command::UseProgram(a));
        let resumed = assigned(&room, guest, false);
        assert!(!resumed.minimized);
        assert_eq!(resumed.window.as_deref(), Some("A"));
        assert!(resumed.programs.iter().all(|p| p.running && p.active == (p.id == a)));
        assert_eq!(probe.opened.load(Ordering::SeqCst), 2);
        assert_eq!(probe.closed.load(Ordering::SeqCst), 0);
        assert!(!probe.actions.lock().unwrap().iter().any(|(_, msg)| matches!(msg, Msg::Text{text} if text != "second")));
        room.revoke_program(guest, b);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert!(room.frame(guest, resumed.revision).is_some());
        room.revoke_program(guest, a);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
        assert!(room.frame(guest, resumed.revision).is_none() && room.programs(guest).is_empty());
    }

    #[test]
    fn close_keeps_the_grant_and_an_explicit_reopen_makes_a_fresh_factory_after_cooldown() {
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        let probe = Arc::new(Probe::default());
        let starts = Arc::new(Mutex::new(Vec::new()));
        let calls = starts.clone();
        let events = probe.clone();
        let make: ProgramFactory = Arc::new(move || {
            calls.lock().unwrap().push(Instant::now());
            window_factory(true, &events)
        });
        let a = room.allow_program(guest, "A", make).unwrap();
        let b = room.allow_program(guest, "B", provider(false, &probe)).unwrap();
        room.command(guest, Command::UseProgram(b));
        assigned(&room, guest, false);
        room.command(guest, Command::UseProgram(a));
        let active = assigned(&room, guest, true);
        let earliest_reopen = {
            let r = room.roster.lock().unwrap();
            let state = r.members[&guest].space.state.lock().unwrap();
            state.next_launch.unwrap()
        };
        room.command_at(guest, active.revision, Command::Close);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        let closed = room.snapshot(guest).unwrap();
        assert!(closed.window.is_none() && !closed.automatic && !closed.error);
        assert!(closed.programs.iter().all(|p| !p.active && p.running == (p.id == b)));
        room.command_at(guest, active.revision, Command::UseProgram(a));
        assert_eq!(room.snapshot(guest).unwrap(), closed);
        room.command(guest, Command::UseProgram(a));
        assigned(&room, guest, true);
        let times = starts.lock().unwrap();
        assert_eq!(times.len(), 2);
        assert!(times[1] >= earliest_reopen);
        assert_eq!(probe.opened.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn revoking_a_parked_launch_discards_its_late_result_without_interrupting_the_active_app() {
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        let (started, began) = std::sync::mpsc::channel();
        let (resume, waiting) = std::sync::mpsc::channel();
        let waiting = Mutex::new(waiting);
        let probe = Arc::new(Probe::default());
        let events = probe.clone();
        let delayed: Factory = Arc::new(move |_| {
            started.send(()).unwrap();
            waiting.lock().unwrap().recv_timeout(Duration::from_secs(4)).unwrap();
            Ok(Arc::new(App(false, events.clone())))
        });
        let slow = room.allow_program(guest, "Slow", Arc::new(move || delayed.clone())).unwrap();
        let fast = room.allow_program(guest, "Fast", provider(true, &probe)).unwrap();
        room.command(guest, Command::UseProgram(slow));
        began.recv_timeout(Duration::from_secs(2)).unwrap();
        let loading = room.snapshot(guest).unwrap();
        assert!(loading.loading);
        room.command_at(guest, loading.revision, Command::UseProgram(fast));
        let active = assigned(&room, guest, true);
        room.revoke_program(guest, slow);
        resume.send(()).unwrap();
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert!(room.frame(guest, loading.revision).is_none());
        assert_eq!(room.frame(guest, active.revision).unwrap().data[0], 1);
        assert_eq!(room.programs(guest), [Program { id: fast, name: "Fast".into(), running: true, active: true, window: false }]);
    }

    #[test]
    fn failed_program_does_not_poison_other_grants_and_cleanup_stops_every_instance() {
        for cleanup in 0..3 {
            let room = Room::native("host");
            let guest = room.join("guest").unwrap();
            let probe = Arc::new(Probe::default());
            let a = room.allow_program(guest, "A", provider(false, &probe)).unwrap();
            let b = room.allow_program(guest, "B", provider(true, &probe)).unwrap();
            let bad: ProgramFactory = Arc::new(|| Arc::new(|_| Err(io::Error::other("test launch failed"))));
            let broken = room.allow_program(guest, "Broken", bad).unwrap();
            room.command(guest, Command::UseProgram(a));
            assigned(&room, guest, false);
            room.command(guest, Command::UseProgram(broken));
            eventually(|| room.snapshot(guest).unwrap().error);
            let failure = room.snapshot(guest).unwrap();
            assert!(failure.app.is_none() && failure.window.is_none());
            assert!(failure.programs.iter().all(|p| !p.active && p.running == (p.id == a)));
            room.command(guest, Command::UseProgram(b));
            assert!(!assigned(&room, guest, true).error);
            room.command(guest, Command::UseProgram(a));
            assigned(&room, guest, false);
            assert_eq!(probe.opened.load(Ordering::SeqCst), 2);
            match cleanup {
                0 => room.clear_programs(guest),
                1 => room.remove(guest),
                _ => room.stop(),
            }
            eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
            room.command(guest, Command::UseProgram(a));
            assert!(room.programs(guest).is_empty());
            assert!(room.snapshot(guest).is_none_or(|s| s.app.is_none() && s.window.is_none()));
        }
    }

    #[test]
    fn automatic_windows_only_fill_empty_native_guest_spaces() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let (synthetic, _) = setup();
        let other = synthetic.join("guest").unwrap();
        assert!(!synthetic.assign_automatic(other, "wrong mode", window_factory(false, &probe)));
        assert!(!room.assign_automatic(OWNER, "host", window_factory(false, &probe)));
        assert!(room.assign_automatic(guest, "automatic", window_factory(true, &probe)));
        assert!(!room.assign_automatic(guest, "duplicate", window_factory(false, &probe)));
        let auto = assigned(&room, guest, true);
        assert!(auto.automatic);
        assert_eq!(auto.window.as_deref(), Some("automatic"));
        assert!(!room.snapshot(OWNER).unwrap().automatic);
        room.command(guest, Command::Share(true));
        room.command(OWNER, Command::Visit(guest));
        assert!(room.snapshot(OWNER).unwrap().automatic);

        assert!(room.assign(guest, "manual", window_factory(false, &probe)));
        let manual = assigned(&room, guest, false);
        assert!(!manual.automatic);
        assert!(!room.snapshot(OWNER).unwrap().automatic);
        assert!(room.frame(guest, auto.revision).is_none());
        assert!(!room.assign_automatic(guest, "late", window_factory(true, &probe)));
        assert_eq!(room.snapshot(guest).unwrap(), manual);
        assert_eq!(probe.opened.load(Ordering::SeqCst), 2);

        room.unassign(guest);
        assert!(room.assign_automatic(guest, "next", window_factory(true, &probe)));
        assert!(assigned(&room, guest, true).automatic);
        room.command(guest, Command::Close);
        let closed = room.snapshot(guest).unwrap();
        assert!(!closed.automatic && closed.window.is_none());
        room.remove(guest);
        assert!(!room.assign_automatic(guest, "disconnected", window_factory(true, &probe)));
    }

    #[test]
    fn automatic_snapshot_flag_round_trips_and_defaults_to_false_for_older_peers() {
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        let probe = Arc::new(Probe::default());
        assert!(room.assign_automatic(guest, "automatic", window_factory(false, &probe)));
        let mut snapshot = assigned(&room, guest, false);
        let mut json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(serde_json::from_value::<Snapshot>(json.clone()).unwrap(), snapshot);
        assert_eq!(json.as_object_mut().unwrap().remove("automatic"), Some(serde_json::Value::Bool(true)));
        snapshot.automatic = false;
        assert_eq!(serde_json::from_value::<Snapshot>(json).unwrap(), snapshot);
    }

    #[test]
    fn native_windows_require_local_assignment_and_titles_are_view_scoped() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let other = room.join("other").unwrap();
        assert!(!room.assign(999, "missing", window_factory(false, &probe)));
        assert!(!setup().0.assign(OWNER, "wrong mode", window_factory(false, &probe)));
        for kind in [true, false] {
            room.command(guest, Command::Open(kind));
            room.command(guest, Command::Share(true));
        }
        assert_eq!(room.snapshot(guest).unwrap().app, None);
        assert!(room.assign(guest, "  Guest\nwindow\u{202e}  ", window_factory(true, &probe)));
        let own = assigned(&room, guest, true);
        assert_eq!(own.window.as_deref(), Some("Guestwindow"));
        assert!(own.people.iter().any(|p| p.id == guest && p.assigned && !p.shared));
        let private = room.snapshot(other).unwrap();
        assert!(private.window.is_none());
        assert!(!serde_json::to_string(&private).unwrap().contains("Guestwindow"));
        room.command(guest, Command::Open(true));
        room.command(guest, Command::Open(false));
        assert_eq!(revision(&room, guest), own.revision);
        room.command(guest, Command::Share(true));
        room.command(OWNER, Command::Visit(guest));
        assert_eq!(room.snapshot(OWNER).unwrap().window.as_deref(), Some("Guestwindow"));
        room.command(OWNER, Command::Close);
        assert!(room.frame(guest, own.revision).is_some());
        room.command(guest, Command::Close);
        room.command(guest, Command::Open(false));
        assert!(room.snapshot(guest).unwrap().window.is_none());
        assert!(room.snapshot(OWNER).unwrap().window.is_none());
        assert_eq!(room.snapshot(OWNER).unwrap().viewing, OWNER);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert_eq!(probe.opened.load(Ordering::SeqCst), 1);
        room.stop();
        assert!(!room.assign(OWNER, "late", window_factory(false, &probe)));
    }

    #[test]
    fn native_close_ignores_a_borrowed_view_and_revokes_control_when_the_assignee_closes() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let assignee = room.join("assignee").unwrap();
        let visitor = room.join("visitor").unwrap();
        assert!(room.assign(assignee, "shared", window_factory(false, &probe)));
        assert!(room.assign(visitor, "personal", window_factory(true, &probe)));
        assigned(&room, assignee, false);
        assigned(&room, visitor, true);
        room.command(assignee, Command::Share(true));
        room.command(visitor, Command::Visit(assignee));
        room.command(visitor, Command::RequestControl);
        room.command(assignee, Command::AnswerControl(visitor, true));
        let borrowed = room.snapshot(visitor).unwrap();
        assert_eq!(borrowed.controller, Some(visitor));
        assert_eq!(borrowed.viewing, assignee);

        // Even the current controller cannot close either assignment while visiting.
        room.command_at(visitor, borrowed.revision, Command::Close);
        assert_eq!(room.snapshot(visitor).unwrap(), borrowed);
        assert!(room.frame(visitor, borrowed.revision).is_some());
        room.command_at(assignee, revision(&room, assignee), Command::Close);
        let closed = room.snapshot(assignee).unwrap();
        assert!(closed.window.is_none() && closed.controller.is_none() && closed.request.is_none());
        assert!(closed.people.iter().any(|p| p.id == assignee && !p.assigned && !p.shared));
        let home = room.snapshot(visitor).unwrap();
        assert_eq!(home.viewing, visitor);
        assert_eq!(home.window.as_deref(), Some("personal"));
        assert!(home.controller.is_none() && !home.pending);
        assert!(room.frame(visitor, borrowed.revision).is_none());
        room.input(visitor, borrowed.revision, Msg::Text { text: "stale".into() });
        room.input(visitor, home.revision, Msg::Text { text: "home".into() });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(own, m)| *own && matches!(m, Msg::Text { text } if text == "home")));
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert!(!probe.actions.lock().unwrap().iter().any(|(_, m)| matches!(m, Msg::Text { text } if text == "stale")));
    }

    #[test]
    fn native_close_keeps_member_unassigned_until_a_fresh_local_assignment() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        assert!(room.assign(OWNER, "reference", window_factory(false, &probe)));
        assigned(&room, OWNER, false);
        assert!(room.assign(guest, "first", window_factory(true, &probe)));
        let first = assigned(&room, guest, true);
        room.command_at(guest, first.revision, Command::Close);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);

        room.command(OWNER, Command::Share(true));
        room.command(guest, Command::Visit(OWNER));
        assert_eq!(room.snapshot(guest).unwrap().viewing, OWNER);
        room.command(OWNER, Command::Share(false));
        room.remove(room.join("another guest").unwrap());
        for cmd in [Command::Close, Command::Open(false), Command::Open(true), Command::Share(true)] {
            room.command(guest, cmd);
        }
        let empty = room.snapshot(guest).unwrap();
        assert_eq!(empty.viewing, guest);
        assert!(empty.app.is_none() && empty.window.is_none() && empty.ghost.is_none());
        assert!(empty.people.iter().any(|p| p.id == guest && !p.assigned && !p.shared));
        assert!(room.frame(guest, empty.revision).is_none());
        assert_eq!(probe.opened.load(Ordering::SeqCst), 2);

        assert!(room.assign(guest, "second", window_factory(true, &probe)));
        let second = assigned(&room, guest, true);
        room.command_at(guest, first.revision, Command::Close);
        assert_eq!(room.snapshot(guest).unwrap(), second);
        assert_eq!(second.window.as_deref(), Some("second"));
    }

    #[test]
    fn native_close_from_a_disconnected_member_cannot_touch_a_reused_color() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let old = room.join("guest").unwrap();
        assert!(room.assign(old, "first", window_factory(false, &probe)));
        let previous = assigned(&room, old, false);
        room.remove(old);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        let next = room.join("guest").unwrap();
        assert!(room.assign(next, "replacement", window_factory(true, &probe)));
        let replacement = assigned(&room, next, true);
        assert_ne!(old, next);
        assert_eq!(previous.people[1].color, replacement.people[1].color);
        room.command_at(old, previous.revision, Command::Close);
        room.command(old, Command::Close);
        assert!(room.snapshot(old).is_none());
        assert_eq!(room.snapshot(next).unwrap(), replacement);
        assert!(room.frame(next, replacement.revision).is_some());
    }

    #[test]
    fn native_reassignment_revokes_visitors_overlays_and_stale_control() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        let other = room.join("other").unwrap();
        for id in [OWNER, other] {
            assert!(room.assign(id, "same title", window_factory(false, &probe)));
            assigned(&room, id, false);
        }
        visit_shared(&room, guest);
        room.command(other, Command::Ghost(Some(OWNER)));
        let overlay = revision(&room, other);
        assert!(room.ghost_frame(other, overlay).is_some());
        room.command(guest, Command::RequestControl);
        room.command(OWNER, Command::AnswerControl(guest, true));
        let old = room.snapshot(OWNER).unwrap();
        let visiting = revision(&room, guest);
        assert_eq!(old.controller, Some(guest));
        assert!(room.assign(OWNER, "same title", window_factory(true, &probe)));
        let new = assigned(&room, OWNER, true);
        assert_ne!(old.revision, new.revision);
        assert!(new.controller.is_none() && new.request.is_none() && !new.people[0].shared);
        assert_eq!(room.snapshot(guest).unwrap().viewing, guest);
        assert!(room.snapshot(other).unwrap().ghost.is_none());
        assert!(room.ghost_frame(other, overlay).is_none());
        assert!(room.frame(guest, visiting).is_none());
        let text = |s: &str| Msg::Text { text: s.to_owned() };
        room.command_at(OWNER, old.revision, Command::Share(true));
        room.command_at(OWNER, old.revision, Command::Close);
        room.input(guest, visiting, text("guest"));
        room.input(OWNER, old.revision, text("old"));
        room.input(OWNER, new.revision, text("current"));
        eventually(|| probe.actions.lock().unwrap().iter().any(|(new, msg)| *new && matches!(msg, Msg::Text { text } if text == "current")));
        assert!(!probe.actions.lock().unwrap().iter().any(|(_, msg)| matches!(msg, Msg::Text { text } if text != "current")));
        assert!(!room.snapshot(OWNER).unwrap().people[0].shared);
        room.remove(other);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
        room.stop();
        eventually(|| probe.closed.load(Ordering::SeqCst) == 3);
    }

    #[test]
    fn local_withdrawal_works_while_visiting_and_ends_borrowed_control() {
        let room = Room::native("host");
        let probe = Arc::new(Probe::default());
        let guest = room.join("guest").unwrap();
        for id in [OWNER, guest] {
            assert!(room.assign(id, "window", window_factory(false, &probe)));
            assigned(&room, id, false);
        }
        room.command(guest, Command::Share(true));
        room.command(OWNER, Command::Visit(guest));
        room.command(OWNER, Command::RequestControl);
        room.command(guest, Command::AnswerControl(OWNER, true));
        assert_eq!(room.snapshot(guest).unwrap().controller, Some(OWNER));
        room.unassign(OWNER);
        assert_eq!(room.snapshot(OWNER).unwrap().viewing, OWNER);
        assert_eq!(room.snapshot(OWNER).unwrap().app, None);
        assert!(room.snapshot(guest).unwrap().controller.is_none());
        room.command(OWNER, Command::Visit(guest));
        assert_eq!(room.snapshot(OWNER).unwrap().viewing, guest);
        room.unassign(guest);
        assert_eq!(room.snapshot(OWNER).unwrap().viewing, OWNER);
        assert!(room.snapshot(guest).unwrap().people.iter().all(|p| !p.assigned && !p.shared));
        eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
    }

    #[test]
    fn native_capture_failure_removes_access_and_cannot_restart() {
        use std::sync::atomic::AtomicBool;
        struct Window(Arc<AtomicBool>, Arc<Probe>);
        struct Capture(Arc<AtomicBool>);
        impl Platform for Window {
            fn open_screen(&self) -> io::Result<Box<dyn ScreenSource>> {
                Ok(Box::new(Capture(self.0.clone())))
            }
            fn open_input(&self) -> io::Result<Box<dyn InputSink>> {
                Ok(Box::new(Sink(false, self.1.clone())))
            }
            fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
                None
            }
        }
        impl ScreenSource for Capture {
            fn capture(&mut self, _: Duration) -> io::Result<Option<Frame<'_>>> {
                if self.0.load(Ordering::SeqCst) {
                    return Err(io::Error::other("window no longer exists"));
                }
                Ok(Some(Frame { data: &[0, 0, 0, 255], width: 1, height: 1 }))
            }
        }
        let closed = Arc::new(AtomicBool::new(false));
        let gone = closed.clone();
        let probe = Arc::new(Probe::default());
        let events = probe.clone();
        let room = Room::native("host");
        let guest = room.join("guest").unwrap();
        assert!(room.assign(
            OWNER,
            "private",
            Arc::new(move |_| {
                events.opened.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(Window(gone.clone(), events.clone())))
            })
        ));
        assigned(&room, OWNER, false);
        visit_shared(&room, guest);
        let visit = revision(&room, guest);
        closed.store(true, Ordering::SeqCst);
        eventually(|| room.snapshot(OWNER).unwrap().error);
        room.command(OWNER, Command::Open(false));
        room.command(OWNER, Command::Share(true));
        let stale = room.snapshot(OWNER).unwrap();
        assert!(stale.error && stale.window.is_none() && stale.app.is_none());
        assert!(!stale.people[0].shared && !stale.people[0].assigned);
        assert!(room.frame(guest, visit).is_none());
        assert_eq!(room.snapshot(guest).unwrap().viewing, guest);
        assert_eq!(probe.opened.load(Ordering::SeqCst), 1);
        assert!(probe.actions.lock().unwrap().iter().any(|(_, msg)| matches!(msg, Msg::ReleaseAll)));
    }

    #[test]
    fn six_guests_can_join_and_a_reused_color_does_not_reuse_an_id() {
        let (room, _) = setup();
        let joins: Vec<_> = (0..12)
            .map(|_| {
                let r = room.clone();
                std::thread::spawn(move || r.join("Guest\u{202e}"))
            })
            .collect();
        let guests: Vec<_> = joins.into_iter().filter_map(|t| t.join().unwrap()).collect();
        assert_eq!(guests.len(), 6);
        assert!(room.join("seventh").is_none());
        let snapshot = room.snapshot(room.owner()).unwrap();
        assert_eq!(snapshot.people.len(), 7);
        assert_eq!(snapshot.people[0].name, "Owner");
        assert_eq!(snapshot.people[1].name, "Guest");
        let mut colors: Vec<_> = snapshot.people.iter().map(|p| p.color).collect();
        colors.sort_unstable();
        assert_eq!(colors, [0, 1, 2, 3, 4, 5, 6]);
        assert!(snapshot.people.iter().all(|p| !p.shared && p.viewing == p.id));
        room.remove(guests[0]);
        let next = room.join("next").unwrap();
        assert!(guests.iter().all(|&id| next > id));
        assert!(room.snapshot(guests[0]).is_none());
        room.remove(room.owner());
        assert!(room.stopped() && room.join("late").is_none());
    }

    #[test]
    fn removal_interrupts_only_that_connection_and_stop_interrupts_the_rest() {
        let (room, _) = setup();
        let a = room.join("A").unwrap();
        let b = room.join("B").unwrap();
        let closed = Arc::new(Mutex::new(Vec::new()));
        let attach = |id| {
            let r = Arc::downgrade(&room);
            let events = closed.clone();
            room.attach(
                id,
                Closer(Arc::new(move || {
                    let room = r.upgrade().unwrap();
                    let roster = room.roster.try_lock().expect("socket shutdown with roster locked");
                    assert!(!roster.members.contains_key(&id));
                    events.lock().unwrap().push(id);
                })),
            )
        };
        assert!(attach(a) && attach(b));
        assert!(!attach(a) && !attach(OWNER));
        room.remove(a);
        room.remove(a);
        assert!(!attach(a));
        assert_eq!(*closed.lock().unwrap(), [a]);
        assert!(room.snapshot(b).is_some());
        room.stop();
        room.stop();
        assert!(!attach(b));
        assert_eq!(*closed.lock().unwrap(), [a, b]);
    }

    #[test]
    fn a_visitor_can_only_point_and_minimizing_is_local() {
        let (room, probe) = setup();
        let owner = room.owner();
        let visitor = room.join("Visitor").unwrap();
        let other = room.join("Other").unwrap();
        let own = ready(&room, owner, false);
        let home = ready(&room, visitor, true);
        room.command(visitor, Command::Visit(owner));
        assert_eq!(room.snapshot(visitor).unwrap().viewing, visitor);
        room.command(owner, Command::Share(true));
        room.command(visitor, Command::Visit(owner));
        let visit = revision(&room, visitor);
        assert!(room.frame(visitor, home).is_none());
        assert_eq!(room.frame(visitor, visit).unwrap().data[0], 0);
        room.input(visitor, visit, Msg::Mouse { x: 71, y: 92 });
        room.input(owner, own, Msg::Mouse { x: 40, y: 10 });
        assert_eq!(cursor(&room, owner, visitor), Some((71, 92)));
        assert_eq!(cursor(&room, visitor, owner), Some((40, 10)));
        assert!(cursor(&room, other, visitor).is_none());
        room.command(visitor, Command::LeavePointer);
        assert!(cursor(&room, owner, visitor).is_none());
        for event in [
            Msg::Button { button: 0, down: true },
            Msg::Key { code: 65, down: true },
            Msg::Text { text: "guest".to_owned() },
            Msg::Wheel { dx: 0, dy: 120 },
        ] {
            room.input(visitor, visit, event);
        }
        room.command(visitor, Command::Close);
        room.command(visitor, Command::Open(true));
        room.input(owner, own, Msg::Text { text: "owner".to_owned() });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(_, m)| matches!(m, Msg::Text { .. })));
        let actions: Vec<_> = probe.actions.lock().unwrap().iter().filter(|(_, m)| !matches!(m, Msg::ReleaseAll)).cloned().collect();
        assert_eq!(actions, [(false, Msg::Mouse { x: 40, y: 10 }), (false, Msg::Text { text: "owner".to_owned() })]);
        room.command(owner, Command::Minimize(true));
        assert!(room.frame(owner, own).is_none());
        assert!(room.frame(visitor, visit).is_some());
        assert!(!room.snapshot(visitor).unwrap().minimized);
        assert!(cursor(&room, visitor, owner).is_none());
        room.command(owner, Command::Minimize(false));
        room.command(owner, Command::Share(false));
        let back = room.snapshot(visitor).unwrap();
        assert_eq!(back.viewing, visitor);
        assert_eq!(back.app, Some(true));
        assert_eq!(room.frame(visitor, back.revision).unwrap().data[0], 1);
        assert!(room.frame(visitor, visit).is_none());
        room.input(visitor, visit, Msg::Text { text: "stale".to_owned() });
        room.input(visitor, back.revision, Msg::Text { text: "own".to_owned() });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(web, m)| *web && matches!(m, Msg::Text { text } if text == "own")));
        assert!(!probe.actions.lock().unwrap().iter().any(|(_, m)| matches!(m, Msg::Text { text } if text == "stale")));
        room.stop();
        eventually(|| probe.closed.load(Ordering::SeqCst) == 2);
    }

    #[test]
    fn stale_actions_cannot_change_the_returned_home_space_but_can_revoke_access() {
        let (room, _) = setup();
        let guest = room.join("Guest").unwrap();
        let home = ready(&room, OWNER, true);
        ready(&room, guest, false);
        room.command(guest, Command::Share(true));
        room.command_at(OWNER, home, Command::Visit(guest));
        let visit = revision(&room, OWNER);
        room.remove(guest);
        room.command_at(OWNER, visit, Command::Minimize(true));
        room.command_at(OWNER, visit, Command::Close);
        room.command_at(OWNER, visit, Command::Share(true));
        let back = room.snapshot(OWNER).unwrap();
        assert_eq!(back.viewing, OWNER);
        assert_eq!(back.app, Some(true));
        assert!(!back.minimized && !back.people[0].shared);
        room.command_at(OWNER, back.revision, Command::Share(true));
        assert!(room.snapshot(OWNER).unwrap().people[0].shared);
        room.command_at(OWNER, visit, Command::Share(false));
        assert!(!room.snapshot(OWNER).unwrap().people[0].shared);
    }

    #[test]
    fn replacing_apps_closing_and_leaving_automatically_revoke_visits() {
        let (room, probe) = setup();
        let guest = room.join("Guest").unwrap();
        let owner = room.owner();
        ready(&room, guest, false);
        room.command(guest, Command::Share(true));
        room.command(owner, Command::Visit(guest));
        let demo = revision(&room, owner);
        assert_eq!(room.frame(owner, demo).unwrap().data[0], 0);
        room.command(guest, Command::Open(true));
        let rev = revision(&room, guest);
        assert!(room.frame(owner, demo).is_none());
        assert_eq!(room.snapshot(owner).unwrap().viewing, owner);
        room.command(owner, Command::Visit(guest));
        assert_eq!(room.snapshot(owner).unwrap().viewing, owner);
        eventually(|| room.frame(guest, rev).is_some_and(|p| p.data[0] == 1));
        room.command(guest, Command::Share(true));
        room.command(owner, Command::Visit(guest));
        assert_eq!(room.snapshot(owner).unwrap().viewing, guest);
        room.command(guest, Command::Close);
        assert_eq!(room.snapshot(owner).unwrap().viewing, owner);
        assert!(room.frame(guest, rev).is_none());
        assert!(room.snapshot(guest).unwrap().people.iter().all(|p| !p.shared));
        ready(&room, guest, false);
        room.command(guest, Command::Share(true));
        room.command(owner, Command::Visit(guest));
        room.remove(guest);
        assert_eq!(room.snapshot(owner).unwrap().viewing, owner);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 3);
    }

    #[test]
    fn closing_during_startup_discards_the_result_and_never_blocks_other_members() {
        let (started, began) = std::sync::mpsc::channel();
        let (proceed, waiting) = std::sync::mpsc::channel();
        let waiting = Mutex::new(waiting);
        let probe = Arc::new(Probe::default());
        let events = probe.clone();
        let room = Room::new(
            "host",
            Arc::new(move |web| {
                started.send(()).unwrap();
                waiting.lock().unwrap().recv_timeout(Duration::from_secs(4)).unwrap();
                Ok(Arc::new(App(web, events.clone())))
            }),
        );
        room.command(OWNER, Command::Open(true));
        began.recv_timeout(Duration::from_secs(2)).unwrap();
        let rev = revision(&room, OWNER);
        assert!(room.snapshot(OWNER).unwrap().loading);
        assert!(room.join("another guest").is_some());
        room.command(OWNER, Command::Close);
        proceed.send(()).unwrap();
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
        assert_eq!(room.snapshot(OWNER).unwrap().app, None);
        assert!(room.frame(OWNER, rev).is_none());
        assert!(room.frame(OWNER, revision(&room, OWNER)).is_none());
    }

    #[test]
    fn automatic_overlays_are_reciprocal_and_private_apps_never_become_sources() {
        let (room, _) = setup();
        let guest = room.join("guest").unwrap();
        let other = room.join("other").unwrap();
        for id in [OWNER, guest, other] {
            ready(&room, id, false);
        }
        room.command(guest, Command::Share(true));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        assert!(room.snapshot(guest).unwrap().ghost.is_none());
        room.command(OWNER, Command::Share(true));
        room.command(other, Command::Share(true));
        let a = room.snapshot(OWNER).unwrap();
        let b = room.snapshot(guest).unwrap();
        assert_eq!((a.ghost, b.ghost), (Some(guest), Some(OWNER)));
        assert_eq!(a.viewing, OWNER);
        assert!(room.ghost_frame(OWNER, a.revision).is_some());
        room.input(OWNER, a.revision, Msg::Mouse { x: 1, y: 2 });
        room.input(guest, b.revision, Msg::Mouse { x: 7, y: 8 });
        assert_eq!(cursor(&room, guest, OWNER), Some((1, 2)));
        assert_eq!(cursor(&room, OWNER, guest), Some((7, 8)));
        assert_eq!(cursor(&room, other, guest), None);

        room.command(OWNER, Command::Ghost(Some(other)));
        let selected = room.snapshot(OWNER).unwrap();
        assert_eq!(selected.ghost, Some(other));
        assert!(room.ghost_frame(OWNER, a.revision).is_none());
        assert_eq!(cursor(&room, OWNER, guest), None);
        room.command(other, Command::Share(false));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        assert!(room.ghost_frame(OWNER, selected.revision).is_none());
        room.command(OWNER, Command::Ghost(None));
        room.command(other, Command::Share(true));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        room.command(guest, Command::Visit(OWNER));
        assert!(room.snapshot(guest).unwrap().ghost.is_none());
        room.command(guest, Command::Visit(guest));
        assert_eq!(room.snapshot(guest).unwrap().ghost, Some(OWNER));
        room.command(OWNER, Command::Minimize(true));
        assert_eq!(room.snapshot(guest).unwrap().ghost, Some(other));
        room.remove(other);
        assert!(room.snapshot(guest).unwrap().ghost.is_none());
    }

    #[test]
    fn explicit_overlay_never_receives_input_or_follows_a_new_app() {
        let (room, probe) = setup();
        let guest = room.join("guest").unwrap();
        ready(&room, OWNER, false);
        ready(&room, guest, true);
        room.command(OWNER, Command::Ghost(Some(guest)));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        room.command(guest, Command::Share(true));
        room.command(OWNER, Command::Share(true));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        room.command(OWNER, Command::Ghost(Some(guest)));
        let rev = revision(&room, OWNER);
        assert_eq!(room.frame(OWNER, rev).unwrap().data[0], 0);
        assert_eq!(room.ghost_frame(OWNER, rev).unwrap().data[0], 1);
        room.command(OWNER, Command::RequestControl);
        assert!(room.snapshot(guest).unwrap().request.is_none());
        room.input(OWNER, rev, Msg::Text { text: "mine".to_owned() });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(web, msg)| !*web && matches!(msg, Msg::Text { .. })));
        assert!(!probe.actions.lock().unwrap().iter().any(|(web, msg)| *web && matches!(msg, Msg::Text { .. })));
        room.command(guest, Command::Open(false));
        assert!(room.snapshot(OWNER).unwrap().ghost.is_none());
        assert!(room.ghost_frame(OWNER, rev).is_none());
    }

    fn visit_shared(room: &Room, id: u64) {
        room.command(OWNER, Command::Share(true));
        room.command(id, Command::Visit(OWNER));
        assert!(room.snapshot(id).unwrap().can_request);
    }

    #[test]
    fn control_needs_fresh_consent_and_only_one_person_operates_the_app() {
        let (room, probe) = setup();
        let guest = room.join("guest").unwrap();
        let other = room.join("other").unwrap();
        ready(&room, OWNER, false);
        visit_shared(&room, guest);
        visit_shared(&room, other);
        let before = revision(&room, OWNER);
        room.command(guest, Command::RequestControl);
        let pending = room.snapshot(guest).unwrap();
        assert!(pending.pending && !pending.can_request);
        assert_eq!(room.snapshot(OWNER).unwrap().request, Some(guest));
        let text = |value: &str| Msg::Text { text: value.to_owned() };
        room.input(guest, pending.revision, text("unapproved"));
        room.command_at(OWNER, before, Command::AnswerControl(guest, true));
        room.command(OWNER, Command::AnswerControl(other, true));
        room.command(guest, Command::AnswerControl(guest, true));
        room.command(other, Command::RequestControl);
        assert_eq!(room.snapshot(OWNER).unwrap().request, Some(guest));
        assert!(room.snapshot(guest).unwrap().controller.is_none());
        let prompt = revision(&room, OWNER);
        room.command_at(OWNER, prompt, Command::AnswerControl(guest, true));
        room.command(other, Command::ReleaseControl);
        let active = room.snapshot(guest).unwrap();
        assert_eq!(active.controller, Some(guest));
        assert!(!active.pending);
        assert_eq!(room.snapshot(OWNER).unwrap().controller, Some(guest));
        room.input(OWNER, revision(&room, OWNER), text("paused owner"));
        room.input(other, revision(&room, other), text("observer"));
        room.input(guest, pending.revision, text("stale"));
        room.input(guest, active.revision, text("controller"));
        room.input(guest, active.revision, Msg::Key { code: 65, down: true });
        eventually(|| probe.actions.lock().unwrap().iter().any(|(_, m)| matches!(m, Msg::Key { down: true, .. })));
        room.command_at(guest, active.revision, Command::ReleaseControl);
        assert_eq!(room.snapshot(OWNER).unwrap().controller, None);
        room.input(guest, active.revision, text("revoked"));
        room.input(OWNER, revision(&room, OWNER), text("owner"));
        eventually(|| probe.actions.lock().unwrap().iter().any(|(_, m)| matches!(m, Msg::Text { text } if text == "owner")));
        let actions = probe.actions.lock().unwrap();
        let messages: Vec<_> = actions.iter().filter_map(|(_, m)| if let Msg::Text { text } = m { Some(text.as_str()) } else { None }).collect();
        assert_eq!(messages, ["controller", "owner"]);
        let pressed = actions.iter().position(|(_, m)| matches!(m, Msg::Key { .. })).unwrap();
        assert!(actions[pressed + 1..].iter().any(|(_, m)| matches!(m, Msg::ReleaseAll)));
    }

    #[test]
    fn denied_cancelled_and_expired_requests_cannot_silently_gain_control() {
        let (room, _) = setup();
        ready(&room, OWNER, false);
        let guest = room.join("guest").unwrap();
        visit_shared(&room, guest);
        room.command(OWNER, Command::AllowControl(false));
        room.command(guest, Command::RequestControl);
        assert!(!room.snapshot(OWNER).unwrap().allow_control);
        assert!(room.snapshot(OWNER).unwrap().request.is_none());
        room.command(OWNER, Command::AllowControl(true));
        room.command(guest, Command::RequestControl);
        let old = revision(&room, OWNER);
        room.command(OWNER, Command::AnswerControl(guest, false));
        room.command(guest, Command::RequestControl);
        assert!(room.snapshot(OWNER).unwrap().request.is_none());
        assert!(!room.snapshot(guest).unwrap().can_request);
        room.roster.lock().unwrap().members.get_mut(&guest).unwrap().retry_after = None;
        room.command(guest, Command::RequestControl);
        room.command_at(OWNER, old, Command::AnswerControl(guest, true));
        assert_eq!(room.snapshot(OWNER).unwrap().request, Some(guest));
        room.roster.lock().unwrap().members.get_mut(&OWNER).unwrap().control = Some(Control::Pending(guest, Instant::now()));
        room.command(OWNER, Command::AnswerControl(guest, true));
        assert_eq!(room.snapshot(OWNER).unwrap().controller, None);
        assert!(!room.snapshot(guest).unwrap().pending);
        let second = room.join("second").unwrap();
        visit_shared(&room, second);
        room.command(second, Command::RequestControl);
        let ask = revision(&room, OWNER);
        room.remove(second);
        room.command_at(OWNER, ask, Command::AnswerControl(second, true));
        assert!(room.snapshot(OWNER).unwrap().request.is_none());
        assert_eq!(room.snapshot(OWNER).unwrap().controller, None);
    }

    #[test]
    fn control_only_transmits_the_primary_app_and_never_loses_owner_revocation() {
        let (room, _) = setup();
        ready(&room, OWNER, false);
        let guest = room.join("guest").unwrap();
        let reference = room.join("reference").unwrap();
        ready(&room, reference, false);
        visit_shared(&room, guest);
        room.command(reference, Command::Share(true));
        let previous = room.snapshot(OWNER).unwrap();
        assert_eq!(previous.ghost, Some(reference));
        room.command(guest, Command::RequestControl);
        room.command(OWNER, Command::AnswerControl(guest, true));
        for id in [OWNER, guest] {
            let current = room.snapshot(id).unwrap();
            assert_eq!(current.controller, Some(guest));
            assert!(current.ghost.is_none());
            assert!(room.ghost_frame(id, current.revision).is_none());
        }
        assert!(room.ghost_frame(OWNER, previous.revision).is_none());
        room.command_at(OWNER, previous.revision, Command::ReleaseControl);
        let current = room.snapshot(OWNER).unwrap();
        assert!(current.controller.is_none());
        assert_eq!(current.ghost, Some(reference));
    }

    #[test]
    fn control_revokes_on_lifecycle_changes() {
        for event in 0..9 {
            let (room, _) = setup();
            ready(&room, OWNER, false);
            let guest = room.join("guest").unwrap();
            visit_shared(&room, guest);
            room.command(guest, Command::RequestControl);
            room.command(OWNER, Command::AnswerControl(guest, true));
            let old = room.snapshot(OWNER).unwrap();
            assert_eq!(old.controller, Some(guest));
            match event {
                0 => room.command(guest, Command::Minimize(true)),
                1 => room.command(OWNER, Command::Minimize(true)),
                2 => room.command(guest, Command::Visit(guest)),
                3 => room.command(OWNER, Command::Share(false)),
                4 => room.command(OWNER, Command::Close),
                5 => room.command(OWNER, Command::Open(true)),
                6 => room.command_at(OWNER, old.revision - 1, Command::AllowControl(false)),
                7 => room.command(OWNER, Command::ReleaseControl),
                _ => room.remove(guest),
            }
            let now = room.snapshot(OWNER).unwrap();
            assert_ne!(old.revision, now.revision);
            assert!(now.controller.is_none() && now.request.is_none());
            assert!(room.snapshot(guest).is_none_or(|s| s.controller.is_none() && !s.pending));
        }
    }

    #[test]
    fn failed_app_has_no_frame_or_shared_access_and_room_drop_stops_workers() {
        let room = Room::new("host", Arc::new(|_| Err(io::Error::other("no browser"))));
        room.command(OWNER, Command::Open(true));
        eventually(|| room.snapshot(OWNER).unwrap().error);
        room.command(OWNER, Command::Share(true));
        assert!(!room.snapshot(OWNER).unwrap().people[0].shared);
        assert!(room.frame(OWNER, revision(&room, OWNER)).is_none());
        let (room, probe) = setup();
        ready(&room, OWNER, true);
        drop(room);
        eventually(|| probe.closed.load(Ordering::SeqCst) == 1);
    }
}
