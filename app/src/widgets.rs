//! The controls of the interface, painted by hand in the glass style.
use crate::theme::{cr, fade, glass_shapes, icons, mix, paint_glass, regular, rim_shape, semibold, Depth, Look};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    pos2, vec2, Align, Align2, Color32, CursorIcon, FontId, Id, Layout, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2,
};

pub const CARD_RADIUS: f32 = 22.0;
pub const CARD_PAD: f32 = 26.0;
pub const GAP: f32 = 20.0;

pub fn label(ui: &mut Ui, text: &str, font: FontId, color: Color32) -> Response {
    ui.add(egui::Label::new(egui::RichText::new(text).font(font).color(color)).selectable(false))
}

/// A small spaced-out heading in capitals.
pub fn caption(ui: &mut Ui, l: &Look, text: &str) -> Response {
    let mut job = LayoutJob::default();
    let format = TextFormat { font_id: semibold(11.0), color: l.pal.text3, extra_letter_spacing: 1.3, ..Default::default() };
    job.append(&text.to_uppercase(), 0.0, format);
    ui.add(egui::Label::new(job).selectable(false))
}

pub fn primary_button(ui: &mut Ui, l: &Look, text: &str, size: Vec2, enabled: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), enabled && resp.hovered(), 0.12);
        let r = if enabled && resp.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
        let p = ui.painter();
        p.rect_filled(r, cr(13.0), fade(mix(l.pal.primary, l.pal.primary_hover, hover), if enabled { 1.0 } else { 0.36 }));
        let ink = fade(l.pal.primary_text, if enabled { 1.0 } else { 0.7 });
        p.text(r.center(), Align2::CENTER_CENTER, text, semibold(15.0), ink);
    }
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Normal,
    Danger,
}

fn pill(ui: &mut Ui, l: &Look, icon: Option<&str>, text: &str, height: f32, size: f32, tone: Tone) -> Response {
    let color = if tone == Tone::Danger { l.pal.bad } else { l.pal.text };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), regular(size), color);
    let pad = (height * 0.38).round();
    let icon_w = if icon.is_some() { size + 9.0 } else { 0.0 };
    let gap = if icon.is_some() && text.is_empty() { -9.0 } else { 0.0 };
    let w = (pad + icon_w + gap + galley.size().x + pad).round().max(height);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
        let r = if resp.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
        let body = mix(l.pal.glass, l.pal.glass_hover, hover);
        paint_glass(ui.painter(), l, r, (height / 2.0).min(12.0), Depth::Control, body);
        let mut x = r.left() + pad;
        if let Some(i) = icon {
            ui.painter().text(pos2(x + size * 0.5, r.center().y), Align2::CENTER_CENTER, i, icons(size + 3.0), color);
            x += icon_w;
        }
        ui.painter().galley(pos2(x, r.center().y - galley.size().y / 2.0), galley, color);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// A secondary button: a glass pill as wide as its text.
pub fn glass_button(ui: &mut Ui, l: &Look, icon: Option<&str>, text: &str, tone: Tone) -> Response {
    pill(ui, l, icon, text, 36.0, 14.0, tone)
}

/// A lower button for the bar above the remote screen.
pub fn small_button(ui: &mut Ui, l: &Look, icon: Option<&str>, text: &str) -> Response {
    pill(ui, l, icon, text, 32.0, 13.5, Tone::Normal)
}

fn paint_icon_button(ui: &Ui, l: &Look, rect: Rect, resp: &Response, icon: &str, glassy: bool) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
    let r = if resp.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
    if glassy {
        paint_glass(ui.painter(), l, r, 11.0, Depth::Control, mix(l.pal.glass, l.pal.glass_hover, hover));
    } else if hover > 0.0 {
        ui.painter().rect_filled(r, cr(11.0), fade(l.pal.glass_hover, hover));
    }
    let ink = mix(l.pal.text2, l.pal.text, hover);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, icons((rect.height() * 0.52).round()), ink);
}

/// A square button with one icon. `glassy` gives it a visible glass body.
pub fn icon_button(ui: &mut Ui, l: &Look, icon: &str, size: f32, hint: &str, glassy: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    paint_icon_button(ui, l, rect, &resp, icon, glassy);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if hint.is_empty() {
        resp
    } else {
        resp.on_hover_text(hint)
    }
}

/// The same button at a place chosen by the caller.
pub fn icon_button_at(ui: &mut Ui, l: &Look, rect: Rect, id: Id, icon: &str, hint: &str, glassy: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    paint_icon_button(ui, l, rect, &resp, icon, glassy);
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if hint.is_empty() {
        resp
    } else {
        resp.on_hover_text(hint)
    }
}

/// Keep the full label available as a tooltip when it cannot fit on one line.
fn select_label(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> bool {
    if rect.width() <= 0.0 {
        return true;
    }
    let mut job = LayoutJob::simple(text.to_owned(), font, color, rect.width());
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = ui.fonts(|f| f.layout_job(job));
    let elided = galley.elided;
    let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(rect).galley(pos, galley, color);
    elided
}

/// The highlighted option can move independently of the committed selection.
#[allow(clippy::too_many_arguments)]
pub fn glass_select(
    ui: &mut Ui,
    l: &Look,
    salt: &str,
    selected: &str,
    items: &[&str],
    current: Option<usize>,
    width: f32,
    height: f32,
) -> Option<usize> {
    use egui::{Key, Modifiers};
    use egui_phosphor::regular as icon;

    let id = ui.make_persistent_id(("glass-select", salt));
    let popup = id.with("popup");
    let highlight = id.with("highlight");
    let (_, rect) = ui.allocate_space(vec2(width, height));
    let enabled = ui.is_enabled() && !items.is_empty();
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, enabled, selected));
    let was_open = ui.memory(|m| m.is_popup_open(popup));
    let mut open = was_open && enabled && ui.is_rect_visible(rect);
    let current = current.filter(|&i| i < items.len());
    let last = items.len().saturating_sub(1);
    let mut at = current.unwrap_or(0);
    if open {
        at = ui.data(|d| d.get_temp::<usize>(highlight)).unwrap_or(at).min(last);
    }
    let mut picked = None;
    let mut reveal = false;
    if enabled && resp.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { vertical_arrows: true, escape: open, ..Default::default() }));
    }
    if enabled && (open || resp.has_focus()) {
        ui.input_mut(|i| {
            if open && (i.consume_key(Modifiers::NONE, Key::Escape) || i.key_pressed(Key::Tab)) {
                open = false;
            } else if open && (i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Space)) {
                picked = Some(at);
                open = false;
            } else {
                let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp);
                let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown);
                let home = open && i.consume_key(Modifiers::NONE, Key::Home);
                let end = open && i.consume_key(Modifiers::NONE, Key::End);
                if up + down > 0 || home || end {
                    at = if home {
                        0
                    } else if end {
                        last
                    } else {
                        (at.saturating_sub(up) + down).min(last)
                    };
                    open = true;
                    reveal = true;
                }
            }
        });
    }
    // egui also reports Enter and Space as clicks for a focused button.
    if enabled && resp.clicked() && picked.is_none() {
        open = !was_open;
        resp.request_focus();
    }
    if open != was_open {
        ui.memory_mut(|m| if open { m.open_popup(popup) } else { m.close_popup() });
        reveal = open;
    }

    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(id.with("hover"), enabled && (open || resp.hovered()), 0.12);
        let radius = (height / 2.0).min(11.0);
        let r = if resp.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
        let body = mix(l.pal.glass, l.pal.glass_hover, hover);
        paint_glass(ui.painter(), l, r, radius, Depth::Control, body);
        if open || resp.has_focus() {
            ui.painter().rect_stroke(r, cr(radius), Stroke::new(1.25_f32, fade(l.pal.accent, 0.85)), StrokeKind::Inside);
        }
        let ink = if enabled { l.pal.text } else { l.pal.text3 };
        let label = Rect::from_min_max(r.min + vec2(12., 0.), r.max - vec2(33., 0.));
        let font = if height >= 40. { semibold(15.) } else { regular(13.5) };
        let cut = select_label(ui, label, selected, font, ink);
        let caret = if open { icon::CARET_UP } else { icon::CARET_DOWN };
        let tint = if open { l.pal.accent } else { mix(l.pal.text2, ink, hover) };
        ui.painter().text(pos2(r.right() - 16., r.center().y), Align2::CENTER_CENTER, caret, icons(15.), tint);
        if cut && !open {
            resp.clone().on_hover_text(selected);
        }
        if enabled && resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }
    if !open {
        return picked;
    }

    // The foreground popup is not clipped by the surrounding card or scroll area.
    let screen = ui.ctx().screen_rect();
    let below = screen.bottom() - rect.bottom();
    let above = rect.top() - screen.top();
    let list_height = (items.len() as f32 * 32.).min(256.);
    let up = below < list_height + 22. && above > below;
    let side = if up { egui::AboveOrBelow::Above } else { egui::AboveOrBelow::Below };
    let space = ((if up { above } else { below }) - 22.).max(32.);
    let mut anchor = resp.clone();
    anchor.rect = rect.expand2(vec2(0., 5.));
    let close = egui::popup::PopupCloseBehavior::CloseOnClickOutside;
    egui::popup::popup_above_or_below_widget(ui, popup, &anchor, side, close, |ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, true]).min_scrolled_height(32.).max_height(list_height.min(space)).show(
            ui,
            |ui| {
                let width = ui.available_width();
                for (index, &text) in items.iter().enumerate() {
                    let (r, row) = ui.allocate_exact_size(vec2(width, 32.), Sense::click() - Sense::focusable_noninteractive());
                    if reveal && index == at {
                        row.scroll_to_me(Some(Align::Center));
                    }
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    let checked = current == Some(index);
                    row.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, checked, text));
                    if row.clicked() {
                        picked = Some(index);
                    }
                    if row.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                        at = index;
                    }
                    let hot = index == at || row.hovered();
                    if checked || hot {
                        let color = if checked { fade(l.pal.accent, if hot { 0.20 } else { 0.12 }) } else { fade(l.pal.text, 0.08) };
                        ui.painter().rect_filled(r.shrink(1.), cr(8.), color);
                    }
                    let label = Rect::from_min_max(r.min + vec2(10., 0.), r.max - vec2(30., 0.));
                    let cut = select_label(ui, label, text, regular(13.5), l.pal.text);
                    if checked {
                        ui.painter().text(pos2(r.right() - 16., r.center().y), Align2::CENTER_CENTER, icon::CHECK, icons(16.), l.pal.accent);
                    }
                    let row = row.on_hover_cursor(CursorIcon::PointingHand);
                    if cut {
                        row.on_hover_text(text);
                    }
                }
            },
        );
    });
    ui.data_mut(|d| d.insert_temp(highlight, at));
    if picked.is_some() {
        ui.memory_mut(|m| m.close_popup());
        resp.request_focus();
    }
    picked
}

/// The track and percentage occupy a fixed width so dragging never shifts nearby controls.
pub fn opacity_slider(ui: &mut Ui, l: &Look, value: &mut u8, width: f32) {
    use egui::{Key, Modifiers};
    const MAX: u8 = 85;
    let original = *value;
    *value = (*value).min(MAX);
    let (id, rect) = ui.allocate_space(vec2(width, 32.));
    let right = rect.right() - 46.0_f32.min(rect.width() * 0.55);
    let hit = Rect::from_min_max(rect.min, pos2(right, rect.bottom()));
    let mut resp = ui.interact(hit, id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::PointingHand);
    let left = hit.left() + 10.;
    let right = (hit.right() - 10.).max(left + 1.);
    if let Some(pos) = resp.interact_pointer_pos() {
        *value = egui::remap_clamp(pos.x, left..=right, 0.0..=MAX as f32).round() as u8;
        resp.request_focus();
    }
    if resp.has_focus() && ui.is_enabled() {
        ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() }));
        ui.input_mut(|i| {
            let step = if i.modifiers.shift { 5 } else { 1 };
            let minus = i.count_and_consume_key(Modifiers::NONE, Key::ArrowLeft) + i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown);
            let plus = i.count_and_consume_key(Modifiers::NONE, Key::ArrowRight) + i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp);
            if i.consume_key(Modifiers::NONE, Key::Home) {
                *value = 0;
            } else if i.consume_key(Modifiers::NONE, Key::End) {
                *value = MAX;
            } else {
                *value = (*value as i32 + step * (plus as i32 - minus as i32)).clamp(0, MAX as i32) as u8;
            }
        });
    }
    if *value != original {
        resp.mark_changed();
    }
    let percent = format!("{} %", *value);
    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), *value as f64, &percent));
    if ui.is_rect_visible(rect) {
        let active = resp.hovered() || resp.dragged() || resp.has_focus();
        let hover = ui.ctx().animate_bool_with_time(id.with("hover"), active, 0.12);
        let p = ui.painter();
        let y = rect.center().y;
        let x = egui::lerp(left..=right, *value as f32 / MAX as f32);
        let rail = Rect::from_min_max(pos2(left, y - 3.), pos2(right, y + 3.));
        p.rect_filled(rail, cr(3.), l.pal.track);
        p.add(rim_shape(rail, 3., fade(l.pal.rim, 0.55), l.pal.rim_low));
        if *value > 0 {
            p.rect_filled(Rect::from_min_max(rail.min, pos2(x, rail.bottom())), cr(3.), l.pal.switch_on);
        }
        let c = pos2(x, y);
        let radius = 7. + hover;
        p.circle_filled(c + vec2(0., 1.), radius + 1., fade(l.pal.shadow, 0.8));
        p.circle_filled(c, radius, Color32::WHITE);
        p.circle_stroke(c, radius, Stroke::new(1.0_f32, fade(l.pal.switch_on, 0.35 + 0.65 * hover)));
        if resp.has_focus() {
            p.circle_stroke(c, radius + 2., Stroke::new(1.0_f32, fade(l.pal.accent, 0.6)));
        }
        p.text(pos2(rect.right() - 2., y), Align2::RIGHT_CENTER, percent, semibold(13.), mix(l.pal.text2, l.pal.text, hover));
    }
}

pub struct Field<'a> {
    pub hint: &'a str,
    pub password: bool,
    pub size: f32,
    pub height: f32,
    /// Room kept free at the right edge, for a button inside the field.
    pub trailing: f32,
    pub enabled: bool,
}

impl Default for Field<'_> {
    fn default() -> Self {
        Field { hint: "", password: false, size: 15.0, height: 44.0, trailing: 0.0, enabled: true }
    }
}

/// A text field. Returns its frame and the response of the text inside.
pub fn text_field(ui: &mut Ui, l: &Look, id: Id, text: &mut String, width: f32, o: Field) -> (Rect, Response) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, o.height), Sense::hover());
    let focus = ui.ctx().animate_bool_with_time(id.with("focus"), ui.memory(|m| m.has_focus(id)), 0.12);
    {
        let p = ui.painter();
        p.rect_filled(rect, cr(12.0), l.pal.field);
        if focus > 0.0 {
            p.rect_stroke(rect, cr(12.0), Stroke::new(3.0_f32, fade(l.pal.accent, 0.22 * focus)), StrokeKind::Outside);
        }
        p.rect_stroke(rect, cr(12.0), Stroke::new(1.0_f32, mix(l.pal.field_rim, l.pal.accent, focus)), StrokeKind::Inside);
    }
    let inner = Rect::from_min_max(rect.min + vec2(14.0, 1.0), rect.max - vec2(14.0 + o.trailing, 1.0));
    let layout = Layout::centered_and_justified(egui::Direction::LeftToRight);
    let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(inner).layout(layout));
    let hint = egui::RichText::new(o.hint).font(regular(o.size)).color(l.pal.text3);
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .frame(false)
        .hint_text(hint)
        .password(o.password)
        .font(regular(o.size))
        .text_color(if o.enabled { l.pal.text } else { l.pal.text2 })
        .margin(egui::Margin::ZERO)
        .desired_width(inner.width())
        .vertical_align(Align::Center)
        .interactive(o.enabled);
    let resp = child.add(edit);
    (rect, resp)
}

pub fn toggle(ui: &mut Ui, l: &Look, on: &mut bool) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(42.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_with_time(resp.id.with("on"), *on, 0.15);
        let p = ui.painter();
        p.rect_filled(rect, cr(12.0), mix(l.pal.track, l.pal.switch_on, t));
        p.add(rim_shape(rect, 12.0, fade(l.pal.rim, 0.5), fade(l.pal.rim_low, 0.6)));
        let c = pos2(egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t), rect.center().y);
        p.circle_filled(c + vec2(0.0, 1.0), 9.5, fade(Color32::BLACK, 0.2));
        p.circle_filled(c, 9.0, Color32::WHITE);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// A small box to tick, with its words beside it.
pub fn checkbox(ui: &mut Ui, l: &Look, on: &mut bool, text: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), regular(13.0), l.pal.text2);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(18.0 + 9.0 + galley.size().x, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_with_time(resp.id.with("on"), *on, 0.12);
        let b = Rect::from_min_size(pos2(rect.left(), rect.center().y - 9.0), vec2(18.0, 18.0));
        let p = ui.painter();
        p.rect_filled(b, cr(5.5), mix(l.pal.field, l.pal.switch_on, t));
        p.rect_stroke(b, cr(5.5), Stroke::new(1.0_f32, mix(l.pal.field_rim, l.pal.switch_on, t)), StrokeKind::Inside);
        if t > 0.0 {
            p.text(b.center(), Align2::CENTER_CENTER, egui_phosphor::regular::CHECK, icons(13.0), fade(Color32::WHITE, t));
        }
        let ink = if resp.hovered() { l.pal.text } else { l.pal.text2 };
        p.galley_with_override_text_color(pos2(b.right() + 9.0, rect.center().y - galley.size().y / 2.0), galley, ink);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// A row of options of which one is chosen. Returns true when it changed.
pub fn segmented(ui: &mut Ui, l: &Look, salt: &str, selected: &mut usize, labels: &[&str], width: f32) -> bool {
    let h = 34.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let id = ui.id().with(salt);
    let n = labels.len().max(1);
    let seg = (rect.width() - 4.0) / n as f32;
    let mut changed = false;
    let p = ui.painter().clone();
    p.rect_filled(rect, cr(11.0), l.pal.trough);
    p.rect_stroke(rect, cr(11.0), Stroke::new(1.0_f32, fade(l.pal.field_rim, 0.7)), StrokeKind::Inside);
    let at = ui.ctx().animate_value_with_time(id.with("at"), (*selected).min(n - 1) as f32, 0.16);
    let thumb = Rect::from_min_size(pos2(rect.left() + 2.0 + seg * at, rect.top() + 2.0), vec2(seg, h - 4.0));
    let lift = egui::epaint::Shadow { offset: [0, 1], blur: 5, spread: 0, color: fade(l.pal.shadow, 0.7) };
    p.add(lift.as_shape(thumb, cr(9.0)));
    p.rect_filled(thumb, cr(9.0), l.pal.thumb);
    p.add(rim_shape(thumb, 9.0, fade(l.pal.rim, 0.75), l.pal.rim_low));
    for (i, text) in labels.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + 2.0 + seg * i as f32, rect.top()), vec2(seg, h));
        let resp = ui.interact(r, id.with(i), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        let ink = if *selected == i || resp.hovered() { l.pal.text } else { l.pal.text2 };
        p.text(r.center(), Align2::CENTER_CENTER, *text, regular(13.5), ink);
    }
    changed
}

/// A quiet text link, optionally with an icon after it.
pub fn link(ui: &mut Ui, l: &Look, text: &str, icon_after: Option<&str>, ink: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), regular(14.0), ink);
    let w = galley.size().x + if icon_after.is_some() { 22.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
        let color = mix(ink, l.pal.text, hover);
        let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
        ui.painter().galley_with_override_text_color(pos, galley, color);
        if let Some(i) = icon_after {
            ui.painter().text(pos2(rect.right() - 8.0, rect.center().y + 1.0), Align2::CENTER_CENTER, i, icons(14.0), color);
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// A status light with a soft halo.
pub fn dot(p: &Painter, c: Pos2, color: Color32) {
    p.circle_filled(c, 7.5, fade(color, 0.2));
    p.circle_filled(c, 3.6, color);
}

pub fn spinner(ui: &Ui, c: Pos2, radius: f32, color: Color32) {
    let a0 = ui.input(|i| i.time) as f32 * 5.5;
    let points: Vec<Pos2> = (0..=20)
        .map(|i| {
            let a = a0 + i as f32 / 20.0 * 4.4;
            c + radius * vec2(a.cos(), a.sin())
        })
        .collect();
    ui.painter().add(Shape::line(points, Stroke::new(2.0_f32, color)));
    ui.ctx().request_repaint();
}

pub fn divider(ui: &mut Ui, l: &Look) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, l.pal.hairline);
}

fn card_content(ui: &mut Ui, salt: (&str, usize), rect: Rect, content: &mut dyn FnMut(&mut Ui, usize)) -> f32 {
    let inner = Rect::from_min_size(rect.min + vec2(CARD_PAD, CARD_PAD), vec2(rect.width() - 2.0 * CARD_PAD, f32::INFINITY));
    let mut child = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(inner).layout(Layout::top_down(Align::Min)));
    content(&mut child, salt.1);
    child.min_rect().height()
}

/// One glass card as wide as the space and as tall as its content.
pub fn card(ui: &mut Ui, l: &Look, salt: &str, content: &mut dyn FnMut(&mut Ui)) {
    let avail = ui.available_width();
    let top = ui.cursor().min;
    let slot = ui.painter().add(Shape::Noop);
    let h = card_content(ui, (salt, 0), Rect::from_min_size(top, vec2(avail, 0.0)), &mut |ui, _| content(ui)) + 2.0 * CARD_PAD;
    let rect = Rect::from_min_size(top, vec2(avail, h));
    ui.painter().set(slot, Shape::Vec(glass_shapes(l, rect, CARD_RADIUS, Depth::Card, l.pal.glass)));
    ui.allocate_rect(rect, Sense::hover());
}

/// Two glass cards of equal height side by side (or one under the other when
/// `stacked`). `content` is called for card 0 and card 1.
pub fn cards_row(ui: &mut Ui, l: &Look, salt: &str, stacked: bool, content: &mut dyn FnMut(&mut Ui, usize)) {
    let avail = ui.available_width();
    let top = ui.cursor().min;
    // The glass goes under the content but is only known once the content is
    // laid out, so its place among the shapes is reserved first.
    let slots = [ui.painter().add(Shape::Noop), ui.painter().add(Shape::Noop)];
    let mut used = Rect::from_min_size(top, vec2(avail, 0.0));
    if stacked {
        let mut y = top.y;
        for (i, slot) in slots.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(top.x, y), vec2(avail, 0.0));
            let h = card_content(ui, (salt, i), r, content) + 2.0 * CARD_PAD;
            let rect = Rect::from_min_size(r.min, vec2(avail, h));
            ui.painter().set(slot, Shape::Vec(glass_shapes(l, rect, CARD_RADIUS, Depth::Card, l.pal.glass)));
            y += h + GAP;
            used = used.union(rect);
        }
    } else {
        let w = ((avail - GAP) / 2.0).floor();
        let rects = [Rect::from_min_size(top, vec2(w, 0.0)), Rect::from_min_size(top + vec2(avail - w, 0.0), vec2(w, 0.0))];
        let mut h = 0f32;
        for (i, r) in rects.iter().enumerate() {
            h = h.max(card_content(ui, (salt, i), *r, content));
        }
        h += 2.0 * CARD_PAD;
        for (slot, r) in slots.into_iter().zip(rects) {
            let rect = Rect::from_min_size(r.min, vec2(w, h));
            ui.painter().set(slot, Shape::Vec(glass_shapes(l, rect, CARD_RADIUS, Depth::Card, l.pal.glass)));
            used = used.union(rect);
        }
    }
    ui.allocate_rect(used, Sense::hover());
}

/// One line of the settings: a title with an explanation on the left and a
/// control on the right.
pub fn setting(ui: &mut Ui, l: &Look, salt: &str, title: &str, desc: &str, control_width: f32, control: impl FnOnce(&mut Ui)) {
    let avail = ui.available_width();
    let top = ui.cursor().min;
    let text_w = (avail - control_width - 16.0).max(80.0);
    let text_rect = Rect::from_min_size(top, vec2(text_w, f32::INFINITY));
    let mut left = ui.new_child(UiBuilder::new().id_salt((salt, "text")).max_rect(text_rect).layout(Layout::top_down(Align::Min)));
    label(&mut left, title, regular(14.5), l.pal.text);
    if !desc.is_empty() {
        left.add_space(3.0);
        label(&mut left, desc, regular(12.5), l.pal.text2);
    }
    let h = left.min_rect().height().max(34.0);
    let control_rect = Rect::from_min_size(pos2(top.x + avail - control_width, top.y), vec2(control_width, h.min(40.0)));
    let mut right = ui.new_child(UiBuilder::new().id_salt((salt, "control")).max_rect(control_rect).layout(Layout::right_to_left(Align::Center)));
    control(&mut right);
    ui.allocate_rect(Rect::from_min_size(top, vec2(avail, h)), Sense::hover());
}

/// A strip across the page that says something important and may carry
/// buttons on the right.
pub fn banner(ui: &mut Ui, l: &Look, salt: &str, tint: Color32, icon: &str, text: &str, buttons: impl FnOnce(&mut Ui)) {
    let avail = ui.available_width();
    let rect = Rect::from_min_size(ui.cursor().min, vec2(avail, 58.0));
    paint_glass(ui.painter(), l, rect, 16.0, Depth::Card, mix(l.pal.glass, tint, 0.15));
    let inner = rect.shrink2(vec2(14.0, 0.0));
    let mut right = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(inner).layout(Layout::right_to_left(Align::Center)));
    buttons(&mut right);
    let text_left = inner.left() + 34.0;
    let text_right = right.min_rect().left().min(inner.right()) - 12.0;
    ui.painter().text(pos2(inner.left() + 12.0, rect.center().y), Align2::CENTER_CENTER, icon, icons(20.0), tint);
    let mut job = LayoutJob::simple(text.to_owned(), regular(14.0), l.pal.text, (text_right - text_left).max(60.0));
    job.wrap.max_rows = 2;
    job.wrap.overflow_character = Some('…');
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(pos2(text_left, rect.center().y - galley.size().y / 2.0), galley, l.pal.text);
    ui.allocate_rect(rect, Sense::hover());
}

#[cfg(test)]
mod glass_control_tests {
    use super::*;
    use crate::theme::{apply_style, apply_visuals, install_fonts, Pal, Tex};
    use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput};

    fn setup(pal: Pal) -> (Context, Look) {
        let ctx = Context::default();
        install_fonts(&ctx);
        apply_style(&ctx);
        apply_visuals(&ctx, &pal);
        let look = Look { pal, tex: Tex::new(&ctx) };
        (ctx, look)
    }

    fn key(key: Key) -> Vec<Event> {
        [true, false].into_iter().map(|pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }).collect()
    }

    fn draw(ctx: &Context, events: Vec<Event>, mut controls: impl FnMut(&mut Ui)) -> egui::FullOutput {
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(360., 280.)));
        ctx.run(RawInput { screen_rect, events, ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| controls(ui));
        })
    }

    #[test]
    fn glass_select_accepts_pointer_input_outside_the_parent_clip() {
        let (ctx, look) = setup(Pal::light());
        let frame = |events| {
            let mut selection = None;
            let out = draw(&ctx, events, |ui| {
                ui.set_clip_rect(Rect::from_min_size(ui.next_widget_position(), vec2(160., 32.)));
                let picked = glass_select(ui, &look, "menu", "First", &["First", "Second"], Some(0), 160., 32.);
                selection = selection.or(picked);
            });
            (selection, out)
        };
        let locate = |out: &egui::FullOutput, label: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
                    _ => None,
                })
                .expect("visible label")
        };
        let click = |pos| {
            frame(vec![Event::PointerMoved(pos)]);
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(vec![button(true)]);
            frame(vec![button(false)]).0
        };
        assert_eq!(click(locate(&frame(vec![]).1, "First")), None);
        assert!(ctx.memory(|m| m.any_popup_open()));
        let second = locate(&frame(vec![]).1, "Second");
        assert!(second.y > 48.);
        assert_eq!(click(second), Some(1));
        assert!(!ctx.memory(|m| m.any_popup_open()));
    }

    #[test]
    fn glass_select_keyboard_can_reach_the_last_row_and_cancel() {
        let (ctx, look) = setup(Pal::dark());
        let frame = |events, focus| {
            let mut selection = None;
            draw(&ctx, events, |ui| {
                if focus {
                    let id = ui.make_persistent_id(("glass-select", "menu"));
                    ui.memory_mut(|m| m.request_focus(id));
                }
                let picked = glass_select(ui, &look, "menu", "First", &["Long window name that cannot fit"; 32], Some(0), 150., 32.);
                selection = selection.or(picked);
            });
            selection
        };
        frame(vec![], true);
        assert_eq!(frame(key(Key::Enter), false), None);
        assert!(ctx.memory(|m| m.any_popup_open()));
        assert_eq!(frame(key(Key::End), false), None);
        assert_eq!(frame(key(Key::Enter), false), Some(31));
        assert!(!ctx.memory(|m| m.any_popup_open()));
        frame(key(Key::Space), false);
        assert!(ctx.memory(|m| m.any_popup_open()));
        assert_eq!(frame(key(Key::Escape), false), None);
        assert!(!ctx.memory(|m| m.any_popup_open()));
    }

    #[test]
    fn opacity_slider_clamps_and_supports_keyboard_endpoints() {
        let (ctx, look) = setup(Pal::dark());
        let mut value = u8::MAX;
        let mut frame = |events| {
            draw(&ctx, events, |ui| {
                let id = ui.next_auto_id();
                ui.memory_mut(|m| m.request_focus(id));
                opacity_slider(ui, &look, &mut value, 160.);
            });
            value
        };
        assert_eq!(frame(vec![]), 85);
        assert_eq!(frame(key(Key::ArrowLeft)), 84);
        assert_eq!(frame(key(Key::Home)), 0);
        assert_eq!(frame(key(Key::ArrowDown)), 0);
        assert_eq!(frame(key(Key::ArrowRight)), 1);
        assert_eq!(frame(key(Key::End)), 85);
    }
}
