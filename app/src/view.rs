//! The window onto the other computer: its screen, with our mouse and
//! keyboard sent there, its pointer and sound, and files going both ways.
use crate::config::Settings;
use crate::files_ui::FilesPanel;
use crate::i18n::Tr;
use crate::keys;
use crate::platform::{self, Player};
use crate::theme::{cr, fade, icons, regular, rim_shape, semibold, Look, UV01};
use crate::widgets::*;
use egui::epaint::Shadow;
use egui::{
    pos2, vec2, Align, Align2, Color32, ColorImage, Context, CursorIcon, Event, EventFilter, Id, Layout, Modifiers, MouseWheelUnit, Order, Pos2,
    Rect, Response, Sense, Stroke, TextureHandle, TextureOptions, Ui, UiBuilder, Vec2, ViewportCommand,
};
use egui_phosphor::regular as icon;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use vitro_core::audio::PlayBuffer;
use vitro_core::msg::*;
use vitro_core::session::{ClipboardPort, Patch, ViewerEvent, ViewerSession};

const BAR: f32 = 46.0;
const PANEL: f32 = 340.0;

pub enum End {
    /// The person pressed "disconnect".
    Left,
    /// The other side or the network ended the session.
    Closed(Option<u8>),
    /// The remote screen is larger than this graphics card can show.
    TooLarge,
}

#[derive(Default, Clone, Copy)]
struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
}

enum Action {
    Chord(&'static [u16]),
    Refresh,
    /// Ctrl+Alt+Del, which only Windows itself can press.
    Sas,
}

#[derive(Clone, Copy, PartialEq)]
enum Popup {
    None,
    Keys,
    Monitors,
}

enum Picked {
    Nothing,
    Item(usize),
    /// A click somewhere else: the list closes.
    Away,
}

/// A pointer picture of the other computer.
struct Cursor {
    tex: TextureHandle,
    size: Vec2,
    hot: Vec2,
}

/// A small copy of the remote screen, kept up to date as pieces arrive, for
/// the list of recent computers.
#[derive(Default)]
struct Small {
    full: (usize, usize),
    size: (usize, usize),
    rgba: Vec<u8>,
    any: bool,
}

impl Small {
    fn reset(&mut self, w: usize, h: usize) {
        let k = (w as f32 / 640.0).max(h as f32 / 400.0).max(1.0);
        self.full = (w, h);
        self.size = (((w as f32 / k) as usize).max(1), ((h as f32 / k) as usize).max(1));
        self.rgba = vec![0; self.size.0 * self.size.1 * 4];
        self.any = false;
    }

    fn patch(&mut self, p: &Patch) {
        let ((w, h), (sw, sh)) = (self.full, self.size);
        if w == 0 || h == 0 || p.w == 0 || p.h == 0 {
            return;
        }
        // The small pixels whose source pixel lies inside this piece.
        let first = |at: usize, small: usize, full: usize| (at * small).div_ceil(full);
        for ty in first(p.y, sh, h)..first(p.y + p.h, sh, h).min(sh) {
            let sy = ty * h / sh;
            for tx in first(p.x, sw, w)..first(p.x + p.w, sw, w).min(sw) {
                let sx = tx * w / sw;
                if sx < p.x || sy < p.y {
                    continue;
                }
                let from = ((sy - p.y) * p.w + (sx - p.x)) * 4;
                let to = (ty * sw + tx) * 4;
                self.rgba[to..to + 4].copy_from_slice(&p.rgba[from..from + 4]);
            }
        }
        self.any = true;
    }
}

pub struct Session {
    v: ViewerSession,
    /// What was typed to get here, for the list of recent computers.
    pub code: String,
    pub host_name: String,
    pub remembered: bool,
    /// The password, if the person asked to remember it; taken once the
    /// computer is on the list of recent ones.
    pub keep_password: Option<String>,
    /// The person allowed the relay for this code once and for all.
    pub keep_relay: bool,
    size: (usize, usize),
    picture: Option<TextureHandle>,
    small: Small,
    /// The other computer cannot see its own screen: it is locked or shows a
    /// system prompt.
    hidden: bool,
    /// What the other computer can do; `None` until it has said so.
    features: Option<u32>,
    monitors: (usize, Vec<MonitorInfo>),
    cursors: HashMap<u32, Cursor>,
    cursor: u32,
    /// Where someone at the other computer moved the pointer, and when.
    ghost: Option<(u16, u16, Instant)>,
    toast: Option<(String, Instant)>,
    sound_on: bool,
    player: Option<Player>,
    files: FilesPanel,
    mods: Mods,
    buttons: [bool; 5],
    keys_down: HashSet<u16>,
    /// The paste of the current key press has already been passed on.
    paste_done: bool,
    wheel: Vec2,
    clipboard: Option<Box<dyn ClipboardPort>>,
    clip_synced: Option<String>,
    clip_checked: Instant,
    stat_at: Instant,
    stat_frames: u32,
    stat_bytes: u64,
    fps: f32,
    mbit: f32,
    popup: Popup,
    popup_anchor: Rect,
    bar_out: bool,
    bar_hold: Instant,
}

impl Session {
    pub fn new(v: ViewerSession, code: String, clipboard: Option<Box<dyn ClipboardPort>>, ctx: Context) -> Session {
        Session {
            v,
            code,
            host_name: String::new(),
            remembered: false,
            keep_password: None,
            keep_relay: false,
            files: FilesPanel::new(ctx),
            size: (0, 0),
            picture: None,
            small: Small::default(),
            hidden: false,
            features: None,
            monitors: (0, Vec::new()),
            cursors: HashMap::new(),
            cursor: 0,
            ghost: None,
            toast: None,
            sound_on: false,
            player: None,
            mods: Mods::default(),
            buttons: [false; 5],
            keys_down: HashSet::new(),
            paste_done: false,
            wheel: Vec2::ZERO,
            clipboard,
            clip_synced: None,
            clip_checked: Instant::now(),
            stat_at: Instant::now(),
            stat_frames: 0,
            stat_bytes: 0,
            fps: 0.0,
            mbit: 0.0,
            popup: Popup::None,
            popup_anchor: Rect::NOTHING,
            bar_out: false,
            bar_hold: Instant::now(),
        }
    }

    pub fn send(&self, msg: Msg) {
        self.v.send(msg);
    }

    /// Says goodbye; the connection is kept for a moment so the word gets through.
    pub fn leave(mut self) {
        self.player = None;
        self.v.send(Msg::ReleaseAll);
        self.v.close();
        let v = self.v;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(450));
            drop(v);
        });
    }

    /// A small JPEG of the screen as it looks now, if anything was seen of it.
    pub fn thumbnail(&self) -> Option<Vec<u8>> {
        if !self.small.any {
            return None;
        }
        vitro_core::codec::thumbnail(&self.small.rgba, self.small.size.0, self.small.size.1, 480, 300)
    }

    fn has(&self, feature: u32) -> bool {
        self.features.is_some_and(|f| f & feature != 0)
    }

    fn say(&mut self, text: &str) {
        self.toast = Some((text.to_string(), Instant::now()));
    }

    /// Asks for the sound of the other computer and plays it, or stops both.
    /// False when this computer has nothing to play it with.
    fn set_sound(&mut self, on: bool) -> bool {
        if on == self.sound_on {
            return true;
        }
        self.player = None;
        *self.v.sound.lock().unwrap() = PlayBuffer::new();
        if on {
            self.player = platform::start_player(self.v.sound.clone());
            if self.player.is_none() {
                return false;
            }
        }
        self.sound_on = on;
        self.v.send(Msg::Sound { on });
        true
    }

    fn events(&mut self, ctx: &Context, tr: &Tr, s: &Settings) -> Option<End> {
        for event in self.v.poll() {
            match event {
                ViewerEvent::Screen { width, height, host_name } => {
                    let limit = ctx.input(|i| i.max_texture_side);
                    if width > limit || height > limit {
                        return Some(End::TooLarge);
                    }
                    self.size = (width, height);
                    self.host_name = host_name;
                    self.small.reset(width, height);
                    let blank = ColorImage::new([width, height], Color32::BLACK);
                    self.picture = Some(ctx.load_texture("remote-screen", blank, TextureOptions::LINEAR));
                }
                ViewerEvent::Patches(patches) => {
                    if let Some(tex) = &mut self.picture {
                        for p in patches {
                            if p.x + p.w <= self.size.0 && p.y + p.h <= self.size.1 && p.rgba.len() == p.w * p.h * 4 {
                                self.small.patch(&p);
                                let image = ColorImage::from_rgba_premultiplied([p.w, p.h], &p.rgba);
                                tex.set_partial([p.x, p.y], image, TextureOptions::LINEAR);
                            }
                        }
                    }
                }
                ViewerEvent::Hidden(hidden) => self.hidden = hidden,
                ViewerEvent::Monitors { current, list } => self.monitors = (current, list),
                ViewerEvent::CursorShape { id, image } => {
                    let (w, h) = (image.width as usize, image.height as usize);
                    if w > 0 && h > 0 && w <= MAX_CURSOR && h <= MAX_CURSOR && image.rgba.len() == w * h * 4 {
                        if self.cursors.len() >= 256 {
                            self.cursors.clear();
                        }
                        let picture = ColorImage::from_rgba_unmultiplied([w, h], &image.rgba);
                        let tex = ctx.load_texture(format!("remote-cursor-{id}"), picture, TextureOptions::LINEAR);
                        let hot = vec2(image.hot_x.min(image.width) as f32, image.hot_y.min(image.height) as f32);
                        self.cursors.insert(id, Cursor { tex, size: vec2(w as f32, h as f32), hot });
                    }
                }
                ViewerEvent::Cursor(id) => self.cursor = id,
                ViewerEvent::Pointer { x, y } => self.ghost = Some((x, y, Instant::now())),
                ViewerEvent::Info { features } => {
                    self.features = Some(features);
                    if features & FEAT_AUDIO != 0 && s.sound {
                        self.set_sound(true);
                    }
                }
                ViewerEvent::Notice(code) => match code {
                    NOTE_NO_SAS => self.say(tr.note_no_sas),
                    NOTE_FILES_OFF => self.say(tr.note_files_off),
                    NOTE_NO_SOUND => {
                        self.set_sound(false);
                        self.say(tr.note_no_sound);
                    }
                    _ => {}
                },
                ViewerEvent::Listing { path, parent, ok, entries } => self.files.listing(path, parent, ok, entries),
                ViewerEvent::Clipboard(text) => {
                    if s.clipboard {
                        if let Some(c) = &mut self.clipboard {
                            c.set(&text);
                        }
                        self.clip_synced = Some(text);
                    }
                }
                ViewerEvent::Closed(why) => return Some(End::Closed(why)),
            }
        }
        None
    }

    pub fn show(&mut self, ctx: &Context, l: &Look, tr: &Tr, s: &mut Settings) -> Option<End> {
        if let Some(end) = self.events(ctx, tr, s) {
            return Some(end);
        }
        self.measure(ctx);
        if s.clipboard && self.clip_checked.elapsed() > Duration::from_millis(600) && ctx.input(|i| i.focused) {
            self.clip_checked = Instant::now();
            self.push_clipboard(None);
        }
        self.drops(ctx, tr, s);

        let mut end = None;
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if !fullscreen {
            egui::TopBottomPanel::top("session-bar")
                .exact_height(BAR)
                .frame(egui::Frame::NONE.fill(l.pal.bar))
                .show_separator_line(false)
                .show(ctx, |ui| end = self.bar(ui, l, tr, s, false));
        }
        if self.files.open {
            let can = self.has(FEAT_FILES) && s.files;
            egui::SidePanel::right("files-panel")
                .exact_width(PANEL)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(l.pal.bar))
                .show_separator_line(false)
                .show(ctx, |ui| self.files.show(ui, l, tr, &self.v, can));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(l.pal.stage)).show(ctx, |ui| self.stage(ui, l, tr, s));
        if fullscreen {
            // The bar hides above the top edge and slides out when the pointer goes there.
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            let want = self.popup != Popup::None
                || Instant::now() < self.bar_hold
                || pointer.is_some_and(|p| p.y <= 2.0 || (self.bar_out && p.y <= BAR + 12.0));
            self.bar_out = want;
            let t = ctx.animate_bool_with_time(Id::new("session-bar-slide"), want, 0.16);
            let width = ctx.screen_rect().width();
            if t > 0.0 {
                egui::Area::new(Id::new("session-bar-overlay"))
                    .order(Order::Foreground)
                    .constrain(false)
                    .fixed_pos(pos2(0.0, -BAR * (1.0 - t)))
                    .show(ctx, |ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(width, BAR), Sense::click());
                        ui.painter().rect_filled(rect, 0.0, l.pal.bar);
                        let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
                        if let Some(e) = self.bar(&mut child, l, tr, s, true) {
                            end = Some(e);
                        }
                    });
            } else {
                // A small handle shows where the bar lives.
                let p = ctx.layer_painter(egui::LayerId::new(Order::Foreground, Id::new("session-bar-handle")));
                let handle = Rect::from_center_size(pos2(width / 2.0, 3.0), vec2(46.0, 4.0));
                p.rect_filled(handle, cr(2.0), fade(Color32::WHITE, 0.35));
            }
            if Instant::now() < self.bar_hold {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        self.popups(ctx, l, tr);
        self.show_toast(ctx, l);
        end
    }

    fn measure(&mut self, ctx: &Context) {
        let dt = self.stat_at.elapsed().as_secs_f32();
        if dt >= 1.0 {
            let frames = self.v.stats.frames.load(Ordering::Relaxed);
            let bytes = self.v.stats.bytes.load(Ordering::Relaxed);
            self.fps = frames.wrapping_sub(self.stat_frames) as f32 / dt;
            self.mbit = bytes.saturating_sub(self.stat_bytes) as f32 * 8.0 / 1_000_000.0 / dt;
            (self.stat_frames, self.stat_bytes, self.stat_at) = (frames, bytes, Instant::now());
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Files dragged into the window go to the other computer.
    fn drops(&mut self, ctx: &Context, tr: &Tr, s: &Settings) {
        let mut paths: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        paths.extend(platform::bench_drops());
        paths.extend(self.files.take_picked());
        if paths.is_empty() {
            return;
        }
        if !(self.has(FEAT_FILES) && s.files) {
            return self.say(tr.note_files_off);
        }
        let mut sent = false;
        for path in paths {
            if path.is_file() {
                self.v.upload(path);
                sent = true;
            } else if path.is_dir() {
                self.say(tr.drop_folder);
            }
        }
        if sent {
            self.files.open = true;
            self.files.tab = 0;
        }
    }

    fn bar(&mut self, ui: &mut Ui, l: &Look, tr: &Tr, s: &mut Settings, fullscreen: bool) -> Option<End> {
        let mut end = None;
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, l.pal.hairline));
        let inner = rect.shrink2(vec2(8.0, 0.0));
        let width = rect.width();

        let mut right = ui.new_child(UiBuilder::new().id_salt("bar-right").max_rect(inner).layout(Layout::right_to_left(Align::Center)));
        let (glyph, hint) = if fullscreen { (icon::CORNERS_IN, tr.exit_fullscreen) } else { (icon::CORNERS_OUT, tr.fullscreen) };
        if icon_button(&mut right, l, glyph, 32.0, hint, false).clicked() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
            self.bar_hold = Instant::now() + Duration::from_millis(2500);
        }
        right.add_space(2.0);
        let keys = if width >= 840.0 {
            bar_button(&mut right, l, Some(icon::KEYBOARD), tr.keys)
        } else {
            icon_button(&mut right, l, icon::KEYBOARD, 32.0, tr.keys, false)
        };
        if keys.clicked() {
            self.toggle_popup(Popup::Keys, keys.rect);
        }
        if s.files {
            right.add_space(2.0);
            let open = self.files.open;
            let files = if width >= 940.0 {
                bar_button(&mut right, l, Some(icon::FOLDER_SIMPLE), tr.files_button)
            } else {
                icon_button(&mut right, l, icon::FOLDER_SIMPLE, 32.0, tr.files_button, open)
            };
            if files.clicked() {
                self.files.open = !open;
            }
        }
        if self.has(FEAT_AUDIO) && platform::can_play_sound() {
            right.add_space(2.0);
            let (glyph, hint) = if self.sound_on { (icon::SPEAKER_HIGH, tr.sound_hint_on) } else { (icon::SPEAKER_SLASH, tr.sound_hint_off) };
            if icon_button(&mut right, l, glyph, 32.0, hint, false).clicked() {
                if self.set_sound(!self.sound_on) {
                    s.sound = self.sound_on;
                } else {
                    self.say(tr.note_no_speaker);
                }
            }
        }
        if self.monitors.1.len() > 1 {
            right.add_space(2.0);
            let b = icon_button(&mut right, l, icon::MONITOR, 32.0, tr.monitors, false);
            if b.clicked() {
                self.toggle_popup(Popup::Monitors, b.rect);
            }
        }
        if width >= 760.0 {
            right.add_space(4.0);
            let mut q = s.quality as usize;
            if segmented(&mut right, l, "bar-quality", &mut q, &[tr.q_low, tr.q_mid, tr.q_high], if width >= 1000.0 { 252.0 } else { 216.0 }) {
                s.quality = q as u8;
            }
        }
        if width >= 1080.0 {
            right.add_space(8.0);
            let rtt = self.v.stats.rtt_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let text = format!("{rtt:.0} {}  ·  {:.0} {}  ·  {:.1} {}", tr.ms, self.fps, tr.fps_unit, self.mbit, tr.mbit);
            label(&mut right, &text, regular(12.5), l.pal.text3);
        }
        let room_right = right.min_rect().left() - 14.0;

        let mut left = ui.new_child(UiBuilder::new().id_salt("bar-left").max_rect(inner).layout(Layout::left_to_right(Align::Center)));
        if bar_button(&mut left, l, Some(icon::ARROW_LEFT), tr.disconnect).clicked() {
            end = Some(End::Left);
        }
        // Show the current transport even on windows without room for the
        // detailed statistics. The name/resolution can be clipped instead.
        if room_right - left.min_rect().right() >= 100.0 {
            left.add_space(10.0);
            let (caption, color) = crate::home::path_label(tr, l, &self.v.link);
            label(&mut left, caption, regular(12.5), color);
        }
        let x = left.min_rect().right() + 14.0;
        if room_right - x > 60.0 {
            let clip = Rect::from_min_max(pos2(x, rect.top()), pos2(room_right, rect.bottom()));
            let p = ui.painter().with_clip_rect(clip);
            let pretty_code;
            let name = if self.host_name.is_empty() {
                pretty_code = crate::home::pretty(&self.code);
                pretty_code.as_str()
            } else {
                self.host_name.as_str()
            };
            let drawn = p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, name, semibold(14.5), l.pal.text);
            if self.size.0 > 0 {
                let size = format!("{} × {}", self.size.0, self.size.1);
                p.text(pos2(drawn.right() + 10.0, rect.center().y + 0.5), Align2::LEFT_CENTER, size, regular(12.5), l.pal.text3);
            }
        }
        end
    }

    fn toggle_popup(&mut self, which: Popup, anchor: Rect) {
        self.popup = if self.popup == which { Popup::None } else { which };
        self.popup_anchor = anchor;
    }

    /// The lists that drop from the bar: key combinations the local system
    /// would otherwise keep for itself, and the monitors of the other computer.
    fn popups(&mut self, ctx: &Context, l: &Look, tr: &Tr) {
        match self.popup {
            Popup::None => {}
            Popup::Keys => {
                use keys::*;
                let items: [(&str, &str, Action); 9] = [
                    (tr.k_win, "Win", Action::Chord(&[VK_LWIN])),
                    (tr.k_alt_tab, "Alt+Tab", Action::Chord(&[VK_MENU, VK_TAB])),
                    (tr.k_desktop, "Win+D", Action::Chord(&[VK_LWIN, 0x44])),
                    (tr.k_explorer, "Win+E", Action::Chord(&[VK_LWIN, 0x45])),
                    (tr.k_taskmgr, "Ctrl+Shift+Esc", Action::Chord(&[VK_CONTROL, VK_SHIFT, VK_ESCAPE])),
                    (tr.k_close, "Alt+F4", Action::Chord(&[VK_MENU, VK_F4])),
                    (tr.k_printscreen, "PrtSc", Action::Chord(&[VK_SNAPSHOT])),
                    (tr.k_cad, "Ctrl+Alt+Del", Action::Sas),
                    (tr.k_refresh, "", Action::Refresh),
                ];
                let lines: Vec<(String, String, bool)> = items.iter().map(|(a, b, _)| (a.to_string(), b.to_string(), false)).collect();
                match self.menu(ctx, l, "keys-menu", 280.0, &lines) {
                    Picked::Item(i) => {
                        match items[i].2 {
                            Action::Chord(keys) => self.chord(keys),
                            Action::Refresh => self.v.send(Msg::Refresh),
                            Action::Sas => self.v.send(Msg::Sas),
                        }
                        self.popup = Popup::None;
                    }
                    Picked::Away => self.popup = Popup::None,
                    Picked::Nothing => {}
                }
            }
            Popup::Monitors => {
                let (current, list) = self.monitors.clone();
                let lines: Vec<(String, String, bool)> = list
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let size = format!("{} × {}", m.width, m.height);
                        let detail = if m.primary { format!("{size}, {}", tr.monitor_primary) } else { size };
                        (tr.monitor_n.replace("{}", &(i + 1).to_string()), detail, i == current)
                    })
                    .collect();
                match self.menu(ctx, l, "monitors-menu", 300.0, &lines) {
                    Picked::Item(i) => {
                        if i != current {
                            self.v.send(Msg::SelectMonitor { index: i as u8 });
                        }
                        self.popup = Popup::None;
                    }
                    Picked::Away => self.popup = Popup::None,
                    Picked::Nothing => {}
                }
            }
        }
    }

    /// A list under the button it belongs to: (name, detail, marked).
    fn menu(&self, ctx: &Context, l: &Look, id: &str, w: f32, items: &[(String, String, bool)]) -> Picked {
        let row = 36.0;
        let anchor = self.popup_anchor;
        let right_edge = ctx.screen_rect().right() - 8.0;
        let pos = pos2((anchor.right().min(right_edge) - w).max(8.0), anchor.bottom() + 10.0);
        let marks = items.iter().any(|i| i.2);
        let mut chosen = None;
        let area = egui::Area::new(Id::new(id)).order(Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(w, items.len() as f32 * row + 12.0), Sense::click());
            let shadow = Shadow { offset: [0, 12], blur: 32, spread: 0, color: l.pal.shadow };
            ui.painter().add(shadow.as_shape(rect, cr(14.0)));
            ui.painter().rect_filled(rect, cr(14.0), l.pal.popup);
            ui.painter().add(rim_shape(rect, 14.0, l.pal.rim, l.pal.rim_low));
            for (i, (name, detail, marked)) in items.iter().enumerate() {
                let r = Rect::from_min_size(pos2(rect.left() + 6.0, rect.top() + 6.0 + row * i as f32), vec2(w - 12.0, row));
                let resp = ui.interact(r, Id::new((id, i)), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if resp.hovered() {
                    ui.painter().rect_filled(r, cr(9.0), fade(l.pal.text, 0.08));
                }
                let mut x = r.left() + 10.0;
                if marks {
                    if *marked {
                        ui.painter().text(pos2(x + 7.0, r.center().y), Align2::CENTER_CENTER, icon::CHECK, icons(15.0), l.pal.accent);
                    }
                    x += 24.0;
                }
                ui.painter().text(pos2(x, r.center().y), Align2::LEFT_CENTER, name, regular(14.0), l.pal.text);
                ui.painter().text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, detail, regular(12.5), l.pal.text3);
                if resp.clicked() {
                    chosen = Some(i);
                }
            }
        });
        if let Some(i) = chosen {
            return Picked::Item(i);
        }
        if area.response.clicked_elsewhere() {
            let on_anchor = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| anchor.contains(p));
            if !on_anchor {
                return Picked::Away;
            }
        }
        Picked::Nothing
    }

    fn chord(&mut self, keys: &[u16]) {
        for k in keys {
            self.v.send(Msg::Key { code: *k, down: true });
        }
        for k in keys.iter().rev() {
            self.v.send(Msg::Key { code: *k, down: false });
        }
    }

    /// A short message at the bottom of the screen that goes away by itself.
    fn show_toast(&mut self, ctx: &Context, l: &Look) {
        let Some((text, since)) = &self.toast else { return };
        let age = since.elapsed().as_secs_f32();
        if age > 7.0 {
            self.toast = None;
            return;
        }
        let alpha = (age / 0.18).min(1.0) * ((7.0 - age) / 0.5).clamp(0.0, 1.0);
        // Over the remote screen, not over the panel beside it.
        let mut screen = ctx.screen_rect();
        if self.files.open {
            screen.max.x = (screen.max.x - PANEL).max(screen.min.x + 200.0);
        }
        let p = ctx.layer_painter(egui::LayerId::new(Order::Foreground, Id::new("session-toast")));
        let wrap = (screen.width() - 80.0).clamp(160.0, 560.0);
        let galley = p.layout(text.clone(), regular(13.5), fade(l.pal.text, alpha), wrap);
        let size = galley.size() + vec2(36.0, 24.0);
        let rect = Rect::from_center_size(pos2(screen.center().x, screen.bottom() - 34.0 - size.y / 2.0), size);
        let shadow = Shadow { offset: [0, 10], blur: 28, spread: 0, color: fade(l.pal.shadow, alpha) };
        p.add(shadow.as_shape(rect, cr(14.0)));
        p.rect_filled(rect, cr(14.0), fade(l.pal.popup, alpha));
        p.add(rim_shape(rect, 14.0, fade(l.pal.rim, alpha), fade(l.pal.rim_low, alpha)));
        p.galley(rect.min + vec2(18.0, 12.0), galley, l.pal.text);
        ctx.request_repaint_after(Duration::from_millis(60));
    }

    fn stage(&mut self, ui: &mut Ui, l: &Look, tr: &Tr, s: &Settings) {
        let area = ui.max_rect();
        let id = Id::new("remote-screen");
        let resp = ui.interact(area, id, Sense::click_and_drag());
        // The keyboard belongs to the remote screen: Tab, arrows and Escape
        // must not move the focus around this window. A text field of the
        // files panel keeps it while it is being typed into.
        ui.memory_mut(|m| {
            m.request_focus(id);
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
        });
        let Some(tex) = &self.picture else {
            if self.hidden {
                hidden_note(ui, l, tr, area);
            } else {
                spinner(ui, area.center() - vec2(0.0, 18.0), 12.0, l.pal.text2);
                ui.painter().text(area.center() + vec2(0.0, 18.0), Align2::CENTER_CENTER, tr.waiting_picture, regular(14.0), l.pal.text2);
            }
            return;
        };
        // Fit the picture into the window; near its natural size show it
        // pixel for pixel, which is the sharpest.
        let ppp = ui.ctx().pixels_per_point();
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let mut scale = (area.width() * ppp / w).min(area.height() * ppp / h);
        if (1.0..1.25).contains(&scale) {
            scale = 1.0;
        }
        let size = vec2(w, h) * scale / ppp;
        let min = area.center() - size / 2.0;
        let pic = Rect::from_min_size(pos2((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp), size);
        ui.painter().image(tex.id(), pic, UV01, Color32::WHITE);
        if self.hidden {
            // The last picture stays, dimmed, under the explanation.
            ui.painter().rect_filled(pic, 0.0, Color32::from_black_alpha(140));
            hidden_note(ui, l, tr, area);
        }
        self.pointers(ui, &resp, pic, scale / ppp);
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            drop_note(ui, l, tr, area, &self.host_name);
        }
        self.input(ui.ctx(), &resp, pic, s);
    }

    /// Draws the pointer of the other computer where our mouse is, and a
    /// mark where someone over there moved theirs.
    fn pointers(&mut self, ui: &Ui, resp: &Response, pic: Rect, per_pixel: f32) {
        // Pointer pictures are in pixels of that screen; they are never
        // drawn so small that they are hard to find.
        let k = per_pixel.max(0.8 / ui.ctx().pixels_per_point());
        let shape = self.cursors.get(&self.cursor);
        if let Some((x, y, at)) = self.ghost {
            let age = at.elapsed().as_secs_f32();
            if age > 1.6 {
                self.ghost = None;
            } else {
                let alpha = (1.6 - age).min(1.0) * 0.85;
                let p = pic.min + vec2(x as f32 / 65535.0 * pic.width(), y as f32 / 65535.0 * pic.height());
                let painter = ui.painter().with_clip_rect(pic);
                painter.circle_stroke(p, 13.0, Stroke::new(2.0_f32, fade(Color32::from_rgb(108, 150, 255), alpha)));
                if let Some(c) = shape {
                    painter.image(c.tex.id(), Rect::from_min_size(p - c.hot * k, c.size * k), UV01, fade(Color32::WHITE, alpha));
                }
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            }
        }
        let over = resp.contains_pointer() && self.popup == Popup::None;
        if let (true, Some(c), Some(p)) = (over && !self.hidden, shape, ui.ctx().input(|i| i.pointer.latest_pos())) {
            if pic.contains(p) {
                ui.ctx().set_cursor_icon(CursorIcon::None);
                ui.painter().image(c.tex.id(), Rect::from_min_size(p - c.hot * k, c.size * k), UV01, Color32::WHITE);
            }
        }
    }

    fn remote_point(p: Pos2, pic: Rect) -> (u16, u16) {
        let fx = ((p.x - pic.left()) / pic.width().max(1.0)).clamp(0.0, 1.0);
        let fy = ((p.y - pic.top()) / pic.height().max(1.0)).clamp(0.0, 1.0);
        ((fx * 65535.0).round() as u16, (fy * 65535.0).round() as u16)
    }

    fn mouse_to(&self, p: Pos2, pic: Rect) {
        let (x, y) = Self::remote_point(p, pic);
        self.v.send(Msg::Mouse { x, y });
    }

    fn input(&mut self, ctx: &Context, resp: &Response, pic: Rect, s: &Settings) {
        let (events, modifiers, focused) = ctx.input(|i| (i.events.clone(), i.modifiers, i.focused));
        let over = resp.contains_pointer();
        // While something in the files panel is being typed into, the keys are its own.
        let typing_here = ctx.memory(|m| m.focused()).is_some_and(|f| f != resp.id);
        for event in &events {
            match event {
                Event::PointerMoved(p) => {
                    if over || self.buttons.iter().any(|b| *b) {
                        self.mouse_to(*p, pic);
                    }
                }
                Event::PointerButton { pos, button, pressed, modifiers } => {
                    let b = match button {
                        egui::PointerButton::Primary => BTN_LEFT,
                        egui::PointerButton::Secondary => BTN_RIGHT,
                        egui::PointerButton::Middle => BTN_MIDDLE,
                        egui::PointerButton::Extra1 => BTN_BACK,
                        egui::PointerButton::Extra2 => BTN_FORWARD,
                    };
                    if *pressed {
                        if over {
                            self.sync_mods(*modifiers);
                            self.mouse_to(*pos, pic);
                            self.v.send(Msg::Button { button: b, down: true });
                            self.buttons[b as usize] = true;
                        }
                    } else if std::mem::take(&mut self.buttons[b as usize]) {
                        self.mouse_to(*pos, pic);
                        self.v.send(Msg::Button { button: b, down: false });
                    }
                }
                Event::MouseWheel { unit, delta, modifiers } => {
                    if over {
                        self.sync_mods(*modifiers);
                        self.scroll(*unit, *delta);
                    }
                }
                _ if typing_here => {}
                Event::Key { key, pressed, modifiers, .. } => self.key(*key, *pressed, *modifiers, s.raw_keys),
                Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                    // With Ctrl or Alt held the keys themselves were sent instead.
                    if !s.raw_keys && !self.mods.ctrl && !self.mods.alt && !text.is_empty() {
                        self.v.send(Msg::Text { text: text.clone() });
                    }
                }
                Event::Copy | Event::Cut | Event::Paste(_) => {
                    // These carry no modifiers of their own; the ones held now are the best guess.
                    self.sync_mods(modifiers);
                    match event {
                        Event::Copy => self.clipboard_key(0, None, s),
                        Event::Cut => self.clipboard_key(1, None, s),
                        Event::Paste(text) => self.clipboard_key(2, Some(text.clone()), s),
                        _ => {}
                    }
                }
                Event::WindowFocused(false) => self.release_all(),
                _ => {}
            }
        }
        if focused && !typing_here {
            self.sync_mods(modifiers);
        }
    }

    /// Makes Ctrl, Alt and Shift on the other computer match ours.
    fn sync_mods(&mut self, m: Modifiers) {
        let want = Mods { ctrl: m.ctrl || m.command, alt: m.alt, shift: m.shift };
        for (now, was, vk) in [
            (want.ctrl, &mut self.mods.ctrl, keys::VK_CONTROL),
            (want.alt, &mut self.mods.alt, keys::VK_MENU),
            (want.shift, &mut self.mods.shift, keys::VK_SHIFT),
        ] {
            if now != *was {
                *was = now;
                self.v.send(Msg::Key { code: vk, down: now });
            }
        }
    }

    fn key(&mut self, key: egui::Key, pressed: bool, m: Modifiers, raw: bool) {
        // Escape closes an open list and goes no further.
        if self.popup != Popup::None && key == egui::Key::Escape {
            self.popup = Popup::None;
            return;
        }
        self.sync_mods(m);
        let Some(vk) = keys::vk(key) else { return };
        if !pressed {
            if self.keys_down.remove(&vk) {
                self.v.send(Msg::Key { code: vk, down: false });
            } else if (key == egui::Key::V && self.mods.ctrl) || (key == egui::Key::Insert && self.mods.shift && !self.mods.ctrl) {
                // The toolkit turns the paste shortcut into a clipboard event
                // and hides the press; when our clipboard holds no text there
                // is no event either, and this release is all that arrives.
                if !std::mem::take(&mut self.paste_done) {
                    self.press_clipboard_key(2);
                }
            }
            return;
        }
        // Letters, digits and signs travel as text unless a shortcut is being pressed.
        if keys::printable(key) && !raw && !self.mods.ctrl && !self.mods.alt {
            return;
        }
        self.keys_down.insert(vk);
        self.v.send(Msg::Key { code: vk, down: true });
    }

    /// Copy (0), cut (1) or paste (2): presses Ctrl+C, X or V on the other
    /// computer and keeps the two clipboards in step.
    fn clipboard_key(&mut self, which: usize, pasted: Option<String>, s: &Settings) {
        if which == 2 {
            if s.clipboard {
                self.push_clipboard(pasted);
            }
            self.paste_done = true;
        }
        self.press_clipboard_key(which);
    }

    fn press_clipboard_key(&mut self, which: usize) {
        let vk = [0x43u16, 0x58, 0x56][which];
        let tap = |v: &ViewerSession| {
            v.send(Msg::Key { code: vk, down: true });
            v.send(Msg::Key { code: vk, down: false });
        };
        if self.mods.ctrl {
            tap(&self.v);
        } else {
            // Shift+Insert and the like: press plain Ctrl+letter there.
            let shift = self.mods.shift;
            if shift {
                self.v.send(Msg::Key { code: keys::VK_SHIFT, down: false });
            }
            self.v.send(Msg::Key { code: keys::VK_CONTROL, down: true });
            tap(&self.v);
            self.v.send(Msg::Key { code: keys::VK_CONTROL, down: false });
            if shift {
                self.v.send(Msg::Key { code: keys::VK_SHIFT, down: true });
            }
        }
    }

    /// Sends our clipboard text to the other computer if it has changed.
    fn push_clipboard(&mut self, known: Option<String>) {
        let fresh = known.or_else(|| self.clipboard.as_mut().and_then(|c| c.changed()));
        if let Some(text) = fresh {
            if !text.is_empty() && text.len() <= 1_000_000 && self.clip_synced.as_deref() != Some(text.as_str()) {
                self.v.send(Msg::Clipboard { text: text.clone() });
                self.clip_synced = Some(text);
            }
        }
    }

    fn scroll(&mut self, unit: MouseWheelUnit, delta: Vec2) {
        let lines = match unit {
            MouseWheelUnit::Line => delta,
            MouseWheelUnit::Point => delta / 40.0,
            MouseWheelUnit::Page => delta * 10.0,
        };
        // 120 units are one notch of a wheel; up and right are positive.
        self.wheel += vec2(-lines.x, lines.y) * 120.0;
        let (dx, dy) = (self.wheel.x.trunc(), self.wheel.y.trunc());
        if dx != 0.0 || dy != 0.0 {
            self.wheel -= vec2(dx, dy);
            self.v.send(Msg::Wheel { dx: dx.clamp(-3000.0, 3000.0) as i16, dy: dy.clamp(-3000.0, 3000.0) as i16 });
        }
    }

    fn release_all(&mut self) {
        self.v.send(Msg::ReleaseAll);
        self.mods = Mods::default();
        self.buttons = [false; 5];
        self.keys_down.clear();
        self.paste_done = false;
    }
}

pub(crate) fn note_card(ui: &Ui, l: &Look, area: Rect, glyph: &str, tint: Color32, title: &str, why: &str) {
    let width = (area.width() - 40.0).clamp(220.0, 470.0);
    let (pad, mark) = (20.0, 44.0);
    let wrap = width - pad * 2.0 - mark;
    let p = ui.painter();
    let title = p.layout(title.to_string(), semibold(15.0), l.pal.text, wrap);
    let why = p.layout(why.to_string(), regular(13.0), l.pal.text2, wrap);
    let gap = if why.size().y > 0.0 && !why.is_empty() { 6.0 } else { 0.0 };
    let height = (pad * 2.0 + title.size().y + gap + if why.is_empty() { 0.0 } else { why.size().y }).max(pad * 2.0 + 24.0);
    let rect = Rect::from_center_size(area.center(), vec2(width, height));
    let shadow = Shadow { offset: [0, 12], blur: 32, spread: 0, color: l.pal.shadow };
    p.add(shadow.as_shape(rect, cr(16.0)));
    p.rect_filled(rect, cr(16.0), l.pal.popup);
    p.add(rim_shape(rect, 16.0, l.pal.rim, l.pal.rim_low));
    p.text(pos2(rect.left() + pad + 12.0, rect.top() + pad + 10.0), Align2::CENTER_CENTER, glyph, icons(24.0), tint);
    let left = rect.left() + pad + mark;
    let title_height = title.size().y;
    let top = if why.is_empty() { rect.center().y - title_height / 2.0 } else { rect.top() + pad };
    p.galley(pos2(left, top), title, l.pal.text);
    if !why.is_empty() {
        p.galley(pos2(left, rect.top() + pad + title_height + gap), why, l.pal.text2);
    }
}

/// Says why there is no fresh picture: the other computer cannot see its own screen.
fn hidden_note(ui: &Ui, l: &Look, tr: &Tr, area: Rect) {
    note_card(ui, l, area, icon::LOCK_SIMPLE, l.pal.warn, tr.screen_hidden, tr.screen_hidden_why);
}

/// Shown while files are held over the window.
fn drop_note(ui: &Ui, l: &Look, tr: &Tr, area: Rect, name: &str) {
    ui.painter().rect_filled(area, 0.0, Color32::from_black_alpha(120));
    note_card(ui, l, area, icon::UPLOAD_SIMPLE, l.pal.accent, &tr.drop_here.replace("{}", name), "");
}

fn bar_button(ui: &mut Ui, l: &Look, icon: Option<&str>, text: &str) -> Response {
    small_button(ui, l, icon, text)
}
