//! The recent computers: tiles under the two cards of the start screen,
//! each with a small picture of that computer's screen. One click connects.
use crate::app::App;
use crate::config::{Recent, Store};
use crate::home::pretty;
use crate::i18n::Tr;
use crate::theme::{cr, fade, icons, mix, paint_glass, regular, semibold, Depth, Look};
use crate::widgets::*;
use egui::{pos2, vec2, Align2, Color32, Context, CornerRadius, CursorIcon, Id, Rect, Sense, TextureHandle, TextureOptions, Ui};
use egui_phosphor::regular as icon;
use std::collections::HashMap;

/// The pictures that have been read from the disk so far.
#[derive(Default)]
pub struct Thumbs {
    map: HashMap<String, Option<TextureHandle>>,
}

impl Thumbs {
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// The picture of this computer has changed on the disk.
    pub fn forget(&mut self, code: &str) {
        self.map.remove(code);
    }

    fn get(&mut self, ctx: &Context, store: &Store, code: &str) -> Option<TextureHandle> {
        self.map
            .entry(code.to_string())
            .or_insert_with(|| {
                let jpeg = std::fs::read(store.thumb_file(code)).ok()?;
                let (rgba, w, h) = vitro_core::codec::decode_thumbnail(&jpeg, 1024)?;
                let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                Some(ctx.load_texture(format!("thumb-{code}"), image, TextureOptions::LINEAR))
            })
            .clone()
    }
}

/// How long ago, in a few characters.
pub fn ago(tr: &Tr, then: u64, now: u64) -> String {
    if then == 0 {
        return String::new();
    }
    let secs = now.saturating_sub(then);
    match secs {
        0..=89 => tr.ago_now.to_string(),
        90..=3599 => tr.ago_min.replace("{}", &(secs / 60).max(2).to_string()),
        3600..=86_399 => tr.ago_hours.replace("{}", &(secs / 3600).to_string()),
        86_400..=172_799 => tr.ago_yesterday.to_string(),
        _ => tr.ago_days.replace("{}", &(secs / 86_400).to_string()),
    }
}

enum Chosen {
    Connect(String),
    Remove(String),
    ForgetPassword(String),
}

impl App {
    /// The row of recent computers. Shows nothing while there are none.
    pub fn recents(&mut self, ui: &mut Ui, l: &Look) {
        if self.s.recent.is_empty() {
            return;
        }
        let tr = self.tr();
        let busy = self.attempt.is_some();
        caption(ui, l, tr.recent);
        ui.add_space(12.0);

        let avail = ui.available_width();
        let cols = ((avail + 16.0) / 236.0).floor().clamp(1.0, 4.0) as usize;
        let gap = 16.0;
        let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor();
        let picture_h = (w * 0.5).round();
        let h = picture_h + 56.0;
        let top = ui.cursor().min;
        let now = crate::config::now();
        let list: Vec<Recent> = self.s.recent.clone();
        let rows = list.len().div_ceil(cols);
        let mut chosen = None;
        for (i, r) in list.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let rect = Rect::from_min_size(pos2(top.x + (w + gap) * col as f32, top.y + (h + gap) * row as f32), vec2(w, h));
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let id = Id::new(("recent", &r.code));
            let resp = ui.interact(rect, id, Sense::click());
            let hover = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered() && !busy, 0.12);
            paint_glass(ui.painter(), l, rect, 16.0, Depth::Card, mix(l.pal.glass, l.pal.glass_hover, hover));

            // The picture, or a quiet stand-in for it.
            let picture = Rect::from_min_size(rect.min + vec2(6.0, 6.0), vec2(w - 12.0, picture_h - 6.0));
            let round = CornerRadius { nw: 11, ne: 11, sw: 5, se: 5 };
            let thumb = if self.s.thumbs { self.thumbs.get(ui.ctx(), &self.backend.store, &r.code) } else { None };
            match thumb {
                Some(tex) => {
                    // Fills the frame; what does not fit is cut off evenly.
                    let size = tex.size_vec2();
                    let (pw, ph) = (picture.width() / size.x, picture.height() / size.y);
                    let k = pw.max(ph);
                    let (cut_x, cut_y) = ((1.0 - pw / k) / 2.0, (1.0 - ph / k) / 2.0);
                    let uv = Rect::from_min_max(pos2(cut_x, cut_y), pos2(1.0 - cut_x, 1.0 - cut_y));
                    egui::Image::new(&tex).corner_radius(round).uv(uv).paint_at(ui, picture);
                    ui.painter().rect_filled(picture, round, fade(Color32::BLACK, 0.12 * (1.0 - hover)));
                }
                None => {
                    ui.painter().rect_filled(picture, round, l.pal.trough);
                    ui.painter().text(picture.center(), Align2::CENTER_CENTER, icon::MONITOR, icons(34.0), fade(l.pal.text3, 0.7));
                }
            }

            // Name, code and when.
            let text_left = rect.left() + 14.0;
            let line1 = picture.bottom() + 18.0;
            let line2 = line1 + 19.0;
            let name = if r.name.is_empty() { pretty(&r.code) } else { r.name.clone() };
            let kept = !r.password.is_empty();
            let room = Rect::from_min_max(pos2(text_left, picture.bottom()), pos2(rect.right() - 12.0, rect.bottom()));
            let mut clip = room;
            if kept {
                clip.max.x -= 22.0;
            }
            ui.painter().with_clip_rect(clip).text(pos2(text_left, line1), Align2::LEFT_CENTER, &name, semibold(14.0), l.pal.text);
            let when = ago(tr, r.last, now);
            let code_text = if r.name.is_empty() { String::new() } else { pretty(&r.code) };
            let mut second = match (code_text.is_empty(), when.is_empty()) {
                (false, false) => format!("{code_text}  ·  {when}"),
                (false, true) => code_text,
                _ => when.clone(),
            };
            // A long code leaves no room for the time: the time says more,
            // and the code is in the hint.
            let fits = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), regular(12.0), l.pal.text3).size().x <= room.width();
            if !when.is_empty() && !fits(&second) {
                second = when;
            }
            ui.painter().with_clip_rect(room).text(pos2(text_left, line2), Align2::LEFT_CENTER, second, regular(12.0), l.pal.text3);
            if kept {
                let at = pos2(rect.right() - 20.0, line1);
                ui.painter().text(at, Align2::CENTER_CENTER, icon::KEY, icons(15.0), l.pal.text3);
            }

            // What can be done with the tile besides connecting.
            let mut over_button = false;
            if resp.hovered() || hover > 0.0 {
                let mut x = picture.right() - 6.0;
                let mut small = |ui: &mut Ui, glyph: &str, hint: &str, salt: &str| {
                    let r = Rect::from_min_size(pos2(x - 28.0, picture.top() + 6.0), vec2(28.0, 28.0));
                    x -= 32.0;
                    let b = ui.interact(r, id.with(salt), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint);
                    let ink = if b.hovered() { 1.0 } else { 0.86 };
                    ui.painter().rect_filled(r, cr(9.0), fade(Color32::from_rgb(16, 18, 24), 0.78 * hover));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, icons(15.0), fade(Color32::WHITE, ink * hover));
                    over_button |= b.hovered();
                    b.clicked()
                };
                if small(ui, icon::X, tr.recent_remove, "remove") {
                    chosen = Some(Chosen::Remove(r.code.clone()));
                }
                if kept && small(ui, icon::KEY, tr.recent_forget, "forget") {
                    chosen = Some(Chosen::ForgetPassword(r.code.clone()));
                }
            }
            if !busy {
                let hint = format!("{}\n{}", pretty(&r.code), if kept { tr.recent_hint_kept } else { tr.recent_hint });
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if !over_button {
                    let resp = resp.on_hover_text(hint);
                    if resp.clicked() && chosen.is_none() {
                        chosen = Some(Chosen::Connect(r.code.clone()));
                    }
                }
            }
        }
        let height = rows as f32 * h + (rows.max(1) - 1) as f32 * gap;
        ui.allocate_rect(Rect::from_min_size(top, vec2(avail, height)), Sense::hover());

        match chosen {
            Some(Chosen::Connect(code)) => self.connect_recent(ui.ctx(), &code),
            Some(Chosen::Remove(code)) => {
                let _ = std::fs::remove_file(self.backend.store.thumb_file(&code));
                self.thumbs.forget(&code);
                self.s.forget(&code);
            }
            Some(Chosen::ForgetPassword(code)) => self.forget_password(&code),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::EN;

    #[test]
    fn time_ago_reads_naturally() {
        let now = 1_000_000_000;
        assert_eq!(ago(&EN, 0, now), "");
        assert_eq!(ago(&EN, now - 20, now), "just now");
        assert_eq!(ago(&EN, now - 600, now), "10 min ago");
        assert_eq!(ago(&EN, now - 7300, now), "2 h ago");
        assert_eq!(ago(&EN, now - 100_000, now), "yesterday");
        assert_eq!(ago(&EN, now - 400_000, now), "4 d ago");
        assert_eq!(ago(&EN, now + 50, now), "just now", "a clock that went back does no harm");
    }
}
