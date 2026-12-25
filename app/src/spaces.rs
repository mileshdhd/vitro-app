//! The host grants a specific top-level window to each participant.
//! A separate, explicit handover is needed for another member to type.
use crate::app::{App, NoticeKind};
use crate::config::Lang;
use crate::network_menu::{self, Consent, Method};
use crate::service::{Network, Service, Shown};
use crate::theme::{self, regular, semibold, Look, UV01};
use crate::widgets::*;
use egui::{pos2, vec2, Align, Align2, Color32, Context, Event, Layout, Pos2, Rect, Sense, Ui, UiBuilder};
use egui_phosphor::regular as icon;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vitro_core::internet::{Internet, Status};
use vitro_core::{
    meeting::{self, Marks, Patch, Remote},
    msg::Msg,
    room::{self, Command, Picture, Room, Snapshot},
    session::Conn,
};

enum Mode {
    Host(Arc<Room>, String),
    Guest(Remote),
}

pub struct Workspace {
    #[cfg(windows)]
    windows: crate::native_window::Windows,
    // The standing permission for guests to work in any open window.
    #[cfg(windows)]
    access: Option<crate::native_window::OpenAccess>,
    #[cfg(windows)]
    access_open: bool,
    mode: Mode,
    // A separate local listener exists only for an explicitly created room
    // when the desktop port belongs to VitroService.
    local_room: Option<Service>,
    room_net: Option<Internet>,
    method: Method,
    temporary_direct: bool,
    texture: Option<egui::TextureHandle>,
    shown: Option<(u64, u64)>,
    // The picture that the texture of the owner's window shows now. The next
    // picture is compared with it, and only what differs is drawn anew.
    preview: Option<Arc<Picture>>,
    // Wakes the owner's window when something in the room is new.
    watch: Option<Watch>,
    pointer: Option<(u16, u16)>,
    focused: bool,
    edit_target: Option<(u64, bool)>,
    modifiers: [bool; 2],
    pressed: [bool; 3],
    // The part of a wheel notch that is not sent yet.
    wheel: egui::Vec2,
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
    // The menu of the phantom was drawn in the last frame.
    ghost_listed: bool,
    opacity: u8,
    // The enlarged working surface. `wide` hides the panels of the room,
    // `zoom` enlarges the picture over the size that fits (1.0), and `pan`
    // is the place of the view in the enlarged picture, 0 to 1 on each axis.
    wide: bool,
    zoom: f32,
    pan: egui::Vec2,
    // Where the stage drew the picture in this frame: all of it, and the
    // part that is on the screen.
    picture: Option<(Rect, Rect)>,
    // Files of this computer that are dropped on the picture: where the
    // mouse holds them, a word about the last drop, and since when none of
    // the files that were sent is on its way.
    drop_at: Option<Pos2>,
    drop_note: Option<(&'static str, Instant)>,
    sent_quiet: Option<Instant>,
    // The view of the picture as the stage drew it last.
    #[cfg(test)]
    view: Rect,
}

/// The place in the picture, as the room counts it, of a point of the window.
/// `None` for a point that is not on the part of the picture that is shown.
fn drop_place(at: Option<Pos2>, rect: Rect, seen: Rect) -> Option<(u16, u16)> {
    let at = at.filter(|p| seen.contains(*p) && rect.width() > 0. && rect.height() > 0.)?;
    let part = |value: f32, from: f32, extent: f32| (((value - from) / extent).clamp(0., 1.) * 65535.).round() as u16;
    Some((part(at.x, rect.left(), rect.width()), part(at.y, rect.top(), rect.height())))
}

/// Why files cannot go to the window that a guest looks at, if they cannot.
fn drop_refusal(lang: Lang, host_takes_files: bool, picture: bool, may_operate: bool) -> Option<&'static str> {
    let t = |ru, en| translated(lang, ru, en);
    if !host_takes_files {
        Some(t(
            "У владельца комнаты Vitro 0.10: он не принимает файлы. Нужна версия 0.11.",
            "The owner of the room runs Vitro 0.10, which takes no files. Version 0.11 is needed.",
        ))
    } else if !picture {
        Some(t("Сначала откройте окно программы.", "Open a program window first."))
    } else if !may_operate {
        Some(t("Файлы принимает только окно, которым управляете вы.", "Only a window that you control takes files."))
    } else {
        None
    }
}

/// What becomes of the things that were dropped on the room window.
#[derive(Debug, PartialEq)]
enum Dropped {
    /// These files go to the owner's computer, for this place in the
    /// picture. The word is for the person if something stays behind.
    Send((u16, u16), Vec<std::path::PathBuf>, Option<&'static str>),
    /// Nothing goes, and this is why.
    Nothing(&'static str),
}

fn dropped_plan(lang: Lang, refusal: Option<&'static str>, place: Option<(u16, u16)>, dropped: &[std::path::PathBuf]) -> Dropped {
    let t = |ru, en| translated(lang, ru, en);
    if let Some(why) = refusal {
        return Dropped::Nothing(why);
    }
    let mut files: Vec<std::path::PathBuf> = dropped.iter().filter(|p| p.is_file()).cloned().collect();
    if files.is_empty() {
        return Dropped::Nothing(t(
            "Папки не отправляются. Бросьте файлы или архив папки.",
            "Folders are not sent. Drop files, or the folder as an archive.",
        ));
    }
    let Some(place) = place else {
        return Dropped::Nothing(t("Бросьте файлы на картинку окна программы.", "Drop the files on the picture of the program window."));
    };
    let note = if files.len() > meeting::MAX_DROP {
        files.truncate(meeting::MAX_DROP);
        Some(t("За один раз уходят 32 файла. Остальные бросьте ещё раз.", "32 files go at a time. Drop the others again."))
    } else if files.len() < dropped.len() {
        Some(t("Папки не отправлены, отправлены только файлы.", "The folders were not sent, only the files."))
    } else {
        None
    };
    Dropped::Send(place, files, note)
}

/// A text of at most `most` characters: the start and the end stay.
fn shortened(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_owned();
    }
    let end = (most - 1) * 2 / 3;
    text.chars().take(most - 1 - end).chain(['…']).chain(text.chars().skip(count - end)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SentTone {
    /// A file is on its way.
    Busy,
    /// The program in the window was given every file.
    Good,
    /// The person has to know something: where a file lies, or that it did not go.
    Warn,
}

/// What a guest is told about the files that were dropped on the window.
fn sent_summary(lang: Lang, list: &[meeting::Sending]) -> (String, SentTone) {
    use meeting::Sent;
    let ru = lang == Lang::Ru;
    let of = |state: Sent| -> (usize, String) {
        let names: Vec<&str> = list.iter().filter(|f| f.state == state).map(|f| f.name.as_str()).collect();
        let mut text = names.iter().take(3).map(|n| format!("«{}»", shortened(n, 30))).collect::<Vec<_>>().join(", ");
        if names.len() > 3 {
            let more = names.len() - 3;
            text += &if ru { format!(" и ещё {more}") } else { format!(" and {more} more") };
        }
        (names.len(), text)
    };
    let running = list.iter().filter(|f| f.state == Sent::Running).count();
    if running > 0 {
        let (all, have) = list
            .iter()
            .fold((0u64, 0u64), |(all, have), f| (all + f.size, have + if f.state == Sent::Running { f.have.min(f.size) } else { f.size }));
        let percent = if all == 0 { 0 } else { have * 100 / all };
        let (now, count) = (list.len() - running + 1, list.len());
        let text = if ru {
            format!("Отправка на компьютер владельца: файл {now} из {count}, {percent} %")
        } else {
            format!("Sending to the owner's computer: file {now} of {count}, {percent} %")
        };
        return (text, SentTone::Busy);
    }
    let ((given, given_names), (kept, _), (refused, _), (failed, failed_names)) =
        (of(Sent::Given), of(Sent::Kept), of(Sent::Refused), of(Sent::Failed));
    let mut parts = Vec::new();
    if given > 0 {
        parts.push(if ru {
            format!("Программа в окне получила: {given_names}.")
        } else {
            format!("The program in the window was given: {given_names}.")
        });
    }
    if kept > 0 {
        let place = list.iter().find(|f| f.state == Sent::Kept).map(|f| shortened(&f.place, 72)).unwrap_or_default();
        let more = match (kept - 1, ru) {
            (0, _) => String::new(),
            (n, true) => format!(" и ещё {n} рядом"),
            (n, false) => format!(" and {n} more beside it"),
        };
        parts.push(if ru {
            format!("Сохранено на компьютере владельца: {place}{more}. Программа в этом месте окна не берёт брошенные файлы.")
        } else {
            format!("Saved on the owner's computer: {place}{more}. The program takes no dropped files at this place of its window.")
        });
    }
    if refused > 0 {
        parts.push(
            translated(
                lang,
                "Владелец не принимает файлы: приём файлов выключен в его настройках Vitro.",
                "The owner takes no files: receiving files is off in the owner's Vitro settings.",
            )
            .to_owned(),
        );
    }
    if failed > 0 {
        parts.push(if ru {
            format!("Не удалось отправить: {failed_names}.")
        } else {
            format!("Could not be sent: {failed_names}.")
        });
    }
    (parts.join(" "), if kept + refused + failed == 0 { SentTone::Good } else { SentTone::Warn })
}

/// The steps of the picture's enlargement. 1.0 shows the whole window.
const ZOOMS: [f32; 7] = [1., 1.25, 1.5, 2., 2.5, 3., 4.];
/// The width of a bar that moves an enlarged picture.
const PAN_BAR: f32 = 12.;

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

/// Asks the owner's window to draw again when a space has a new picture, a
/// guest acts or the list of members changes. The window draws what is new
/// at once and does not ask on a clock.
struct Watch(Arc<AtomicBool>);

impl Watch {
    fn start(room: Arc<Room>, notify: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("vitro-room-watch".into())
            .spawn(move || {
                let mut seen = 0;
                let mut shown = None;
                while !flag.load(Ordering::Acquire) && !room.stopped() {
                    if !room::wait_change(&mut seen, Duration::from_millis(200)) {
                        continue;
                    }
                    // Most changes in a room are pictures of other spaces.
                    // Only what the owner's window shows is a reason to draw.
                    let state = room.snapshot(room.owner());
                    let picture = state.as_ref().and_then(|s| room.frame(room.owner(), s.revision)).map(|f| f.seq);
                    let ghost = state.as_ref().and_then(|s| room.ghost_frame(room.owner(), s.revision)).map(|f| f.seq);
                    let now = Some((state, picture, ghost));
                    if now != shown {
                        shown = now;
                        notify();
                    }
                    // Not more often than a screen shows pictures.
                    std::thread::sleep(Duration::from_millis(4));
                }
                notify();
            })
            .ok()?;
        Some(Self(stop))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn image(part: &Patch) -> egui::ColorImage {
    let pixels = part.rgba.chunks_exact(4).map(|p| Color32::from_rgb(p[0], p[1], p[2])).collect();
    egui::ColorImage { size: [part.width, part.height], pixels }
}

// Brings the texture of a space up to date. `whole` holds one part with the
// complete picture; otherwise the parts replace what changed in place.
fn draw_parts(ui: &Ui, slot: &mut Option<egui::TextureHandle>, whole: bool, parts: &[Patch]) {
    let options = egui::TextureOptions::LINEAR;
    for part in parts {
        match slot {
            Some(tx) if !whole => tx.set_partial([part.x, part.y], image(part), options),
            Some(tx) => tx.set(image(part), options),
            None if whole => *slot = Some(ui.ctx().load_texture("space", image(part), options)),
            None => {}
        }
    }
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

// The owner's switch for the standing permission. Returns false when the
// dialog is to close.
#[cfg(windows)]
fn access_dialog(
    ctx: &Context,
    l: &Look,
    lang: Lang,
    room: &Room,
    s: &Snapshot,
    access: &crate::native_window::OpenAccess,
    remembered: &mut bool,
) -> bool {
    let t = |ru, en| translated(lang, ru, en);
    let mut open = true;
    let frame = egui::Frame::NONE
        .inner_margin(20)
        .corner_radius(theme::cr(CARD_RADIUS))
        .fill(l.pal.popup)
        .stroke(egui::Stroke::new(1.0_f32, l.pal.rim))
        .shadow(egui::epaint::Shadow { offset: [0, 12], blur: 40, spread: 0, color: l.pal.shadow });
    let modal = egui::Modal::new(egui::Id::new("open-access"))
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(if l.pal.dark > 0.5 { 122 } else { 60 }))
        .show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 85.).clamp(315., 525.));
            ui.horizontal(|ui| {
                label(ui, icon::LOCK_OPEN, theme::icons(22.), l.pal.accent);
                label(ui, t("Полный доступ для гостей", "Full access for guests"), semibold(19.), l.pal.text);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, l, icon::X, 32., t("Закрыть", "Close"), true).clicked() {
                        open = false;
                    }
                });
            });
            ui.add_space(12.);
            label(
                ui,
                t(
                    "Гость видит слева список ваших открытых окон, сам выбирает любое и переключается между ними. Разрешать каждое окно отдельно не нужно. Новые окна попадают в список сами.",
                    "A guest sees a list of your open windows, chooses any of them and switches between them. There is no approval for each window. New windows join the list by themselves.",
                ),
                regular(14.),
                l.pal.text2,
            );
            ui.add_space(8.);
            label(
                ui,
                t(
                    "Только для людей, которым вы полностью доверяете. Гость действует в окне от вашего имени: почта, мессенджеры, файлы, вкладки браузера с вашими входами. Открытый терминал или менеджер паролей даст ему доступ ко всему компьютеру: закройте их заранее.",
                    "Only for people you trust completely. A guest acts in a window as you: mail, messengers, files, browser tabs with your sign-ins. An open terminal or password manager gives access to the whole computer: close them first.",
                ),
                regular(13.),
                l.pal.warn,
            );
            ui.add_space(12.);
            let mut on = access.enabled();
            ui.horizontal(|ui| {
                toggle(ui, l, &mut on);
                label(
                    ui,
                    if on { t("Включён для этой и следующих комнат", "On for this room and the next ones") } else { t("Выключен", "Off") },
                    semibold(14.),
                    l.pal.text,
                );
            });
            if on != access.enabled() {
                access.set(on);
                *remembered = on;
            }
            if on {
                ui.add_space(10.);
                divider(ui, l);
                ui.add_space(8.);
                let guests: Vec<_> = s.people.iter().filter(|p| p.id != s.me).collect();
                if guests.is_empty() {
                    label(ui, t("Гости появятся здесь после входа в комнату.", "Guests appear here once they join."), regular(13.), l.pal.text2);
                }
                for p in guests {
                    let offered = room.programs(p.id).iter().filter(|program| program.window).count();
                    let mut allowed = !access.barred(p.id);
                    ui.horizontal(|ui| {
                        if toggle(ui, l, &mut allowed).changed() {
                            access.bar(p.id, !allowed);
                        }
                        label(ui, &p.name, semibold(14.), l.pal.text);
                        let (note, ink) = if !allowed {
                            (t("нет доступа", "no access").to_owned(), l.pal.text2)
                        } else if offered > 0 && !room.modern(p.id) {
                            (
                                if lang == Lang::Ru {
                                    format!("окон: {offered}. У гостя версия 0.10, она показывает не больше 6")
                                } else {
                                    format!("{offered} windows. This guest has version 0.10, which shows 6 at most")
                                },
                                l.pal.warn,
                            )
                        } else if offered > 0 {
                            (if lang == Lang::Ru { format!("окон в списке: {offered}") } else { format!("{offered} windows listed") }, l.pal.ok)
                        } else if p.assigned {
                            (
                                t("сначала отключите окно, которое назначено гостю", "first release the window assigned to this guest").to_owned(),
                                l.pal.warn,
                            )
                        } else {
                            (t("ищем открытые окна…", "looking for open windows…").to_owned(), l.pal.text2)
                        };
                        label(ui, &note, regular(13.), ink);
                    });
                    ui.add_space(4.);
                }
                ui.add_space(6.);
                label(
                    ui,
                    t(
                        "В список не входят окна программ, запущенных от имени администратора. Свёрнутое окно Vitro развернёт, когда гость его выберет. Окна могут лежать под другими: гость всё равно видит их целиком. В двух окнах одного браузера печатает кто-то один: пока вы работаете, гость может щёлкать и прокручивать.",
                        "Windows of programs that run as administrator are not listed. Vitro restores a minimized window when a guest chooses it. The windows may lie under others: the guest still sees them whole. In two windows of one browser one person types at a time: while you work, the guest can click and scroll.",
                    ),
                    regular(12.5),
                    l.pal.text2,
                );
            }
            ui.add_space(14.);
            if primary_button(ui, l, t("Готово", "Done"), vec2(ui.available_width(), 42.), true).clicked() {
                open = false;
            }
        });
    open && !modal.should_close()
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
    fn ghost(&mut self, ui: &Ui, s: &Snapshot, rect: Rect, view: Rect) -> Option<Rect> {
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
            let painter = ui.painter().with_clip_rect(view);
            painter.image(tx.id(), rect, UV01, Color32::from_white_alpha(opacity));
            if let Some(p) = s.people.iter().find(|p| p.id == id) {
                painter.rect_stroke(rect, 0., egui::Stroke::new(1.5_f32, color(p.color)), egui::StrokeKind::Inside);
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
            let watch = Watch::start(room.clone(), self.backend.notify());
            #[cfg(windows)]
            let access = crate::native_window::OpenAccess::start(room.clone(), self.s.team_full_access);
            let mut space = Workspace::new(Mode::Host(room, secret));
            space.watch = watch;
            #[cfg(windows)]
            {
                space.access = Some(access);
            }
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
        // F11 is a key of Vitro here: the programs of the room never get it.
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
        }
        // The enlarged working surface: the rows and the list of the room
        // give their place to the picture.
        let wide = space.wide || fullscreen;
        let margin: i8 = if wide { 6 } else { 16 };
        theme::paint_background(ctx, &l);
        egui::CentralPanel::default().frame(egui::Frame::NONE.inner_margin(margin)).show(ctx, |ui| {
            if self.backend.host.pending_ask().is_some() {
                #[cfg(windows)]
                if space.access.as_ref().is_some_and(|a| a.enabled()) {
                    label(
                        ui,
                        t(
                            "Включён полный доступ: после входа гость сможет работать в любом вашем открытом окне.",
                            "Full access is on: once admitted, this guest can work in any window you have open.",
                        ),
                        regular(13.),
                        l.pal.warn,
                    );
                    ui.add_space(5.);
                }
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
            if !wide {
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
                            if let Some(access) = &space.access {
                                let on = access.enabled();
                                let (sign, text, tone) = if on {
                                    (icon::LOCK_OPEN, t("Полный доступ включён", "Full access is on"), Tone::Danger)
                                } else {
                                    (icon::LOCK, t("Полный доступ", "Full access"), Tone::Normal)
                                };
                                let hint = t(
                                    "Гость сам выбирает любое ваше открытое окно. Разрешать каждое окно не нужно.",
                                    "A guest chooses any window you have open. No approval for each window.",
                                );
                                if glass_button(ui, &l, Some(sign), text, tone).on_hover_text(hint).clicked() {
                                    space.access_open = true;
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
                        // In one piece: it goes to the next row as a whole.
                        let pass = egui::RichText::new(tr.team_pass).font(regular(12.)).color(l.pal.text2);
                        ui.add(egui::Label::new(pass).selectable(false).wrap_mode(egui::TextWrapMode::Extend));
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
                    let local = matches!(route, Some(Shown::Adapter(Network::Physical, _) | Shown::Unavailable(_) | Shown::Nothing) | None);
                    if local && space.method == Method::Direct {
                        // Vitro Direct has no intermediary: it says what the
                        // code can do and never offers the relay.
                        if matches!(route, Some(Shown::Adapter(Network::Physical, _))) {
                            ui.add_space(5.);
                            label(
                                ui,
                                t(
                                    "Этот код действует только в общей сети: входящий порт из интернета не найден. Другой способ связи выбирается в списке слева.",
                                    "This code works on the same network only: no inbound Internet port was found. Another way is chosen in the list on the left.",
                                ),
                                regular(13.),
                                l.pal.warn,
                            );
                        }
                    } else if local && !self.relay_dismissed {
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
            }
            let Some(s) = snapshot else {
                ui.centered_and_justified(|ui| {
                    let (slot, _) = ui.allocate_exact_size(vec2(30., 30.), Sense::hover());
                    spinner(ui, slot.center(), 10., l.pal.accent);
                });
                return;
            };
            if space.settings_open && !wide {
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
            space.files_banner(ui, &l, lang);
            let area = ui.available_rect_before_wrap();
            if area.height() < 40. {
                return;
            }
            let mut split = area.left();
            if !wide {
                split += if area.width() > 820. { 216. } else { 182. };
                let panel = Rect::from_min_max(area.min, pos2(split - 12., area.bottom()));
                theme::paint_glass(ui.painter(), &l, panel, CARD_RADIUS, theme::Depth::Card, l.pal.glass);
                let mut side = ui.new_child(UiBuilder::new().id_salt("roster").max_rect(panel.shrink2(vec2(12., 16.))));
                egui::ScrollArea::vertical().show(&mut side, |ui| space.roster(ui, &l, &s, lang));
            }
            let mut screen = ui.new_child(UiBuilder::new().id_salt("screen").max_rect(Rect::from_min_max(pos2(split, area.top()), area.max)));
            space.stage(&mut screen, &l, &s, lang);
            space.file_drops(&mut screen, &l, &s, lang);
            #[cfg(windows)]
            if let Mode::Host(r, _) = &space.mode {
                space.windows.draw(ctx, &l, r, &s, lang);
                if space.access_open && !space.windows.active() {
                    if let Some(access) = &space.access {
                        space.access_open = access_dialog(ctx, &l, lang, r, &s, access, &mut self.s.team_full_access);
                    }
                }
            }
        });
        if leave {
            if fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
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
        // New pictures and changes of the room ask for a frame themselves,
        // the moment they come. This tick only serves the housekeeping.
        ctx.request_repaint_after(Duration::from_millis(100));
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
            preview: None,
            watch: None,
            pointer: None,
            focused: false,
            edit_target: None,
            modifiers: [false; 2],
            pressed: [false; 3],
            wheel: egui::Vec2::ZERO,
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
            ghost_listed: false,
            opacity: 35,
            wide: false,
            zoom: 1.,
            pan: egui::Vec2::ZERO,
            picture: None,
            drop_at: None,
            drop_note: None,
            sent_quiet: None,
            #[cfg(test)]
            view: Rect::NOTHING,
            #[cfg(windows)]
            windows: Default::default(),
            #[cfg(windows)]
            access: None,
            #[cfg(windows)]
            access_open: false,
        }
    }
    /// `notify` asks the window to draw again. The connection calls it the
    /// moment a picture or a change of the room arrives.
    pub(crate) fn guest(conn: Conn, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::new(Mode::Guest(Remote::start_with(conn, notify)))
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
    // Draws what is new in the picture of the viewed space into the texture.
    fn refresh(&mut self, ui: &Ui, s: &Snapshot) {
        let have = self.shown.filter(|(rev, _)| *rev == s.revision && self.texture.is_some()).map(|(_, seq)| seq);
        match &self.mode {
            Mode::Guest(r) => {
                if let Some(update) = r.update(s.revision, have) {
                    draw_parts(ui, &mut self.texture, update.whole, &update.parts);
                    self.shown = Some((s.revision, update.seq));
                }
            }
            Mode::Host(r, _) => {
                let Some(frame) = r.frame(r.owner(), s.revision) else { return };
                if have == Some(frame.seq) {
                    return;
                }
                let marks = self.preview.as_ref().filter(|_| have.is_some()).and_then(|old| Marks::between(old, &frame));
                match marks {
                    Some(marks) => draw_parts(ui, &mut self.texture, false, &marks.cut(&frame)),
                    None => draw_parts(ui, &mut self.texture, true, &[meeting::whole(&frame)]),
                }
                self.shown = Some((s.revision, frame.seq));
                self.preview = Some(frame);
            }
        }
    }

    fn roster(&self, ui: &mut Ui, l: &Look, s: &Snapshot, lang: Lang) {
        let t = |ru, en| translated(lang, ru, en);
        // Programs that the guest starts, then windows that the owner has open.
        for windows in [false, true] {
            let list: Vec<_> = s.programs.iter().filter(|p| p.window == windows && s.viewing == s.me).collect();
            if list.is_empty() {
                continue;
            }
            caption(ui, l, if windows { t("Окна владельца", "Owner's windows") } else { t("Мои программы", "My apps") });
            ui.add_space(8.);
            for app in list {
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
                let sign = if windows { icon::BROWSERS } else { icon::APP_WINDOW };
                ui.painter().text(row.left_center() + vec2(18., 0.), Align2::CENTER_CENTER, sign, theme::icons(17.), ink);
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
        self.picture = None;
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
            self.preview = None;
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
        let fullscreen = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let wide = self.wide || fullscreen;
        ui.horizontal_wrapped(|ui| {
            let name = s.window.as_deref().unwrap_or(t("Моё пространство", "My space"));
            // With the list of the room hidden, the windows are chosen here.
            let choices: Vec<_> = s.programs.iter().filter(|_| wide && own).collect();
            if choices.is_empty() {
                let short: String = if name.chars().count() > 23 { name.chars().take(21).chain(['…']).collect() } else { name.to_string() };
                label(ui, &short, semibold(15.), l.pal.text).on_hover_text(name);
            } else {
                let names: Vec<&str> = choices.iter().map(|p| p.name.as_str()).collect();
                let current = choices.iter().position(|p| p.active);
                let title = current.map_or(t("Выберите окно", "Choose a window"), |i| names[i]);
                if let Some(next) = glass_select(ui, l, "stage-window", title, &names, current, 250., 30.) {
                    if Some(next) != current {
                        self.command(s, Command::UseProgram(choices[next].id));
                    } else if s.minimized {
                        self.command(s, Command::Minimize(false));
                    }
                }
            }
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
            self.surface_tools(ui, l, lang, s.app.is_some() && !s.minimized && !s.error && !s.loading, fullscreen);
        });
        ui.add_space(if wide { 5. } else { 9. });
        // An outside click dismissing the menu belongs to Vitro, even
        // if the native app is directly beneath that click.
        let menu_before = ui.memory(|m| m.any_popup_open());
        let menu_present = self.ghost_menu(ui, l, s, lang);
        let menu_active = menu_before || ui.memory(|m| m.any_popup_open());
        // A participant can withdraw their share while the menu of the phantom
        // is open: the menu goes with it. Every other menu of the room stays.
        if std::mem::replace(&mut self.ghost_listed, menu_present) && !menu_present && menu_before {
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
                    let windows = s.programs.iter().any(|p| p.window);
                    label(
                        ui,
                        if windows {
                            t("Выберите окно или программу слева", "Choose a window or an app on the left")
                        } else {
                            t("Откройте программу слева", "Open an app on the left")
                        },
                        semibold(20.),
                        l.pal.text,
                    );
                    ui.add_space(12.);
                    label(ui,t("Зелёная точка отмечает открытые окна. При переключении работа сохраняется в окне, а показ другим участникам прекращается.", "A green dot marks an open app. Switching keeps the window open and stops sharing."),regular(14.),l.pal.text2);
                    if windows {
                        ui.add_space(8.);
                        label(
                            ui,
                            t(
                                "«Окна владельца» открыты на его компьютере. Вы работаете в них вместе с владельцем, и другое окно можно выбрать в любой момент.",
                                "The owner's windows are open on the owner's computer. You work in them together with the owner and can choose another at any time.",
                            ),
                            regular(14.),
                            l.pal.text2,
                        );
                    }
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
        self.refresh(ui, s);
        let Some(tx) = self.texture.as_ref() else { return };
        let (texture, size) = (tx.id(), tx.size_vec2());
        // The whole window fits at zoom 1. A larger picture moves in its view
        // with the bars at the edges or by a drag with the middle button.
        let (view, full, hidden) = enlarged(area, size, self.zoom);
        if hidden.y > 0. {
            let track = Rect::from_min_max(pos2(area.right() - PAN_BAR + 4., view.top() + 3.), pos2(area.right() - 3., view.bottom() - 3.));
            pan_bar(ui, l, track, false, view.height() / full.y, &mut self.pan.y);
        }
        if hidden.x > 0. {
            let track = Rect::from_min_max(pos2(view.left() + 3., area.bottom() - PAN_BAR + 4.), pos2(view.right() - 3., area.bottom() - 3.));
            pan_bar(ui, l, track, true, view.width() / full.x, &mut self.pan.x);
        }
        let (held, moved, at) = ui.input(|i| (i.pointer.button_down(egui::PointerButton::Middle), i.pointer.delta(), i.pointer.latest_pos()));
        if held && at.is_some_and(|p| view.contains(p)) {
            if hidden.x > 0. {
                self.pan.x = (self.pan.x - moved.x / hidden.x).clamp(0., 1.);
            }
            if hidden.y > 0. {
                self.pan.y = (self.pan.y - moved.y / hidden.y).clamp(0., 1.);
            }
        }
        let rect = placed(view, full, hidden, self.pan);
        #[cfg(test)]
        {
            self.view = view;
        }
        // What is on the screen of the picture. Only that takes the mouse.
        let seen = rect.intersect(view);
        self.picture = Some((rect, seen));
        ui.painter().with_clip_rect(view).image(texture, rect, UV01, Color32::WHITE);
        let overlay = self.ghost(ui, s, rect, view);
        self.interactions(ui, s, rect, seen, menu_active);
        let p = ui.painter().with_clip_rect(seen);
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

    /// Files that the person drags from this computer onto the picture go to
    /// the computer of the owner, for the program in the window.
    fn file_drops(&mut self, ui: &mut Ui, l: &Look, s: &Snapshot, lang: Lang) {
        let Mode::Guest(remote) = &self.mode else { return };
        let t = |ru, en| translated(lang, ru, en);
        let (held, mut dropped) =
            ui.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect::<Vec<_>>()));
        dropped.extend(crate::platform::bench_drops());
        if !held && dropped.is_empty() {
            self.drop_at = None;
            return;
        }
        let at = crate::platform::pointer_now(ui.ctx()).or(self.drop_at);
        self.drop_at = at;
        let may = !s.minimized && !s.error && !s.loading && s.controller.map_or(s.me == s.viewing, |id| id == s.me);
        let refusal = drop_refusal(lang, remote.takes_files(), self.picture.is_some(), may);
        if dropped.is_empty() {
            // The files are still held over the window.
            if let Some((_, seen)) = self.picture {
                ui.painter().with_clip_rect(seen).rect_filled(seen, 0., Color32::from_black_alpha(120));
                match refusal {
                    Some(why) => {
                        let title = t("Сюда файлы бросить нельзя", "Files cannot be dropped here");
                        crate::view::note_card(ui, l, seen, icon::PROHIBIT, l.pal.warn, title, why);
                    }
                    None => {
                        crate::view::note_card(
                            ui,
                            l,
                            seen,
                            icon::UPLOAD_SIMPLE,
                            l.pal.accent,
                            t("Отпустите файлы над нужным местом окна", "Drop the files on the place in the window"),
                            t(
                                "Vitro отправит их на компьютер владельца. Программа получит их, если она принимает брошенные файлы.",
                                "Vitro sends them to the owner's computer. The program gets them if it takes dropped files.",
                            ),
                        );
                        if let Some(at) = at.filter(|p| seen.contains(*p)) {
                            ui.painter().circle_stroke(at, 9., egui::Stroke::new(2.0_f32, l.pal.accent));
                        }
                    }
                }
            }
            // The mouse moves without a word to the window.
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            return;
        }
        self.drop_at = None;
        // A system that does not tell the place: the middle of the picture.
        let at = at.or(self.picture.map(|(_, seen)| seen.center()));
        let place = self.picture.and_then(|(rect, seen)| drop_place(at, rect, seen));
        let note = match dropped_plan(lang, refusal, place, &dropped) {
            Dropped::Nothing(why) => Some(why),
            Dropped::Send(place, files, note) => {
                if remote.send_files(s.revision, place, files) {
                    note
                } else {
                    Some(t("Не удалось начать отправку файлов.", "The files could not be sent."))
                }
            }
        };
        self.drop_note = note.map(|text| (text, Instant::now()));
        self.sent_quiet = None;
    }

    /// A line above the picture about the files that this guest sent: how
    /// far they are and what became of them.
    fn files_banner(&mut self, ui: &mut Ui, l: &Look, lang: Lang) {
        let Mode::Guest(remote) = &self.mode else { return };
        let t = |ru, en| translated(lang, ru, en);
        match self.drop_note {
            Some((text, at)) if at.elapsed() < Duration::from_secs(8) => {
                banner(ui, l, "drop-note", l.pal.warn, icon::WARNING, text, |_| {});
                ui.add_space(8.);
            }
            _ => self.drop_note = None,
        }
        let list = remote.sending();
        if list.is_empty() {
            self.sent_quiet = None;
            return;
        }
        let (text, tone) = sent_summary(lang, &list);
        let (tint, glyph) = match tone {
            SentTone::Busy => (l.pal.accent, icon::UPLOAD_SIMPLE),
            SentTone::Good => (l.pal.ok, icon::CHECK),
            SentTone::Warn => (l.pal.warn, icon::FOLDER_SIMPLE),
        };
        let quiet = if tone == SentTone::Busy {
            self.sent_quiet = None;
            Duration::ZERO
        } else {
            self.sent_quiet.get_or_insert_with(Instant::now).elapsed()
        };
        // Good news needs no answer and goes away by itself.
        let mut forget = tone == SentTone::Good && quiet > Duration::from_secs(6);
        banner(ui, l, "sent-files", tint, glyph, &text, |ui| {
            if tone != SentTone::Busy && icon_button(ui, l, icon::X, 28., t("Скрыть", "Dismiss"), false).clicked() {
                forget = true;
            }
        });
        ui.add_space(8.);
        if forget {
            remote.forget_sent();
            self.sent_quiet = None;
        }
    }

    // The controls that give the picture more room: its scale, the panels
    // of the room and the whole screen.
    fn surface_tools(&mut self, ui: &mut Ui, l: &Look, lang: Lang, picture: bool, fullscreen: bool) {
        let t = |ru, en| translated(lang, ru, en);
        if picture {
            let step = ZOOMS.iter().position(|z| *z >= self.zoom - 0.01).unwrap_or(ZOOMS.len() - 1);
            if icon_button(ui, l, icon::MAGNIFYING_GLASS_MINUS, 28., t("Уменьшить картинку", "Make the picture smaller"), false).clicked()
            {
                self.zoom = ZOOMS[step.saturating_sub(1)];
            }
            let percent = format!("{} %", (self.zoom * 100.).round());
            if small_button(ui, l, None, &percent).on_hover_text(t("Показать окно целиком", "Show the whole window")).clicked() {
                self.zoom = 1.;
            }
            let hint = t(
                "Увеличить картинку. Двигать её можно полосами у краёв или средней кнопкой мыши.",
                "Make the picture larger. Move it with the bars at the edges or with the middle mouse button.",
            );
            if icon_button(ui, l, icon::MAGNIFYING_GLASS_PLUS, 28., hint, false).clicked() {
                self.zoom = ZOOMS[(step + 1).min(ZOOMS.len() - 1)];
            }
        }
        if !fullscreen {
            let (sign, text, hint) = if self.wide {
                (
                    icon::ARROWS_IN_SIMPLE,
                    t("Вернуть панели", "Show panels"),
                    t("Показать список участников и строки комнаты", "Show the list of people and the rows of the room"),
                )
            } else {
                (
                    icon::ARROWS_OUT_SIMPLE,
                    t("Развернуть", "Expand"),
                    t("Отдать всё окно Vitro под рабочую область", "Give the whole Vitro window to the working area"),
                )
            };
            if small_button(ui, l, Some(sign), text).on_hover_text(hint).clicked() {
                self.wide = !self.wide;
            }
        }
        let (sign, hint) = if fullscreen {
            (icon::CORNERS_IN, t("Выйти из полного экрана (F11)", "Leave full screen (F11)"))
        } else {
            (icon::CORNERS_OUT, t("На весь экран (F11)", "Full screen (F11)"))
        };
        if icon_button(ui, l, sign, 28., hint, false).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
        }
    }

    /// `rect` is the place of the whole picture and `seen` the part of it
    /// that is on the screen. They differ when the picture is enlarged.
    fn interactions(&mut self, ui: &mut Ui, s: &Snapshot, rect: Rect, seen: Rect, menu_active: bool) {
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
        let hovered = focused && pos.is_some_and(|pos| seen.contains(pos)) && ui.rect_contains_pointer(seen);
        // A position outside the picture becomes the nearest edge.
        let xy =
            |p: Pos2| (((p.x - rect.left()) / rect.width() * 65535.).round() as u16, ((p.y - rect.top()) / rect.height() * 65535.).round() as u16);
        // While the button is held the pointer stays with the window: a
        // selection or a slider goes on when the mouse leaves the picture.
        let dragging = focused && may_type && self.pressed[0];
        let next = pos.filter(|_| hovered || dragging).map(xy);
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
            || events.iter().any(|e| matches!(e,Event::PointerButton{pos,pressed:true,..} if !seen.contains(*pos)))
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
                        if !seen.contains(pos) || !hovered || ui.ctx().layer_id_at(pos) != Some(ui.layer_id()) {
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
                    let lines = match unit {
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Point => delta / 40.,
                        egui::MouseWheelUnit::Page => delta * 10.,
                    };
                    // 120 units are one notch of a wheel; up and right are positive.
                    self.wheel += vec2(-lines.x, lines.y) * 120.;
                    let (dx, dy) = (self.wheel.x.trunc(), self.wheel.y.trunc());
                    if dx != 0. || dy != 0. {
                        self.wheel -= vec2(dx, dy);
                        self.input(s, Msg::Wheel { dx: dx.clamp(-3000., 3000.) as i16, dy: dy.clamp(-3000., 3000.) as i16 });
                    }
                }
                Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) if self.focused && text.len() <= 4096 => {
                    self.input(s, Msg::Text { text });
                }
                // Ctrl+V types the text of this computer into the remote program.
                Event::Paste(text) if self.focused => {
                    for text in paste_parts(&text) {
                        self.input(s, Msg::Text { text });
                    }
                }
                // Ctrl+C and Ctrl+X copy inside the remote program.
                Event::Copy | Event::Cut if self.focused && self.modifiers[1] => {
                    let code = if matches!(event, Event::Copy) { b'C' } else { b'X' } as u16;
                    self.input(s, Msg::Key { code, down: true });
                    self.input(s, Msg::Key { code, down: false });
                }
                Event::Key { key, pressed: true, modifiers, .. } if self.focused && !modifiers.alt => {
                    let Some(code) = crate::keys::vk(key) else { continue };
                    if forwarded(code, modifiers.ctrl) {
                        self.input(s, Msg::Key { code, down: true });
                        self.input(s, Msg::Key { code, down: false });
                    }
                }
                _ => {}
            }
        }
    }
}

/// Where an enlarged picture goes. Returns the view (the area without the
/// strips of the bars), the size of the picture on the screen and how much
/// of the picture does not fit into the view on each axis.
fn enlarged(area: Rect, size: egui::Vec2, zoom: f32) -> (Rect, egui::Vec2, egui::Vec2) {
    let fit = (area.width() / size.x).min(area.height() / size.y);
    let full = size * fit * zoom.clamp(1., ZOOMS[ZOOMS.len() - 1]);
    let mut view = area;
    // A bar takes its strip only where the picture does not fit. The strip
    // of one bar can make the view too small on the other axis as well.
    for _ in 0..2 {
        if full.y > view.height() + 0.5 {
            view.max.x = area.right() - PAN_BAR;
        }
        if full.x > view.width() + 0.5 {
            view.max.y = area.bottom() - PAN_BAR;
        }
    }
    let rest = |whole: f32, shown: f32| if whole > shown + 0.5 { whole - shown } else { 0. };
    (view, full, vec2(rest(full.x, view.width()), rest(full.y, view.height())))
}

/// The place of the picture: moved by `pan` on an axis where it does not
/// fit, and in the middle of the view on an axis where it does.
fn placed(view: Rect, full: egui::Vec2, hidden: egui::Vec2, pan: egui::Vec2) -> Rect {
    let x = if hidden.x > 0. { view.left() - hidden.x * pan.x.clamp(0., 1.) } else { view.center().x - full.x / 2. };
    let y = if hidden.y > 0. { view.top() - hidden.y * pan.y.clamp(0., 1.) } else { view.center().y - full.y / 2. };
    Rect::from_min_size(pos2(x, y), full)
}

// A bar at the edge of an enlarged picture. `part` is the share of the
// picture that is in view and `at` the place of the view, from 0 to 1.
fn pan_bar(ui: &mut Ui, l: &Look, track: Rect, across: bool, part: f32, at: &mut f32) {
    let (start, length) = if across { (track.left(), track.width()) } else { (track.top(), track.height()) };
    let thumb = (length * part.clamp(0., 1.)).max(28.).min(length);
    let free = (length - thumb).max(1.);
    let resp = ui.interact(track.expand(3.), ui.make_persistent_id(("pan-bar", across)), Sense::click_and_drag());
    let grip = start + free * at.clamp(0., 1.);
    // A press beside the grip brings the grip there. A drag is known only
    // after some way, so it is judged by the place where it began.
    let began = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()) } else { resp.interact_pointer_pos().filter(|_| resp.clicked()) };
    if let Some(p) = began {
        let p = if across { p.x } else { p.y };
        if p < grip || p > grip + thumb {
            *at = (p - start - thumb / 2.) / free;
        }
    }
    if resp.dragged() {
        let moved = resp.drag_delta();
        *at += if across { moved.x } else { moved.y } / free;
    }
    *at = at.clamp(0., 1.);
    let grip = start + free * *at;
    let bar = if across {
        Rect::from_min_max(pos2(grip, track.top()), pos2(grip + thumb, track.bottom()))
    } else {
        Rect::from_min_max(pos2(track.left(), grip), pos2(track.right(), grip + thumb))
    };
    let round = track.width().min(track.height()) / 2.;
    let p = ui.painter();
    p.rect_filled(track, round, theme::fade(l.pal.text, 0.07));
    p.rect_filled(
        bar,
        round,
        theme::fade(
            l.pal.text,
            if resp.dragged() {
                0.62
            } else if resp.hovered() {
                0.48
            } else {
                0.32
            },
        ),
    );
}

/// The keys that go to the window of the room as keys. Everything else is
/// typed text. Letters, digits, plus and minus are keys only with Ctrl.
fn forwarded(code: u16, ctrl: bool) -> bool {
    matches!(code, 8 | 9 | 13 | 27 | 33..=40 | 45 | 46 | 113..=120 | 123) || (ctrl && matches!(code, 48..=57 | 65..=90 | 0xbb | 0xbd))
}

/// Pasted text in pieces that one input message can carry. A copied line
/// often ends with a line break; it must not press Enter in the program.
fn paste_parts(text: &str) -> Vec<String> {
    let mut rest = text.trim_end_matches(['\r', '\n']);
    let mut parts = Vec::new();
    while !rest.is_empty() && parts.len() < 16 {
        let mut end = rest.len().min(3600);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        parts.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    parts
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

#[cfg(test)]
mod plain_tests {
    use super::*;

    #[test]
    fn the_whole_window_fits_until_the_picture_is_enlarged() {
        let area = Rect::from_min_size(pos2(10., 20.), vec2(800., 600.));
        let nothing = egui::Vec2::ZERO;
        // A wide picture fits by its width and stays in the middle.
        let (view, full, hidden) = enlarged(area, vec2(1600., 900.), 1.);
        assert_eq!((view, full, hidden), (area, vec2(800., 450.), nothing));
        assert_eq!(placed(view, full, hidden, vec2(1., 1.)), Rect::from_center_size(area.center(), full));
        // Twice as large, it fits on no axis. Each bar takes its strip.
        let (view, full, hidden) = enlarged(area, vec2(1600., 900.), 2.);
        assert_eq!(full, vec2(1600., 900.));
        assert_eq!(view, Rect::from_min_size(area.min, vec2(800. - PAN_BAR, 600. - PAN_BAR)));
        assert_eq!(hidden, vec2(800. + PAN_BAR, 300. + PAN_BAR));
        // The ends of the way show the first and the last pixel.
        assert_eq!(placed(view, full, hidden, nothing).min, view.min);
        assert_eq!(placed(view, full, hidden, vec2(1., 1.)).max, view.max);
        assert_eq!(placed(view, full, hidden, vec2(7., -3.)).max.x, view.max.x);
        // Too wide only: one bar, and the picture stays in the middle of the height.
        let (view, full, hidden) = enlarged(area, vec2(1600., 900.), 1.25);
        assert_eq!(view, Rect::from_min_size(area.min, vec2(800., 600. - PAN_BAR)));
        assert_eq!(hidden, vec2(200., 0.));
        let at = placed(view, full, hidden, vec2(0.5, 0.3));
        assert_eq!((at.left(), at.center().y), (area.left() - 100., view.center().y));
        // The strip of one bar can make the other axis too small as well.
        let (view, full, hidden) = enlarged(area, vec2(1600., 950.), 1.25);
        assert_eq!(full, vec2(1000., 593.75));
        assert_eq!(view.size(), vec2(800. - PAN_BAR, 600. - PAN_BAR));
        assert_eq!(hidden, vec2(200. + PAN_BAR, 593.75 - (600. - PAN_BAR)));
        // A scale outside the steps is brought back into them.
        assert_eq!(enlarged(area, vec2(1600., 900.), 0.2).1, vec2(800., 450.));
        assert_eq!(enlarged(area, vec2(1600., 900.), 50.).1, vec2(3200., 1800.));
    }

    #[test]
    fn a_drop_is_placed_in_the_picture_as_the_room_counts_it() {
        let rect = Rect::from_min_size(pos2(100., 50.), vec2(800., 400.));
        // The whole picture is on the screen.
        assert_eq!(drop_place(Some(pos2(100., 50.)), rect, rect), Some((0, 0)));
        assert_eq!(drop_place(Some(pos2(500., 250.)), rect, rect), Some((32768, 32768)));
        assert_eq!(drop_place(Some(pos2(900., 450.)), rect, rect), Some((65535, 65535)));
        // Beside the picture, or with no known place: nowhere.
        assert_eq!(drop_place(Some(pos2(99., 250.)), rect, rect), None);
        assert_eq!(drop_place(Some(pos2(500., 451.)), rect, rect), None);
        assert_eq!(drop_place(None, rect, rect), None);
        // An enlarged picture: the place counts in all of it, and only the
        // part that is shown takes a drop.
        let full = Rect::from_min_size(pos2(-300., -150.), vec2(1600., 800.));
        assert_eq!(drop_place(Some(pos2(500., 250.)), full, rect), Some((32768, 32768)));
        assert_eq!(drop_place(Some(pos2(100., 50.)), full, rect), Some((16384, 16384)));
        assert_eq!(drop_place(Some(pos2(50., 250.)), full, rect), None);
    }

    #[test]
    fn dropped_things_are_sorted_into_what_goes_and_what_stays() {
        let dir = std::env::temp_dir().join(format!("vitro-drop-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("папка")).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let (a, b, folder) = (file("a.txt"), file("б.png"), dir.join("папка"));
        let at = Some((7, 9));
        let plan = |refusal, place, dropped: &[std::path::PathBuf]| dropped_plan(Lang::Ru, refusal, place, dropped);
        assert_eq!(plan(None, at, &[a.clone(), b.clone()]), Dropped::Send((7, 9), vec![a.clone(), b.clone()], None));
        // A folder stays behind, and the person is told so.
        let Dropped::Send(place, files, Some(note)) = plan(None, at, &[folder.clone(), a.clone()]) else { panic!("the file must go") };
        assert_eq!((place, files), ((7, 9), vec![a.clone()]));
        assert!(note.contains("Папки не отправлены"));
        assert!(matches!(plan(None, at, &[folder.clone()]), Dropped::Nothing(why) if why.contains("Папки не отправляются")));
        // What is no longer there is not a file.
        assert!(matches!(plan(None, at, &[dir.join("нет.txt")]), Dropped::Nothing(_)));
        // Beside the picture.
        assert!(matches!(plan(None, None, &[a.clone()]), Dropped::Nothing(why) if why.contains("на картинку")));
        // More than goes at a time.
        let many: Vec<_> = (0..meeting::MAX_DROP + 3).map(|i| file(&format!("{i}.bin"))).collect();
        let Dropped::Send(_, files, Some(note)) = plan(None, at, &many) else { panic!("the first files must go") };
        assert_eq!(files, many[..meeting::MAX_DROP]);
        assert!(note.contains("32"));
        // A window that takes no files: nothing goes, whatever was dropped.
        let old = drop_refusal(Lang::Ru, false, true, true);
        assert!(old.unwrap().contains("0.10"));
        assert_eq!(plan(old, at, &[a.clone()]), Dropped::Nothing(old.unwrap()));
        assert!(drop_refusal(Lang::Ru, true, false, true).unwrap().contains("откройте окно"));
        assert!(drop_refusal(Lang::En, true, true, false).unwrap().contains("that you control"));
        assert_eq!(drop_refusal(Lang::Ru, true, true, true), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_guest_is_told_how_far_the_files_are_and_what_became_of_them() {
        use meeting::{Sending, Sent};
        let file = |id: u32, name: &str, size: u64, have: u64, state: Sent, place: &str| Sending {
            id,
            drop: 1,
            name: name.into(),
            size,
            have,
            state,
            place: place.into(),
        };
        // On their way: the files that are over count in full.
        let list = [
            file(1, "a.txt", 100, 100, Sent::Kept, "C:\\in\\a.txt"),
            file(2, "b.bin", 300, 100, Sent::Running, ""),
            file(3, "c.bin", 600, 0, Sent::Running, ""),
        ];
        assert_eq!(sent_summary(Lang::Ru, &list), ("Отправка на компьютер владельца: файл 2 из 3, 20 %".to_owned(), SentTone::Busy));
        assert_eq!(sent_summary(Lang::En, &list).0, "Sending to the owner's computer: file 2 of 3, 20 %");
        // An empty file on its way is no division by nothing.
        assert_eq!(sent_summary(Lang::Ru, &[file(1, "e", 0, 0, Sent::Running, "")]).1, SentTone::Busy);

        // The program was given all of them: good news.
        let given: Vec<_> = (1..=5).map(|i| file(i, &format!("f{i}.txt"), 1, 1, Sent::Given, "C:\\in\\f.txt")).collect();
        let (text, tone) = sent_summary(Lang::Ru, &given);
        assert_eq!(text, "Программа в окне получила: «f1.txt», «f2.txt», «f3.txt» и ещё 2.");
        assert_eq!(tone, SentTone::Good);

        // Kept in the folder: the person is told where, and why.
        let place = "C:\\Users\\Гость\\Downloads\\Vitro\\заметки.txt";
        let (text, tone) = sent_summary(Lang::Ru, &[file(1, "заметки.txt", 5, 5, Sent::Kept, place), file(2, "b", 5, 5, Sent::Kept, "C:\\b")]);
        assert_eq!(tone, SentTone::Warn);
        assert!(text.starts_with(&format!("Сохранено на компьютере владельца: {place} и ещё 1 рядом.")), "{text}");
        assert!(text.contains("не берёт брошенные файлы"));
        // A very long path keeps its start and its end.
        let long = format!("C:\\Users\\{}\\Downloads\\Vitro\\x.txt", "очень длинное имя ".repeat(8));
        let (text, _) = sent_summary(Lang::En, &[file(1, "x.txt", 5, 5, Sent::Kept, &long)]);
        assert!(text.contains("C:\\Users\\") && text.contains("…") && text.contains("Vitro\\x.txt."), "{text}");

        // Refused and failed.
        let (text, tone) = sent_summary(Lang::Ru, &[file(1, "a", 5, 0, Sent::Refused, ""), file(2, "б", 5, 0, Sent::Failed, "")]);
        assert_eq!(tone, SentTone::Warn);
        assert_eq!(text, "Владелец не принимает файлы: приём файлов выключен в его настройках Vitro. Не удалось отправить: «б».");
        // A mix: each part is said once.
        let (text, tone) = sent_summary(Lang::En, &[file(1, "a", 5, 5, Sent::Given, "C:\\a"), file(2, "b", 5, 0, Sent::Failed, "")]);
        assert_eq!((text.as_str(), tone), ("The program in the window was given: «a». Could not be sent: «b».", SentTone::Warn));

        assert_eq!(shortened("короткое", 30), "короткое");
        let cut = shortened(&"я".repeat(100), 30);
        assert_eq!(cut.chars().count(), 30);
        assert!(cut.contains('…'));
    }

    #[test]
    fn keys_go_as_keys_and_letters_as_text() {
        for code in [8, 9, 13, 27, 33, 40, 45, 46, 113, 120, 123] {
            assert!(forwarded(code, false), "{code}");
        }
        // F1, F10 and F11 stay with Vitro. A letter, a digit or a plus is text.
        for code in [112, 121, 122, 65, 48, 0xbb, 0xbd] {
            assert!(!forwarded(code, false), "{code}");
        }
        // With Ctrl they are commands of the program.
        for code in [65, 90, 48, 57, 0xbb, 0xbd] {
            assert!(forwarded(code, true), "{code}");
        }
        assert!(!forwarded(122, true));
    }

    #[test]
    fn pasted_text_is_cut_between_characters_and_loses_its_last_line_break() {
        assert_eq!(paste_parts("строка\r\n"), ["строка"]);
        assert_eq!(paste_parts("a\nb\n"), ["a\nb"]);
        assert!(paste_parts("\n").is_empty() && paste_parts("").is_empty());
        let long = "я".repeat(4001);
        let parts = paste_parts(&long);
        assert_eq!(parts.concat(), long);
        assert!(parts.len() == 3 && parts.iter().all(|p| p.len() <= 3600));
        // One paste is never more than 16 messages.
        assert_eq!(paste_parts(&"x".repeat(100_000)).len(), 16);
    }
}

#[cfg(test)]
mod guest_tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use vitro_core::client::join_room;
    use vitro_core::code::Target;
    use vitro_core::files::Home;
    use vitro_core::hostsvc::{HostEvent, HostState};
    use vitro_core::session::{ClipboardPort, InputSink, Platform, ScreenSource};

    /// A computer that takes files into a folder of the test and has nothing else.
    struct Folder(PathBuf);
    impl Platform for Folder {
        fn open_screen(&self) -> std::io::Result<Box<dyn ScreenSource>> {
            Err(std::io::Error::other("no screen"))
        }
        fn open_input(&self) -> std::io::Result<Box<dyn InputSink>> {
            Err(std::io::Error::other("no input"))
        }
        fn open_clipboard(&self) -> Option<Box<dyn ClipboardPort>> {
            None
        }
        fn files_enter(&self) -> Option<Home> {
            Some(Home { inbox: self.0.join("inbox"), roots: Vec::new() })
        }
        fn files_allowed(&self) -> bool {
            true
        }
    }

    fn texts(output: &egui::FullOutput) -> Vec<String> {
        output
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn files_dropped_on_the_picture_of_a_guest_travel_to_the_owner() {
        let dir = std::env::temp_dir().join(format!("vitro-guest-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("папка")).unwrap();
        let mine = dir.join("заметки гостя.txt");
        std::fs::write(&mine, "привет владельцу").unwrap();

        // The owner: a room on this computer that guests reach over the network.
        let journal = Arc::new(Mutex::new(Vec::new()));
        let seen = journal.clone();
        let state = HostState::new(
            "test".into(),
            Box::new(|| {}),
            Box::new(|_| {}),
            Box::new(move |e| {
                if let HostEvent::File { name, taken: false } = e {
                    seen.lock().unwrap().push(name);
                }
            }),
        );
        let room = Room::native("Owner");
        let password = state.start_room(room.clone()).unwrap();
        let service = Service::start_local_room(state.clone(), Arc::new(Folder(dir.clone())), Arc::new(|| {}));
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, service.status().port.unwrap());
        // The guest, admitted by the owner.
        let conn = std::thread::scope(|scope| {
            let call = scope.spawn(|| join_room(&Target::Direct(addr), &password, "Guest", None));
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some((id, _)) = state.pending_ask() {
                    state.answer_ask(id, true);
                    break;
                }
                assert!(Instant::now() < end && !call.is_finished(), "the guest did not ask to come in");
                std::thread::sleep(Duration::from_millis(5));
            }
            call.join().unwrap().expect("the guest joins")
        });
        let mut space = Workspace::guest(conn, Arc::new(|| {}));
        let wait = |what: &str, done: &mut dyn FnMut() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < end, "timed out waiting for: {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait("the room tells that it takes files", &mut || matches!(&space.mode, Mode::Guest(r) if r.takes_files()));
        // As if the guest worked in a window of 400 × 200 pixels.
        let mut s = space.snapshot().unwrap();
        s.app = Some(true);

        let ctx = Context::default();
        theme::install_fonts(&ctx);
        let l = Look { pal: theme::Pal::blend(1.), tex: theme::Tex::new(&ctx) };
        theme::apply_visuals(&ctx, &l.pal);
        let draw = |space: &mut Workspace, s: &Snapshot, at: Pos2, held: &[&PathBuf], dropped: &[&PathBuf], more: Vec<Event>| {
            let mut events = vec![Event::PointerMoved(at)];
            events.extend(more);
            let input = egui::RawInput {
                events,
                hovered_files: held.iter().map(|p| egui::HoveredFile { path: Some((*p).clone()), ..Default::default() }).collect(),
                dropped_files: dropped.iter().map(|p| egui::DroppedFile { path: Some((*p).clone()), ..Default::default() }).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 700.))),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if space.texture.is_none() {
                        let image = egui::ColorImage::new([400, 200], Color32::GRAY);
                        space.texture = Some(ui.ctx().load_texture("test", image, Default::default()));
                        space.shown = Some((s.revision, 1));
                    }
                    space.files_banner(ui, &l, Lang::Ru);
                    space.stage(ui, &l, s, Lang::Ru);
                    space.file_drops(ui, &l, s, Lang::Ru);
                });
            })
        };
        let said = |output: &egui::FullOutput, part: &str| texts(output).iter().any(|t| t.contains(part));
        draw(&mut space, &s, pos2(500., 400.), &[], &[], vec![]);
        let (rect, shown) = space.picture.expect("the picture is drawn");
        let middle = shown.center();

        // Held over the picture: the person is told what a drop will do.
        let output = draw(&mut space, &s, middle, &[&mine], &[], vec![]);
        assert!(said(&output, "Отпустите файлы над нужным местом окна"), "{:?}", texts(&output));
        // Over a window that somebody else operates: no drop.
        let mut watched = s.clone();
        watched.controller = Some(room.owner());
        let output = draw(&mut space, &watched, middle, &[&mine], &[], vec![]);
        assert!(said(&output, "Сюда файлы бросить нельзя") && said(&output, "которым управляете вы"), "{:?}", texts(&output));
        draw(&mut space, &watched, middle, &[], &[&mine], vec![]);
        let output = draw(&mut space, &watched, middle, &[], &[], vec![]);
        assert!(said(&output, "которым управляете вы"), "{:?}", texts(&output));
        assert!(matches!(&space.mode, Mode::Guest(r) if r.sending().is_empty()));

        // A folder alone does not go.
        let folder = dir.join("папка");
        draw(&mut space, &s, middle, &[], &[&folder], vec![]);
        let output = draw(&mut space, &s, middle, &[], &[], vec![]);
        assert!(said(&output, "Папки не отправляются"), "{:?}", texts(&output));
        // Beside the picture the files have no place to go to.
        draw(&mut space, &s, pos2(rect.left() - 20., middle.y), &[], &[&mine], vec![]);
        let output = draw(&mut space, &s, middle, &[], &[], vec![]);
        assert!(said(&output, "на картинку окна программы"), "{:?}", texts(&output));
        assert!(matches!(&space.mode, Mode::Guest(r) if r.sending().is_empty()));

        // Dropped on the picture: the file travels. This guest has no window
        // on the owner's computer, so the file stays in the folder there.
        draw(&mut space, &s, middle, &[], &[&mine], vec![]);
        assert!(matches!(&space.mode, Mode::Guest(r) if r.sending().len() == 1));
        let mut last = None;
        wait("the guest is told where the file lies", &mut || {
            let output = draw(&mut space, &s, middle, &[], &[], vec![]);
            let told = said(&output, "Сохранено на компьютере владельца");
            last = Some(output);
            told
        });
        let arrived = dir.join("inbox").join("заметки гостя.txt");
        assert_eq!(std::fs::read_to_string(&arrived).unwrap(), "привет владельцу");
        assert!(said(last.as_ref().unwrap(), "заметки гостя.txt"), "{:?}", texts(last.as_ref().unwrap()));
        assert_eq!(*journal.lock().unwrap(), ["заметки гостя.txt"]);

        // The cross takes the line away.
        let cross = last
            .unwrap()
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(t) if t.galley.text() == icon::X => Some(t.pos + t.galley.size() * 0.5),
                _ => None,
            })
            .expect("the line has a cross");
        draw(&mut space, &s, cross, &[], &[], vec![]);
        for pressed in [true, false] {
            let click = Event::PointerButton { pos: cross, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            draw(&mut space, &s, cross, &[], &[], vec![click]);
        }
        let output = draw(&mut space, &s, middle, &[], &[], vec![]);
        assert!(!said(&output, "Сохранено на компьютере владельца"));
        assert!(matches!(&space.mode, Mode::Guest(r) if r.sending().is_empty() && !r.closed()));

        drop(space);
        drop(service);
        state.stop_room();
        room.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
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
                    let rect = ui.available_rect_before_wrap();
                    space.interactions(ui, &s, rect, rect, blocked);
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
    fn look(ctx: &Context) -> Look {
        theme::install_fonts(ctx);
        let l = Look { pal: theme::Pal::blend(1.), tex: theme::Tex::new(ctx) };
        theme::apply_visuals(ctx, &l.pal);
        l
    }

    #[test]
    fn a_menu_above_the_stage_stays_open() {
        let ctx = Context::default();
        let l = look(&ctx);
        let room = Room::native("Owner");
        let s = room.snapshot(room.owner()).unwrap();
        let mut space = Workspace::new(Mode::Host(room.clone(), String::new()));
        let draw = |space: &mut Workspace, events| {
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))), ..Default::default() };
            let mut open = false;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    // The network menu of the room is such a menu.
                    let _ = glass_select(ui, &l, "probe", "one", &["one", "two"], Some(0), 200., 32.);
                    space.stage(ui, &l, &s, Lang::Ru);
                    open = ui.memory(|m| m.any_popup_open());
                });
            });
            open
        };
        let pos = pos2(60., 24.);
        draw(&mut space, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(&mut space, vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        assert!(draw(&mut space, vec![]), "the stage closed a menu that is not its own");
        assert!(draw(&mut space, vec![]));
        room.stop();
    }

    #[test]
    fn the_picture_is_enlarged_and_moved_and_keeps_its_places() {
        let ctx = Context::default();
        let l = look(&ctx);
        let room = Room::native("Owner");
        let mut s = room.snapshot(room.owner()).unwrap();
        s.app = Some(true);
        let mut space = Workspace::new(Mode::Host(room.clone(), String::new()));
        let draw = |space: &mut Workspace, events| {
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000., 700.))), ..Default::default() };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if space.texture.is_none() {
                        // As if a window of 400 × 200 pixels were shown.
                        let image = egui::ColorImage::new([400, 200], Color32::GRAY);
                        space.texture = Some(ui.ctx().load_texture("test", image, Default::default()));
                        space.shown = Some((s.revision, 1));
                    }
                    space.stage(ui, &l, &s, Lang::Ru);
                });
            })
        };
        let button = egui::PointerButton::Primary;
        let press = |space: &mut Workspace, pos, button, pressed| {
            draw(space, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers: Default::default() }]);
        };
        let click = |space: &mut Workspace, text: &str| {
            draw(space, vec![]);
            let output = draw(space, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {text}"));
            draw(space, vec![Event::PointerMoved(pos)]);
            press(space, pos, button, true);
            press(space, pos, button, false);
        };
        let hover = |space: &mut Workspace, pos| {
            draw(space, vec![Event::PointerMoved(pos)]);
            draw(space, vec![]);
            space.pointer.unwrap()
        };
        draw(&mut space, vec![]);
        let whole = space.view;
        // The picture is 2 : 1, so it fits by one axis and is in the middle.
        let corner = hover(&mut space, whole.center() - vec2(0., 1.));
        assert!((32000..=33500).contains(&corner.0), "{corner:?}");

        click(&mut space, "Развернуть");
        assert!(space.wide);
        draw(&mut space, vec![]);
        let whole = space.view;
        for step in [1.25, 1.5, 2.] {
            click(&mut space, icon::MAGNIFYING_GLASS_PLUS);
            assert_eq!(space.zoom, step);
        }
        draw(&mut space, vec![]);
        let view = space.view;
        // Both bars are there: the view lost a strip on the right and below.
        assert!(view.width() < whole.width() && view.min == whole.min, "{view:?} {whole:?}");
        // The first pixels of the picture are in the corner of the view.
        let first = hover(&mut space, view.min + vec2(1., 1.));
        assert!(first.0 < 200 && first.1 < 400, "{first:?}");

        // The bar below is dragged to its end. That is no click in the program.
        let y = view.bottom() + PAN_BAR / 2.;
        press(&mut space, pos2(view.left() + 12., y), button, true);
        draw(&mut space, vec![Event::PointerMoved(pos2(view.center().x, y))]);
        assert!(space.pan.x > 0.2 && space.pan.x < 1., "{:?}", space.pan);
        draw(&mut space, vec![Event::PointerMoved(pos2(view.right() + 300., y))]);
        press(&mut space, pos2(view.right() + 300., y), button, false);
        assert_eq!(space.pan.x, 1.);
        assert!(!space.pressed[0] && !space.focused);
        // A press beside the grip of the bar at the right brings the grip there.
        let x = view.right() + PAN_BAR / 2.;
        press(&mut space, pos2(x, view.bottom() - 4.), button, true);
        press(&mut space, pos2(x, view.bottom() - 4.), button, false);
        assert_eq!(space.pan.y, 1.);
        let last = hover(&mut space, view.max - vec2(1., 1.));
        assert!(last.0 > 65300 && last.1 > 65100, "{last:?}");

        // The middle button moves the picture, as a hand moves a sheet.
        let from = view.center();
        press(&mut space, from, egui::PointerButton::Middle, true);
        draw(&mut space, vec![Event::PointerMoved(from + vec2(60., 40.))]);
        press(&mut space, from + vec2(60., 40.), egui::PointerButton::Middle, false);
        assert!(space.pan.x < 1. && space.pan.y < 1., "{:?}", space.pan);

        click(&mut space, "200 %");
        assert_eq!(space.zoom, 1.);
        draw(&mut space, vec![]);
        assert_eq!(space.view, whole);
        click(&mut space, "Вернуть панели");
        assert!(!space.wide);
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
