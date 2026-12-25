//! What keeps running whether or not the window is open: the part that lets
//! others in, its network service and the journal of who came.
use crate::config::{self, Lang, Settings, Store};
use crate::i18n;
use crate::journal::{Entry, Journal};
use crate::platform::{self, Native, Sign, SignAct};
use crate::service::{Service, Status};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use vitro_core::devices::{Book, Known};
use vitro_core::hostsvc::{HostEvent, HostState};
use vitro_core::internet::{self, Dialer, Internet};
use vitro_core::session::Platform;

/// What the window and the background threads pass to each other.
struct Shared {
    /// The window, while there is one: it is asked to draw again when something changes.
    ui: Mutex<Option<egui::Context>>,
    /// What happened at the door and the window has not looked at yet.
    inbox: Mutex<Vec<HostEvent>>,
}

impl Shared {
    fn poke(&self) {
        if let Some(ctx) = self.ui.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }
}

pub struct Backend {
    pub store: Store,
    pub host: Arc<HostState>,
    pub phones: Arc<crate::phones::Phones>,
    /// The computers that connected before. `None` where the list could not
    /// be protected, and in the helper of the Windows service.
    pub computers: Option<Arc<Book>>,
    pub native: Arc<Native>,
    pub journal: Arc<Journal>,
    /// The journal the helper of the Windows service keeps, once looked for.
    service_journal: Mutex<Option<Arc<Journal>>>,
    pub my_name: String,
    /// The language of whatever is shown without the window: the sign on
    /// the screen, the menu beside the clock.
    pub lang: Arc<AtomicU8>,
    shared: Arc<Shared>,
    /// The settings as they are now, for whatever starts the network part again.
    current: Mutex<Settings>,
    /// The network part. `None` while the Windows service lets others in
    /// in place of this program.
    service: Mutex<Option<Arc<Service>>>,
    /// The listener for twelve-digit codes, while Auto-P2P is on. It is not
    /// the window's own: with a permanent code it goes on beside the clock.
    online: Mutex<Option<Internet>>,
    /// The program has been told to end: a window that closes now must not
    /// leave it waiting beside the clock.
    pub exiting: AtomicBool,
}

pub fn lang_of(code: &AtomicU8) -> Lang {
    if code.load(Ordering::Relaxed) == Lang::En as u8 {
        Lang::En
    } else {
        Lang::Ru
    }
}

impl Backend {
    pub fn start(store: Store, s: &Settings, native: Native) -> Arc<Backend> {
        let shared = Arc::new(Shared { ui: Mutex::new(None), inbox: Mutex::new(Vec::new()) });
        let journal = Arc::new(Journal::new(store.journal_file()));
        let lang = Arc::new(AtomicU8::new(s.lang as u8));
        let my_name = platform::computer_name();

        let poke = shared.clone();
        let (events_shared, events_journal, events_lang) = (shared.clone(), journal.clone(), lang.clone());
        let host = HostState::new(
            my_name.clone(),
            Box::new(move || poke.poke()),
            Box::new(crate::log),
            Box::new(move |event| {
                // Written at once, by the thread at the door: the record must
                // not depend on a window being open.
                let entry = Entry::of(&event, config::now());
                events_journal.add(&entry);
                // Sessions also go where this program cannot take them back.
                if matches!(event, HostEvent::Started { .. } | HostEvent::Ended { .. }) {
                    platform::record_event(&crate::home::journal_line(i18n::tr(lang_of(&events_lang)), &entry));
                }
                announce(&event, lang_of(&events_lang));
                let mut inbox = events_shared.inbox.lock().unwrap();
                if inbox.len() < 256 {
                    inbox.push(event);
                }
                drop(inbox);
                events_shared.poke();
            }),
        );
        host.ask_before.store(s.ask_before, Ordering::SeqCst);
        host.set_permanent(s.permanent_access());
        let phones = Arc::new(crate::phones::Phones::new(&store.dir));
        if !native.is_agent() && phones.bind(s) {
            host.enable_device_trust(phones.clone());
        }
        let computers = if native.is_agent() { None } else { crate::computers::open(&store.dir, s) };
        if let Some(book) = &computers {
            host.enable_book(book.clone());
        }
        native.apply(s);
        let native = Arc::new(native);
        // With the Windows service set up, the door is the service's: its
        // helper keeps it, and the window program stands back.
        let here = native.is_agent() || platform::service_state() == platform::ServiceState::Absent;
        let service = here.then(|| Arc::new(Service::start(s, host.clone(), native.clone() as Arc<dyn Platform>, Self::notifier(&shared))));
        platform::tray_enable(s.tray);
        let backend = Arc::new(Backend {
            store,
            host,
            phones,
            computers,
            native,
            journal,
            service_journal: Mutex::new(None),
            my_name,
            lang,
            shared,
            current: Mutex::new(s.clone()),
            service: Mutex::new(service),
            online: Mutex::new(None),
            exiting: AtomicBool::new(false),
        });
        start_sign(&backend);
        vitro_core::room::set_frame_rate(u32::from(backend.current.lock().unwrap().fps));
        backend
    }

    fn notifier(shared: &Arc<Shared>) -> Arc<dyn Fn() + Send + Sync> {
        let shared = shared.clone();
        Arc::new(move || shared.poke())
    }

    /// A function for background threads that asks the window to draw again.
    pub fn notify(&self) -> Arc<dyn Fn() + Send + Sync> {
        Self::notifier(&self.shared)
    }

    /// Tells which window to wake when something changes; `None` when it closes.
    pub fn attach(&self, ctx: Option<egui::Context>) {
        *self.shared.ui.lock().unwrap() = ctx;
    }

    /// The window that is open now, if any.
    pub fn window(&self) -> Option<egui::Context> {
        self.shared.ui.lock().unwrap().clone()
    }

    pub fn take_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut *self.shared.inbox.lock().unwrap())
    }

    /// True while this program itself lets others in.
    pub fn hosting(&self) -> bool {
        self.service.lock().unwrap().is_some()
    }

    /// The journal to show: this program's own, or the one the helper of
    /// the Windows service keeps while the door is the service's (`true`).
    pub fn shown_journal(&self) -> (bool, Arc<Journal>) {
        if self.hosting() {
            return (false, self.journal.clone());
        }
        let mut kept = self.service_journal.lock().unwrap();
        if kept.is_none() {
            *kept = platform::service_journal_file().map(|path| Arc::new(Journal::new(path)));
        }
        match kept.as_ref() {
            Some(journal) => (true, journal.clone()),
            None => (false, self.journal.clone()),
        }
    }

    /// Who is connected to this computer right now, whichever part of the
    /// program let them in: name and address.
    pub fn visitor(&self) -> Option<(String, String)> {
        if let Some(active) = self.host.active() {
            return Some((active.peer, active.from));
        }
        if self.hosting() {
            return None;
        }
        platform::service_status().visitor
    }

    /// Recheck at the click. A Windows service session could have started
    /// since the prompt appeared, or the report may no longer be readable.
    pub(crate) fn can_manage_devices(&self) -> bool {
        if self.native.is_agent() || self.host.active().is_some() {
            return false;
        }
        if self.hosting() {
            return true;
        }
        let status = platform::service_status();
        !status.private && !status.silent && status.visitor.is_none()
    }

    /// The person here says "always" about a computer from the list.
    pub fn trust_computer(&self, computer: &Known) -> bool {
        let done = self.can_manage_devices() && self.host.trust_computer(&computer.key);
        if done {
            let event = HostEvent::Trusted { name: computer.name.clone(), from: computer.from.clone() };
            self.journal.add(&Entry::of(&event, config::now()));
        }
        done
    }

    /// Both the native strip and the main window dispatch through here.
    pub(crate) fn sign_action(&self, action: SignAct) {
        match action {
            SignAct::Allow(id) => self.host.answer_ask(id, true),
            SignAct::Trust(id) if self.can_manage_devices() => self.host.approve_device(id),
            SignAct::Trust(id) | SignAct::Decline(id) => self.host.answer_ask(id, false),
            SignAct::End => self.host.stop_session(),
        }
    }

    /// How this computer can be reached: from this program's own network
    /// part, or from what the Windows service reports.
    pub fn status(&self) -> Status {
        match self.service.lock().unwrap().as_ref() {
            Some(service) => service.status(),
            None => platform::service_status(),
        }
    }

    pub fn settings(&self) -> Settings {
        self.current.lock().unwrap().clone()
    }

    fn new_service(&self) -> Arc<Service> {
        let s = self.settings();
        Arc::new(Service::start(&s, self.host.clone(), self.native.clone() as Arc<dyn Platform>, self.notify()))
    }

    /// Starts the network part again after its settings changed.
    pub fn restart_service(&self) {
        let mut service = self.service.lock().unwrap();
        if let Some(old) = service.take() {
            old.stop(false);
            *service = Some(self.new_service());
        }
    }

    /// Stops letting others in from this program and frees its port.
    pub fn pause_hosting(&self) {
        self.host.stop_session();
        if let Some(old) = self.service.lock().unwrap().take() {
            old.stop(true);
        }
    }

    /// Takes the door back (`true`) or leaves it to the Windows service.
    pub fn set_hosting(&self, here: bool) {
        if !here {
            return self.pause_hosting();
        }
        let mut service = self.service.lock().unwrap();
        if service.is_none() {
            *service = Some(self.new_service());
        }
        drop(service);
        self.shared.poke();
    }

    /// Keeps the listener for twelve-digit codes the way the settings want
    /// it. `free` is false while something else goes first: a room, or a
    /// visitor of the Windows service. What the listener needs to come back
    /// with the same code goes into the settings. True if it was started.
    pub fn tend_online(&self, s: &mut Settings, free: bool) -> bool {
        let wanted = free && s.window_receives_p2p(self.hosting(), false) && self.host.room().is_none();
        let mut online = self.online.lock().unwrap();
        if !wanted {
            *online = None;
            return false;
        }
        let started = online.is_none();
        let listener = online.get_or_insert_with(|| {
            Internet::start_desktop(s.endpoint_identity(), s.internet_region, self.host.clone(), self.native.clone(), self.notify())
        });
        listener.keep_code(s.p2p_always);
        if let Some(region) = listener.connected_region() {
            s.internet_region = Some(region);
        }
        started
    }

    pub fn go_offline(&self) {
        *self.online.lock().unwrap() = None;
    }

    /// How the listener for twelve-digit codes is doing, while there is one.
    pub fn online_status(&self) -> Option<internet::Status> {
        self.online.lock().unwrap().as_ref().map(Internet::status)
    }

    /// The listener can also place a call to another code.
    pub fn dialer(&self) -> Option<Dialer> {
        self.online.lock().unwrap().as_ref().and_then(Internet::dialer)
    }

    /// The Windows service has a visitor: this program lets nobody in now.
    pub fn give_way(&self) {
        if let Some((id, _)) = self.host.pending_ask() {
            self.host.answer_ask(id, false);
        }
        if self.host.active().is_some() {
            self.host.stop_session();
        }
    }

    /// What has to go on while there is no window: called about once a
    /// second from the loop that waits beside the clock.
    pub fn beside_the_clock(&self) {
        let before = self.settings();
        let mut s = before.clone();
        let busy = !self.hosting() && platform::service_status().visitor.is_some();
        if busy {
            self.give_way();
        }
        self.tend_online(&mut s, !busy);
        if s != before {
            self.store.save(&s);
            *self.current.lock().unwrap() = s;
        }
    }

    /// Settings that take effect without a restart of anything.
    pub fn apply(&self, s: &Settings) {
        *self.current.lock().unwrap() = s.clone();
        self.host.ask_before.store(s.ask_before, Ordering::SeqCst);
        // Rooms of this computer follow the same setting.
        vitro_core::room::set_frame_rate(u32::from(s.fps));
        self.native.apply(s);
        self.lang.store(s.lang as u8, Ordering::Relaxed);
        platform::tray_enable(s.tray);
    }

    /// Ends whatever runs and gives the router its port back.
    pub fn shutdown(&self) {
        self.go_offline();
        self.pause_hosting();
    }
}

/// Things worth a notice beside the clock even when the window is closed.
fn announce(event: &HostEvent, lang: Lang) {
    let tr = i18n::tr(lang);
    match event {
        HostEvent::Started { .. } => {
            let who = crate::home::who_text(tr, &Entry::of(event, 0));
            platform::tray_notify(tr.note_connected, &tr.note_connected_from.replace("{}", &who));
        }
        HostEvent::Trusted { name, .. } => platform::tray_notify(tr.note_trusted, &tr.note_trusted_text.replace("{}", name)),
        HostEvent::Locked { secs } => platform::tray_notify(tr.note_locked, &tr.note_locked_for.replace("{}", &(secs / 60).max(1).to_string())),
        _ => {}
    }
}

/// The strip above all windows that tells the person at this computer that
/// someone is connected or asks to be.
fn start_sign(backend: &Arc<Backend>) {
    let (state, lang, answer) = (backend.host.clone(), backend.lang.clone(), Arc::downgrade(backend));
    platform::start_sign(
        Box::new(move || {
            let tr = i18n::tr(lang_of(&lang));
            if let Some(q) = state.question() {
                let buttons = SignAct::answers(tr, &q).into_iter().map(|(label, act)| (label.to_owned(), act)).collect();
                return Some(Sign { text: format!("Vitro  ·  {}", i18n::ask_line(tr, &q)), buttons });
            }
            let active = state.active()?;
            let path = i18n::path_text(tr, active.link.path());
            let text = format!("Vitro  ·  {path}  ·  {}", i18n::active_line(tr, &active.peer, &active.from));
            Some(Sign { text, buttons: vec![(tr.end_session.to_string(), SignAct::End)] })
        }),
        Box::new(move |act| {
            if let Some(backend) = answer.upgrade() {
                backend.sign_action(act);
            }
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::room::Room;

    /// No window is open here at any time: the loop beside the clock alone
    /// keeps the permanent code alive.
    #[test]
    fn a_permanent_code_needs_no_window() {
        let dir = std::env::temp_dir().join(format!("vitro-test-backend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Settings { auto_p2p: true, p2p_always: true, ..Default::default() };
        let backend = Backend::start(Store::new(Some(dir.clone())), &s, Native::new(false));
        assert_eq!(backend.computers.is_some(), platform::can_protect());
        assert!(backend.online_status().is_none());
        backend.beside_the_clock();
        assert!(backend.online_status().is_some());
        // What makes the code is kept for the next start, protected.
        let kept = backend.settings().internet_identity;
        assert_eq!(kept.is_empty(), !platform::can_protect());
        if !kept.is_empty() {
            assert_eq!(backend.store.load().internet_identity, kept);
        }
        backend.beside_the_clock();
        assert_eq!(backend.settings().internet_identity, kept, "once is enough");
        // A room has a code of its own; the permanent one is back after it.
        assert!(backend.host.start_room(Room::native("Owner")).is_some());
        backend.beside_the_clock();
        assert!(backend.online_status().is_none());
        backend.host.stop_room();
        backend.beside_the_clock();
        assert!(backend.online_status().is_some());
        // Without the switch the listener is the window's and ends with it.
        s.p2p_always = false;
        s.auto_p2p = false;
        backend.apply(&s);
        backend.beside_the_clock();
        assert!(backend.online_status().is_none());
        backend.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
