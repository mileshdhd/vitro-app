//! The window: its state and everything that happens between two frames.
//! What has to go on without a window lives in `backend`.
use crate::backend::Backend;
use crate::config::{self, Settings, Theme, Weak};
use crate::i18n::{self, Tr};
use crate::journal::{self, Entry, News};
use crate::network_menu::{self, Consent, Method};
use crate::platform;
use crate::recent::Thumbs;
use crate::service::{network_key, Service, Status};
use crate::theme::{self, Look, Pal, Tex};
use crate::view::{End, Session};
use eframe::egui;
use egui::{Context, Id, ViewportCommand};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vitro_core::client::{self, ConnectError, Introduction, ServerSettings};
use vitro_core::code::{self, Target};
use vitro_core::crypto::{DeviceKey, HsError};
use vitro_core::devices::card_code;
use vitro_core::hostsvc::HostEvent;
use vitro_core::internet::Status as InternetStatus;
use vitro_core::msg::{Msg, BYE_ERROR, BYE_HOST_STOPPED};
use vitro_core::reach::Reach;
use vitro_core::session::{Conn, ViewerSession};

type NetKey = (u16, bool, bool, String);

/// A connection that is being opened in the background.
/// The address a sixteen-digit code leads to, when it is one that is seen
/// only inside its own network (192.168.…, 10.…, and the like).
fn home_address(code: &str) -> Option<std::net::Ipv4Addr> {
    match code::parse_target(code) {
        Ok(Target::Direct(addr)) if vitro_core::reach::is_unroutable(*addr.ip()) => Some(*addr.ip()),
        _ => None,
    }
}

fn is_radmin_code(code: &str) -> bool {
    let ip = match code::parse_target(code) {
        Ok(Target::Direct(addr)) => *addr.ip(),
        Ok(Target::Address(name, _)) => match name.parse::<Ipv4Addr>() {
            Ok(ip) => ip,
            Err(_) => return false,
        },
        _ => return false,
    };
    ip.octets()[0] == 26
}

pub struct Attempt {
    cancel: client::Cancel,
    room: bool,
    share: bool,
    rx: Receiver<Result<Conn, ConnectError>>,
    code: String,
    password: String,
    /// The person asked to keep the password for this computer.
    remember: bool,
    /// The password came from the list of recent computers.
    saved: bool,
    /// The person does not want to be asked about the relay for this code again.
    relay: bool,
}

/// What the person said about the relay for a connection.
#[derive(Clone, Copy, PartialEq)]
enum Relay {
    NotAsked,
    Once,
    Always,
}

#[derive(Clone, Copy, PartialEq)]
pub enum NoticeKind {
    Info,
    Warn,
    Bad,
}

pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
}

pub struct App {
    // Only needed alongside an installed Windows service. A standalone
    // window already owns its listeners in Backend.
    direct_window: Option<Service>,
    pub backend: Arc<Backend>,
    pub s: Settings,
    saved: Settings,
    service_key: NetKey,
    pending_key: Option<(NetKey, Instant)>,
    pub my_name: String,
    /// The key by which other computers know this one, and the code they
    /// show for it.
    device_key: Option<DeviceKey>,
    pub own_code: Option<String>,
    pal: Pal,
    pal_at: f32,
    tex: Tex,
    title: String,
    title_theme: Option<Theme>,
    start_minimized: bool,
    asked_attention: bool,

    // The start screen.
    pub code_input: String,
    pub route: Option<Method>,
    pub consent: Option<Consent>,
    pub relay_dismissed: bool,
    // The person pressed the button that ends the Vitro VPN network and
    // has not confirmed it yet.
    #[cfg(windows)]
    pub vpn_confirm: bool,
    pub share_mode: usize,
    pub pass_input: String,
    pub show_pass: bool,
    pub focus_password: bool,
    pub remember_pass: bool,
    pub connect_error: Option<String>,
    pub attempt: Option<Attempt>,
    outgoing_share: Option<client::Cancel>,
    pub notice: Option<Notice>,
    /// The notice is an error that has not been shown yet.
    pub show_error: bool,
    pub perm_input: String,
    pub perm_error: Option<Weak>,
    /// A password the program made up, on show until the person has it written down.
    pub perm_generated: Option<String>,
    /// The request to connect that is on show, and since when.
    pub ask_shown: Option<(u64, Instant)>,
    pub port_text: String,
    pub copied: Option<(u8, Instant)>,
    /// The journal as it was last read from its file, oldest first.
    pub journal: Vec<Entry>,
    journal_version: (bool, u64),
    journal_looked: Instant,
    /// The journal on show is the one the Windows service keeps.
    pub journal_of_service: bool,
    /// What it holds that the person has not looked at yet.
    pub news: News,
    /// Bring the journal into view on the next frame.
    pub show_journal: bool,
    pub show_network: bool,
    pub thumbs: Thumbs,
    pub service_ui: crate::home::ServiceUi,

    pub workspace: Option<crate::spaces::Workspace>,
    pub session: Option<Session>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, backend: Arc<Backend>, start_minimized: bool) -> App {
        let ctx = cc.egui_ctx.clone();
        theme::apply_style(&ctx);
        theme::install_fonts(&ctx);
        // Reuse the ID and owner generated by the server on a first launch.
        let s = backend.settings();
        let pal = Pal::of(s.theme);
        theme::apply_visuals(&ctx, &pal);
        let tex = Tex::new(&ctx);
        backend.attach(Some(ctx));
        // Keep the autostart entry pointing at this exe, wherever it was moved.
        if s.autostart {
            let _ = platform::set_autostart(true);
        }
        crate::log("window opened".into());
        let mut s = s;
        let told = std::mem::take(&mut s.old_password_notice);
        // A key made just now is a change that the first frame saves.
        let saved = s.clone();
        let device_key = s.device_key();

        let mut app = App {
            direct_window: None,
            saved,
            service_key: network_key(&s),
            pending_key: None,
            port_text: s.port.to_string(),
            pal_at: if s.theme == Theme::Dark { 1.0 } else { 0.0 },
            my_name: backend.my_name.clone(),
            own_code: device_key.as_ref().map(|key| card_code(&key.public())),
            device_key,
            s,
            backend,
            pal,
            tex,
            title: "Vitro".into(),
            title_theme: None,
            start_minimized,
            asked_attention: false,
            code_input: String::new(),
            route: None,
            consent: None,
            relay_dismissed: false,
            #[cfg(windows)]
            vpn_confirm: false,
            share_mode: 0,
            pass_input: String::new(),
            show_pass: false,
            focus_password: false,
            remember_pass: false,
            connect_error: None,
            attempt: None,
            outgoing_share: None,
            notice: None,
            show_error: false,
            perm_input: String::new(),
            perm_error: None,
            perm_generated: None,
            ask_shown: None,
            copied: None,
            journal: Vec::new(),
            journal_version: (false, 0),
            journal_looked: Instant::now(),
            journal_of_service: false,
            news: News::default(),
            show_journal: false,
            show_network: false,
            thumbs: Thumbs::default(),
            service_ui: Default::default(),
            workspace: None,
            session: None,
        };
        if told {
            let text = app.tr().n_old_password.to_string();
            app.say(NoticeKind::Warn, text);
        }
        app
    }

    /// True while someone is connected to this computer.
    pub fn incoming(&self) -> bool {
        self.backend.visitor().is_some()
    }

    pub fn tr(&self) -> &'static Tr {
        i18n::tr(self.s.lang)
    }

    pub fn look(&self) -> Look {
        Look { pal: self.pal, tex: self.tex.clone() }
    }

    pub fn say(&mut self, kind: NoticeKind, text: String) {
        self.show_error = kind == NoticeKind::Bad;
        self.notice = Some(Notice { kind, text });
    }

    fn set_title(&mut self, ctx: &Context, title: String) {
        if self.title != title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// True if the typed target is this very computer.
    fn is_self(&self, target: &Target) -> bool {
        let status = self.network_status();
        let port = status.port.unwrap_or(0);
        let mut mine: Vec<Ipv4Addr> = vec![Ipv4Addr::LOCALHOST];
        mine.extend(status.adapters.iter().map(|a| a.ip));
        match &status.reach {
            Some(Reach::Internet { addr, .. }) => mine.push(*addr.ip()),
            Some(Reach::Lan { addr, .. }) => {
                mine.extend(addr.map(|a| *a.ip()));
            }
            None => {}
        }
        mine.extend(vitro_core::reach::lan_ipv4());
        match target {
            Target::Dual(a, b) => self.is_self(&Target::Direct(*a)) || self.is_self(&Target::Direct6(*b)),
            Target::Direct6(a) => status.ipv6.contains(a) || (a.ip().is_loopback() && a.port() == port),
            Target::Internet(code) => self.backend.online_status() == Some(InternetStatus::Ready(code.clone())),
            Target::Id(id) => *id == self.s.id,
            Target::Direct(addr) => {
                matches!(status.reach,Some(Reach::Internet{addr:a,..}) if a==*addr) || (addr.port() == port && mine.contains(addr.ip()))
            }
            Target::Address(host, p) => {
                if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
                    return status.ipv6.iter().any(|a| *a.ip() == ip && a.port() == *p) || (ip.is_loopback() && *p == port);
                }
                *p == port
                    && (host.eq_ignore_ascii_case("localhost")
                        || host.parse::<IpAddr>().is_ok_and(|ip| match ip {
                            IpAddr::V4(v4) => mine.contains(&v4),
                            IpAddr::V6(v6) => v6.is_loopback(),
                        }))
            }
        }
    }

    /// Connects with what is typed into the form.
    pub fn begin_connect(&mut self, ctx: &Context) {
        let password = self.pass_input.clone();
        let remember = self.share_mode == 0 && self.remember_pass && platform::can_protect();
        self.connect(ctx, password, remember, false, Relay::NotAsked);
    }

    /// Connects to a computer from the recent ones. Without a kept password
    /// its code goes into the form and the password is asked for.
    pub fn connect_recent(&mut self, ctx: &Context, code: &str) {
        self.share_mode = 0;
        self.code_input = crate::home::pretty(code);
        self.connect_error = None;
        let kept = self.s.recent.iter().find(|r| r.code == code).map(|r| r.password.clone()).unwrap_or_default();
        match platform::unprotect(&kept).filter(|p| !p.is_empty()) {
            Some(password) => self.connect(ctx, password, false, true, Relay::NotAsked),
            None => {
                if !kept.is_empty() {
                    // Kept by another user account or on another computer: of no use here.
                    self.forget_password(code);
                }
                self.focus_password = true;
            }
        }
    }

    pub fn forget_password(&mut self, code: &str) {
        for r in self.s.recent.iter_mut().filter(|r| r.code == code) {
            r.password.clear();
        }
    }

    pub(crate) fn cancel_attempt(&mut self) {
        if let Some(attempt) = self.attempt.take() {
            attempt.cancel.cancel();
            if attempt.room {
                self.backend.host.visiting_room(false);
            }
        }
    }

    fn connect(&mut self, ctx: &Context, password: String, remember: bool, saved: bool, relay: Relay) {
        if self.attempt.is_some() || self.consent.is_some() {
            return;
        }
        let tr = self.tr();
        self.connect_error = None;
        let target = match code::parse_target(&self.code_input) {
            Ok(t) => t,
            Err(why) => {
                self.connect_error = Some(i18n::parse_error(tr, why).to_string());
                return;
            }
        };
        if password.is_empty() {
            self.connect_error = Some(tr.err_no_password.to_string());
            self.focus_password = true;
            return;
        }
        let online = matches!(target, Target::Internet(_));
        // A code of iroh is the only thing that brings up the question about
        // the relay here: the person typed such a code themselves. A computer
        // they control may have been allowed it once and for all.
        let known = self.share_mode == 0 && matches!(&target, Target::Internet(code) if self.s.recent.iter().any(|r| r.relay && r.code == *code));
        if online && relay == Relay::NotAsked && !known {
            let input = self.code_input.clone();
            self.consent = Some(Consent::Dial { input, mode: self.share_mode, password, remember, saved, always: false });
            return;
        }
        if !online && self.method() == Method::Direct && !crate::direct::literal(&target) {
            self.connect_error = Some(tr.direct_numeric.to_owned());
            return;
        }
        if matches!(target, Target::Id(_)) {
            self.connect_error = Some(tr.err_no_server.to_string());
            return;
        }
        let room = self.share_mode == 2 && !saved;
        let name = self.team_name();
        if room && name.is_empty() {
            self.connect_error = Some(tr.team_name.to_owned());
            return;
        }
        let share = self.share_mode == 1 && !saved;
        if share && (self.incoming() || !self.window_can_share()) {
            self.connect_error = Some(tr.err_busy.to_string());
            return;
        }
        if self.is_self(&target) {
            self.connect_error = Some(tr.err_self.to_string());
            return;
        }
        let code = match &target {
            Target::Dual(a, b) => code::dual_code(*a, *b),
            Target::Direct6(a) => code::ipv6_code(*a),
            Target::Internet(id) | Target::Id(id) => id.clone(),
            Target::Direct(addr) => {
                if self.code_input.chars().filter(|c| c.is_ascii_digit()).count() == 12 {
                    code::internet_code(*addr)
                } else {
                    code::direct_code(*addr)
                }
            }
            Target::Address(..) => self.code_input.trim().to_string(),
        };
        if room && (self.incoming() || self.service_ui.job.is_some() || !self.backend.host.visiting_room(true)) {
            self.connect_error = Some(tr.err_busy.to_string());
            return;
        }
        // A new attempt: what was said about the previous one is history.
        self.notice = None;
        let (tx, rx) = mpsc::channel();
        let server = ServerSettings::default();
        let repaint = ctx.clone();
        let secret = password.clone();
        let cancel = client::Cancel::default();
        let worker = cancel.clone();
        let dialer = if online { self.backend.dialer() } else { None };
        let (key, my_name) = (self.device_key.clone(), self.my_name.clone());
        std::thread::spawn(move || {
            // Resolve once, on the same thread that will open the socket.
            let result = if room {
                client::join_room_cancellable(&target, &secret, &name, dialer, &worker)
            } else if share {
                client::offer_screen_cancellable(&target, &secret, dialer, &worker)
            } else {
                // The other computer can recognize this one the next time.
                let me = key.as_ref().map(|key| Introduction { key, name: &my_name });
                client::connect_cancellable(&target, &secret, &server, dialer, me, &worker)
            };
            if let Err(e) = &result {
                crate::log(format!("connecting failed: {e:?}"));
            }
            let _ = tx.send(result);
            repaint.request_repaint();
        });
        self.attempt = Some(Attempt { cancel, room, rx, code, password, remember, saved, share, relay: relay == Relay::Always });
    }

    /// `relay`: the relay is allowed for this code from now on.
    fn start_session(&mut self, ctx: &Context, conn: Conn, code: String, password: Option<String>, relay: bool) {
        let repaint = ctx.clone();
        let v = ViewerSession::start(conn, self.my_name.clone(), platform::downloads_dir(), Arc::new(move || repaint.request_repaint()));
        v.send(Msg::Settings { quality: self.s.quality, fps: self.s.fps });
        self.share_mode = 0;
        self.code_input = crate::home::pretty(&code);
        let clipboard = if self.s.clipboard { platform::open_clipboard() } else { None };
        let mut session = Session::new(v, code, clipboard, ctx.clone());
        session.keep_password = password;
        session.keep_relay = relay;
        self.session = Some(session);
        self.pass_input.clear();
        self.show_pass = false;
        self.remember_pass = false;
        self.connect_error = None;
        self.notice = None;
        crate::log("connected".into());
    }

    pub(crate) fn method(&self) -> Method {
        if self.s.auto_p2p {
            Method::Relay
        } else if let Some(r) = &self.route {
            r.clone()
        } else if self.s.vitro_direct || self.backend.hosting() {
            Method::Direct
        } else {
            Method::Service
        }
    }

    fn consent_dialog(&mut self, ctx: &Context) {
        let Some(mut intent) = self.consent.take() else {
            return;
        };
        if self.incoming() || self.backend.host.pending_ask().is_some() || self.session.is_some() {
            return;
        }
        let Some(ok) = network_menu::confirm(ctx, &self.look(), self.s.lang, &mut intent) else {
            self.consent = Some(intent);
            return;
        };
        if !ok {
            self.relay_dismissed = true;
            return;
        }
        match intent {
            Consent::Dial { input, mode, password, remember, saved, always }
                if self.workspace.is_none() && self.code_input == input && self.share_mode == mode =>
            {
                self.connect(ctx, password, remember, saved, if always { Relay::Always } else { Relay::Once })
            }
            Consent::Listen { always } if self.workspace.is_none() && self.can_change_reception() && self.service_ui.job.is_none() => {
                self.s.window_p2p = !self.backend.hosting();
                self.s.p2p_always = always;
                // A code that is always there is one that lets people in.
                self.s.accept_incoming |= always;
                self.switch_network(self.s.accept_incoming, true, self.s.vitro_direct);
            }
            Consent::Room => self.enable_room_relay(),
            Consent::CreateRoom if self.workspace.is_none() => self.create_workspace_with(true),
            _ => {}
        }
        ctx.request_repaint();
    }

    // Revoke independently of the UI lock on switches. A late event or
    // service takeover must not leave a listener ready for a second visit,
    // unless its owner wants just that: a code that is always there.
    pub(crate) fn finish_relay(&mut self) {
        self.consent = None;
        if !self.s.auto_p2p || self.s.p2p_always {
            return;
        }
        self.backend.go_offline();
        self.s.auto_p2p = false;
        self.s.window_p2p = false;
        self.saved.auto_p2p = false;
        self.saved.window_p2p = false;
        self.route = None;
        self.backend.apply(&self.s);
        if self.backend.hosting() {
            self.backend.restart_service();
        }
    }

    /// The person chose another way to be reached. That ends the permanent
    /// code, too, and is said in so many words.
    pub(crate) fn leave_relay(&mut self) {
        self.give_up_code();
        self.finish_relay();
    }

    fn give_up_code(&mut self) {
        if std::mem::take(&mut self.s.p2p_always) {
            self.say(NoticeKind::Info, self.tr().n_code_not_kept.to_owned());
        }
    }

    pub(crate) fn network_status(&self) -> Status {
        if self.s.vitro_direct && !self.s.auto_p2p && !self.backend.hosting() {
            if let Some(service) = &self.direct_window {
                return service.status();
            }
            let status = platform::service_status();
            // Never display the Windows service's code beside a window password.
            return Status { private: status.private, silent: status.silent, ..Status::default() };
        }
        self.backend.status()
    }

    pub(crate) fn window_can_share(&self) -> bool {
        self.backend.hosting() || ((self.s.window_p2p || self.s.vitro_direct && self.direct_window.is_some()) && !self.incoming())
    }

    pub(crate) fn can_change_reception(&self) -> bool {
        self.attempt.is_none() && !self.incoming() && self.backend.host.pending_ask().is_none() && self.backend.host.room().is_none()
    }

    /// Apply and persist a switch in the same frame, even if the window
    /// closes to the tray before another tick. The service may outlive it.
    pub(crate) fn change_reception(&mut self, accept_incoming: bool, auto_p2p: bool) {
        self.switch_network(accept_incoming, auto_p2p, self.s.vitro_direct);
    }

    pub(crate) fn switch_network(&mut self, accept_incoming: bool, auto_p2p: bool, direct: bool) {
        if !self.can_change_reception() || self.service_ui.job.is_some() {
            return;
        }
        if self.s.accept_incoming != accept_incoming && !self.backend.hosting() && !self.s.vitro_direct {
            return;
        }
        let restart = self.s.accepts_tcp() != (accept_incoming && !auto_p2p);
        // Reception as a whole can pause: the code comes back with it.
        if !auto_p2p && self.s.auto_p2p && accept_incoming == self.s.accept_incoming {
            self.give_up_code();
        }
        self.saved.p2p_always = self.s.p2p_always;
        self.s.vitro_direct = direct;
        self.saved.vitro_direct = direct;
        self.direct_window = None;
        self.relay_dismissed = false;
        self.s.accept_incoming = accept_incoming;
        self.s.auto_p2p = auto_p2p;
        if !auto_p2p {
            self.s.window_p2p = false;
            self.saved.window_p2p = false;
        }
        self.backend.host.receive_offers(false);
        self.backend.go_offline();
        self.route = None;
        self.copied = None;
        self.connect_error = None;
        self.saved.accept_incoming = accept_incoming;
        self.saved.auto_p2p = auto_p2p;
        self.saved.window_p2p = self.s.window_p2p;
        self.backend.apply(&self.saved);
        if self.backend.hosting() {
            // Reuse live TCP sockets and router leases when only the way
            // addresses are selected changes.
            if restart {
                self.backend.restart_service();
            }
            // Retire credentials from the previous mode and close anything
            // that finished admission while the listeners were stopping.
            self.backend.host.new_one_time();
            if !accept_incoming {
                if let Some((id, _)) = self.backend.host.pending_ask() {
                    self.backend.host.answer_ask(id, false);
                }
                self.backend.host.stop_session();
            }
            self.service_key = network_key(&self.saved);
            self.pending_key = None;
        } else {
            self.backend.host.new_one_time();
            self.backend.host.stop_session();
        }
        self.backend.store.save(&self.saved);
    }

    /// What has to happen whether or not anything is drawn.
    fn tick(&mut self, ctx: &Context) {
        let tr = self.tr();

        // What happened at the door since the last frame.
        for event in self.backend.take_events() {
            match event {
                HostEvent::Ended { .. } => {
                    self.outgoing_share = None;
                    self.finish_relay();
                }
                HostEvent::Rotated => self.say(NoticeKind::Warn, tr.n_rotated.to_string()),
                HostEvent::Locked { secs } => self.say(NoticeKind::Warn, tr.n_locked.replace("{}", &(secs / 60).max(1).to_string())),
                _ => {}
            }
        }
        // The journal is this program's own, or the service's while the
        // service keeps the door; that one is written by another process and
        // has to be looked at now and then.
        let (of_service, shown) = self.backend.shown_journal();
        if of_service && self.journal_looked.elapsed() > Duration::from_secs(2) {
            self.journal_looked = Instant::now();
            shown.watch();
        }
        let version = (of_service, shown.version.load(Ordering::SeqCst));
        if version != self.journal_version {
            self.journal_version = version;
            self.journal_of_service = of_service;
            self.journal = shown.read();
            self.news = journal::news(&self.journal, self.s.journal_seen);
        }

        // Someone asks to be let in: make it noticed. On Windows the sign on
        // the screen carries the question, so the window only blinks; elsewhere
        // the window itself has to come forward.
        let asking = self.backend.host.pending_ask().is_some();
        if asking && !self.asked_attention {
            if !cfg!(windows) {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
        }
        self.asked_attention = asking;

        // Who may come in and what they may do is not for the one who is
        // connected to change: whatever the window let through is undone.
        if self.incoming() {
            let k = self.saved.clone();
            self.s.external_address = k.external_address;
            self.s.auto_p2p = k.auto_p2p;
            self.s.window_p2p = k.window_p2p;
            self.s.p2p_always = k.p2p_always;
            self.s.vitro_direct = k.vitro_direct;
            self.s.accept_incoming = k.accept_incoming;
            self.share_mode = 0;
            self.s.allow_control_requests = k.allow_control_requests;
            self.s.team_full_access = k.team_full_access;
            self.s.ghost_opacity = k.ghost_opacity;
            self.s.member_name = k.member_name;
            let s = &mut self.s;
            (s.permanent, s.ask_before, s.clipboard, s.files, s.sound) = (k.permanent, k.ask_before, k.clipboard, k.files, k.sound);
            (s.server, s.server_key, s.port, s.upnp, s.manual_forward, s.stun) = (k.server, k.server_key, k.port, k.upnp, k.manual_forward, k.stun);
            s.journal_seen = k.journal_seen;
            self.port_text = s.port.to_string();
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        // Only the interactive window receives requests via an Internet code.
        // Never expose the unattended Windows service via this route.
        let standalone = self.backend.hosting();
        let report = (!standalone).then(platform::service_status);
        let service_busy = report.as_ref().is_some_and(|s| s.visitor.is_some());
        // A second listener is only for an explicitly selected Vitro Direct
        // window. Pause it while the independent service has a visitor.
        let companion = self.s.vitro_direct
            && self.s.accepts_tcp()
            && self.service_ui.job.is_none()
            && report.as_ref().is_some_and(|s| !s.private && !s.silent && s.visitor.is_none());
        if companion {
            if self.direct_window.is_none() {
                let settings = crate::direct::companion(&self.s, report.as_ref().and_then(|s| s.port));
                self.direct_window = Some(Service::start(&settings, self.backend.host.clone(), self.backend.native.clone(), self.backend.notify()));
                self.service_key = network_key(&self.s);
                self.pending_key = None;
            }
        } else if self.direct_window.take().is_some() {
            self.backend.host.receive_offers(false);
            if let Some((id, _)) = self.backend.host.pending_ask() {
                self.backend.host.answer_ask(id, false);
            }
            self.backend.host.stop_session();
            self.backend.host.new_one_time();
        }
        if service_busy {
            self.finish_relay();
            if self.workspace.is_some() {
                self.workspace = None;
                self.backend.host.stop_room();
                self.backend.host.visiting_room(false);
                self.say(NoticeKind::Warn, tr.team_ended.to_owned());
            }
            self.backend.give_way();
        }
        if !standalone && (self.s.vitro_direct || self.s.window_p2p || self.workspace.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if self.backend.tend_online(&mut self.s, self.workspace.is_none() && !service_busy) {
            self.route = None;
        }

        // A remote screen offer becomes a viewer session only in an idle
        // interactive window, after approval on this computer.
        if self.workspace.is_none() && !self.attempt.as_ref().is_some_and(|a| a.room) {
            self.backend.host.visiting_room(false);
        }
        let idle = self.workspace.is_none()
            && self.s.accept_incoming
            && self.window_can_share()
            && !self.incoming()
            && self.attempt.is_none()
            && self.session.is_none();
        self.backend.host.receive_offers(idle);
        if idle {
            if let Some(conn) = self.backend.host.take_offer() {
                self.start_session(ctx, conn, String::new(), None, false);
            }
        }

        // Settings: apply and save what changed.
        if self.s != self.saved {
            self.backend.apply(&self.s);
            if self.s.permanent != self.saved.permanent {
                self.backend.host.set_permanent(self.s.permanent_access());
                if !self.backend.native.is_agent() && self.backend.phones.bind(&self.s) {
                    self.backend.host.enable_device_trust(self.backend.phones.clone());
                }
            }
            if self.s.quality != self.saved.quality || self.s.fps != self.saved.fps {
                if let Some(session) = &self.session {
                    session.send(Msg::Settings { quality: self.s.quality, fps: self.s.fps });
                }
            }
            if self.s.journal_seen != self.saved.journal_seen {
                self.news = journal::news(&self.journal, self.s.journal_seen);
            }
            if !self.s.thumbs && self.saved.thumbs {
                // Asked not to keep pictures: the ones already kept go too.
                let _ = std::fs::remove_dir_all(self.backend.store.dir.join("thumbs"));
                self.thumbs.clear();
            }
            self.backend.store.save(&self.s);
            self.saved = self.s.clone();
        }

        // Network settings restart the background service, a moment after the last change.
        let key = network_key(&self.s);
        if !self.s.accepts_tcp() || key == self.service_key {
            self.pending_key = None;
        } else {
            match &self.pending_key {
                Some((k, since)) if *k == key => {
                    if since.elapsed() > Duration::from_millis(900) {
                        if self.direct_window.take().is_none() {
                            self.backend.restart_service();
                        }
                        self.service_key = key;
                        self.pending_key = None;
                    }
                }
                _ => self.pending_key = Some((key, Instant::now())),
            }
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // A connection attempt that finished.
        if let Some(attempt) = &self.attempt {
            match attempt.rx.try_recv() {
                Ok(Ok(conn)) => {
                    let attempt = self.attempt.take().unwrap();
                    if attempt.room {
                        self.enter_workspace(crate::spaces::Workspace::guest(conn, self.backend.notify()));
                    } else if attempt.share {
                        self.share_mode = 0;
                        self.pass_input.clear();
                        self.show_pass = false;
                        self.remember_pass = false;
                        if self.window_can_share() && !self.incoming() && self.session.is_none() {
                            self.outgoing_share = Some(attempt.cancel);
                            let host = self.backend.host.clone();
                            let platform: Arc<dyn vitro_core::hostsvc::Platform> = self.backend.native.clone();
                            std::thread::spawn(move || vitro_core::hostsvc::share_outgoing(conn, attempt.code, &host, &platform));
                        } else {
                            conn.closer.close();
                        }
                    } else {
                        self.start_session(ctx, conn, attempt.code, attempt.remember.then_some(attempt.password), attempt.relay);
                    }
                }
                Ok(Err(e)) => {
                    let attempt = self.attempt.take().unwrap();
                    if attempt.saved && matches!(e, ConnectError::Handshake(HsError::BadPassword)) {
                        // The password was changed over there: the kept one is of no use.
                        self.forget_password(&attempt.code);
                        self.connect_error = Some(tr.err_saved_password.to_string());
                        self.focus_password = true;
                    } else if matches!(e, ConnectError::Unreachable(_)) && matches!(code::parse_target(&attempt.code), Ok(Target::Internet(_))) {
                        self.connect_error = Some(tr.err_p2p.to_string());
                    } else if self.method() == Method::Direct && matches!(e, ConnectError::Unreachable(_)) {
                        // Vitro Direct has no intermediary, so a failed call
                        // is only explained. It never asks for the relay.
                        self.connect_error =
                            Some(if home_address(&attempt.code).is_some() { tr.direct_lan_error } else { tr.direct_error }.to_owned());
                    } else if matches!(e, ConnectError::Unreachable(_)) && is_radmin_code(&attempt.code) {
                        self.connect_error = Some(tr.err_radmin.to_string());
                    } else if let (ConnectError::Unreachable(_), Some(ip)) = (&e, home_address(&attempt.code)) {
                        // The most common surprise: a code made inside one home network,
                        // tried from another one.
                        self.connect_error = Some(tr.err_home_code.replace("{}", &ip.to_string()));
                    } else {
                        self.connect_error = Some(i18n::connect_error(tr, &e).to_string());
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.attempt = None;
                    self.connect_error = Some(tr.err_broken.to_string());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    fn show_session(&mut self, ctx: &Context) {
        let Some(mut session) = self.session.take() else { return };
        let (l, tr) = (self.look(), self.tr());
        let end = session.show(ctx, &l, tr, &mut self.s);
        if !session.remembered && !session.code.is_empty() && !session.host_name.is_empty() {
            session.remembered = true;
            self.s.remember(&session.code, &session.host_name);
            if let Some(kept) = session.keep_password.take().and_then(|p| platform::protect(&p)) {
                self.s.recent[0].password = kept;
            }
            self.s.recent[0].relay |= session.keep_relay;
        }
        let Some(end) = end else {
            let name = if session.host_name.is_empty() { crate::home::pretty(&session.code) } else { session.host_name.clone() };
            self.set_title(ctx, format!("{name} · Vitro"));
            self.session = Some(session);
            return;
        };
        self.finish_relay();
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        ctx.set_cursor_icon(egui::CursorIcon::Default);
        self.set_title(ctx, "Vitro".into());
        match end {
            End::Left => {}
            End::Closed(Some(BYE_HOST_STOPPED)) => self.say(NoticeKind::Info, tr.n_host_ended.to_string()),
            End::Closed(Some(BYE_ERROR)) => self.say(NoticeKind::Bad, tr.n_host_error.to_string()),
            End::Closed(_) => self.say(NoticeKind::Warn, tr.n_lost.to_string()),
            End::TooLarge => self.say(NoticeKind::Bad, tr.n_too_large.to_string()),
        }
        crate::log("session closed".into());
        self.keep_picture(&session);
        session.leave();
        // The next frame shows the start screen.
        ctx.request_repaint();
    }

    /// Keeps a small picture of the screen for the list of recent computers.
    fn keep_picture(&mut self, session: &Session) {
        if !self.s.thumbs || !session.remembered {
            return;
        }
        if let Some(jpeg) = session.thumbnail() {
            let file = self.backend.store.thumb_file(&session.code);
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&file, jpeg).is_ok() {
                self.thumbs.forget(&session.code);
            }
        }
    }

    /// Marks the journal as looked at up to now.
    pub fn journal_seen(&mut self) {
        // Not while someone is connected: "seen" must be the owner's word.
        if self.incoming() {
            return;
        }
        self.s.journal_seen = config::now().max(self.journal.last().map_or(0, |e| e.t));
        self.news = News::default();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.start_minimized) {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        if self.title_theme != Some(self.s.theme) {
            self.title_theme = Some(self.s.theme);
            let theme = if self.s.theme == Theme::Dark { egui::SystemTheme::Dark } else { egui::SystemTheme::Light };
            ctx.send_viewport_cmd(ViewportCommand::SetTheme(theme));
        }
        // The change of theme is a short cross-fade of every colour.
        let at = ctx.animate_bool_with_time(Id::new("theme"), self.s.theme == Theme::Dark, 0.28);
        if at != self.pal_at {
            self.pal_at = at;
            self.pal = Pal::blend(at);
            theme::apply_visuals(ctx, &self.pal);
        }
        self.tick(ctx);
        if self.workspace.is_some() {
            self.show_workspace(ctx);
        } else if self.session.is_some() {
            self.show_session(ctx);
        } else {
            self.show_home(ctx);
        }
        self.consent_dialog(ctx);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let c = self.pal.bg_bottom;
        [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0, 1.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(windows)]
        crate::vpn_window::close_with_window();
        self.cancel_attempt();
        if let Some(share) = self.outgoing_share.take() {
            share.cancel();
        }
        self.workspace = None;
        // A permanent code outlives the window, and so does the session of
        // whoever came in with it.
        let internet = self.backend.online_status().is_some() && !self.s.p2p_always;
        self.finish_relay();
        let direct = self.direct_window.take().is_some();
        self.backend.host.stop_room();
        self.backend.host.visiting_room(false);
        if internet || direct {
            self.backend.host.stop_session();
        }
        self.backend.host.receive_offers(false);
        if let Some(session) = self.session.take() {
            self.keep_picture(&session);
            session.leave();
            std::thread::sleep(Duration::from_millis(120));
        }
        self.backend.attach(None);
        self.backend.apply(&self.s);
        self.backend.store.save(&self.s);
        crate::log("window closed".into());
    }
}
