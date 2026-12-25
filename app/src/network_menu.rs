//! Route selection is a preference, never a permission to contact a relay.
use crate::config::Lang;
use crate::i18n::Tr;
use crate::service::{routes, Network, Shown, Status};
use crate::theme::{self, regular, semibold, Look};
use crate::widgets::*;
use egui::{vec2, Context, Id, Ui};
use vitro_core::internet::Status as Online;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    Direct,
    Relay,
    Service,
    Lan,
    Radmin,
    Vpn,
    V4,
    V6,
    Specific(Shown),
}

fn base(r: &Shown) -> Method {
    match r {
        Shown::Adapter(Network::Physical, _) => Method::Lan,
        Shown::Adapter(Network::Radmin, _) => Method::Radmin,
        Shown::Adapter(Network::Vitro, _) => Method::Vpn,
        Shown::Adapter(Network::Other, _) => Method::Specific(r.clone()),
        Shown::V6(_) => Method::V6,
        Shown::Internet(_) => Method::V4,
        Shown::Auto(_) => Method::Relay,
        _ => Method::Direct,
    }
}

impl Method {
    pub fn resolve(&self, s: &Status, online: Option<Online>) -> Option<Shown> {
        match self {
            Self::Direct => Some(crate::direct::best(s)),
            Self::Relay => Some(Shown::Auto(online.unwrap_or(Online::Waiting))),
            Self::Service => routes(s).into_iter().next(),
            Self::Specific(r) => routes(s).into_iter().find(|x| match (x, r) {
                (Shown::Adapter(a, old), Shown::Adapter(b, new)) => a == b && old.ip() == new.ip(),
                (Shown::V6(a), Shown::V6(b)) => a.ip() == b.ip() && a.scope_id() == b.scope_id(),
                _ => x == r,
            }),
            _ => routes(s).into_iter().find(|r| &base(r) == self),
        }
    }
    fn title(&self, tr: &Tr, ru: bool) -> String {
        match self {
            Self::Direct => tr.direct_item,
            Self::Relay => {
                if ru {
                    "Авто-P2P · через службу iroh"
                } else {
                    "Auto-P2P · through the iroh service"
                }
            }
            Self::Service => tr.direct_service,
            Self::Lan => tr.net_lan,
            Self::Vpn => "Vitro VPN",
            Self::Radmin => "Radmin VPN",
            Self::V4 => {
                if ru {
                    "Интернет напрямую · IPv4"
                } else {
                    "Direct Internet · IPv4"
                }
            }
            Self::V6 => tr.net_ipv6,
            Self::Specific(r) => return crate::home::route_label(tr, r),
        }
        .to_owned()
    }
    pub fn unavailable(&self, ru: bool) -> &'static str {
        match (self, ru) {
            (Self::Radmin, true) => "Адаптер Radmin VPN не найден. Подключитесь к общей сети в Radmin VPN.",
            (Self::Radmin, false) => "Radmin VPN adapter not found. Join the same network in Radmin VPN.",
            (Self::Vpn, true) => "Сначала создайте сеть Vitro VPN или войдите в сеть друга.",
            (Self::Vpn, false) => "Create or join a Vitro VPN network first.",
            (Self::V6, true) => "Публичный адрес IPv6 пока не найден.",
            (Self::V6, false) => "No public IPv6 address found yet.",
            (Self::V4, true) => "Входящий порт IPv4 из интернета пока не найден.",
            (Self::V4, false) => "No inbound Internet port on IPv4 found yet.",
            (_, true) => "Нет доступного адреса для этой сети.",
            (_, false) => "No address is available on this network.",
        }
    }
}

fn choices(s: &Status, service: bool) -> Vec<Method> {
    let mut list = vec![Method::Direct, Method::Relay, Method::Lan, Method::Radmin, Method::Vpn, Method::V4, Method::V6];
    if service {
        list.push(Method::Service);
    }
    let mut seen = Vec::new();
    for r in routes(s) {
        let kind = base(&r);
        if matches!(kind, Method::Specific(_)) || seen.contains(&kind) {
            list.push(Method::Specific(r));
        }
        seen.push(kind);
    }
    list
}

pub fn select(ui: &mut Ui, l: &Look, lang: Lang, method: &Method, status: &Status, service: bool, width: f32) -> Option<Method> {
    let tr = crate::i18n::tr(lang);
    let ru = lang == Lang::Ru;
    let list = choices(status, service);
    let current_method = match method {
        Method::Specific(_) => method.resolve(status, None).map(Method::Specific).unwrap_or_else(|| method.clone()),
        _ => method.clone(),
    };
    let current = list.iter().position(|m| m == &current_method);
    let names: Vec<_> = list.iter().map(|m| m.title(tr, ru)).collect();
    let labels: Vec<_> = names.iter().map(String::as_str).collect();
    let i = glass_select(ui, l, "direct-network", &current_method.title(tr, ru), &labels, current, width, 32.)?;
    if Some(i) == current {
        return None;
    }
    list.get(i).cloned()
}

pub enum Consent {
    /// `always`: Auto-P2P stays on for good, with one and the same code.
    Listen {
        always: bool,
    },
    CreateRoom,
    Room,
    /// `always`: the relay is allowed for this code from now on.
    Dial {
        input: String,
        mode: usize,
        password: String,
        remember: bool,
        saved: bool,
        always: bool,
    },
}

pub fn confirm(ctx: &Context, l: &Look, lang: Lang, intent: &mut Consent) -> Option<bool> {
    let t = |ru: &'static str, en: &'static str| if lang == Lang::Ru { ru } else { en };
    let cause = match intent {
        Consent::Dial { .. } => {
            t("Для этого интернет-кода нужен поиск через iroh. Разрешить его?", "This Internet code requires iroh discovery. Allow it?")
        }
        Consent::CreateRoom | Consent::Room => t(
            "У комнаты появится отдельный интернет-код. Передайте гостям этот код и пароль комнаты.",
            "The room will get a separate Internet code. Give guests this code and the room password.",
        ),
        Consent::Listen { .. } => t(
            "Для приёма через интернет Vitro выдаст 12-значный код. Передайте другу новый код и пароль.",
            "Vitro will provide a 12-digit Internet code. Give your friend the new code and password.",
        ),
    };
    let about = t(
        "Внешняя служба iroh помогает найти друг друга. Зашифрованный трафик может идти через её ретранслятор. При возможности Vitro перейдёт на прямую связь.",
        "The external iroh service helps peers find each other. Encrypted traffic can use its relay. Vitro switches to a direct path when available.",
    );
    // How long the permission holds is the person's to say, with a tick.
    let lasting = match intent {
        Consent::Listen { always } => Some((
            always,
            t("Постоянный код: не выключать после сеанса", "Permanent code: keep it on after the session"),
            t(
                "Код останется тем же и после перезапуска. Разрешение действует, пока включён «Постоянный код».",
                "The code stays the same, also after a restart. The permission holds while “Permanent code” is on.",
            ),
        )),
        Consent::Dial { always, mode: 0, .. } => Some((
            always,
            t("Больше не спрашивать для этого кода", "Do not ask again for this code"),
            t(
                "Разрешение действует, пока этот компьютер есть в списке недавних.",
                "The permission holds while this computer is in the list of recent ones.",
            ),
        )),
        _ => None,
    };
    let mut scope = t("Разрешение действует только на этот сеанс.", "Permission is for this session only.");
    let frame =
        egui::Frame::NONE.inner_margin(22).corner_radius(theme::cr(CARD_RADIUS)).fill(l.pal.popup).stroke(egui::Stroke::new(1_f32, l.pal.rim));
    let result = egui::Modal::new(Id::new("relay-consent")).frame(frame).show(ctx, |ui| {
        ui.set_width((ctx.screen_rect().width() - 94.).clamp(330., 460.));
        label(ui, t("Включить ретранслятор?", "Enable the relay?"), semibold(20.), l.pal.text);
        ui.add_space(12.);
        label(ui, cause, regular(14.), l.pal.text);
        ui.add_space(10.);
        label(ui, about, regular(14.), l.pal.text2);
        if let Some((always, tick, holds)) = lasting {
            ui.add_space(14.);
            checkbox(ui, l, always, tick);
            if *always {
                scope = holds;
            }
        }
        ui.add_space(10.);
        label(ui, scope, regular(13.), l.pal.text2);
        ui.add_space(19.);
        ui.horizontal(|ui| {
            let no = glass_button(ui, l, None, t("Не сейчас", "Not now"), Tone::Normal).clicked();
            let yes = primary_button(ui, l, t("Включить ретранслятор", "Enable relay"), vec2(ui.available_width(), 40.), true).clicked();
            (no, yes)
        })
        .inner
    });
    if result.should_close() || result.inner.0 {
        Some(false)
    } else if result.inner.1 {
        Some(true)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};
    use std::cell::RefCell;

    // Exercise the actual modal and its hit testing, without an App or any
    // network backend. Only the caller of confirm can act on its decision.
    fn consent_dialog(lang: Lang, intent: &RefCell<Consent>) -> impl Fn(Vec<Event>) -> (Option<bool>, egui::FullOutput) + '_ {
        let ctx = Context::default();
        let pal = if lang == Lang::Ru { theme::Pal::dark() } else { theme::Pal::light() };
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx);
        theme::apply_visuals(&ctx, &pal);
        let look = Look { pal, tex: theme::Tex::new(&ctx) };
        move |events| {
            let mut decision = None;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(760., 540.)));
            let out = ctx.run(RawInput { screen_rect, events, ..Default::default() }, |ctx| {
                decision = decision.or(confirm(ctx, &look, lang, &mut intent.borrow_mut()));
            });
            (decision, out)
        }
    }

    fn click_dialog(frame: &impl Fn(Vec<Event>) -> (Option<bool>, egui::FullOutput), pos: Pos2) -> Option<bool> {
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        assert_eq!(frame(vec![Event::PointerMoved(pos)]).0, None);
        assert_eq!(frame(vec![button(true)]).0, None);
        frame(vec![button(false)]).0
    }

    fn place_of(out: &egui::FullOutput, text: &str) -> Option<Pos2> {
        out.shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        })
    }

    fn dial(mode: usize) -> Consent {
        Consent::Dial { input: "example".into(), mode, password: "test-secret".into(), remember: true, saved: false, always: false }
    }

    fn always(intent: &RefCell<Consent>) -> bool {
        matches!(&*intent.borrow(), Consent::Listen { always: true } | Consent::Dial { always: true, .. })
    }

    #[test]
    fn a_lasting_permission_takes_its_own_tick() {
        let (listen_ru, listen_en) = ("Постоянный код: не выключать после сеанса", "Permanent code: keep it on after the session");
        let (dial_ru, dial_en) = ("Больше не спрашивать для этого кода", "Do not ask again for this code");
        for (lang, listen, ask, yes) in [(Lang::Ru, listen_ru, dial_ru, "Включить ретранслятор"), (Lang::En, listen_en, dial_en, "Enable relay")]
        {
            for (intent, tick) in [(Consent::Listen { always: false }, listen), (dial(0), ask)] {
                let intent = RefCell::new(intent);
                let frame = consent_dialog(lang, &intent);
                frame(vec![]);
                frame(vec![]);
                // The tick decides nothing yet and can be taken back.
                for expected in [true, false, true] {
                    let at = place_of(&frame(vec![]).1, tick).expect("a visible box to tick");
                    assert_eq!(click_dialog(&frame, at), None);
                    assert_eq!(always(&intent), expected);
                    // The dialog grows with its text and centres itself again.
                    frame(vec![]);
                    frame(vec![]);
                }
                let at = place_of(&frame(vec![]).1, yes).unwrap();
                assert_eq!(click_dialog(&frame, at), Some(true));
                assert!(always(&intent));
            }
            // A room has a code of its own every time, and showing one's own
            // screen is always a decision for the moment.
            for intent in [Consent::Room, Consent::CreateRoom, dial(1), dial(2)] {
                let intent = RefCell::new(intent);
                let frame = consent_dialog(lang, &intent);
                frame(vec![]);
                let out = frame(vec![]).1;
                assert!(place_of(&out, listen).is_none() && place_of(&out, ask).is_none());
            }
        }
    }

    #[test]
    fn relay_consent_requires_the_explicit_button_for_every_intent() {
        for (lang, yes, no) in [(Lang::Ru, "Включить ретранслятор", "Не сейчас"), (Lang::En, "Enable relay", "Not now")] {
            for intent in [Consent::Listen { always: false }, Consent::Listen { always: true }, Consent::CreateRoom, Consent::Room, dial(0)] {
                let intent = RefCell::new(intent);
                let frame = consent_dialog(lang, &intent);
                // The first pass measures the area before egui centers it.
                assert_eq!(frame(vec![]).0, None);
                assert_eq!(frame(vec![]).0, None);
                for (label, expected) in [(no, false), (yes, true)] {
                    let (decision, out) = frame(vec![]);
                    assert_eq!(decision, None);
                    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text().contains("test-secret"))));
                    let pos = place_of(&out, label);
                    assert_eq!(click_dialog(&frame, pos.expect("visible consent button")), Some(expected), "{label}");
                }
                assert_eq!(frame(vec![]).0, None, "consent must not carry over");
            }
        }
    }

    #[test]
    fn relay_consent_escape_and_backdrop_both_decline() {
        let intent = RefCell::new(Consent::Room);
        let frame = consent_dialog(Lang::Ru, &intent);
        assert_eq!(frame(vec![]).0, None);
        assert_eq!(frame(vec![]).0, None);
        assert_eq!(click_dialog(&frame, pos2(12., 12.)), Some(false));
        assert_eq!(frame(vec![]).0, None);
        let escape = |pressed| Event::Key { key: Key::Escape, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(frame(vec![escape(true), escape(false)]).0, Some(false));
        assert_eq!(frame(vec![]).0, None);
    }

    #[test]
    fn room_adapter_selection_uses_the_new_port() {
        let mut s = Status { port: Some(48000), ..Default::default() };
        let ip = "172.20.4.1".parse().unwrap();
        s.adapters.push(crate::service::Adapter { kind: Network::Other, ip });
        let selected = Method::Specific(Shown::Adapter(Network::Other, std::net::SocketAddrV4::new(ip, 47047)));
        assert_eq!(selected.resolve(&s, None), Some(Shown::Adapter(Network::Other, std::net::SocketAddrV4::new(ip, 48000))));
    }
    #[test]
    fn unavailable_choices_never_show_the_private_code() {
        let mut s = Status { port: Some(47047), ..Default::default() };
        s.adapters.push(crate::service::Adapter { kind: Network::Physical, ip: "192.168.1.9".parse().unwrap() });
        let all = choices(&s, false);
        for m in [Method::Radmin, Method::Vpn, Method::V4, Method::V6] {
            assert!(all.contains(&m));
            assert!(m.resolve(&s, None).is_none());
        }
        assert!(matches!(Method::Relay.resolve(&s, None), Some(Shown::Auto(Online::Waiting))));
        assert_eq!(Method::Direct.resolve(&s, None), Method::Lan.resolve(&s, None));
        assert!(!all.contains(&Method::Service));
    }
}
