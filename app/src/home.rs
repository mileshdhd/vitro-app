//! The start screen: this computer's code and password, the form to connect
//! to another computer and, on request, the detailed settings.
use crate::app::{App, NoticeKind};
use crate::config::{password_weakness, Lang, Theme, Weak};
use crate::i18n::Tr;
use crate::journal::{civil, Entry, Kind, News};
use crate::network_menu::{self, Consent, Method};
use crate::platform::SignAct;
use crate::service::{routes, Network, Shown, Status};
use crate::theme::{self, fade, icons, light, regular, semibold, Look, UV01};
use crate::widgets::*;
use egui::text::{LayoutJob, TextFormat};
use egui::{pos2, vec2, Align, Align2, Color32, Context, Id, Key, Layout, Rect, Sense, Ui, UiBuilder};
use egui_phosphor::regular as icon;
use std::time::{Duration, Instant};
use vitro_core::code::group_digits;
use vitro_core::devices::{card_code, Known};
use vitro_core::internet::Status as P2pStatus;
use vitro_core::reach::{Reach, Via, Why};
use vitro_core::session::{Link, PathKind};

pub(crate) fn path_label(tr: &Tr, l: &Look, link: &Link) -> (&'static str, Color32) {
    let path = link.path();
    let color = match path {
        PathKind::Direct => l.pal.ok,
        PathKind::Relayed => l.pal.warn,
        PathKind::Pending => l.pal.text2,
    };
    (crate::i18n::path_text(tr, path), color)
}

/// How long a request to connect is on show before its buttons work.
const ASK_GRACE: Duration = Duration::from_millis(700);
const CODE_FIELD: &str = "connect-code";
const PASS_FIELD: &str = "connect-password";
/// Height of a line in the list of computers that connected before.
const COMPUTER_ROW: f32 = 46.0;
/// Where the height of the error line under the connect button is kept.
const ERROR_HEIGHT: &str = "connect-error-height";
/// How far down the page the settings begin, if they are open.
const SETTINGS_AT: &str = "settings-at";

impl App {
    pub fn show_home(&mut self, ctx: &Context) {
        let l = self.look();
        theme::paint_background(ctx, &l);
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
            let page = egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let full = ui.available_width();
                let w = (full - 48.0).clamp(300.0, 960.0);
                let x0 = ui.max_rect().left() + ((full - w) / 2.0).floor();
                let column = Rect::from_min_size(pos2(x0, ui.cursor().top()), vec2(w, f32::INFINITY));
                let mut settings_at = None;
                // While everything fits the window, the cards sit a little
                // lower so the page does not look top-heavy. The height of
                // the page is known from the previous frame.
                let height_id = Id::new("home-height");
                let page = ui.ctx().data(|d| d.get_temp::<f32>(height_id)).unwrap_or(0.0);
                let spare = (ui.clip_rect().height() - page).max(0.0);
                let lift = if self.s.advanced_open { 0.0 } else { (spare * 0.36).min(72.0).floor() };
                ui.scope_builder(UiBuilder::new().max_rect(column).layout(Layout::top_down(Align::Min)), |ui| {
                    let stacked = w < 700.0;
                    ui.add_space(18.0);
                    self.header(ui, &l);
                    ui.add_space(18.0 + lift);
                    let top = ui.cursor().top();
                    self.banners(ui, &l);
                    cards_row(ui, &l, "main", stacked, &mut |ui, i| match i {
                        0 => {
                            self.card_this_computer(ui, &l);
                            #[cfg(windows)]
                            {
                                ui.add_space(10.);
                                ui.add_enabled_ui(self.can_change_reception() && self.service_ui.job.is_none(), |ui| {
                                    self.vpn_button(ui, &l);
                                });
                            }
                        }
                        _ => self.card_connect(ui, &l),
                    });
                    ui.add_space(22.0);
                    if self.share_mode == 2 {
                        label(ui, self.tr().team_help, regular(14.0), l.pal.text2);
                    } else if self.s.recent.is_empty() {
                        self.steps(ui, &l, stacked);
                    } else {
                        self.recents(ui, &l);
                    }
                    ui.add_space(16.0);
                    self.advanced_switch(ui, &l);
                    // A passing error line under the button must not shift the page.
                    let passing = ui.ctx().data(|d| d.get_temp::<f32>(Id::new(ERROR_HEIGHT))).unwrap_or(0.0);
                    let used = ui.cursor().top() - top + 18.0 + 38.0 + 18.0 + 30.0 - passing;
                    ui.ctx().data_mut(|d| d.insert_temp(height_id, used));
                    if self.s.advanced_open {
                        ui.add_space(14.0);
                        settings_at = Some(ui.cursor().top() - column.top());
                        self.settings(ui, &l, stacked);
                    }
                    ui.add_space(30.0);
                });
                settings_at
            });
            self.steady_page(ctx, page);
        });
    }

    /// The cards above the settings grow and shrink with the state of the
    /// connection. The page moves along, so that the settings do not slip
    /// away under the pointer of somebody who is about to press a button
    /// there. An error is worth a jump: it stands at the top of the page.
    fn steady_page(&mut self, ctx: &Context, page: egui::scroll_area::ScrollAreaOutput<Option<f32>>) {
        let id = Id::new(SETTINGS_AT);
        let before = ctx.data(|d| d.get_temp::<Option<f32>>(id)).flatten();
        ctx.data_mut(|d| d.insert_temp(id, page.inner));
        let mut state = page.state;
        let shown = state.offset.y;
        if std::mem::take(&mut self.show_error) {
            state.offset.y = 0.0;
        } else if let (Some(before), Some(now)) = (before, page.inner) {
            let looks_at = ctx.pointer_latest_pos().unwrap_or(page.inner_rect.center()).y - page.inner_rect.top();
            if looks_at > before - shown {
                state.offset.y = (shown + now - before).max(0.0);
            }
        }
        if (state.offset.y - shown).abs() > 0.5 {
            state.store(ctx, page.id);
            ctx.request_discard("the page moves along with the settings");
        }
    }

    fn header(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
        let logo = Rect::from_min_size(pos2(rect.left(), rect.center().y - 16.0), vec2(32.0, 32.0));
        ui.painter().image(l.tex.logo.id(), logo, UV01, Color32::WHITE);
        let name = ui.painter().text(pos2(logo.right() + 11.0, rect.center().y), Align2::LEFT_CENTER, "Vitro", semibold(19.0), l.pal.text);
        let subtitle = format!("{}  ·  {}", tr.tagline, vitro_core::version());
        ui.painter().text(pos2(name.right() + 12.0, rect.center().y + 1.5), Align2::LEFT_CENTER, subtitle, regular(13.0), l.pal.text3);
        let button = Rect::from_min_size(pos2(rect.right() - 36.0, rect.center().y - 18.0), vec2(36.0, 36.0));
        let dark = self.s.theme == Theme::Dark;
        let (glyph, hint) = if dark { (icon::SUN, tr.to_light) } else { (icon::MOON, tr.to_dark) };
        if icon_button_at(ui, l, button, Id::new("theme-switch"), glyph, hint, true).clicked() {
            self.s.theme = if dark { Theme::Light } else { Theme::Dark };
        }
    }

    /// Things the person must not miss: a request to connect, a running
    /// session, a message.
    pub(crate) fn banners(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        if let Some(q) = self.backend.host.question() {
            let id = q.id;
            // A question that has only just appeared takes no clicks yet: a
            // click meant for something else, or for the question before it,
            // must not answer this one.
            let since = match self.ask_shown {
                Some((n, at)) if n == id => at,
                _ => {
                    let now = Instant::now();
                    self.ask_shown = Some((id, now));
                    now
                }
            };
            let ready = since.elapsed() >= ASK_GRACE;
            let answers = SignAct::answers(tr, &q);
            let prompt = crate::i18n::ask_line(tr, &q);
            let buttons = |ui: &mut Ui| {
                if !ready {
                    ui.disable();
                }
                // Laid out from the right: the first answer is the big button.
                for (i, (text, action)) in answers.iter().enumerate().rev() {
                    let clicked = if i == 0 {
                        primary_button(ui, l, text, vec2(118.0, 36.0), ready).clicked()
                    } else {
                        glass_button(ui, l, None, text, Tone::Normal).clicked()
                    };
                    if clicked {
                        self.backend.sign_action(*action);
                    }
                    ui.add_space(8.0);
                }
            };
            if prompt.contains('\n') {
                // The ordinary strip truncates at two lines. Always show the
                // comparison code and the explanation, even in a narrow window.
                card(ui, l, "device-approval", &mut |ui| {
                    let (code, scope) = prompt.split_once('\n').unwrap_or((&prompt, ""));
                    ui.horizontal_top(|ui| {
                        label(ui, icon::SHIELD_CHECK, icons(20.0), l.pal.accent);
                        ui.vertical(|ui| {
                            label(ui, code, semibold(15.0), l.pal.text);
                            ui.add_space(4.0);
                            label(ui, scope, regular(14.0), l.pal.text2);
                        });
                    });
                    ui.add_space(12.0);
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), Layout::right_to_left(Align::Center), buttons);
                });
            } else {
                banner(ui, l, "ask", l.pal.accent, icon::SHIELD_CHECK, &prompt, buttons);
            }
            ui.add_space(14.0);
            let wait = if ready { Duration::from_millis(500) } else { ASK_GRACE.saturating_sub(since.elapsed()) + Duration::from_millis(20) };
            ui.ctx().request_repaint_after(wait);
        }
        if let Some(active) = self.backend.host.active() {
            let secs = active.since.elapsed().as_secs();
            let (path, _) = path_label(tr, l, &active.link);
            let text = format!("{}  ·  {path}  ·  {:02}:{:02}", crate::i18n::active_line(tr, &active.peer, &active.from), secs / 60, secs % 60);
            let host = self.backend.host.clone();
            banner(ui, l, "active", l.pal.warn, icon::BROADCAST, &text, |ui| {
                if glass_button(ui, l, Some(icon::X), tr.end_session, Tone::Danger).clicked() {
                    host.stop_session();
                }
            });
            ui.add_space(14.0);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        } else if let Some((peer, from)) = self.backend.visitor() {
            // Let in by the Windows service: this window can tell, the strip
            // on the screen is where the session is ended.
            let text = format!("{}. {}", crate::i18n::active_line(tr, &peer, &from), tr.service_visitor);
            banner(ui, l, "active", l.pal.warn, icon::BROADCAST, &text, |_| {});
            ui.add_space(14.0);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let mut close = false;
        if let Some(n) = &self.notice {
            let (tint, glyph) = match n.kind {
                NoticeKind::Info => (l.pal.accent, icon::INFO),
                NoticeKind::Warn => (l.pal.warn, icon::WARNING),
                NoticeKind::Bad => (l.pal.bad, icon::WARNING_CIRCLE),
            };
            banner(ui, l, "notice", tint, glyph, &n.text, |ui| {
                close = icon_button(ui, l, icon::X, 32.0, "", false).clicked();
            });
            ui.add_space(14.0);
        }
        if close {
            self.notice = None;
        }
        // Who came while nobody was looking.
        if self.news.sessions > 0 || self.news.wrong > 0 {
            let text = news_line(tr, &self.news);
            let (mut open, mut seen) = (false, false);
            let tint = if self.news.sessions > 0 { l.pal.warn } else { l.pal.accent };
            // "Got it" is the owner's to say, not the visitor's.
            let mine = !self.incoming();
            banner(ui, l, "news", tint, icon::CLOCK_COUNTER_CLOCKWISE, &text, |ui| {
                seen = primary_button(ui, l, tr.news_ok, vec2(104.0, 36.0), mine).clicked() && mine;
                ui.add_space(8.0);
                open = glass_button(ui, l, None, tr.journal_short, Tone::Normal).clicked();
            });
            ui.add_space(14.0);
            if open {
                self.s.advanced_open = true;
                self.show_journal = true;
            }
            if seen || open {
                self.journal_seen();
            }
        }
    }

    fn copy_button(&mut self, ui: &mut Ui, l: &Look, rect: Rect, which: u8, text: &str) {
        let tr = self.tr();
        let done = self.copied.is_some_and(|(w, at)| w == which && at.elapsed() < Duration::from_millis(1400));
        let (glyph, hint) = if done { (icon::CHECK, tr.copied) } else { (icon::COPY, tr.copy) };
        if icon_button_at(ui, l, rect, Id::new(("copy", which)), glyph, hint, true).clicked() {
            ui.ctx().copy_text(text.to_string());
            self.copied = Some((which, Instant::now()));
        }
        if done {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }

    /// Opens the window of Vitro VPN. While that window is open, the same
    /// place brings it to the front and can end its network: the network is
    /// kept by that window only, so the person never has to look for it.
    #[cfg(windows)]
    pub(crate) fn vpn_button(&mut self, ui: &mut Ui, l: &Look) {
        let ru = self.s.lang == Lang::Ru;
        let t = |a: &'static str, b: &'static str| if ru { a } else { b };
        let open = crate::vpn_window::opened();
        if !open {
            self.vpn_confirm = false;
        }
        // The owner of a network has the first address of it.
        let address = self.network_status().adapters.iter().find(|a| a.kind == Network::Vitro).map(|a| a.ip);
        let owner = address.is_some_and(|ip| ip.octets()[3] == 1);
        ui.horizontal_wrapped(|ui| {
            let title = if open {
                t("Vitro VPN · показать окно", "Vitro VPN · show window")
            } else {
                t("Vitro VPN · сеть Windows", "Vitro VPN · Windows network")
            };
            if glass_button(ui, l, Some(icon::PLUGS_CONNECTED), title, Tone::Normal).clicked() {
                match crate::vpn_window::launch(self.s.lang) {
                    Ok(()) => crate::log("the window of Vitro VPN was started".into()),
                    Err(err) => {
                        crate::log(format!("Vitro VPN: {err}"));
                        self.say(NoticeKind::Warn, err);
                    }
                }
            }
            if !open {
                return;
            }
            let (ask, yes, done, hint) = match (address.is_some(), owner) {
                (true, true) => (
                    t("Удалить сеть", "Delete network"),
                    t("Да, удалить сеть", "Yes, delete it"),
                    t("Сеть Vitro VPN удалена.", "The Vitro VPN network is deleted."),
                    t(
                        "Участники будут отключены, код и пароль сети перестанут действовать, адаптер будет убран из Windows.",
                        "The members are disconnected, the code and the password stop working, and the adapter leaves Windows.",
                    ),
                ),
                (true, false) => (
                    t("Выйти из сети", "Leave network"),
                    t("Да, выйти", "Yes, leave"),
                    t("Вы вышли из сети Vitro VPN.", "You left the Vitro VPN network."),
                    t("Окно Vitro VPN закроется, адаптер будет убран из Windows.", "The Vitro VPN window closes and the adapter leaves Windows."),
                ),
                _ => (
                    t("Закрыть Vitro VPN", "Close Vitro VPN"),
                    t("Да, закрыть", "Yes, close"),
                    t("Окно Vitro VPN закрыто.", "The Vitro VPN window is closed."),
                    t("Окно Vitro VPN закроется.", "The Vitro VPN window closes."),
                ),
            };
            if !self.vpn_confirm {
                if glass_button(ui, l, Some(icon::TRASH), ask, Tone::Normal).on_hover_text(hint).clicked() {
                    self.vpn_confirm = true;
                }
                return;
            }
            if glass_button(ui, l, None, yes, Tone::Danger).on_hover_text(hint).clicked() {
                crate::vpn_window::close_with_window();
                self.vpn_confirm = false;
                self.say(NoticeKind::Info, done.to_owned());
            }
            if small_button(ui, l, None, self.tr().cancel).clicked() {
                self.vpn_confirm = false;
            }
        });
    }

    fn card_this_computer(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let installed = !self.backend.hosting();
        let method = self.method();
        let direct = method == Method::Direct;
        let companion = self.s.vitro_direct && !self.s.auto_p2p;
        let by_service = installed && !companion && !self.s.window_p2p;
        let ru = self.s.lang == Lang::Ru;
        let team = self.share_mode == 2;
        let width = ui.available_width();

        let head = caption(ui, l, tr.this_computer).rect;
        ui.painter().text(pos2(head.left() + width, head.center().y), Align2::RIGHT_CENTER, &self.my_name, regular(12.5), l.pal.text3);
        ui.add_space(10.0);
        if installed && crate::platform::service_status().visitor.is_some() {
            label(ui, if ru { "Приём в этом окне приостановлен" } else { "Window reception paused" }, semibold(17.), l.pal.text);
            ui.add_space(9.);
            label(
                ui,
                if ru {
                    "Сейчас идёт сеанс через службу Windows. Выбор сети и создание комнаты снова станут доступны после его завершения."
                } else {
                    "A Windows service session is active. You can choose a network or create a room after it ends."
                },
                regular(14.),
                l.pal.text2,
            );
            return;
        }
        if installed && !team {
            label(ui, if by_service { tr.receiver_service } else { tr.window_receiver }, regular(12.5), l.pal.text2);
        }
        if !installed || companion {
            let mut accept = self.s.accept_incoming;
            setting(ui, l, "accept-incoming", tr.accept_incoming, "", 46.0, |ui| {
                ui.add_enabled_ui(self.can_change_reception(), |ui| {
                    toggle(ui, l, &mut accept);
                });
            });
            if accept != self.s.accept_incoming {
                self.change_reception(accept, accept && (self.s.auto_p2p || self.s.p2p_always));
                ui.ctx().request_repaint();
            }
        }
        ui.add_space(10.0);
        if (!installed || companion) && !self.s.accept_incoming {
            label(ui, tr.outgoing_mode, semibold(18.0), l.pal.text);
            ui.add_space(8.0);
            label(ui, tr.outgoing_desc, regular(14.0), l.pal.text2);
            ui.add_space(18.0);
            divider(ui, l);
            if companion && installed {
                if glass_button(ui, l, None, tr.direct_service, Tone::Normal).clicked() {
                    self.switch_network(false, false, false);
                    ui.ctx().request_repaint();
                }
            }
            label(
                ui,
                if ru {
                    "По интернет-коду Vitro запросит разрешение на ретранслятор перед подключением."
                } else {
                    "Internet codes require approval before Vitro uses the relay."
                },
                regular(13.),
                l.pal.text2,
            );
            return;
        }

        let status = self.network_status();
        let selected = if team && method == Method::Service { Method::Lan } else { method.clone() };
        let mut picked = None;
        ui.horizontal(|ui| {
            label(
                ui,
                if team {
                    if ru {
                        "Сеть"
                    } else {
                        "Route"
                    }
                } else {
                    tr.code
                },
                regular(12.5),
                l.pal.text2,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(self.can_change_reception() && self.service_ui.job.is_none(), |ui| {
                    picked = network_menu::select(ui, l, self.s.lang, &selected, &status, installed && !team, (width - 60.).min(360.));
                });
            });
        });
        if let Some(next) = picked {
            match next {
                Method::Relay => self.consent = Some(if team { Consent::CreateRoom } else { Consent::Listen { always: false } }),
                Method::Direct => self.switch_network(self.s.accept_incoming, false, true),
                Method::Service => self.switch_network(self.s.accept_incoming, false, false),
                other => {
                    if self.s.auto_p2p {
                        self.leave_relay();
                    }
                    self.route = Some(other);
                }
            }
            self.copied = None;
            ui.ctx().request_repaint();
            return;
        }
        // The two ways over the Internet differ in who helps the computers
        // to meet. The card says it in words, so the names are not a riddle.
        let about = match &selected {
            Method::Direct if ru => "Компьютеры соединяются напрямую по адресу из кода. Внешние службы не участвуют.",
            Method::Direct => "The computers connect straight to the address in the code. No outside service takes part.",
            Method::Relay if ru => "Компьютеры находят друг друга через внешнюю службу iroh. Настраивать роутер не нужно.",
            Method::Relay => "The computers find each other through the external iroh service. No router setup is needed.",
            _ => "",
        };
        if !about.is_empty() {
            ui.add_space(4.);
            label(ui, about, regular(12.5), l.pal.text3);
        }
        let resolved = selected.resolve(&status, self.backend.online_status());
        let suggest = matches!(resolved, Some(Shown::Adapter(Network::Physical, _) | Shown::Unavailable(_) | Shown::Nothing) | None)
            && (status.reach.is_some() || status.port.is_none())
            && !self.s.auto_p2p;
        if team {
            ui.add_space(16.);
            label(ui, tr.team_mode, semibold(18.), l.pal.text);
            ui.add_space(8.);
            label(
                ui,
                if ru {
                    "После создания комнаты появятся её код и пароль. Выберите одну программу для всех или разрешите каждому гостю свои приложения."
                } else {
                    "Create the room to get its code and password. Choose one app for everyone or allow apps per guest."
                },
                regular(14.),
                l.pal.text2,
            );
            ui.add_space(12.);
            if primary_button(ui, l, tr.team_host, vec2(width, 45.), self.can_change_reception() && self.service_ui.job.is_none()).clicked() {
                self.create_workspace();
            }
            ui.add_space(15.);
            divider(ui, l);
            if selected == Method::Direct {
                if suggest {
                    ui.add_space(10.);
                    label(
                        ui,
                        if ru {
                            "Код комнаты будет работать только в общей сети: входящий порт из интернета не найден."
                        } else {
                            "The room code will work on the same network only: no inbound Internet port was found."
                        },
                        regular(13.),
                        l.pal.warn,
                    );
                }
            } else if selected != Method::Relay && (suggest || selected == Method::Lan) {
                ui.add_space(10.);
                label(
                    ui,
                    if ru {
                        "Для входа из другой сети можно создать комнату через «Авто-P2P»."
                    } else {
                        "For guests on another network you can create an Auto-P2P room."
                    },
                    regular(13.),
                    l.pal.warn,
                );
            }
            self.p2p_switch(ui, l, suggest || selected == Method::Lan);
            return;
        }
        let Some(what) = resolved else {
            ui.add_space(15.);
            label(ui, method.unavailable(ru), regular(14.), l.pal.warn);
            self.p2p_switch(ui, l, suggest);
            return;
        };
        ui.add_space(2.0);
        let (row, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
        let code = crate::direct::code_for(&what);
        match &code {
            Some(code) => {
                let text = pretty(code);
                let displayed = if matches!(what, Shown::Dual(..)) {
                    text.split('-')
                        .enumerate()
                        .map(|(i, p)| match i {
                            0 => p.to_owned(),
                            5 => format!("-\n{p}"),
                            _ => format!("-{p}"),
                        })
                        .collect::<String>()
                } else {
                    text.clone()
                };
                // The long code must fit beside its button whatever the window width.
                let room = width - 46.0;
                let mut size = if matches!(what, Shown::Dual(..)) { 16.0 } else { 31.0 };
                let galley = loop {
                    let g = ui.painter().layout_no_wrap(displayed.clone(), light(size), l.pal.text);
                    if g.size().x <= room || size <= 10.0 {
                        break g;
                    }
                    size -= 1.0;
                };
                ui.painter().galley(pos2(row.left(), row.center().y - galley.size().y / 2.0), galley, l.pal.text);
                let button = Rect::from_min_size(pos2(row.right() - 36.0, row.center().y - 18.0), vec2(36.0, 36.0));
                self.copy_button(ui, l, button, 0, &text);
            }
            None if matches!(what, Shown::Auto(P2pStatus::Offline)) => {
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, tr.p2p_retry, regular(15.0), l.pal.text2);
            }
            None if matches!(what, Shown::Checking | Shown::Auto(P2pStatus::Waiting)) => {
                spinner(ui, pos2(row.left() + 11.0, row.center().y), 9.0, l.pal.text2);
                ui.painter().text(pos2(row.left() + 32.0, row.center().y), Align2::LEFT_CENTER, tr.checking, regular(15.0), l.pal.text2);
            }
            None if matches!(what, Shown::Unavailable(_)) => {
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, tr.outgoing_only, semibold(18.0), l.pal.text);
            }
            None => {
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, "—", light(31.0), l.pal.text3);
            }
        }
        ui.add_space(14.0);

        // The password.
        // While the Windows service keeps the door, the password is the
        // permanent one the service was given, whatever this window has.
        if matches!(what, Shown::Unavailable(_)) {
            label(ui, tr.no_public_code, regular(14.0), l.pal.text2);
            if routes(&status).iter().any(|r| matches!(r, Shown::Adapter(Network::Physical, _))) {
                ui.add_space(8.0);
                if link(ui, l, tr.show_lan, Some(icon::ARROW_RIGHT), l.pal.accent).clicked() {
                    self.route = Some(Method::Lan);
                    self.copied = None;
                }
            }
        } else {
            let head = label(ui, tr.password, regular(12.5), l.pal.text2).rect;
            if self.s.permanent.is_none() && !by_service {
                ui.painter().text(pos2(head.left() + width, head.center().y), Align2::RIGHT_CENTER, tr.one_time_note, regular(12.0), l.pal.text3);
            }
            ui.add_space(2.0);
            let (row, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
            if self.s.permanent.is_some() || by_service {
                let note = if by_service { tr.service_password } else { tr.permanent_in_use };
                ui.painter().text(row.left_center(), Align2::LEFT_CENTER, "••••••••", regular(26.0), l.pal.text);
                ui.painter().text(pos2(row.right(), row.center().y), Align2::RIGHT_CENTER, note, regular(12.5), l.pal.text3);
            } else {
                let one_time = self.backend.host.one_time();
                let mut job = LayoutJob::default();
                let format = TextFormat { font_id: semibold(27.0), color: l.pal.text, extra_letter_spacing: 2.5, ..Default::default() };
                job.append(&one_time, 0.0, format);
                let galley = ui.fonts(|f| f.layout_job(job));
                ui.painter().galley(pos2(row.left(), row.center().y - galley.size().y / 2.0), galley, l.pal.text);
                let copy = Rect::from_min_size(pos2(row.right() - 36.0, row.center().y - 18.0), vec2(36.0, 36.0));
                let renew = copy.translate(vec2(-44.0, 0.0));
                self.copy_button(ui, l, copy, 1, &one_time);
                if icon_button_at(ui, l, renew, Id::new("new-password"), icon::ARROWS_CLOCKWISE, tr.new_password, true).clicked() {
                    self.backend.host.new_one_time();
                }
            }
        }
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(15.0);

        // How this computer can be reached.
        let (color, title, mut detail, help) = if direct { direct_text(tr, l, &status, &what) } else { reach_text(tr, l, &status, &what) };
        if !by_service && status.port.is_some_and(|port| port != self.s.port) && matches!(what, Shown::Adapter(..) | Shown::Internet(_)) {
            detail.push(' ');
            if installed && direct && self.s.manual_forward {
                detail.push_str(tr.direct_manual);
            } else if !installed || !direct {
                detail.push_str(&tr.st_other_port.replace("{}", &self.s.port.to_string()));
            }
        }
        let line = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover()).0;
        dot(ui.painter(), pos2(line.left() + 7.0, line.center().y), color);
        ui.painter().text(pos2(line.left() + 22.0, line.center().y), Align2::LEFT_CENTER, title, regular(14.5), l.pal.text);
        if !detail.is_empty() {
            ui.add_space(5.0);
            label(ui, &detail, regular(12.5), l.pal.text2);
        }
        if direct
            && self.share_mode == 0
            && self.window_can_share()
            && self.can_change_reception()
            && matches!(what, Shown::Adapter(Network::Physical, _) | Shown::Unavailable(_))
        {
            ui.add_space(4.);
            if link(ui, l, tr.direct_offer, Some(icon::ARROW_RIGHT), l.pal.accent).clicked() {
                // Only select the mode. The owner still explicitly starts
                // the offer and the other computer must approve it.
                self.share_mode = 1;
                self.remember_pass = false;
                self.pass_input.clear();
                self.show_pass = false;
                self.connect_error = None;
                ui.ctx().request_repaint();
            }
        } else if help && !self.s.advanced_open {
            ui.add_space(2.0);
            if link(ui, l, tr.what_to_do, Some(icon::ARROW_RIGHT), l.pal.accent).clicked() {
                self.show_network = true;
                self.s.advanced_open = true;
            }
        }
        self.p2p_switch(ui, l, suggest);
    }

    fn p2p_switch(&mut self, ui: &mut Ui, l: &Look, suggest: bool) {
        // Vitro Direct means no intermediary, so this mode offers no relay.
        // Auto-P2P is a mode of its own in the list of the card.
        if self.method() == Method::Direct {
            return;
        }
        let ru = self.s.lang == Lang::Ru;
        let on = self.s.auto_p2p;
        let team = self.share_mode == 2;
        ui.add_space(10.);
        ui.add_enabled_ui(self.can_change_reception() && self.service_ui.job.is_none(), |ui| {
            if suggest && !self.relay_dismissed && !on {
                ui.horizontal_wrapped(|ui| {
                    if glass_button(ui, l, Some(icon::PLUGS_CONNECTED), if ru { "Включить ретранслятор" } else { "Enable relay" }, Tone::Normal)
                        .clicked()
                    {
                        self.consent = Some(if team { Consent::CreateRoom } else { Consent::Listen { always: false } });
                    }
                    if link(ui, l, if ru { "Не сейчас" } else { "Not now" }, None, l.pal.text2).clicked() {
                        self.relay_dismissed = true;
                    }
                });
            } else {
                let mut checked = on;
                let detail = if on && self.s.p2p_always {
                    self.tr().code_always_on
                } else if on {
                    if ru {
                        "Ретранслятор разрешён до конца сеанса."
                    } else {
                        "Relay allowed for this session."
                    }
                } else if ru {
                    "Поиск и ретранслятор iroh только с вашего разрешения."
                } else {
                    "iroh discovery and relay require your permission."
                };
                setting(ui, l, "auto-p2p", self.tr().auto_p2p, detail, 46., |ui| {
                    toggle(ui, l, &mut checked);
                });
                if checked != on {
                    if checked {
                        self.consent = Some(if team { Consent::CreateRoom } else { Consent::Listen { always: false } });
                    } else {
                        self.switch_network(self.s.accept_incoming, false, self.s.vitro_direct);
                    }
                }
                if on && !team && !self.s.p2p_always {
                    ui.add_space(2.);
                    if link(ui, l, self.tr().code_always_make, Some(icon::ARROW_RIGHT), l.pal.accent).clicked() {
                        self.consent = Some(Consent::Listen { always: true });
                    }
                }
            }
        });
    }

    fn card_connect(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        let busy = self.attempt.is_some();
        caption(ui, l, tr.connect_title);
        ui.add_space(10.0);
        if !self.incoming() {
            let standalone = self.window_can_share();
            let modes: &[&str] = if standalone { &[tr.control_mode, tr.share_mode, tr.team_mode] } else { &[tr.control_mode, tr.team_mode] };
            let before = self.share_mode;
            if !standalone && before == 1 {
                self.share_mode = 0;
            }
            let selected = if standalone { self.share_mode } else { usize::from(self.share_mode == 2) };
            ui.add_enabled_ui(!busy && self.service_ui.job.is_none(), |ui| {
                if let Some(index) = glass_select(ui, l, "connection-mode", modes[selected], modes, Some(selected), width, 42.) {
                    self.share_mode = if !standalone && index == 1 { 2 } else { index };
                }
            });
            if self.share_mode != before {
                self.connect_error = None;
                self.remember_pass = false;
                self.pass_input.clear();
                self.show_pass = false;
                ui.ctx().request_repaint();
            }
        }
        ui.add_space(10.0);
        let team = self.share_mode == 2;
        let share = self.share_mode == 1;

        label(ui, tr.their_code, regular(12.5), l.pal.text2);
        ui.add_space(6.0);
        let code_id = Id::new(CODE_FIELD);
        let field = Field { hint: tr.code_hint, size: 17.0, height: 46.0, enabled: !busy, ..Default::default() };
        let (_, code_resp) = text_field(ui, l, code_id, &mut self.code_input, width, field);
        if code_resp.changed() || code_resp.lost_focus() {
            self.group_code(ui.ctx(), code_id, code_resp.lost_focus());
        }
        ui.add_space(12.0);

        label(ui, if team { tr.team_pass } else { tr.password }, regular(12.5), l.pal.text2);
        ui.add_space(6.0);
        let pass_id = Id::new(PASS_FIELD);
        let field = Field {
            hint: if team { tr.team_pass } else { tr.pass_hint },
            password: !self.show_pass,
            size: 17.0,
            height: 46.0,
            trailing: 34.0,
            enabled: !busy,
        };
        let (rect, pass_resp) = text_field(ui, l, pass_id, &mut self.pass_input, width, field);
        let eye = Rect::from_min_size(pos2(rect.right() - 41.0, rect.center().y - 17.0), vec2(34.0, 34.0));
        let (glyph, hint) = if self.show_pass { (icon::EYE_SLASH, tr.hide_pass) } else { (icon::EYE, tr.show_pass) };
        if icon_button_at(ui, l, eye, Id::new("eye"), glyph, hint, false).clicked() {
            self.show_pass = !self.show_pass;
        }
        if std::mem::take(&mut self.focus_password) {
            pass_resp.request_focus();
        }
        if team {
            ui.add_space(10.);
            label(ui, tr.team_name, regular(12.5), l.pal.text2);
            ui.add_space(5.);
            let field = Field { size: 17., height: 46., enabled: !busy, ..Default::default() };
            text_field(ui, l, Id::new("team-name"), &mut self.s.member_name, width, field);
            self.s.member_name = self.s.member_name.chars().take(22).collect();
            ui.add_space(12.);
        } else if share {
            ui.add_space(9.0);
            label(ui, tr.share_warning, regular(12.5), l.pal.warn);
            ui.add_space(10.0);
        } else if crate::platform::can_protect() {
            ui.add_space(10.0);
            checkbox(ui, l, &mut self.remember_pass, tr.remember_pass).on_hover_text(tr.remember_pass_hint);
            ui.add_space(14.0);
        } else {
            ui.add_space(18.0);
        }

        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let mut go = enter && pass_resp.lost_focus();
        if enter && code_resp.lost_focus() {
            // Enter in the code field moves on to the password.
            if self.pass_input.is_empty() {
                self.focus_password = true;
            } else {
                go = true;
            }
        }
        if busy {
            let (row, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
            spinner(ui, pos2(row.left() + 12.0, row.center().y), 9.0, l.pal.text);
            ui.painter().text(pos2(row.left() + 34.0, row.center().y), Align2::LEFT_CENTER, tr.connecting, regular(15.0), l.pal.text);
            let mut right = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)));
            if glass_button(&mut right, l, None, tr.cancel, Tone::Normal).clicked() {
                self.cancel_attempt();
            }
        } else {
            if primary_button(
                ui,
                l,
                if team {
                    tr.team_guest
                } else if share {
                    tr.grant
                } else {
                    tr.connect
                },
                vec2(width, 46.0),
                true,
            )
            .clicked()
                || (go && !share)
            {
                self.begin_connect(ui.ctx());
            }
        }

        // An error line comes and goes; its height is remembered so that the
        // page above it stays where it is.
        let below = ui.cursor().top();
        if let Some(error) = &self.connect_error {
            ui.add_space(12.0);
            ui.horizontal_top(|ui| {
                label(ui, icon::WARNING_CIRCLE, icons(16.0), l.pal.bad);
                ui.add_space(-2.0);
                ui.vertical(|ui| label(ui, error, regular(13.0), l.pal.bad));
            });
        }
        // The person at the other computer may ask which code is right.
        if let Some(code) = self.own_code.as_ref().filter(|_| busy && self.share_mode == 0) {
            ui.add_space(8.0);
            label(ui, &tr.own_code_asked.replace("{}", code), regular(12.5), l.pal.text2);
        }
        let passing = ui.cursor().top() - below;
        ui.ctx().data_mut(|d| d.insert_temp(Id::new(ERROR_HEIGHT), passing));
    }

    /// A complete code snaps into the groups it is shown in on the other
    /// computer: 334 293 524 or 2111 0626 6265 5432.
    fn group_code(&mut self, ctx: &Context, id: Id, leaving: bool) {
        let compact: String = self.code_input.chars().filter(|c| !c.is_whitespace()).collect();
        if !matches!(compact.len(), 9 | 12 | 16) || !compact.bytes().all(|b| b.is_ascii_digit()) {
            return;
        }
        let grouped = group_digits(&compact);
        if grouped == self.code_input {
            return;
        }
        // While typing, only when the cursor is at the end: text must not
        // jump under a cursor that is in the middle of it.
        let mut state = egui::TextEdit::load_state(ctx, id);
        let at_end = state
            .as_ref()
            .and_then(|s| s.cursor.char_range())
            .is_none_or(|r| r.primary.index == r.secondary.index && r.primary.index >= self.code_input.chars().count());
        if !leaving && !at_end {
            return;
        }
        let end = egui::text::CCursor::new(grouped.chars().count());
        self.code_input = grouped;
        if let Some(state) = &mut state {
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.clone().store(ctx, id);
        }
    }

    /// Three short steps for someone who sees the program for the first time.
    fn steps(&mut self, ui: &mut Ui, l: &Look, stacked: bool) {
        let tr = self.tr();
        let texts = [tr.step1, tr.step2, tr.step3];
        let avail = ui.available_width();
        let top = ui.cursor().min;
        let n = if stacked { 1 } else { 3 };
        let gap = 24.0;
        let w = ((avail - gap * (n as f32 - 1.0)) / n as f32).floor();
        let mut bottom = top.y;
        let mut y = top.y;
        for (i, text) in texts.iter().enumerate() {
            let x = top.x + if stacked { 0.0 } else { (w + gap) * i as f32 };
            let badge = Rect::from_min_size(pos2(x, y), vec2(22.0, 22.0));
            ui.painter().circle_filled(badge.center(), 11.0, l.pal.glass_hover);
            ui.painter().circle_stroke(badge.center(), 10.5, egui::Stroke::new(1.0_f32, l.pal.field_rim));
            ui.painter().text(badge.center(), Align2::CENTER_CENTER, (i + 1).to_string(), semibold(12.0), l.pal.text2);
            let room = Rect::from_min_size(pos2(x + 32.0, y + 2.0), vec2(w - 32.0, f32::INFINITY));
            let mut child = ui.new_child(UiBuilder::new().id_salt(("step", i)).max_rect(room).layout(Layout::top_down(Align::Min)));
            label(&mut child, text, regular(12.5), l.pal.text2);
            let end = child.min_rect().bottom().max(badge.bottom());
            bottom = bottom.max(end);
            if stacked {
                y = end + 10.0;
            }
        }
        ui.allocate_rect(Rect::from_min_max(top, pos2(top.x + avail, bottom)), Sense::hover());
    }

    fn advanced_switch(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let open = self.s.advanced_open;
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            let (text, glyph) = if open { (tr.hide_advanced, icon::CARET_UP) } else { (tr.show_advanced, icon::CARET_DOWN) };
            if link(ui, l, text, Some(glyph), l.pal.text2).clicked() {
                self.s.advanced_open = !open;
            }
        });
    }

    /// The detailed settings: cards in two columns, each column as tall as
    /// its own cards.
    fn settings(&mut self, ui: &mut Ui, l: &Look, stacked: bool) {
        if stacked {
            card(ui, l, "access", &mut |ui| self.settings_access(ui, l));
            ui.add_space(GAP);
            card(ui, l, "network", &mut |ui| self.settings_network(ui, l));
            ui.add_space(GAP);
            card(ui, l, "session", &mut |ui| self.settings_session(ui, l));
            ui.add_space(GAP);
            card(ui, l, "journal", &mut |ui| self.settings_journal(ui, l));
            ui.add_space(GAP);
            card(ui, l, "look", &mut |ui| self.settings_look(ui, l));
            return;
        }
        let avail = ui.available_width();
        let top = ui.cursor().min;
        let w = ((avail - GAP) / 2.0).floor();
        let column = |ui: &mut Ui, salt: &str, x: f32| {
            let rect = Rect::from_min_size(pos2(x, top.y), vec2(w, f32::INFINITY));
            ui.new_child(UiBuilder::new().id_salt(salt).max_rect(rect).layout(Layout::top_down(Align::Min)))
        };
        let mut left = column(ui, "settings-left", top.x);
        card(&mut left, l, "access", &mut |ui| self.settings_access(ui, l));
        left.add_space(GAP);
        card(&mut left, l, "journal", &mut |ui| self.settings_journal(ui, l));
        left.add_space(GAP);
        card(&mut left, l, "look", &mut |ui| self.settings_look(ui, l));
        let mut right = column(ui, "settings-right", top.x + avail - w);
        card(&mut right, l, "network", &mut |ui| self.settings_network(ui, l));
        right.add_space(GAP);
        card(&mut right, l, "session", &mut |ui| self.settings_session(ui, l));
        let h = left.min_rect().height().max(right.min_rect().height());
        ui.allocate_rect(Rect::from_min_size(top, vec2(avail, h)), Sense::hover());
    }

    fn settings_access(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        caption(ui, l, tr.sec_access);
        ui.add_space(18.0);
        self.lock_if_connected(ui, l);

        label(ui, tr.permanent, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        label(ui, tr.permanent_desc, regular(12.5), l.pal.text2);
        ui.add_space(10.0);
        if self.s.permanent.is_some() {
            let (row, _) = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover());
            dot(ui.painter(), pos2(row.left() + 7.0, row.center().y), l.pal.ok);
            ui.painter().text(pos2(row.left() + 22.0, row.center().y), Align2::LEFT_CENTER, tr.permanent_set, regular(14.0), l.pal.text);
            let mut right = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)));
            if glass_button(&mut right, l, None, tr.remove, Tone::Danger).clicked() {
                self.s.permanent = None;
                self.perm_error = None;
                self.perm_generated = None;
            }
            // A password the program made up is shown once, to be written down.
            if let Some(made) = self.perm_generated.clone() {
                ui.add_space(10.0);
                let (row, _) = ui.allocate_exact_size(vec2(width, 48.0), Sense::hover());
                ui.painter().rect_filled(row, 12.0, fade(l.pal.text, 0.06));
                let format = TextFormat { font_id: semibold(21.0), color: l.pal.text, extra_letter_spacing: 1.5, ..Default::default() };
                let mut job = LayoutJob::default();
                job.append(&made, 0.0, format);
                let galley = ui.fonts(|f| f.layout_job(job));
                ui.painter().galley(pos2(row.left() + 16.0, row.center().y - galley.size().y / 2.0), galley, l.pal.text);
                let copy = Rect::from_min_size(pos2(row.right() - 42.0, row.center().y - 18.0), vec2(36.0, 36.0));
                self.copy_button(ui, l, copy, 2, &made);
                ui.add_space(8.0);
                label(ui, tr.permanent_generated, regular(12.5), l.pal.text2);
                ui.add_space(8.0);
                if glass_button(ui, l, Some(icon::CHECK), tr.permanent_written, Tone::Normal).clicked() {
                    self.perm_generated = None;
                }
            }
        } else {
            let button_w = 96.0;
            ui.horizontal(|ui| {
                let field = Field { hint: tr.permanent_hint, password: true, height: 40.0, ..Default::default() };
                let (_, resp) = text_field(ui, l, Id::new("permanent"), &mut self.perm_input, width - button_w - 10.0, field);
                ui.add_space(2.0);
                if resp.changed() {
                    self.perm_error = None;
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if primary_button(ui, l, tr.set, vec2(button_w, 40.0), !self.perm_input.is_empty()).clicked() || enter {
                    // This password guards the computer day and night:
                    // short ones and the usual ones are not taken.
                    self.perm_error = password_weakness(&self.perm_input);
                    if self.perm_error.is_none() {
                        let password = std::mem::take(&mut self.perm_input);
                        self.s.set_permanent(&password);
                    }
                }
            });
            if let Some(why) = self.perm_error {
                ui.add_space(6.0);
                let text = if why == Weak::Short { tr.permanent_short } else { tr.permanent_common };
                label(ui, text, regular(12.5), l.pal.bad);
            }
            ui.add_space(8.0);
            if link(ui, l, tr.permanent_generate, None, l.pal.accent).clicked() {
                let made = vitro_core::code::strong_password();
                self.s.set_permanent(&made);
                self.perm_generated = Some(made);
                self.perm_input.clear();
                self.perm_error = None;
            }
        }
        ui.add_space(18.0);
        self.settings_code(ui, l);
        if crate::platform::can_protect() && ui.is_enabled() && self.backend.can_manage_devices() {
            ui.add_space(18.0);
            divider(ui, l);
            ui.add_space(16.0);
            self.settings_computers(ui, l);
            ui.add_space(18.0);
            divider(ui, l);
            ui.add_space(16.0);
            self.settings_phones(ui, l);
        }
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(16.0);
        setting(ui, l, "ask", tr.ask_before, tr.ask_before_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.ask_before);
        });
        if crate::platform::autostart_supported() {
            ui.add_space(16.0);
            let mut on = self.s.autostart;
            setting(ui, l, "autostart", tr.autostart, tr.autostart_desc, 50.0, |ui| {
                toggle(ui, l, &mut on);
            });
            if on != self.s.autostart {
                self.set_autostart(on);
            }
        }
        if cfg!(windows) || crate::platform::tray_alive() {
            ui.add_space(16.0);
            setting(ui, l, "tray", tr.tray, tr.tray_desc, 50.0, |ui| {
                toggle(ui, l, &mut self.s.tray);
            });
        }
        self.settings_service(ui, l);
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(14.0);
        ui.horizontal_top(|ui| {
            label(ui, icon::LOCK_KEY, icons(16.0), l.pal.text3);
            ui.vertical(|ui| label(ui, tr.security_note, regular(12.5), l.pal.text3));
        });
    }

    fn set_autostart(&mut self, on: bool) {
        match crate::platform::set_autostart(on) {
            Ok(()) => self.s.autostart = on,
            Err(e) => {
                crate::log(format!("autostart could not be changed: {e}"));
                self.say(NoticeKind::Bad, self.tr().autostart_failed.to_string());
            }
        }
    }

    /// The code that stays the same: with the permanent password it makes an
    /// access that does not have to be arranged anew every time.
    fn settings_code(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let mut always = self.s.p2p_always;
        ui.add_enabled_ui(self.can_change_reception() && self.service_ui.job.is_none(), |ui| {
            setting(ui, l, "code-always", tr.code_always, tr.code_always_desc, 50.0, |ui| {
                toggle(ui, l, &mut always);
            });
        });
        match (self.s.p2p_always, always) {
            // iroh is an outside service: the person has to agree to it first.
            (false, true) => self.consent = Some(Consent::Listen { always: true }),
            // Auto-P2P itself then ends with the session, as it always did.
            (true, false) => self.s.p2p_always = false,
            _ => {}
        }
        if !self.s.p2p_always {
            return;
        }
        ui.add_space(8.0);
        let starts = self.s.autostart || !crate::platform::autostart_supported();
        if starts && self.s.tray {
            label(ui, tr.code_always_ready, regular(12.5), l.pal.text3);
        } else {
            label(ui, tr.code_always_runs, regular(12.5), l.pal.warn);
            ui.add_space(2.0);
            if link(ui, l, tr.code_always_runs_fix, None, l.pal.accent).clicked() {
                self.s.tray = true;
                if !starts {
                    self.set_autostart(true);
                }
            }
        }
    }

    /// The computers that connected before, and which of them come in
    /// without a question.
    fn settings_computers(&mut self, ui: &mut Ui, l: &Look) {
        let Some(book) = self.backend.computers.clone() else { return };
        let tr = self.tr();
        let permanent = self.s.permanent.is_some();
        label(ui, tr.computers, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        label(ui, tr.computers_desc, regular(12.5), l.pal.text2);
        if !self.backend.hosting() {
            ui.add_space(4.0);
            label(ui, tr.computers_not_service, regular(12.5), l.pal.text2);
        }
        let list = book.list();
        if list.is_empty() || !permanent {
            ui.add_space(6.0);
            let (text, ink) = if permanent { (tr.computers_empty, l.pal.text3) } else { (tr.computers_need_password, l.pal.warn) };
            label(ui, text, regular(12.5), ink);
        }
        if !list.is_empty() {
            ui.add_space(8.0);
            let height = list.len() as f32 * COMPUTER_ROW;
            egui::ScrollArea::vertical().id_salt("computers").max_height(height.min(5.5 * COMPUTER_ROW)).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for computer in &list {
                    self.computer_row(ui, l, computer, permanent);
                }
            });
        }
        if let Some(code) = &self.own_code {
            ui.add_space(8.0);
            label(ui, &tr.own_code.replace("{}", code), regular(12.5), l.pal.text3);
        }
    }

    fn computer_row(&mut self, ui: &mut Ui, l: &Look, computer: &Known, permanent: bool) {
        let tr = self.tr();
        let code = card_code(&computer.key);
        let title = if computer.name.is_empty() { &code } else { &computer.name };
        let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), COMPUTER_ROW), Sense::hover());

        let mut right = ui.new_child(UiBuilder::new().id_salt(computer.key).max_rect(row).layout(Layout::right_to_left(Align::Center)));
        let forget = icon_button(&mut right, l, icon::X, 28.0, tr.recent_remove, false).clicked();
        let turn = if computer.trusted {
            glass_button(&mut right, l, None, tr.revoke_phone, Tone::Danger).clicked()
        } else {
            right.add_enabled_ui(permanent, |ui| glass_button(ui, l, None, tr.allow_always, Tone::Normal).clicked()).inner
        };

        // The name is as long as its owner likes: it gives way to the buttons.
        let left = row.left() + 26.0;
        let line = |text: &str, font: egui::FontId, ink: Color32| {
            let mut job = LayoutJob::simple_singleline(text.to_owned(), font, ink);
            let max_width = (right.min_rect().left() - left - 10.0).max(40.0);
            job.wrap = egui::text::TextWrapping { max_width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            ui.fonts(|f| f.layout_job(job))
        };
        let open = computer.trusted && permanent;
        let state = if open { tr.computer_trusted } else { tr.computer_asks };
        let name = line(title, semibold(14.0), l.pal.text);
        let below = line(&format!("{code}  ·  {state}"), regular(12.0), if open { l.pal.ok } else { l.pal.text3 });
        let (glyph, tint) = if open { (icon::SHIELD_CHECK, l.pal.ok) } else { (icon::MONITOR, l.pal.text3) };
        ui.painter().text(pos2(row.left() + 9.0, row.center().y), Align2::CENTER_CENTER, glyph, icons(18.0), tint);
        ui.painter().galley(pos2(left, row.center().y - 1.0 - name.size().y), name, l.pal.text);
        ui.painter().galley(pos2(left, row.center().y + 2.0), below, l.pal.text3);
        let when = when_text(tr, computer.last, crate::platform::local_offset_minutes(), crate::config::now());
        let from = if computer.from.is_empty() { tr.via_server } else { &computer.from };
        resp.on_hover_text(format!("{title}\n{when}, {from}"));

        // Somebody may have come in since this frame began.
        if !(forget || turn) || !self.backend.can_manage_devices() {
            return;
        }
        let gives = turn && !computer.trusted;
        let done = if gives { self.backend.trust_computer(computer) } else { self.backend.host.revoke_computer(&computer.key, forget) };
        let who = if computer.name.is_empty() { code } else { format!("«{}» ({code})", computer.name) };
        let (kind, text) = match (done, gives) {
            (false, _) => (NoticeKind::Bad, tr.computer_failed),
            (true, true) => (NoticeKind::Info, tr.computer_allowed),
            // Struck off without having had access: nothing worth a word.
            (true, false) if !computer.trusted => return,
            (true, false) => (NoticeKind::Info, tr.computer_revoked),
        };
        self.say(kind, text.replace("{}", &who));
        ui.ctx().request_repaint();
    }

    fn settings_phones(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        label(ui, tr.trusted_phones, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        if self.s.permanent.is_none() {
            label(ui, tr.phones_need_password, regular(12.5), l.pal.text2);
            return;
        }
        let phones = self.backend.phones.list();
        if phones.is_empty() {
            label(ui, tr.phones_empty, regular(12.5), l.pal.text2);
            ui.add_space(4.0);
        }
        label(ui, tr.phones_desc, regular(12.5), l.pal.text2);
        for key in phones {
            let code = vitro_core::hostsvc::device_fingerprint(&key);
            ui.add_space(8.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
            ui.painter().text(pos2(row.left() + 9.0, row.center().y), Align2::CENTER_CENTER, icon::SHIELD_CHECK, icons(18.0), l.pal.ok);
            ui.painter().text(pos2(row.left() + 25.0, row.center().y), Align2::LEFT_CENTER, &code, semibold(14.0), l.pal.text);
            let mut right = ui.new_child(UiBuilder::new().id_salt(("phone", key)).max_rect(row).layout(Layout::right_to_left(Align::Center)));
            if glass_button(&mut right, l, None, tr.revoke_phone, Tone::Danger).clicked() && self.backend.can_manage_devices() {
                if self.backend.host.revoke_device(&key) {
                    self.say(NoticeKind::Info, tr.phone_revoked.replace("{}", &code));
                } else {
                    self.say(NoticeKind::Bad, tr.phone_revoke_failed.replace("{}", &code));
                }
                ui.ctx().request_repaint();
            }
        }
    }

    /// Who connected to this computer and who tried to.
    fn settings_journal(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        if std::mem::take(&mut self.show_journal) {
            ui.scroll_to_cursor(Some(Align::Min));
        }
        caption(ui, l, tr.sec_journal);
        ui.add_space(18.0);
        label(ui, tr.journal_desc, regular(12.5), l.pal.text2);
        ui.add_space(12.0);
        if self.journal.is_empty() {
            label(ui, tr.journal_empty, regular(13.5), l.pal.text3);
            return;
        }
        let offset = crate::platform::local_offset_minutes();
        let now = crate::config::now();
        let shown: Vec<&Entry> = self.journal.iter().rev().take(60).collect();
        let row_h = 26.0;
        let height = (shown.len() as f32 * row_h).min(238.0);
        egui::ScrollArea::vertical().id_salt("journal").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
            for e in &shown {
                let (row, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
                let (glyph, tint) = match e.kind {
                    Kind::Started => (icon::SIGN_IN, l.pal.warn),
                    Kind::Ended => (icon::SIGN_OUT, l.pal.text3),
                    Kind::Wrong | Kind::Locked => (icon::WARNING, l.pal.bad),
                    Kind::Declined => (icon::PROHIBIT, l.pal.text3),
                    Kind::Trusted => (icon::SHIELD_CHECK, l.pal.ok),
                    Kind::Rotated => (icon::ARROWS_CLOCKWISE, l.pal.text3),
                    Kind::FileIn => (icon::ARROW_DOWN, l.pal.text3),
                    Kind::FileOut => (icon::ARROW_UP, l.pal.warn),
                };
                ui.painter().text(pos2(row.left() + 8.0, row.center().y), Align2::CENTER_CENTER, glyph, icons(15.0), tint);
                let when = when_text(tr, e.t, offset, now);
                let p = ui.painter().with_clip_rect(row);
                let drawn = p.text(pos2(row.left() + 24.0, row.center().y), Align2::LEFT_CENTER, when, regular(12.5), l.pal.text3);
                let x = (drawn.right() + 10.0).max(row.left() + 138.0);
                // A line too long for the card is cut short and shown whole
                // when the pointer rests on it.
                let line = journal_line(tr, e);
                let mut job = LayoutJob::simple_singleline(line.clone(), regular(13.0), l.pal.text);
                job.wrap = egui::text::TextWrapping {
                    max_width: (row.right() - x).max(40.0),
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('…'),
                };
                let galley = ui.fonts(|f| f.layout_job(job));
                let cut = galley.elided;
                p.galley(pos2(x, row.center().y - galley.size().y / 2.0), galley, l.pal.text);
                if cut {
                    resp.on_hover_text(line);
                }
            }
        });
        ui.add_space(12.0);
        if self.journal_of_service {
            // Kept by the service, where this window cannot write.
            label(ui, tr.journal_of_service, regular(12.5), l.pal.text3);
            return;
        }
        // The record of a visit is not for the visitor to wipe.
        let mine = !self.incoming();
        ui.add_enabled_ui(mine, |ui| {
            if glass_button(ui, l, None, tr.journal_clear, Tone::Normal).clicked() && mine {
                self.backend.journal.clear();
                self.journal_seen();
            }
        });
    }

    /// While someone is connected, the settings that decide who may come in
    /// and what they may do there are not theirs to change: says so and
    /// switches off whatever follows in this card.
    fn lock_if_connected(&self, ui: &mut Ui, l: &Look) {
        if !self.incoming() {
            return;
        }
        let tr = self.tr();
        ui.horizontal_top(|ui| {
            label(ui, icon::LOCK, icons(16.0), l.pal.warn);
            ui.vertical(|ui| label(ui, tr.locked_while_connected, regular(12.5), l.pal.warn));
        });
        ui.add_space(14.0);
        ui.disable();
    }

    /// The Windows service that lets a viewer through the lock screen.
    fn settings_service(&mut self, ui: &mut Ui, l: &Look) {
        if !crate::platform::service_supported() {
            return;
        }
        let tr = self.tr();
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(16.0);
        self.service_ui.refresh();
        let state = self.service_ui.state;
        let busy = self.service_ui.job.is_some();
        let mut act = None;
        setting(ui, l, "service", tr.service, tr.service_desc, 132.0, |ui| {
            if busy {
                let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                spinner(ui, r.center(), 8.0, l.pal.text2);
            } else if state == ServiceState::Absent {
                if glass_button(ui, l, None, tr.service_install, Tone::Normal).clicked() {
                    act = Some(true);
                }
            } else if glass_button(ui, l, None, tr.remove, Tone::Danger).clicked() {
                act = Some(false);
            }
        });
        match state {
            ServiceState::Absent => {}
            ServiceState::Running | ServiceState::Stopped => {
                ui.add_space(8.0);
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                let (color, text) = if state == ServiceState::Running { (l.pal.ok, tr.service_running) } else { (l.pal.warn, tr.service_stopped) };
                dot(ui.painter(), pos2(row.left() + 7.0, row.center().y), color);
                ui.painter().text(pos2(row.left() + 22.0, row.center().y), Align2::LEFT_CENTER, text, regular(13.5), l.pal.text);
                if !busy && self.service_ui.pushed != service_key(&self.s) {
                    ui.add_space(6.0);
                    label(ui, tr.service_differs, regular(12.5), l.pal.text2);
                    ui.add_space(6.0);
                    if glass_button(ui, l, Some(icon::ARROWS_CLOCKWISE), tr.service_update, Tone::Normal).clicked() {
                        act = Some(true);
                    }
                }
            }
        }
        if let Some(error) = &self.service_ui.error {
            ui.add_space(6.0);
            label(ui, error, regular(12.5), l.pal.bad);
        }
        match act {
            Some(true) => {
                if self.s.permanent.is_none() {
                    self.service_ui.error = Some(tr.service_needs_password.to_string());
                } else {
                    // The service reads the settings as they are on the disk.
                    self.backend.store.save(&self.s);
                    self.service_ui.begin(true, &self.backend, &self.s, ui.ctx());
                }
            }
            Some(false) => self.service_ui.begin(false, &self.backend, &self.s, ui.ctx()),
            None => {}
        }
        if let Some(done) = self.service_ui.finished() {
            self.service_ui.error = done.err().map(|why| {
                let reason = match why.as_str() {
                    "cancelled" | "6" => tr.service_err_cancelled.to_string(),
                    "2" => tr.service_needs_password.to_string(),
                    "3" => tr.service_err_copy.to_string(),
                    "4" => tr.service_err_settings.to_string(),
                    "5" => tr.service_err_register.to_string(),
                    other => tr.service_err_other.replace("{}", other),
                };
                format!("{} {reason}", tr.service_failed)
            });
        }
    }

    fn settings_network(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        if std::mem::take(&mut self.show_network) {
            ui.scroll_to_cursor(Some(Align::Min));
        }
        caption(ui, l, tr.sec_network);
        ui.add_space(18.0);
        self.lock_if_connected(ui, l);

        label(ui, tr.direct_desc, regular(12.5), l.pal.text2);
        if matches!(self.network_status().reach, Some(Reach::Lan { why: Why::SharedAddress, .. })) {
            ui.add_space(8.0);
            label(ui, tr.double_nat, regular(12.5), l.pal.warn);
        }
        ui.add_space(15.0);
        setting(ui, l, "port", tr.port, tr.port_desc, 96.0, |ui| {
            let field = Field { height: 36.0, ..Default::default() };
            text_field(ui, l, Id::new("port"), &mut self.port_text, 96.0, field);
        });
        self.port_text.retain(|c| c.is_ascii_digit());
        self.port_text.truncate(5);
        if let Ok(port) = self.port_text.parse::<u16>() {
            if port >= 1024 {
                self.s.port = port;
            }
        }
        ui.add_space(16.0);
        ui.add_enabled_ui(!self.s.manual_forward, |ui| {
            setting(ui, l, "upnp", tr.upnp, tr.upnp_desc, 50.0, |ui| {
                toggle(ui, l, &mut self.s.upnp);
            });
        });
        ui.add_space(16.0);
        setting(ui, l, "manual", tr.manual, tr.manual_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.manual_forward);
        });
        ui.add_space(16.0);
        if self.s.manual_forward {
            let field = Field { hint: tr.external_hint, height: 40.0, ..Default::default() };
            text_field(ui, l, Id::new("external"), &mut self.s.external_address, width, field);
            if !self.s.external_address.trim().is_empty() && vitro_core::reach::manual_address(&self.s.external_address, self.s.port).is_none() {
                label(ui, tr.external_invalid, regular(12.5), l.pal.warn);
            }
        }
        let status = self.network_status();
        if let Some(text) = address_text(tr, &status) {
            ui.add_space(16.0);
            divider(ui, l);
            ui.add_space(14.0);
            label(ui, &text, regular(12.5), l.pal.text3);
        }
    }

    fn settings_session(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        caption(ui, l, tr.sec_session);
        ui.add_space(18.0);

        label(ui, tr.quality, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        label(ui, tr.quality_desc, regular(12.5), l.pal.text2);
        ui.add_space(10.0);
        let mut q = self.s.quality as usize;
        if segmented(ui, l, "quality", &mut q, &[tr.q_low, tr.q_mid, tr.q_high], width) {
            self.s.quality = q as u8;
        }
        ui.add_space(18.0);

        label(ui, tr.fps, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        label(ui, tr.fps_desc, regular(12.5), l.pal.text2);
        ui.add_space(10.0);
        let mut f = crate::config::FRAME_RATES.iter().position(|r| *r == self.s.fps).unwrap_or(1);
        if segmented(ui, l, "fps", &mut f, &["15", "30", "60", "120"], width) {
            self.s.fps = crate::config::FRAME_RATES[f];
        }
        ui.add_space(18.0);

        label(ui, tr.keyboard, regular(14.5), l.pal.text);
        ui.add_space(3.0);
        label(ui, tr.keyboard_desc, regular(12.5), l.pal.text2);
        ui.add_space(10.0);
        let mut k = self.s.raw_keys as usize;
        if segmented(ui, l, "keys", &mut k, &[tr.kb_text, tr.kb_keys], width) {
            self.s.raw_keys = k == 1;
        }
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(16.0);
        setting(ui, l, "thumbs", tr.thumbs, tr.thumbs_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.thumbs);
        });
        ui.add_space(16.0);
        // What a visitor may use here is the last thing in the card, so that
        // it can be switched off as a whole while one is connected.
        self.lock_if_connected(ui, l);
        divider(ui, l);
        ui.add_space(12.);
        caption(ui, l, tr.team_mode);
        ui.add_space(12.);
        crate::spaces::team_settings(ui, l, &mut self.s);
        ui.add_space(16.);
        divider(ui, l);
        ui.add_space(12.);
        setting(ui, l, "sound", tr.sound, tr.sound_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.sound);
        });
        ui.add_space(16.0);
        setting(ui, l, "clipboard", tr.clipboard, tr.clipboard_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.clipboard);
        });
        ui.add_space(16.0);
        setting(ui, l, "files", tr.files, tr.files_desc, 50.0, |ui| {
            toggle(ui, l, &mut self.s.files);
        });
    }

    fn settings_look(&mut self, ui: &mut Ui, l: &Look) {
        let tr = self.tr();
        let width = ui.available_width();
        caption(ui, l, tr.sec_look);
        ui.add_space(18.0);

        label(ui, tr.theme, regular(14.5), l.pal.text);
        ui.add_space(10.0);
        let mut t = (self.s.theme == Theme::Light) as usize;
        if segmented(ui, l, "theme", &mut t, &[tr.theme_dark, tr.theme_light], width) {
            self.s.theme = if t == 1 { Theme::Light } else { Theme::Dark };
        }
        ui.add_space(18.0);

        label(ui, tr.language, regular(14.5), l.pal.text);
        ui.add_space(10.0);
        let mut g = (self.s.lang == Lang::En) as usize;
        if segmented(ui, l, "lang", &mut g, &["Русский", "English"], width) {
            self.s.lang = if g == 1 { Lang::En } else { Lang::Ru };
        }
        ui.add_space(18.0);
        divider(ui, l);
        ui.add_space(16.0);

        let version = format!("Vitro {}", vitro_core::version());
        let folder = self.backend.store.dir.clone();
        setting(ui, l, "about", &version, tr.about_desc, 150.0, |ui| {
            if glass_button(ui, l, Some(icon::FOLDER_OPEN), tr.open_folder, Tone::Normal).clicked() {
                crate::platform::open_folder(&folder);
            }
        });
        if !self.s.recent.is_empty() {
            ui.add_space(16.0);
            let mut clear = false;
            setting(ui, l, "recent", tr.recent, tr.recent_desc, 150.0, |ui| {
                clear = glass_button(ui, l, None, tr.clear, Tone::Normal).clicked();
            });
            if clear {
                self.s.recent.clear();
                let _ = std::fs::remove_dir_all(self.backend.store.dir.join("thumbs"));
                self.thumbs.clear();
            }
        }
    }
}

pub(crate) fn route_label(tr: &Tr, route: &Shown) -> String {
    let (network, addr) = match route {
        Shown::Auto(_) => return tr.auto_p2p.to_string(),
        Shown::Dual(..) => return crate::direct::NAME.to_string(),
        Shown::Private | Shown::Silent | Shown::Nothing => return tr.net_internet.to_string(),
        Shown::Checking | Shown::Unavailable(_) | Shown::Internet(_) => return tr.net_internet.to_string(),
        Shown::V6(_) => return tr.net_ipv6.to_string(),
        Shown::Adapter(Network::Vitro, a) => ("Vitro VPN", a),
        Shown::Adapter(Network::Radmin, a) => ("Radmin VPN", a),
        Shown::Adapter(Network::Physical, a) => (tr.net_lan, a),
        Shown::Adapter(Network::Other, a) => (tr.net_other, a),
    };
    format!("{network} · {addr}")
}

fn direct_text(tr: &Tr, l: &Look, status: &Status, what: &Shown) -> (Color32, &'static str, String, bool) {
    match what {
        Shown::Adapter(Network::Physical, _) | Shown::Unavailable(_) => {
            let hint = match status.reach {
                None => tr.direct_check,
                Some(Reach::Lan { why: Why::SharedAddress, .. }) => tr.direct_shared,
                _ => tr.direct_reverse,
            };
            let title = if matches!(what, Shown::Adapter(..)) { tr.direct_lan } else { tr.st_lan };
            (l.pal.warn, title, hint.to_owned(), status.reach.is_some())
        }
        _ => reach_text(tr, l, status, what),
    }
}

/// Colour of the status light, the headline, the explanation and whether a
/// "what to do" link makes sense.
fn reach_text(tr: &Tr, l: &Look, status: &Status, what: &Shown) -> (Color32, &'static str, String, bool) {
    match what {
        Shown::Auto(P2pStatus::Ready(_)) => (l.pal.ok, tr.p2p_ready, tr.p2p_share.to_string(), false),
        Shown::Auto(P2pStatus::Waiting) => (l.pal.text3, tr.p2p_wait, String::new(), false),
        Shown::Auto(P2pStatus::Offline) => (l.pal.warn, tr.p2p_offline, tr.p2p_other.to_string(), false),
        Shown::Dual(..) => (l.pal.ok, tr.direct_dual, tr.direct_dual_hint.to_owned(), false),
        Shown::V6(_) => (l.pal.ok, tr.st_internet, tr.via_ipv6.to_string(), false),
        Shown::Checking => (fade(l.pal.text3, 0.9), tr.st_checking, String::new(), false),
        Shown::Silent => (l.pal.warn, tr.st_silent, tr.st_silent_desc.to_string(), true),
        Shown::Private => (fade(l.pal.text3, 0.9), tr.st_private, tr.st_private_desc.to_string(), false),
        Shown::Adapter(Network::Vitro, _) => (l.pal.ok, "Vitro VPN", tr.st_local_desc.to_string(), false),
        Shown::Adapter(Network::Radmin, _) => (l.pal.ok, tr.st_radmin, tr.st_radmin_desc.to_string(), false),
        Shown::Adapter(Network::Physical, _) => (l.pal.ok, tr.st_local, tr.st_local_desc.to_string(), false),
        Shown::Adapter(Network::Other, _) => (l.pal.warn, tr.st_adapter, tr.st_adapter_desc.to_string(), false),
        Shown::Internet(_) => {
            let how = match &status.reach {
                Some(Reach::Internet { via: Via::Upnp, .. }) => tr.via_upnp,
                Some(Reach::Internet { via: Via::Manual, .. }) => tr.via_manual,
                _ => tr.via_direct,
            };
            (l.pal.ok, tr.st_internet, how.to_string(), false)
        }
        Shown::Unavailable(_) => {
            let why = match &status.reach {
                Some(Reach::Lan { why: Why::SharedAddress, .. }) => tr.why_shared,
                Some(Reach::Lan { why: Why::RouterRefused, .. }) => tr.why_refused,
                _ => tr.why_no_help,
            };
            (l.pal.warn, tr.st_lan, why.to_string(), true)
        }
        Shown::Nothing if status.port.is_none() => (l.pal.bad, tr.st_failed, tr.st_failed_desc.to_string(), true),
        Shown::Nothing => (l.pal.bad, tr.st_offline, tr.st_offline_desc.to_string(), false),
    }
}

/// The plain addresses, for people who want to check or forward a port.
fn address_text(tr: &Tr, status: &Status) -> Option<String> {
    let port = status.port?;
    let mut parts = vec![format!("{} {port}", tr.addr_port)];
    match status.reach.as_ref()? {
        Reach::Internet { addr, .. } => parts.push(format!("{} {}", tr.addr_public, addr.ip())),
        Reach::Lan { addr, public_ip, .. } => {
            if let Some(a) = addr {
                parts.push(format!("{} {}", tr.addr_local, a.ip()));
            }
            if let Some(p) = public_ip {
                parts.push(format!("{} {p}", tr.addr_public));
            }
        }
    }
    Some(parts.join("  ·  "))
}

/// A code the way a person reads it: digits in groups, anything else as typed.
pub fn pretty(code: &str) -> String {
    if !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit()) {
        group_digits(code)
    } else {
        code.to_string()
    }
}

/// What the journal holds that has not been looked at, in one or two sentences.
fn news_line(tr: &Tr, news: &News) -> String {
    let mut parts = Vec::new();
    if news.sessions > 0 {
        let mut text = tr.news_sessions.replace("{}", &news.sessions.to_string());
        if let Some(last) = &news.last {
            let when = when_text(tr, last.t, crate::platform::local_offset_minutes(), crate::config::now());
            text = format!("{text} {}", tr.news_last.replacen("{}", &when, 1).replacen("{}", &who_text(tr, last), 1));
        }
        parts.push(text);
    }
    if news.wrong > 0 {
        parts.push(tr.news_wrong.replace("{}", &news.wrong.to_string()));
    }
    parts.join(" ")
}

/// Who it was: the name the computer gave itself and where it called from.
pub(crate) fn who_text(tr: &Tr, e: &Entry) -> String {
    let from = match (e.from.is_empty(), e.via_server) {
        (true, _) => tr.via_server.to_string(),
        (false, true) => format!("{}, {}", e.from, tr.via_server),
        (false, false) => e.from.clone(),
    };
    if e.peer.is_empty() {
        from
    } else {
        format!("{} ({from})", e.peer)
    }
}

/// A moment the way a person says it: today at 14:05, yesterday at 9:30, 20.11 at 18:00.
pub fn when_text(tr: &Tr, t: u64, offset_min: i32, now: u64) -> String {
    let (y, m, d, h, min) = civil(t, offset_min);
    let (ny, nm, nd, ..) = civil(now, offset_min);
    let (yy, ym, yd, ..) = civil(now.saturating_sub(86_400), offset_min);
    let day = if (y, m, d) == (ny, nm, nd) {
        tr.today.to_string()
    } else if (y, m, d) == (yy, ym, yd) {
        tr.yesterday.to_string()
    } else if y == ny {
        format!("{d:02}.{m:02}")
    } else {
        format!("{d:02}.{m:02}.{y}")
    };
    format!("{day} {} {h}:{min:02}", tr.at_time)
}

fn duration_text(tr: &Tr, secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} {}", tr.unit_sec),
        60..=3599 => format!("{} {}", secs / 60, tr.unit_min),
        _ => format!("{} {} {} {}", secs / 3600, tr.unit_hour, secs % 3600 / 60, tr.unit_min),
    }
}

/// One line of the journal.
pub fn journal_line(tr: &Tr, e: &Entry) -> String {
    match e.kind {
        Kind::Started => tr.j_started.replace("{}", &who_text(tr, e)),
        Kind::Ended => {
            let mut line = format!("{}, {}", tr.j_ended.replace("{}", &who_text(tr, e)), duration_text(tr, e.secs));
            if e.files_in > 0 || e.files_out > 0 {
                let files = tr.j_files.replacen("{}", &e.files_in.to_string(), 1).replacen("{}", &e.files_out.to_string(), 1);
                line = format!("{line}, {files}");
            }
            line
        }
        Kind::FileIn => tr.j_file_in.replace("{}", &e.name),
        Kind::FileOut => tr.j_file_out.replace("{}", &e.name),
        Kind::Wrong => tr.j_wrong.replace("{}", &who_text(tr, e)),
        Kind::Declined => tr.j_declined.replace("{}", &who_text(tr, e)),
        Kind::Trusted => tr.j_trusted.replace("{}", &who_text(tr, e)),
        Kind::Locked => tr.j_locked.replace("{}", &duration_text(tr, e.secs)),
        Kind::Rotated => tr.j_rotated.to_string(),
    }
}

pub use crate::platform::ServiceState;

/// The settings the service works with: when they differ from the ones it
/// was last given, the person is offered to pass them on.
pub fn service_key(s: &crate::config::Settings) -> String {
    let (port, upnp, manual, external) = crate::service::network_key(s);
    let text = format!("{port}|{upnp}|{manual}|{external}|{:?}|{}|{}|{}|{}", s.permanent, s.ask_before, s.sound, s.clipboard, s.files);
    // A check sum is enough here: it only has to notice a change.
    format!("{:016x}", text.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3)))
}

/// What the settings show about the Windows service and the work of
/// setting it up or removing it, which runs apart from the window.
pub struct ServiceUi {
    pub state: ServiceState,
    checked: Option<Instant>,
    pub job: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    pub error: Option<String>,
    /// `service_key` of the settings the service was last given.
    pub pushed: String,
}

impl Default for ServiceUi {
    fn default() -> Self {
        ServiceUi { state: ServiceState::Absent, checked: None, job: None, error: None, pushed: String::new() }
    }
}

impl ServiceUi {
    fn refresh(&mut self) {
        if self.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.checked = Some(Instant::now());
            self.state = crate::platform::service_state();
            self.pushed = crate::platform::service_pushed();
        }
    }

    /// Sets the service up (or passes it new settings), or removes it.
    /// Windows asks for administrator rights along the way.
    fn begin(&mut self, install: bool, backend: &std::sync::Arc<crate::backend::Backend>, s: &crate::config::Settings, ctx: &Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.job = Some(rx);
        self.error = None;
        let (backend, key, ctx, dir) = (backend.clone(), service_key(s), ctx.clone(), backend.store.dir.clone());
        std::thread::spawn(move || {
            // The port has to be free for the service to take it.
            if install {
                backend.pause_hosting();
            }
            let done = crate::platform::service_change(install, &dir, &key);
            // The door is the service's while it is set up. Otherwise it is
            // this program's again: after a removal, and after a refusal too.
            backend.set_hosting(crate::platform::service_state() == ServiceState::Absent);
            let _ = tx.send(done);
            ctx.request_repaint();
        });
    }

    fn finished(&mut self) -> Option<Result<(), String>> {
        let done = self.job.as_ref()?.try_recv().ok()?;
        self.job = None;
        self.checked = None;
        Some(done)
    }
}
