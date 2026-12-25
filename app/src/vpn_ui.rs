//! Foreground window for the elevated VPN process. No network exists until
//! the user confirms the relay prompt for this particular session.
use crate::config::Lang;
use crate::i18n::tr;
use crate::theme::{self, regular, semibold, Look, Pal, Tex};
use crate::vpn::{Network, Snapshot};
use crate::widgets::*;
use egui::{vec2, Align, Context, Id, Layout, Rect, Sense, Ui};
use egui_phosphor::regular as icon;
use std::time::{Duration, Instant};
use vitro_core::code::{parse_target, Target};

pub fn run(lang: Lang, renderer: eframe::Renderer) {
    let icon = egui::IconData { rgba: crate::icon::render(128), width: 128, height: 128 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Vitro VPN")
            .with_app_id("vitro-vpn")
            .with_icon(icon)
            .with_inner_size([600., 625.])
            .with_min_inner_size([490., 430.]),
        renderer,
        centered: true,
        ..Default::default()
    };
    let open = || {
        eframe::run_native(
            "Vitro VPN",
            options,
            Box::new(move |cc| {
                let ctx = &cc.egui_ctx;
                theme::apply_style(ctx);
                theme::install_fonts(ctx);
                let look = Look { pal: Pal::dark(), tex: Tex::new(ctx) };
                theme::apply_visuals(ctx, &look.pal);
                let wake = ctx.clone();
                crate::vpn_window::watch(move || wake.request_repaint());
                Ok(Box::new(Window { lang, look, form: Form::default(), network: None, confirm_delete: false, deleted: None }))
            }),
        )
    };
    let error = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(open)) {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error.to_string(),
        Err(_) => "internal error".to_owned(),
    };
    // This process has no log, and the main window only knows that it was
    // started. Without a word the button would seem to do nothing.
    let text = if lang == Lang::Ru { "Не удалось показать окно Vitro VPN:" } else { "The Vitro VPN window could not be shown:" };
    crate::platform::message("Vitro VPN", &format!("{text} {error}"));
}

struct Window {
    lang: Lang,
    look: Look,
    form: Form,
    network: Option<Network>,
    // The owner asked to delete the network and has not confirmed it yet.
    confirm_delete: bool,
    deleted: Option<Instant>,
}

#[derive(Default)]
struct Form {
    mode: usize,
    name: String,
    code: String,
    password: String,
    reveal: bool,
    confirm: bool,
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) || crate::vpn::parent_closed() {
            self.network = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(if self.network.is_some() { 250 } else { 700 }));
        self.draw(ctx);
    }
}

impl Window {
    fn draw(&mut self, ctx: &Context) {
        let l = &self.look;
        let lang = self.lang;
        let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
        theme::paint_background(ctx, l);
        egui::CentralPanel::default().frame(egui::Frame::NONE.inner_margin(22)).show(ctx, |ui| {
            let snapshot = self.network.as_ref().map(Network::snapshot);
            let host = self.form.mode == 0;
            let mut stop = false;
            ui.horizontal(|ui| {
                ui.image((l.tex.logo.id(), vec2(32., 32.)));
                label(ui, "Vitro VPN", semibold(20.), l.pal.text);
                if let Some(s) = &snapshot {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let owned = host && s.online && s.error.is_none();
                        let text = if s.error.is_some() {
                            t("Назад", "Back")
                        } else if !s.online {
                            tr(lang).cancel
                        } else if host {
                            t("Удалить сеть", "Delete network")
                        } else {
                            tr(lang).disconnect
                        };
                        let sign = owned.then_some(icon::TRASH);
                        if glass_button(ui, l, sign, text, if s.online { Tone::Danger } else { Tone::Normal }).clicked() {
                            // An open network has members: its owner confirms.
                            if owned {
                                self.confirm_delete = true;
                            } else {
                                stop = true;
                            }
                        }
                    });
                } else {
                    label(ui, t("Виртуальная сеть", "Virtual network"), regular(13.), l.pal.text2);
                }
            });
            ui.add_space(18.);
            if stop {
                self.network = None;
                self.form.reveal = false;
            }
            egui::ScrollArea::vertical().id_salt(("vpn-body", self.network.is_some())).auto_shrink([false, false]).show(ui, |ui| {
                if let (Some(network), Some(s)) = (&self.network, &snapshot) {
                    self.deleted = None;
                    card(ui, l, "connection", &mut |ui| {
                        if connection(ui, l, lang, network, s, host, &mut self.form.reveal) {
                            self.confirm_delete = true;
                        }
                    });
                    if s.online && s.error.is_none() {
                        ui.add_space(16.);
                        label(ui, t(
                            "Для управления компьютером введите в главном окне Vitro виртуальный IP участника и его пароль удалённого доступа. Оставьте окно VPN открытым.",
                            "To control a PC, enter its virtual IP and remote access password in Vitro’s main window. Keep this VPN window open."
                        ), regular(13.5), l.pal.text2);
                    }
                } else {
                    if self.deleted.is_some_and(|at| at.elapsed() < Duration::from_secs(20)) {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(vec2(18., 22.), Sense::hover());
                            dot(ui.painter(), rect.center(), l.pal.ok);
                            label(
                                ui,
                                t(
                                    "Сеть удалена. Её код и пароль больше не действуют, адаптер убран из Windows.",
                                    "The network is deleted. Its code and password no longer work, and the adapter left Windows.",
                                ),
                                regular(14.),
                                l.pal.text,
                            );
                        });
                        ui.add_space(12.);
                    }
                    card(ui, l, "setup", &mut |ui| self.form.show(ui, l, lang));
                }
            });
        });
        if self.confirm_delete {
            let members = self.network.as_ref().map_or(0, |n| n.snapshot().members.len());
            match (self.network.is_some(), delete_dialog(ctx, l, lang, members)) {
                (true, None) => {}
                (true, Some(true)) => {
                    // Dropping the network disconnects the members, ends its
                    // code and password and removes the adapter from Windows.
                    self.network = None;
                    self.form.reveal = false;
                    self.confirm_delete = false;
                    self.deleted = Some(Instant::now());
                }
                _ => self.confirm_delete = false,
            }
        }
        if self.form.confirm && self.network.is_none() {
            self.network = self.form.consent(ctx, l, lang);
        }
    }
}

// The question before the owner deletes an open network. None while open.
fn delete_dialog(ctx: &Context, l: &Look, lang: Lang, members: usize) -> Option<bool> {
    let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
    let frame =
        egui::Frame::NONE.inner_margin(22).corner_radius(theme::cr(CARD_RADIUS)).fill(l.pal.popup).stroke(egui::Stroke::new(1_f32, l.pal.rim));
    let modal = egui::Modal::new(Id::new("vpn-delete")).frame(frame).show(ctx, |ui| {
        ui.set_width((ctx.screen_rect().width() - 94.).clamp(360., 460.));
        label(ui, t("Удалить сеть?", "Delete the network?"), semibold(19.), l.pal.text);
        ui.add_space(12.);
        label(
            ui,
            t(
                "Участники будут отключены. Код и пароль этой сети перестанут действовать, а адаптер Vitro Network будет убран из Windows.",
                "The members are disconnected. The code and the password of this network stop working, and the Vitro Network adapter is removed from Windows.",
            ),
            regular(14.),
            l.pal.text,
        );
        if members > 1 {
            ui.add_space(8.);
            let now = if lang == Lang::Ru { format!("Сейчас в сети участников: {members}.") } else { format!("Members on the network now: {members}.") };
            label(ui, &now, regular(14.), l.pal.warn);
        }
        ui.add_space(10.);
        label(
            ui,
            t(
                "Позже можно создать новую сеть. У неё будут другие код и пароль.",
                "You can create a new network later. It gets another code and password.",
            ),
            regular(14.),
            l.pal.text2,
        );
        ui.add_space(20.);
        ui.horizontal(|ui| {
            let cancel = glass_button(ui, l, None, tr(lang).cancel, Tone::Normal).clicked();
            let yes = glass_button(ui, l, Some(icon::TRASH), t("Удалить сеть", "Delete network"), Tone::Danger).clicked();
            (cancel, yes)
        })
        .inner
    });
    if modal.should_close() || modal.inner.0 {
        Some(false)
    } else if modal.inner.1 {
        Some(true)
    } else {
        None
    }
}

fn limit(value: &mut String, chars: usize) {
    if let Some((end, _)) = value.char_indices().nth(chars) {
        value.truncate(end);
    }
}

impl Form {
    fn show(&mut self, ui: &mut Ui, l: &Look, lang: Lang) {
        let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
        let tr = tr(lang);
        let width = ui.available_width();
        let create = t("Создать сеть", "Create network");
        if segmented(ui, l, "mode", &mut self.mode, &[create, tr.connect], width) {
            self.password.clear();
            self.reveal = false;
        }
        ui.add_space(18.);
        label(ui, t("Ваше имя в сети", "Your name on this network"), regular(12.5), l.pal.text2);
        ui.add_space(6.);
        let field = Field { hint: t("До 22 символов", "Up to 22 characters"), ..Default::default() };
        text_field(ui, l, Id::new("name"), &mut self.name, width, field);
        limit(&mut self.name, 22);
        let mut ready = !self.name.trim().is_empty();
        if self.mode == 0 {
            ui.add_space(12.);
            label(
                ui,
                t(
                    "Отправьте друзьям код и пароль новой сети. Вы решаете, кого впустить.",
                    "Share the new network’s code and password with friends. You decide who can join.",
                ),
                regular(14.),
                l.pal.text2,
            );
        } else {
            ui.add_space(12.);
            label(ui, t("Код сети Vitro VPN", "Vitro VPN network code"), regular(12.5), l.pal.text2);
            ui.add_space(6.);
            let field = Field { hint: t("12 цифр", "12 digits"), ..Default::default() };
            let (_, code) = text_field(ui, l, Id::new("code"), &mut self.code, width, field);
            limit(&mut self.code, 32);
            let valid = matches!(parse_target(&self.code), Ok(Target::Internet(_)));
            if !valid && !self.code.trim().is_empty() && !code.has_focus() {
                ui.add_space(4.);
                label(
                    ui,
                    t("Проверьте код в окне Vitro VPN у владельца сети.", "Check the code in the host’s Vitro VPN window."),
                    regular(13.),
                    l.pal.bad,
                );
            }
            ui.add_space(12.);
            label(ui, t("Пароль сети", "Network password"), regular(12.5), l.pal.text2);
            ui.add_space(6.);
            let field = Field { password: !self.reveal, trailing: 34., ..Default::default() };
            let (rect, _) = text_field(ui, l, Id::new("password"), &mut self.password, width, field);
            limit(&mut self.password, 128);
            let eye = Rect::from_center_size(rect.right_center() - vec2(24., 0.), vec2(34., 34.));
            let (glyph, hint) = if self.reveal { (icon::EYE_SLASH, tr.hide_pass) } else { (icon::EYE, tr.show_pass) };
            if icon_button_at(ui, l, eye, Id::new("eye"), glyph, hint, false).clicked() {
                self.reveal = !self.reveal;
            }
            ready &= valid && !self.password.trim().is_empty();
        }
        ui.add_space(18.);
        divider(ui, l);
        ui.add_space(14.);
        label(ui, t("Подключайтесь только к тем, кому доверяете", "Only connect with people you trust"), semibold(14.), l.pal.text);
        ui.add_space(5.);
        label(ui, t("Игры и программы участников смогут обращаться к службам, доступным через виртуальный адаптер. Vitro не меняет правила брандмауэра Windows.",
            "Members’ games and apps can reach services exposed on this virtual adapter. Vitro leaves Windows Firewall rules unchanged."), regular(13.5), l.pal.text2);
        ui.add_space(18.);
        if primary_button(ui, l, if self.mode == 0 { create } else { tr.connect }, vec2(width, 46.), ready).clicked() && ready {
            self.reveal = false;
            self.confirm = true;
        }
    }

    fn consent(&mut self, ctx: &Context, l: &Look, lang: Lang) -> Option<Network> {
        let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
        let frame =
            egui::Frame::NONE.inner_margin(22).corner_radius(theme::cr(CARD_RADIUS)).fill(l.pal.popup).stroke(egui::Stroke::new(1_f32, l.pal.rim));
        let modal = egui::Modal::new(Id::new("vpn-relay")).frame(frame).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 94.).clamp(360., 460.));
            label(ui, t("Включить ретранслятор iroh?", "Enable the iroh relay?"), semibold(19.), l.pal.text);
            ui.add_space(12.);
            label(ui, t("Vitro VPN использует внешнюю службу iroh для поиска участников. Если роутер или провайдер мешает прямой связи, зашифрованные пакеты могут идти через общедоступный ретранслятор iroh.",
                "Vitro VPN uses an external iroh service to find peers. If NAT prevents a direct connection, encrypted packets may travel via a shared public iroh relay."), regular(14.), l.pal.text);
            ui.add_space(10.);
            label(ui, t("Маршрут может меняться во время работы. Разрешение действует только для этого сеанса.",
                "The route can change during the session. Your permission applies to this session only."), regular(14.), l.pal.text2);
            ui.add_space(20.);
            ui.horizontal(|ui| {
                let cancel = glass_button(ui, l, None, t("Не сейчас", "Not now"), Tone::Normal).clicked();
                let size = vec2(ui.available_width(), 40.);
                let yes = primary_button(ui, l, t("Включить ретранслятор", "Enable relay"), size, true).clicked();
                (cancel, yes)
            }).inner
        });
        if modal.should_close() || modal.inner.0 {
            self.confirm = false;
            return None;
        }
        if !modal.inner.1 {
            return None;
        }
        self.confirm = false;
        let name = self.name.trim().to_owned();
        if self.mode == 0 {
            Some(Network::host(lang, name))
        } else {
            let Ok(Target::Internet(code)) = parse_target(&self.code) else { return None };
            let password = std::mem::take(&mut self.password);
            Some(Network::join(lang, name, code, password.trim().to_owned()))
        }
    }
}

/// Returns true when the owner asks to delete the network.
fn connection(ui: &mut Ui, l: &Look, lang: Lang, network: &Network, s: &Snapshot, host: bool, reveal: &mut bool) -> bool {
    let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
    let tr = tr(lang);
    if let Some(error) = &s.error {
        label(ui, t("Сеть недоступна", "Network unavailable"), semibold(17.), l.pal.bad);
        ui.add_space(8.);
        label(ui, error, regular(14.), l.pal.text);
        return false;
    }
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(18., 22.), Sense::hover());
        let text = if s.online {
            dot(ui.painter(), rect.center(), l.pal.ok);
            if host {
                t("Сеть открыта", "Network open")
            } else {
                t("Вы в сети", "Connected")
            }
        } else {
            spinner(ui, rect.center(), 7., l.pal.accent);
            if host {
                t("Создаю сеть…", "Creating network…")
            } else {
                tr.connecting
            }
        };
        label(ui, text, semibold(17.), l.pal.text);
    });
    if !s.online {
        if !host {
            ui.add_space(8.);
            label(ui, t("Владелец сети должен разрешить вход.", "The host needs to approve your request."), regular(14.), l.pal.text2);
        }
        return false;
    }
    if let Some(ip) = s.ip {
        ui.add_space(12.);
        ui.horizontal(|ui| {
            label(ui, t("Ваш виртуальный IP", "Your virtual IP"), regular(13.), l.pal.text2);
            copy_value(ui, l, lang, "ip", &ip.to_string(), false);
        });
    }
    if host {
        if let (Some(code), Some(password)) = (&s.code, &s.password) {
            ui.add_space(14.);
            divider(ui, l);
            ui.add_space(14.);
            caption(ui, l, t("Доступ к сети", "Network access"));
            ui.add_space(9.);
            ui.horizontal(|ui| {
                label(ui, t("Код сети", "Network code"), regular(13.), l.pal.text2);
                copy_value(ui, l, lang, "code", &crate::home::pretty(code), false);
            });
            ui.add_space(5.);
            ui.horizontal(|ui| {
                label(ui, tr.password, regular(13.), l.pal.text2);
                copy_value(ui, l, lang, "password", password, !*reveal);
                let (glyph, hint) = if *reveal { (icon::EYE_SLASH, tr.hide_pass) } else { (icon::EYE, tr.show_pass) };
                if icon_button(ui, l, glyph, 32., hint, false).clicked() {
                    *reveal = !*reveal;
                }
            });
            ui.add_space(8.);
            label(
                ui,
                t("Отправьте эти данные друзьям и подтвердите их вход здесь.", "Send these details to friends, then approve their requests here."),
                regular(13.),
                l.pal.text2,
            );
        }
        if !s.pending.is_empty() {
            ui.add_space(18.);
            caption(ui, l, t("Запросы на вход", "Join requests"));
            for (id, name) in &s.pending {
                ui.add_space(8.);
                ui.push_id(("request", id), |ui| {
                    ui.horizontal(|ui| {
                        // A request arriving under a moving pointer must not be approved by a stray click.
                        let request = ui.id();
                        let first = ui.ctx().data_mut(|data| *data.get_temp_mut_or_insert_with(request, Instant::now));
                        let ready = first.elapsed() >= Duration::from_millis(700);
                        member_name(ui, l, name, 238.);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if primary_button(ui, l, tr.allow, vec2(114., 36.), ready).clicked() && ready {
                                network.answer(*id, true);
                            }
                            if glass_button(ui, l, None, tr.decline, Tone::Normal).clicked() {
                                network.answer(*id, false);
                            }
                        });
                    });
                });
            }
        }
    }
    ui.add_space(16.);
    divider(ui, l);
    ui.add_space(14.);
    caption(ui, l, &format!("{}  ·  {}", t("Участники", "Members"), s.members.len()));
    for (last, name) in &s.members {
        let me = s.ip.is_some_and(|ip| ip.octets()[3] == *last);
        let removable = host && *last != 1 && !me;
        let title = if me {
            format!("{name}  ·  {}", t("вы", "you"))
        } else if *last == 1 {
            format!("{name}  ·  {}", t("владелец", "host"))
        } else {
            name.clone()
        };
        ui.add_space(7.);
        ui.push_id(("member", last), |ui| {
            ui.horizontal(|ui| {
                member_name(ui, l, &title, if removable { 255. } else { 170. });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if removable && glass_button(ui, l, None, tr.remove, Tone::Danger).clicked() {
                        network.remove(*last);
                    }
                    if let Some(ip) = s.ip {
                        let mut octets = ip.octets();
                        octets[3] = *last;
                        copy_value(ui, l, lang, "member-ip", &std::net::Ipv4Addr::from(octets).to_string(), false);
                    }
                });
            });
        });
    }
    if !host {
        return false;
    }
    // The network lives as long as this window keeps it. Its owner can
    // delete it here at any time.
    ui.add_space(16.);
    divider(ui, l);
    ui.add_space(14.);
    label(
        ui,
        t(
            "Сеть существует, пока она открыта в этом окне. Если она больше не нужна, удалите её.",
            "The network exists while it is open in this window. Delete it when you no longer need it.",
        ),
        regular(13.),
        l.pal.text2,
    );
    ui.add_space(8.);
    glass_button(ui, l, Some(icon::TRASH), t("Удалить сеть", "Delete network"), Tone::Danger).clicked()
}

fn member_name(ui: &mut Ui, l: &Look, name: &str, reserve: f32) {
    let text = egui::RichText::new(name).font(semibold(14.)).color(l.pal.text);
    let size = vec2((ui.available_width() - reserve).max(64.), 34.);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        ui.add(egui::Label::new(text).truncate()).on_hover_text(name);
    });
}

fn copy_value(ui: &mut Ui, l: &Look, lang: Lang, key: &str, value: &str, hidden: bool) {
    let tr = tr(lang);
    let id = ui.id().with(key);
    let copied = ui.ctx().data(|data| data.get_temp::<Instant>(id)).is_some_and(|at| at.elapsed() < Duration::from_millis(1400));
    let (glyph, hint) = if copied { (icon::CHECK, tr.copied) } else { (icon::COPY, tr.copy) };
    let text = if hidden { "••••••••••••••••" } else { value };
    if small_button(ui, l, Some(glyph), text).on_hover_text(hint).clicked() {
        ui.ctx().copy_text(value.to_owned());
        ui.ctx().data_mut(|data| data.insert_temp(id, Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Shape};

    #[test]
    fn the_owner_deletes_an_open_network_after_one_question() {
        let ctx = Context::default();
        theme::apply_style(&ctx);
        theme::install_fonts(&ctx);
        let look = Look { pal: Pal::dark(), tex: Tex::new(&ctx) };
        theme::apply_visuals(&ctx, &look.pal);
        let open = |last: u8| {
            Network::preset(Snapshot {
                online: true,
                ip: Some(std::net::Ipv4Addr::new(10, 201, 7, last)),
                code: Some("123456789012".into()),
                password: Some("secret".into()),
                members: vec![(1, "Owner".into()), (2, "Friend".into())],
                ..Default::default()
            })
        };
        let mut window = Window { lang: Lang::Ru, look, form: Form::default(), network: Some(open(1)), confirm_delete: false, deleted: None };
        let frame = |w: &mut Window, events| {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(600., 900.)));
            ctx.run(RawInput { screen_rect, events, ..Default::default() }, |ctx| w.draw(ctx))
        };
        // The middle of every text that reads `text`, in the order of drawing.
        let places = |w: &mut Window, text: &str| -> Vec<Pos2> {
            frame(w, vec![]);
            let shapes = frame(w, vec![]).shapes;
            let middle = |s: &egui::epaint::ClippedShape| match &s.shape {
                Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
                _ => None,
            };
            shapes.iter().filter_map(middle).collect()
        };
        let click = |w: &mut Window, pos: Pos2| {
            frame(w, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(w, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
        };
        // Two buttons ask for it: at the top and under the list of members.
        let asks = places(&mut window, "Удалить сеть");
        assert_eq!(asks.len(), 2);
        click(&mut window, asks[1]);
        assert!(window.confirm_delete && window.network.is_some());
        // The question names the number of members, and "Отмена" keeps the network.
        assert_eq!(places(&mut window, "Сейчас в сети участников: 2.").len(), 1);
        let cancel = places(&mut window, "Отмена");
        click(&mut window, cancel[0]);
        assert!(!window.confirm_delete && window.network.is_some());
        // The button at the top, then the button of the question.
        click(&mut window, asks[0]);
        assert!(window.confirm_delete && window.network.is_some());
        let all = places(&mut window, "Удалить сеть");
        assert_eq!(all.len(), 3);
        click(&mut window, all[2]);
        assert!(window.network.is_none() && window.deleted.is_some() && !window.confirm_delete);
        // The form is back and tells what happened.
        assert_eq!(places(&mut window, "Сеть удалена. Её код и пароль больше не действуют, адаптер убран из Windows.").len(), 1);
        assert_eq!(places(&mut window, "Создать сеть").len(), 2);
        // A guest leaves without a question and cannot delete the network.
        window.form.mode = 1;
        window.network = Some(open(2));
        assert!(places(&mut window, "Удалить сеть").is_empty());
        let leave = places(&mut window, "Отключиться");
        assert_eq!(leave.len(), 1);
        click(&mut window, leave[0]);
        assert!(window.network.is_none() && window.deleted.is_none());
    }
}
