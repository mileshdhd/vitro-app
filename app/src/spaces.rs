//! The host grants a specific top-level window to each participant.
//! A separate, explicit handover is needed for another member to type.
use crate::app::{App, NoticeKind};
use crate::config::Lang;
use crate::network_menu::{self, Consent, Method};
use crate::service::{Network, Service, Shown};
use crate::theme::{self, regular, semibold, Look, UV01};
use crate::widgets::*;
use egui::{pos2, vec2, Align, Align2, Color32, Context, Event, Key, Layout, Pos2, Rect, Sense, Ui, UiBuilder};
use egui_phosphor::regular as icon;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vitro_core::internet::{Internet, Status};
use vitro_core::{
    meeting::Remote,
    msg::Msg,
    room::{Command, Picture, Room, Snapshot},
    session::Conn,
};

enum Mode {
    Host(Arc<Room>, String),
    Guest(Remote),
}

pub struct Workspace {
    #[cfg(windows)]
    windows: crate::native_window::Windows,
    mode: Mode,
    // A separate local listener exists only for an explicitly created room
    // when the desktop port belongs to VitroService.
    local_room: Option<Service>,
    room_net: Option<Internet>,
    method: Method,
    temporary_direct: bool,
    texture: Option<egui::TextureHandle>,
    shown: Option<(u64, u64)>,
    pointer: Option<(u16, u16)>,
    focused: bool,
    edit_target: Option<(u64, bool)>,
    modifiers: [bool; 2],
    pressed: [bool; 3],
    reveal: bool,
    confirm_end: bool,
    confirm_close: bool,
    settings_open: bool,
    request_shown: Option<(u64, u64, Instant)>,
    was_pending: Option<u64>,
    denied: Option<Instant>,
    sync_requests: Option<Instant>,
    ghost_texture: Option<egui::TextureHandle>,
    ghost_shown: Option<(u64, u64)>,
    opacity: u8,
}

fn translated(l: Lang, ru: &'static str, en: &'static str) -> &'static str {
    match l {
        Lang::Ru => ru,
        Lang::En => en,
    }
}

fn color(index: u8) -> Color32 {
    let [r, g, b] =
        [[61, 148, 255], [255, 103, 134], [31, 199, 152], [250, 161, 53], [169, 123, 255], [42, 192, 219], [217, 111, 210]][(index as usize).min(6)];
    Color32::from_rgb(r, g, b)
}

pub(crate) fn team_settings(ui: &mut Ui, l: &Look, cfg: &mut crate::config::Settings) {
    let lang = cfg.lang;
    let t = |ru, en| translated(lang, ru, en);
    let width = (ui.available_width() * 0.48).clamp(122., 268.);
    setting(ui, l, "opacity", t("Непрозрачность фантома", "Ghost opacity"), "", width, |ui| {
        opacity_slider(ui, l, &mut cfg.ghost_opacity, width)
    });
    ui.add_space(6.);
    setting(
        ui,
        l,
        "handovers",
        t("Запросы на управление", "Control requests"),
        t(
            "Кнопка «Вторгнуться» доступна зрителям. Каждую передачу нужно разрешить.",
            "Viewers can request control. Each handover needs your approval.",
        ),
        48.,
        |ui| {
            toggle(ui, l, &mut cfg.allow_control_requests);
        },
    );
}

// Each stream gets its own texture. A ghost is never drawn into the
// application surface sent to peers or used as a source of input.
fn upload(ui: &Ui, frame: &Picture, slot: &mut Option<egui::TextureHandle>) {
    let pixels = frame.data.chunks_exact(4).map(|p| Color32::from_rgb(p[2], p[1], p[0])).collect();
    let image = egui::ColorImage { size: [frame.width, frame.height], pixels };
    let options = egui::TextureOptions::LINEAR;
    if let Some(tx) = slot {
        tx.set(image, options);
    } else {
        *slot = Some(ui.ctx().load_texture("space", image, options));
    }
}

impl Workspace {
    fn consent(&mut self, ui: &mut Ui, l: &Look, s: &Snapshot, cfg: &crate::config::Settings) {
        let tr = crate::i18n::tr(cfg.lang);
        let t = |ru, en| translated(cfg.lang, ru, en);
        if cfg.allow_control_requests != s.allow_control {
            if self.sync_requests.is_none_or(|a| a.elapsed() > Duration::from_millis(500)) {
                self.command(s, Command::AllowControl(cfg.allow_control_requests));
                self.sync_requests = Some(Instant::now());
            }
        } else {
            self.sync_requests = None;
        }
        let name = |id| s.people.iter().find(|p| p.id == id).map_or("?", |p| p.name.as_str());
        if s.pending {
            self.was_pending = Some(s.viewing);
            self.denied = None;
        } else if self.was_pending.take() == Some(s.viewing) && s.controller.is_none() {
            self.denied = Some(Instant::now());
        }
        if s.controller.is_some() || s.viewing == s.me || self.denied.is_some_and(|a| a.elapsed() > Duration::from_secs(4)) {
            self.denied = None;
        }
        if let Some(id) = s.request.filter(|_| cfg.allow_control_requests && s.allow_control && s.me == s.viewing) {
            let since = match self.request_shown {
                Some((n, rev, at)) if n == id && rev == s.revision => at,
                _ => {
                    let now = Instant::now();
                    self.request_shown = Some((id, s.revision, now));
                    now
                }
            };
            let text = t("«{}» хочет управлять вашим окном вместо вас. Разрешить ввод?", "“{}” wants to take over this window. Allow input?")
                .replace("{}", name(id));
            banner(ui, l, "takeover", l.pal.warn, icon::SHIELD_CHECK, &text, |ui| {
                let close = icon_button(ui, l, icon::X, 28., t("Закрыть без передачи", "Dismiss without granting access"), false).clicked();
                let no = glass_button(ui, l, None, tr.decline, Tone::Normal).clicked();
                let guarded = since.elapsed() < Duration::from_millis(650);
                let yes = ui.add_enabled_ui(!guarded, |ui| glass_button(ui, l, None, tr.allow, Tone::Normal).clicked()).inner;
                if close || no || (yes && !guarded) {
                    self.command(s, Command::AnswerControl(id, yes && !close && !no));
                }
            });
            ui.add_space(8.);
        } else {
            self.request_shown = None;
        }
        if let Some(id) = s.controller {
            let mine = s.me == id;
            let owner = s.me == s.viewing;
            let text = if mine {
                t("Вы управляете окном участника «{}».", "You control the window of “{}”.").replace("{}", name(s.viewing))
            } else {
                t("Управляет «{}».", "“{}” has control.").replace("{}", name(id))
            };
            banner(ui, l, "in-control", l.pal.accent, icon::SHIELD_CHECK, &text, |ui| {
                if owner || mine {
                    let back = if owner {
                        t("Вернуть управление", "Take back control")
                    } else {
                        t("Отдать управление", "Give control back")
                    };
                    if glass_button(ui, l, None, back, Tone::Normal).clicked() {
                        self.command(s, Command::ReleaseControl);
                    }
                }
            });
            ui.add_space(8.);
        }
    }

    fn ghost_menu(&self, ui: &mut Ui, l: &Look, s: &Snapshot, lang: Lang) -> bool {
        let t = |ru, en| translated(lang, ru, en);
        if s.me != s.viewing || s.app.is_none() || s.minimized || s.loading || s.error || s.controller.is_some() {
            return false;
        }
        let choices: Vec<_> = s.people.iter().filter(|p| p.id != s.me && p.shared && p.viewing == p.id).collect();
        if choices.is_empty() {
            return false;
        }
        let selected = choices.iter().position(|p| Some(p.id) == s.ghost);
        let off = t("Выключен", "Off");
        let names: Vec<_> = std::iter::once(off).chain(choices.iter().map(|p| p.name.as_str())).collect();
        let index = selected.map_or(0, |i| i + 1);
        ui.horizontal_wrapped(|ui| {
            label(ui, t("Фантом", "Ghost"), regular(13.), l.pal.text2);
            if let Some(next) = glass_select(ui, l, "ghost-source", names[index], &names, Some(index), 168., 32.) {
                if next != index {
                    self.command(s, Command::Ghost(next.checked_sub(1).map(|i| choices[i].id)));
                }
            }
            let selected = selected.map(|i| choices[i]);
            if let Some(p) = selected {
                let center = ui.allocate_space(vec2(10., 16.)).1.center();
                ui.painter().circle_filled(center, 4.0, color(p.color));
                label(ui, &format!("{} %", self.opacity), regular(13.), l.pal.text2);
                label(ui, t("Ввод остаётся у вас", "You type in your own window"), regular(12.5), l.pal.text2);
            }
        });
        ui.add_space(6.);
        true
    }
    fn ghost(&mut self, ui: &Ui, s: &Snapshot, rect: Rect) -> Option<Rect> {
        let Some(id) = s.ghost.filter(|_| self.opacity > 0 && s.me == s.viewing && s.controller.is_none()) else {
            self.ghost_texture = None;
            self.ghost_shown = None;
            return None;
        };
        let frame = match &self.mode {
            Mode::Host(r, _) => r.ghost_frame(r.owner(), s.revision),
            Mode::Guest(r) => r.ghost_frame(s.revision),
        };
        let frame = frame?;
        let key = (s.revision, frame.seq);
        if self.ghost_shown != Some(key) {
            upload(ui, &frame, &mut self.ghost_texture);
            self.ghost_shown = Some(key);
        }
        if let Some(tx) = &self.ghost_texture {
            let size = tx.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            let rect = Rect::from_center_size(rect.center(), size * scale);
            let opacity = ((self.opacity as u16 * 255 + 50) / 100) as u8;
            ui.painter().image(tx.id(), rect, UV01, Color32::from_white_alpha(opacity));
            if let Some(p) = s.people.iter().find(|p| p.id == id) {
                ui.painter().rect_stroke(rect, 0., egui::Stroke::new(1.5_f32, color(p.color)), egui::StrokeKind::Inside);
            }
            return Some(rect);
        }
        None
    }
}

impl App {
    pub(crate) fn team_name(&self) -> String {
        vitro_core::msg::clean_name(&self.s.member_name, 22).trim().to_owned()
    }
    pub(crate) fn create_workspace(&mut self) {
        if self.s.auto_p2p {
            self.consent = Some(Consent::CreateRoom);
        } else {
            self.create_workspace_with(false);
        }
    }
    pub(crate) fn enable_room_relay(&mut self) {
        let Some(space) = self.workspace.as_mut() else {
            return;
        };
        if !matches!(space.mode, Mode::Host(..)) || self.backend.host.room().is_none() {
            return;
        }
        if space.room_net.is_none() {
            space.room_net =
                Some(Internet::start_room(self.s.internet_region, self.backend.host.clone(), self.backend.native.clone(), self.backend.notify()));
        }
        space.method = Method::Relay;
    }
    fn room_listener(&self, direct: bool) -> Service {
        if direct {
            let mut settings = self.s.clone();
            settings.vitro_direct = true;
            settings.accept_incoming = true;
            settings.auto_p2p = false;
            if !self.backend.hosting() {
                settings = crate::direct::companion(&settings, crate::platform::service_status().port);
            }
            Service::start_room_bound(&settings, self.backend.host.clone(), self.backend.native.clone(), self.backend.notify())
        } else {
            Service::start_local_room(self.backend.host.clone(), self.backend.native.clone(), self.backend.notify())
        }
    }

    pub(crate) fn create_workspace_with(&mut self, online: bool) {
        let standalone = self.backend.hosting();
        if !online && self.s.vitro_direct && (!self.s.accept_incoming || self.network_status().port.is_none()) {
            self.connect_error = Some(self.tr().direct_unavailable.to_owned());
            return;
        }
        if (standalone && !self.s.accept_incoming) || self.service_ui.job.is_some() || !self.can_change_reception() {
            return;
        }
        let name = self.team_name();
        if name.is_empty() {
            self.connect_error = Some(self.tr().team_name.to_owned());
            return;
        }
        let room = Room::native(&name);
        if let Some(secret) = self.backend.host.start_room(room.clone()) {
            let mut space = Workspace::new(Mode::Host(room, secret));
            self.internet = None;
            space.method = match self.method() {
                Method::Service | Method::Relay => Method::Lan,
                m => m,
            };
            if !online && !standalone && !self.s.vitro_direct {
                let direct = matches!(space.method, Method::Direct | Method::V4 | Method::V6);
                space.local_room = Some(self.room_listener(direct));
                space.temporary_direct = direct;
            }
            self.enter_workspace(space);
            if online {
                self.enable_room_relay();
            }
        } else {
            self.connect_error = Some(self.tr().err_busy.to_owned());
        }
    }
    pub(crate) fn enter_workspace(&mut self, w: Workspace) {
        self.next_relay = None;
        self.consent = None;
        self.relay_dismissed = false;
        self.workspace = Some(w);
        self.pass_input.clear();
        self.show_pass = false;
        self.remember_pass = false;
        self.connect_error = None;
        self.notice = None;
        self.share_mode = 0;
    }
    pub(crate) fn show_workspace(&mut self, ctx: &Context) {
        let Some(mut space) = self.workspace.take() else { return };
        let l = self.look();
        let tr = self.tr();
        let lang = self.s.lang;
        let t = |ru, en| translated(lang, ru, en);
        let closed = match &space.mode {
            Mode::Guest(r) => r.closed(),
            Mode::Host(r, _) => r.stopped(),
        };
        let mut leave = closed;
        theme::paint_background(ctx, &l);
        egui::CentralPanel::default().frame(egui::Frame::NONE.inner_margin(16)).show(ctx, |ui| {
            if self.backend.host.pending_ask().is_some() {
                #[cfg(windows)]
                if let Some(program) = space.windows.program() {
                    let notice = if lang == Lang::Ru {
                        format!("При входе гость получит своё окно {program} с правами вашей учётной записи Windows.")
                    } else {
                        format!("If admitted, this guest gets a separate {program} window under your Windows account.")
                    };
                    label(ui, &notice, regular(13.), l.pal.warn);
                    ui.add_space(5.);
                }
                self.banners(ui, &l);
            } else {
                self.ask_shown = None;
            }
            let snapshot = space.snapshot();
            let count = snapshot.as_ref().map_or(0, |s| s.people.len());
            let host = matches!(space.mode, Mode::Host(..));
            ui.horizontal(|ui| {
                let (logo, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
                ui.painter().image(l.tex.logo.id(), logo, UV01, Color32::WHITE);
                label(ui, tr.team_mode, semibold(19.), l.pal.text);
                label(ui, &format!("{count} / 7"), regular(14.), l.pal.text2);
                if let Mode::Guest(r) = &space.mode {
                    let (path, c) = crate::home::path_label(tr, &l, &r.link);
                    label(ui, path, regular(12.), c);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let text = if space.confirm_end {
                        t("Да, завершить", "Confirm exit")
                    } else if host {
                        t("Закрыть комнату", "End room")
                    } else {
                        t("Выйти", "Leave")
                    };
                    if glass_button(ui, &l, None, text, Tone::Danger).clicked() {
                        if space.confirm_end {
                            leave = true;
                        } else {
                            space.confirm_end = true;
                        }
                    }
                    if !space.confirm_end
                        && glass_button(ui, &l, Some(icon::GEAR_SIX), t("Настройки сессии", "Session settings"), Tone::Normal).clicked()
                    {
                        space.settings_open = !space.settings_open;
                    }
                    if space.confirm_end && small_button(ui, &l, None, tr.cancel).clicked() {
                        space.confirm_end = false;
                    }
                });
            });
            if let Mode::Host(_, password) = &space.mode {
                ui.add_space(6.);
                ui.horizontal_wrapped(|ui| {
                    #[cfg(windows)]
                    {
                        let button = if space.windows.automatic() {
                            t("Окна гостей", "Guest windows")
                        } else {
                            t("Окна Windows", "Windows apps")
                        };
                        if glass_button(ui, &l, Some(icon::BROWSERS), button, Tone::Normal).clicked() {
                            if let Some(s) = &snapshot {
                                space.windows.show(s.me);
                            }
                        }
                    }
                    let status = space.local_room.as_ref().map_or_else(|| self.network_status(), |service| service.status());
                    let selected = network_menu::select(ui, &l, lang, &space.method, &status, false, 242.);
                    if let Some(next) = selected {
                        if next == Method::Relay {
                            self.consent = Some(Consent::Room);
                        } else {
                            space.room_net = None;
                            let direct = matches!(next, Method::Direct | Method::V4 | Method::V6);
                            if (self.s.auto_p2p || (!self.backend.hosting() && !self.s.vitro_direct))
                                && (space.local_room.is_none() || direct != space.temporary_direct)
                            {
                                drop(space.local_room.take());
                                space.local_room = Some(self.room_listener(direct));
                                space.temporary_direct = direct;
                            }
                            space.method = next;
                            self.relay_dismissed = false;
                            ui.ctx().request_repaint();
                            return;
                        }
                    }
                    let route = space.method.resolve(&status, space.room_net.as_ref().map(Internet::status));
                    let code = route.as_ref().and_then(crate::direct::code_for);
                    if let Some(id) = code {
                        let id = crate::home::pretty(&id);
                        if small_button(ui, &l, Some(icon::COPY), &id).clicked() {
                            ui.ctx().copy_text(id);
                        }
                    } else {
                        let message = match route {
                            Some(Shown::Auto(Status::Waiting) | Shown::Checking) => tr.checking,
                            Some(Shown::Auto(Status::Offline)) => tr.p2p_retry,
                            _ => space.method.unavailable(lang == Lang::Ru),
                        };
                        label(ui, message, regular(13.), l.pal.warn);
                    }
                    ui.add_space(10.);
                    label(ui, tr.team_pass, regular(12.), l.pal.text2);
                    let text = if space.reveal { password.as_str() } else { "••••••••••••" };
                    if small_button(ui, &l, Some(icon::COPY), text).clicked() {
                        ui.ctx().copy_text(password.clone());
                    }
                    if icon_button(
                        ui,
                        &l,
                        if space.reveal { icon::EYE_SLASH } else { icon::EYE },
                        28.,
                        if space.reveal { tr.hide_pass } else { tr.show_pass },
                        false,
                    )
                    .clicked()
                    {
                        space.reveal = !space.reveal;
                    }
                });
                let status = space.local_room.as_ref().map_or_else(|| self.network_status(), Service::status);
                let route = space.method.resolve(&status, None);
                if !self.relay_dismissed
                    && matches!(route, Some(Shown::Adapter(Network::Physical, _) | Shown::Unavailable(_) | Shown::Nothing) | None)
                {
                    ui.add_space(5.);
                    ui.horizontal_wrapped(|ui| {
                        let reason = if matches!(route, Some(Shown::Adapter(Network::Physical, _))) {
                            t(
                                "Этот код действует только в общей сети. Друг в другой сети?",
                                "This code only works on the same network. Friend elsewhere?",
                            )
                        } else {
                            t("У комнаты пока нет доступного кода.", "This room has no usable code yet.")
                        };
                        label(ui, reason, regular(13.), l.pal.warn);
                        if small_button(ui, &l, Some(icon::PLUGS_CONNECTED), t("Включить ретранслятор", "Enable relay")).clicked()
                        {
                            self.consent = Some(Consent::Room);
                        }
                        if link(ui, &l, t("Не сейчас", "Not now"), None, l.pal.text2).clicked() {
                            self.relay_dismissed = true;
                        }
                    });
                }
                #[cfg(windows)]
                if space.method == Method::Vpn && route.is_none() {
                    self.vpn_button(ui, &l);
                }
            }
            ui.add_space(9.);
            divider(ui, &l);
            ui.add_space(10.);
            let Some(s) = snapshot else {
                ui.centered_and_justified(|ui| {
                    let (slot, _) = ui.allocate_exact_size(vec2(30., 30.), Sense::hover());
                    spinner(ui, slot.center(), 10., l.pal.accent);
                });
                return;
            };
            if space.settings_open {
                team_settings(ui, &l, &mut self.s);
                ui.add_space(8.);
                divider(ui, &l);
                ui.add_space(8.);
            }
            #[cfg(windows)]
            if let Mode::Host(r, _) = &space.mode {
                space.windows.sync(r, &s, lang);
                if !space.windows.active() {
                    space.windows.notice(ui, &l);
                }
            }
            space.opacity = self.s.ghost_opacity;
            space.consent(ui, &l, &s, &self.s);
            let area = ui.available_rect_before_wrap();
            let split = area.left() + if area.width() > 820. { 216. } else { 182. };
            let panel = Rect::from_min_max(area.min, pos2(split - 12., area.bottom()));
            if panel.height() < 40. {
                return;
            }
            theme::paint_glass(ui.painter(), &l, panel, CARD_RADIUS, theme::Depth::Card, l.pal.glass);
            let mut side = ui.new_child(UiBuilder::new().id_salt("roster").max_rect(panel.shrink2(vec2(12., 16.))));
            egui::ScrollArea::vertical().show(&mut side, |ui| space.roster(ui, &l, &s, lang));
            let mut screen = ui.new_child(UiBuilder::new().id_salt("screen").max_rect(Rect::from_min_max(pos2(split, area.top()), area.max)));
            space.stage(&mut screen, &l, &s, lang);
            #[cfg(windows)]
            if let Mode::Host(r, _) = &space.mode {
                space.windows.draw(ctx, &l, r, &s, lang);
            }
        });
        if leave {
            // Stop accepting new connections before the room password is retired.
            space.local_room = None;
            space.room_net = None;
            self.internet = None;
            self.backend.host.stop_room();
            self.finish_relay();
            self.relay_dismissed = false;
            self.backend.host.visiting_room(false);
            self.code_input.clear();
            if closed {
                self.say(NoticeKind::Warn, tr.team_ended.to_owned());
            }
        } else {
            self.workspace = Some(space);
        }
        ctx.request_repaint_after(Duration::from_millis(28));
    }
}

impl Workspace {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            local_room: None,
            room_net: None,
            method: Method::Lan,
            temporary_direct: false,
            texture: None,
            shown: None,
            pointer: None,
            focused: false,
            edit_target: None,
            modifiers: [false; 2],
            pressed: [false; 3],
            reveal: false,
            confirm_end: false,
            confirm_close: false,
            settings_open: false,
            request_shown: None,
            was_pending: None,
            denied: None,
            sync_requests: None,
            ghost_texture: None,
            ghost_shown: None,
            opacity: 35,
            #[cfg(windows)]
            windows: Default::default(),
        }
    }
    pub(crate) fn guest(conn: Conn) -> Self {
        Self::new(Mode::Guest(Remote::start(conn)))
    }
    fn snapshot(&self) -> Option<Snapshot> {
        match &self.mode {
            Mode::Host(r, _) => r.snapshot(r.owner()),
            Mode::Guest(r) => r.snapshot(),
        }
    }
    fn command(&self, s: &Snapshot, cmd: Command) {
        match &self.mode {
            Mode::Host(r, _) => r.command_at(r.owner(), s.revision, cmd),
            Mode::Guest(r) => r.command_at(s.revision, cmd),
        }
    }
    fn input(&self, s: &Snapshot, msg: Msg) {
        match &self.mode {
            Mode::Host(r, _) => r.input(r.owner(), s.revision, msg),
            Mode::Guest(r) => r.input(s.revision, msg),
        }
    }
    fn frame(&self, s: &Snapshot) -> Option<Arc<Picture>> {
        match &self.mode {
            Mode::Host(r, _) => r.frame(r.owner(), s.revision),
            Mode::Guest(r) => r.frame(s.revision),
        }
    }

    fn roster(&self, ui: &mut Ui, l: &Look, s: &Snapshot, lang: Lang) {
        let t = |ru, en| translated(lang, ru, en);
        if !s.programs.is_empty() && s.viewing == s.me {
            caption(ui, l, t("Мои программы", "My apps"));
            ui.add_space(8.);
            for app in &s.programs {
                let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.), Sense::click());
                let active = app.active && !s.minimized;
                let bg = if active {
                    theme::fade(l.pal.accent, 0.16)
                } else if response.hovered() {
                    l.pal.glass_hover
                } else {
                    l.pal.field
                };
                theme::paint_glass(ui.painter(), l, row, 11., theme::Depth::Control, bg);
                let ink = if active { l.pal.accent } else { l.pal.text };
                ui.painter().text(row.left_center() + vec2(18., 0.), Align2::CENTER_CENTER, icon::APP_WINDOW, theme::icons(17.), ink);
                let area = Rect::from_min_max(row.min + vec2(34., 0.), row.max - vec2(20., 0.));
                let mut job = egui::text::LayoutJob::simple_singleline(app.name.clone(), semibold(13.5), ink);
                job.wrap = egui::text::TextWrapping::truncate_at_width(area.width());
                let text = ui.painter().layout_job(job);
                ui.painter().galley(area.left_center() - vec2(0., text.size().y * 0.5), text, ink);
                if app.running {
                    dot(ui.painter(), row.right_center() - vec2(12., 0.), l.pal.ok);
                }
                if response.on_hover_text(&app.name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    if app.active && s.minimized {
                        self.command(s, Command::Minimize(false));
                    } else if !app.active {
                        self.command(s, Command::UseProgram(app.id));
                    }
                }
                ui.add_space(4.);
            }
            ui.add_space(6.);
            divider(ui, l);
            ui.add_space(10.);
        }
        caption(ui, l, t("Пространства", "Spaces"));
        ui.add_space(10.);
        for person in &s.people {
            let me = person.id == s.me;
            let active = person.id == s.viewing;
            let accessible = me || person.shared;
            let kick = matches!(self.mode, Mode::Host(..)) && !me;
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 51.), Sense::hover());
            let mut hit = row;
            if kick {
                hit.max.x -= 28.;
            }
            let resp = ui.interact(hit, ui.make_persistent_id(("visit", person.id)), if accessible { Sense::click() } else { Sense::hover() });
            let p = ui.painter();
            let c = color(person.color);
            if active || (accessible && resp.hovered()) {
                let body = if active { theme::fade(c, 0.15) } else { l.pal.glass_hover };
                theme::paint_glass(p, l, row, 12., theme::Depth::Control, body);
            }
            dot(p, row.min + vec2(13., 16.), c);
            let name = p.with_clip_rect(ui.clip_rect().intersect(hit.shrink(2.)));
            name.text(row.min + vec2(24., 6.), Align2::LEFT_TOP, &person.name, semibold(14.), l.pal.text);
            name.text(
                row.min + vec2(24., 27.),
                Align2::LEFT_TOP,
                match (me, person.shared) {
                    _ if s.native && !person.assigned => t("Без окна", "No window"),
                    (true, true) => t("Вы · показ", "You · sharing"),
                    (true, false) => t("Вы · приватно", "You · private"),
                    (false, true) if s.ghost == Some(person.id) => t("Фантом", "Ghost"),
                    (false, true) => t("Открыт показ", "Sharing"),
                    (false, false) => t("Приватно", "Private"),
                },
                regular(12.),
                l.pal.text2,
            );
            if resp.on_hover_text(&person.name).clicked() && accessible && !active {
                self.command(s, Command::Visit(person.id));
            }
            if let Mode::Host(room, _) = &self.mode {
                let remove = Rect::from_center_size(row.right_center() - vec2(14., 0.), vec2(26., 26.));
                if kick
                    && icon_button_at(ui, l, remove, egui::Id::new(("remove", person.id)), icon::X, t("Отключить гостя", "Disconnect guest"), false)
                        .clicked()
                {
                    room.remove(person.id);
                }
            }
            ui.add_space(4.);
        }
        ui.add_space(10.);
        divider(ui, l);
        ui.add_space(8.);
        label(
            ui,
            t(
                "Для взаимного фантома оба включите показ своих окон. Чтобы запросить управление, выберите имя участника.",
                "For mutual overlays, both share your windows. Select a name to request control.",
            ),
            regular(12.5),
            l.pal.text2,
        );
    }

    fn stage(&mut self, ui: &mut Ui, l: &Look, s: &Snapshot, lang: Lang) {
        let t = |ru, en| translated(lang, ru, en);
        // An incoming prompt or a colleague switching their overlay must not
        // steal keyboard focus from the app. A handover or a visit must.
        let editable = !s.minimized && !s.error && !s.loading && s.controller.unwrap_or(s.viewing) == s.me;
        let target = s.app.filter(|_| editable).map(|app| (s.viewing, app));
        if self.edit_target != target {
            self.focused = false;
            self.pressed = [false; 3];
            self.edit_target = target;
        }
        if self.shown.is_some_and(|(rev, _)| rev != s.revision) || s.error || s.app.is_none() || s.minimized {
            self.shown = None;
            self.texture = None;
            self.ghost_shown = None;
            self.ghost_texture = None;
            self.pointer = None;
            self.modifiers = [false; 2];
            self.pressed = [false; 3];
            if !s.error || s.app.is_none() {
                self.confirm_close = false;
            }
        }
        let own = s.viewing == s.me;
        let shared = s.people.iter().any(|p| p.id == s.me && p.shared);
        ui.horizontal_wrapped(|ui| {
            let name = s.window.as_deref().unwrap_or(t("Моё пространство", "My space"));
            let short: String = if name.chars().count() > 23 { name.chars().take(21).chain(['…']).collect() } else { name.to_string() };
            label(ui, &short, semibold(15.), l.pal.text).on_hover_text(name);
            if !own {
                if s.pending {
                    label(ui, t("Ждём ответа…", "Awaiting approval…"), regular(13.), l.pal.text2);
                } else if s.controller.is_none() {
                    if self.denied.is_some() {
                        label(ui, t("Доступ не предоставлен", "Access not granted"), regular(13.), l.pal.warn);
                    } else {
                        label(ui, t("Только просмотр", "View only"), regular(13.), l.pal.text2);
                    }
                    if s.can_request
                        && small_button(ui, l, Some(icon::HAND_POINTING), t("Вторгнуться", "Request control"))
                            .on_hover_text(t("Запросить мышь и клавиатуру в этом окне", "Ask to use the mouse and keyboard in this window"))
                            .clicked()
                    {
                        self.command(s, Command::RequestControl);
                    }
                }
                if small_button(ui, l, Some(icon::ARROW_LEFT), t("К себе", "Go back")).clicked() {
                    self.command(s, Command::Visit(s.me));
                }
            }
            if shared || (own && !s.loading && !s.error && !s.minimized && s.app.is_some()) {
                let text =
                    if shared { t("Остановить показ", "Stop sharing") } else { t("Показать всем", "Share with all") };
                if small_button(ui, l, Some(if shared { icon::EYE_SLASH } else { icon::EYE }), text).clicked() {
                    self.command(s, Command::Share(!shared));
                }
            }
            if s.app.is_some() && !s.minimized {
                if small_button(ui, l, Some(icon::MINUS), t("Свернуть у меня", "Minimize for me")).clicked() {
                    self.command(s, Command::Minimize(true));
                }
                if own {
                    if self.confirm_close {
                        let confirm = if s.automatic {
                            t("Закрыть моё окно", "Close my window")
                        } else {
                            t("Отключить окно", "Release window")
                        };
                        if small_button(ui, l, None, confirm).clicked() {
                            self.command(s, Command::Close);
                        }
                        if small_button(ui, l, None, t("Отмена", "Cancel")).clicked() {
                            self.confirm_close = false;
                        }
                    } else if icon_button(
                        ui,
                        l,
                        icon::X,
                        28.,
                        if s.automatic {
                            t("Закрыть своё окно в Windows. Сначала сохраните работу.", "Close your Windows app window. Save your work first.")
                        } else {
                            t("Отключить окно от Vitro", "Release the window from Vitro")
                        },
                        false,
                    )
                    .clicked()
                    {
                        self.confirm_close = true;
                    }
                }
            }
        });
        ui.add_space(9.);
        // An outside click dismissing the menu belongs to Vitro, even
        // if the native app is directly beneath that click.
        let menu_before = ui.memory(|m| m.any_popup_open());
        let menu_present = self.ghost_menu(ui, l, s, lang);
        let menu_active = menu_before || ui.memory(|m| m.any_popup_open());
        #[cfg(windows)]
        let menu_present = menu_present || self.windows.active();
        if menu_before && !menu_present {
            // A participant can withdraw their share while the menu is open.
            ui.memory_mut(|m| m.close_popup());
        }
        let area = ui.available_rect_before_wrap();
        if area.width() <= 46. || area.height() <= 36. {
            return;
        }
        theme::paint_glass(ui.painter(), l, area, CARD_RADIUS, theme::Depth::Card, l.pal.glass);
        if s.app.is_none() || s.minimized || s.error || s.loading {
            let center = Rect::from_center_size(area.center(), vec2((area.width() - 38.).min(510.), area.height().min(252.)));
            let mut child = ui.new_child(UiBuilder::new().max_rect(center).layout(Layout::top_down(Align::Center)));
            let ui = &mut child;
            if s.minimized {
                label(ui, t("Свёрнуто только у вас", "Minimized only for you"), semibold(18.), l.pal.text);
                ui.add_space(12.);
                if glass_button(ui, l, None, t("Развернуть", "Restore"), Tone::Normal).clicked() {
                    self.command(s, Command::Minimize(false));
                }
            } else if s.error {
                label(
                    ui,
                    if own && !s.programs.is_empty() {
                        t(
                            "Не удалось открыть отдельное окно. Выберите другую программу слева или повторите попытку.",
                            "No separate window available. Choose another app on the left or try again.",
                        )
                    } else {
                        t(
                            "Окно недоступно. Владелец может выбрать другую программу в разделе «Окна гостей».",
                            "App closed or no independent window available. The host can retry or choose another app.",
                        )
                    },
                    regular(15.),
                    l.pal.warn,
                );
            } else if s.loading {
                let (slot, _) = ui.allocate_exact_size(vec2(30., 30.), Sense::hover());
                spinner(ui, slot.center(), 10., l.pal.accent);
                label(ui, t("Открываем окно…", "Opening window…"), regular(14.), l.pal.text2);
            } else if own {
                if !s.programs.is_empty() {
                    label(ui, t("Откройте программу слева", "Open an app on the left"), semibold(20.), l.pal.text);
                    ui.add_space(12.);
                    label(ui,t("Зелёная точка отмечает открытые окна. При переключении работа сохраняется в окне, а показ другим участникам прекращается.", "A green dot marks an open app. Switching keeps the window open and stops sharing."),regular(14.),l.pal.text2);
                    return;
                }
                let host = matches!(self.mode, Mode::Host(..));
                #[cfg(windows)]
                if host && self.windows.automatic() {
                    label(ui, t("Ваше окно отключено", "Your window is disconnected"), semibold(20.), l.pal.text);
                    ui.add_space(12.);
                    label(
                        ui,
                        t(
                            "Открытые окна гостей остаются у них. Чтобы сменить программу, сначала закройте гостевые окна.",
                            "Guests keep their windows. Close guest windows before switching apps.",
                        ),
                        regular(14.),
                        l.pal.text2,
                    );
                    ui.add_space(14.);
                    if primary_button(ui, l, t("Окна гостей", "Guest windows"), vec2(220., 42.), true).clicked() {
                        self.windows.show(s.me);
                    }
                    return;
                }
                label(
                    ui,
                    if host {
                        t("Выберите программу для команды", "Choose your team's app")
                    } else {
                        t("Ожидание окна Windows", "Waiting for a window")
                    },
                    semibold(21.),
                    l.pal.text,
                );
                ui.add_space(15.);
                label(
                    ui,
                    if host {
                        t(
                            "Выберите одну программу для всех или разрешите каждому гостю свои приложения на вкладке «По списку».",
                            "Choose one app for everyone or give each guest their own selection using Allow list.",
                        )
                    } else {
                        t(
                            "Когда владелец предоставит доступ, вы увидите своё окно или список программ слева.",
                            "Once the host grants access, you’ll see your own window or a list of apps on the left.",
                        )
                    },
                    regular(14.),
                    l.pal.text2,
                );
                ui.add_space(16.);
                #[cfg(windows)]
                if host && primary_button(ui, l, t("Выбрать программу", "Choose app"), vec2(230., 43.), true).clicked() {
                    self.windows.show(s.me);
                }
                ui.add_space(14.);
                label(ui, t("Сохраняйте изменения в самой программе.", "Save your work in the app itself."), regular(13.), l.pal.text2);
            }
            return;
        }
        if let Some(frame) = self.frame(s) {
            let key = (s.revision, frame.seq);
            if self.shown != Some(key) {
                upload(ui, &frame, &mut self.texture);
                self.shown = Some(key);
            }
        }
        let Some(tx) = self.texture.as_ref() else { return };
        let size = tx.size_vec2();
        let scale = (area.width() / size.x).min(area.height() / size.y);
        let rect = Rect::from_center_size(area.center(), size * scale);
        ui.painter().image(tx.id(), rect, UV01, Color32::WHITE);
        let overlay = self.ghost(ui, s, rect);
        self.interactions(ui, s, rect, menu_active);
        let p = ui.painter().with_clip_rect(rect);
        for person in &s.people {
            let rect = if person.viewing != s.viewing {
                let Some(area) = overlay else { continue };
                area
            } else {
                rect
            };
            let pointer = if person.id == s.me { self.pointer } else { person.cursor };
            let Some((x, y)) = pointer else { continue };
            let at = rect.min + vec2(rect.width() * x as f32 / 65535., rect.height() * y as f32 / 65535.);
            draw_cursor(&p, rect, at, &person.name, color(person.color));
        }
    }

    fn interactions(&mut self, ui: &mut Ui, s: &Snapshot, rect: Rect, menu_active: bool) {
        #[cfg(windows)]
        let menu_active = menu_active || self.windows.active();
        if menu_active {
            if self.focused {
                self.input(s, Msg::ReleaseAll);
            }
            if self.pointer.take().is_some() {
                self.command(s, Command::LeavePointer);
            }
            self.focused = false;
            self.modifiers = [false; 2];
            self.pressed = [false; 3];
            return;
        }
        let may_type = s.controller.map_or(s.me == s.viewing, |id| id == s.me);
        let (focused, pos, events, mods) = ui.input(|i| (i.focused, i.pointer.hover_pos(), i.events.clone(), i.modifiers));
        let hovered = focused && pos.is_some_and(|pos| rect.contains(pos)) && ui.rect_contains_pointer(rect);
        let xy =
            |p: Pos2| (((p.x - rect.left()) / rect.width() * 65535.).round() as u16, ((p.y - rect.top()) / rect.height() * 65535.).round() as u16);
        let next = pos.filter(|_| hovered).map(xy);
        if self.pointer != next {
            if let Some((x, y)) = next {
                self.input(s, Msg::Mouse { x, y });
            } else {
                self.command(s, Command::LeavePointer);
            }
            self.pointer = next;
        }
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }
        if !may_type {
            self.focused = false;
            self.modifiers = [false; 2];
            self.pressed = [false; 3];
            return;
        }
        if !focused
            || ui.ctx().wants_keyboard_input()
            || events.iter().any(|e| matches!(e,Event::PointerButton{pos,pressed:true,..} if !rect.contains(*pos)))
        {
            if self.focused {
                self.input(s, Msg::ReleaseAll);
            }
            self.focused = false;
            self.modifiers = [false; 2];
            self.pressed = [false; 3];
        }
        if !focused {
            return;
        }
        if self.focused {
            for (i, (code, down)) in [(16, mods.shift), (17, mods.ctrl)].into_iter().enumerate() {
                if self.modifiers[i] != down {
                    self.input(s, Msg::Key { code, down });
                    self.modifiers[i] = down;
                }
            }
        }
        for event in events {
            match event {
                Event::PointerButton { button, pressed, pos, .. } => {
                    let button = match button {
                        egui::PointerButton::Primary => 0,
                        egui::PointerButton::Secondary => 1,
                        egui::PointerButton::Middle => 2,
                        _ => continue,
                    };
                    if pressed {
                        if !rect.contains(pos) || !hovered || ui.ctx().layer_id_at(pos) != Some(ui.layer_id()) {
                            continue;
                        }
                        self.focused = true;
                    } else if !self.pressed[button as usize] {
                        continue;
                    }
                    self.pressed[button as usize] = pressed;
                    let (x, y) = xy(pos);
                    self.input(s, Msg::Mouse { x, y });
                    self.input(s, Msg::Button { button, down: pressed });
                    if !hovered {
                        self.command(s, Command::LeavePointer);
                    }
                }
                Event::MouseWheel { unit, delta, .. } if hovered => {
                    let scale = match unit {
                        egui::MouseWheelUnit::Point => 3.,
                        egui::MouseWheelUnit::Line => 40.,
                        egui::MouseWheelUnit::Page => 720.,
                    };
                    self.input(s, Msg::Wheel { dx: (delta.x * scale) as i16, dy: (delta.y * scale) as i16 });
                }
                Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) if self.focused && text.len() <= 4096 => {
                    self.input(s, Msg::Text { text });
                }
                Event::Key { key, pressed, modifiers, .. } if self.focused && !modifiers.alt => {
                    let Some(code) = crate::keys::vk(key) else { continue };
                    if matches!(code, 8 | 9 | 13 | 27 | 33..=40 | 46) || (matches!(key, Key::A | Key::Z | Key::Y) && (modifiers.ctrl || !pressed)) {
                        self.input(s, Msg::Key { code, down: pressed });
                    }
                }
                _ => {}
            }
        }
    }
}

fn draw_cursor(p: &egui::Painter, rect: Rect, at: Pos2, name: &str, c: Color32) {
    let outline = egui::Stroke::new(1.25_f32, Color32::WHITE);
    p.add(egui::Shape::convex_polygon(vec![at, at + vec2(4., 19.), at + vec2(9., 11.), at + vec2(18., 9.)], c, outline));
    let text = p.layout_no_wrap(name.to_owned(), semibold(12.), Color32::WHITE);
    let size = text.size() + vec2(15., 6.);
    let top = if at.y + size.y + 17. > rect.bottom() { at.y - size.y - 6. } else { at.y + 16. };
    let tag = Rect::from_min_size(pos2((at.x + 10.).min(rect.right() - size.x), top), size);
    p.rect_filled(tag, 6., Color32::from_rgb(c.r() / 2, c.g() / 2, c.b() / 2));
    p.galley(tag.min + vec2(7., 3.), text, Color32::WHITE);
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn dismissing_a_menu_cannot_click_or_focus_the_app() {
        let ctx = Context::default();
        let room = Room::native("Owner");
        let s = room.snapshot(room.owner()).unwrap();
        let mut space = Workspace::new(Mode::Host(room.clone(), String::new()));
        let pos = pos2(200., 130.);
        let draw = |space: &mut Workspace, blocked, pressed: Option<bool>| {
            let mut events = vec![Event::PointerMoved(pos)];
            if let Some(pressed) = pressed {
                events.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
            }
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640., 390.))), ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    space.interactions(ui, &s, ui.available_rect_before_wrap(), blocked);
                });
            });
        };
        draw(&mut space, false, None);
        draw(&mut space, true, Some(true));
        draw(&mut space, false, Some(false));
        assert!(!space.focused && !space.pressed[0]);
        draw(&mut space, false, Some(true));
        assert!(space.focused && space.pressed[0]);
        draw(&mut space, false, Some(false));
        assert!(space.focused && !space.pressed[0]);
        draw(&mut space, true, None);
        assert!(!space.focused && space.pointer.is_none());
        room.stop();
    }
    #[test]
    #[ignore = "Uses a local native fixture window and an in-memory egui panel."]
    fn control_prompt_requires_a_real_decision() {
        let fixture = crate::team_test::Fixture::new();
        let room = Room::native("Владелец");
        let host = room.owner();
        let mut assignment = crate::native_window::Windows::default();
        assignment.assign(&room, host, fixture.windows[0].clone()).unwrap();
        crate::team_test::wait_frame(&room, host);
        room.command(host, Command::Share(true));
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        let l = Look { pal: theme::Pal::blend(1.), tex: theme::Tex::new(&ctx) };
        theme::apply_visuals(&ctx, &l.pal);
        let cfg = crate::config::Settings::default();
        let mut space = Workspace::new(Mode::Host(room.clone(), String::new()));
        let draw = |space: &mut Workspace, events| {
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(850., 300.))), ..Default::default() };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let s = space.snapshot().unwrap();
                    space.consent(ui, &l, &s, &cfg);
                });
            })
        };
        let click = |space: &mut Workspace, text: &str| {
            let output = draw(space, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing button {text}"));
            for pressed in [true, false] {
                draw(
                    space,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
                    ],
                );
            }
        };
        for button in [icon::X, "Отклонить", "Разрешить"] {
            let guest = room.join("Друг").unwrap();
            room.command(guest, Command::Visit(host));
            room.command(guest, Command::RequestControl);
            assert_eq!(room.snapshot(host).unwrap().request, Some(guest));
            draw(&mut space, vec![]);
            if button == "Разрешить" {
                click(&mut space, button);
                assert_eq!(room.snapshot(host).unwrap().controller, None, "click-through");
                space.request_shown.as_mut().unwrap().2 -= Duration::from_secs(1);
            }
            click(&mut space, button);
            let s = room.snapshot(host).unwrap();
            assert_eq!(s.request, None);
            assert_eq!(s.controller, (button == "Разрешить").then_some(guest));
            if s.controller.is_some() {
                click(&mut space, "Вернуть управление");
                assert_eq!(room.snapshot(host).unwrap().controller, None);
            }
            room.remove(guest);
        }
        room.stop();
    }
}
