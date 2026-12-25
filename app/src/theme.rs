//! Colours, fonts and the "glass" surfaces the interface is built from.
use crate::config::Theme;
use egui::epaint::tessellator::path::rounded_rectangle;
use egui::epaint::{CornerRadiusF32, Mesh, PathShape, PathStroke, RectShape, Shadow};
use egui::{
    pos2, vec2, Color32, ColorImage, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, LayerId, Rect, Shape, Stroke, StrokeKind,
    TextureHandle, TextureOptions, TextureWrapMode,
};
use std::sync::Arc;

pub const UV01: Rect = Rect { min: pos2(0.0, 0.0), max: pos2(1.0, 1.0) };

/// Every colour the interface uses. Blending the dark and the light set
/// gives a smooth change of theme.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pal {
    /// 1 in the dark theme, 0 in the light one.
    pub dark: f32,
    pub bg_top: Color32,
    pub bg_bottom: Color32,
    pub blobs: [Color32; 3],
    pub grain: Color32,
    /// Glass: body, body under the pointer, light falling on the top, rim.
    pub glass: Color32,
    pub glass_hover: Color32,
    pub sheen: Color32,
    pub rim: Color32,
    pub rim_low: Color32,
    pub hairline: Color32,
    pub shadow: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub field: Color32,
    pub field_rim: Color32,
    pub primary: Color32,
    pub primary_hover: Color32,
    pub primary_text: Color32,
    pub thumb: Color32,
    /// The trough a segmented control's thumb slides in.
    pub trough: Color32,
    pub track: Color32,
    pub switch_on: Color32,
    pub popup: Color32,
    pub bar: Color32,
    pub stage: Color32,
}

/// A colour with the given opacity, mixed the way the screen mixes it
/// (the toolkit's own constructor treats opacity differently and makes
/// faint whites far too bright).
fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color32 {
    let m = |c: u8| (c as f32 * a).round() as u8;
    Color32::from_rgba_premultiplied(m(r), m(g), m(b), (a * 255.0).round() as u8)
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// The same colour, more transparent.
pub fn fade(c: Color32, k: f32) -> Color32 {
    c.gamma_multiply(k.clamp(0.0, 1.0))
}

impl Pal {
    pub fn dark() -> Pal {
        Pal {
            dark: 1.0,
            bg_top: Color32::from_rgb(11, 13, 19),
            bg_bottom: Color32::from_rgb(5, 6, 9),
            blobs: [rgba(58, 104, 255, 0.58), rgba(142, 88, 255, 0.40), rgba(24, 190, 172, 0.27)],
            grain: rgba(255, 255, 255, 0.55),
            glass: rgba(255, 255, 255, 0.065),
            glass_hover: rgba(255, 255, 255, 0.12),
            sheen: rgba(255, 255, 255, 0.10),
            rim: rgba(255, 255, 255, 0.36),
            rim_low: rgba(255, 255, 255, 0.06),
            hairline: rgba(255, 255, 255, 0.085),
            shadow: rgba(0, 0, 0, 0.42),
            text: Color32::from_rgb(243, 245, 249),
            text2: Color32::from_rgb(168, 176, 191),
            text3: Color32::from_rgb(112, 120, 136),
            accent: Color32::from_rgb(132, 170, 255),
            ok: Color32::from_rgb(86, 214, 142),
            warn: Color32::from_rgb(245, 186, 82),
            bad: Color32::from_rgb(255, 120, 120),
            field: rgba(0, 0, 0, 0.30),
            field_rim: rgba(255, 255, 255, 0.11),
            primary: Color32::from_rgb(243, 245, 249),
            primary_hover: Color32::from_rgb(255, 255, 255),
            primary_text: Color32::from_rgb(10, 12, 17),
            thumb: rgba(255, 255, 255, 0.15),
            trough: rgba(0, 0, 0, 0.30),
            track: rgba(255, 255, 255, 0.12),
            switch_on: Color32::from_rgb(82, 126, 255),
            popup: Color32::from_rgb(24, 27, 36),
            bar: rgba(13, 15, 21, 0.90),
            stage: Color32::from_rgb(4, 5, 7),
        }
    }

    pub fn light() -> Pal {
        Pal {
            dark: 0.0,
            bg_top: Color32::from_rgb(244, 246, 250),
            bg_bottom: Color32::from_rgb(228, 233, 242),
            blobs: [rgba(92, 142, 255, 0.40), rgba(188, 148, 255, 0.34), rgba(92, 218, 198, 0.28)],
            grain: rgba(255, 255, 255, 0.35),
            glass: rgba(255, 255, 255, 0.60),
            glass_hover: rgba(255, 255, 255, 0.82),
            sheen: rgba(255, 255, 255, 0.55),
            rim: rgba(255, 255, 255, 0.98),
            rim_low: rgba(255, 255, 255, 0.50),
            hairline: rgba(24, 34, 58, 0.09),
            shadow: rgba(34, 50, 92, 0.16),
            text: Color32::from_rgb(13, 16, 22),
            text2: Color32::from_rgb(72, 81, 99),
            text3: Color32::from_rgb(128, 138, 156),
            accent: Color32::from_rgb(42, 100, 246),
            ok: Color32::from_rgb(24, 152, 84),
            warn: Color32::from_rgb(190, 120, 8),
            bad: Color32::from_rgb(214, 56, 56),
            field: rgba(255, 255, 255, 0.70),
            field_rim: rgba(24, 34, 58, 0.13),
            primary: Color32::from_rgb(13, 16, 22),
            primary_hover: Color32::from_rgb(38, 44, 58),
            primary_text: Color32::from_rgb(255, 255, 255),
            thumb: rgba(255, 255, 255, 0.98),
            trough: rgba(24, 34, 58, 0.085),
            track: rgba(24, 34, 58, 0.14),
            switch_on: Color32::from_rgb(42, 100, 246),
            popup: Color32::from_rgb(255, 255, 255),
            bar: rgba(246, 248, 251, 0.92),
            stage: Color32::from_rgb(214, 219, 229),
        }
    }

    pub fn of(theme: Theme) -> Pal {
        match theme {
            Theme::Dark => Pal::dark(),
            Theme::Light => Pal::light(),
        }
    }

    /// `t` = 1 gives the dark set, 0 the light one, anything between a blend.
    pub fn blend(t: f32) -> Pal {
        if t >= 1.0 {
            return Pal::dark();
        }
        if t <= 0.0 {
            return Pal::light();
        }
        let (a, b) = (Pal::light(), Pal::dark());
        let m = |x: Color32, y: Color32| mix(x, y, t);
        Pal {
            dark: t,
            bg_top: m(a.bg_top, b.bg_top),
            bg_bottom: m(a.bg_bottom, b.bg_bottom),
            blobs: [m(a.blobs[0], b.blobs[0]), m(a.blobs[1], b.blobs[1]), m(a.blobs[2], b.blobs[2])],
            grain: m(a.grain, b.grain),
            glass: m(a.glass, b.glass),
            glass_hover: m(a.glass_hover, b.glass_hover),
            sheen: m(a.sheen, b.sheen),
            rim: m(a.rim, b.rim),
            rim_low: m(a.rim_low, b.rim_low),
            hairline: m(a.hairline, b.hairline),
            shadow: m(a.shadow, b.shadow),
            text: m(a.text, b.text),
            text2: m(a.text2, b.text2),
            text3: m(a.text3, b.text3),
            accent: m(a.accent, b.accent),
            ok: m(a.ok, b.ok),
            warn: m(a.warn, b.warn),
            bad: m(a.bad, b.bad),
            field: m(a.field, b.field),
            field_rim: m(a.field_rim, b.field_rim),
            primary: m(a.primary, b.primary),
            primary_hover: m(a.primary_hover, b.primary_hover),
            primary_text: m(a.primary_text, b.primary_text),
            thumb: m(a.thumb, b.thumb),
            trough: m(a.trough, b.trough),
            track: m(a.track, b.track),
            switch_on: m(a.switch_on, b.switch_on),
            popup: m(a.popup, b.popup),
            bar: m(a.bar, b.bar),
            stage: m(a.stage, b.stage),
        }
    }
}

// ───────────────────────────── fonts ─────────────────────────────

const SEMIBOLD: &str = "semibold";
const LIGHT: &str = "light";
const ICONS: &str = "icons";

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}
pub fn light(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(LIGHT.into()))
}
/// The icon font. It is a family of its own because text fonts may carry
/// other glyphs at the same private code points.
pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

/// Uses the fonts of the system (Segoe UI on Windows) and adds the icons.
/// Whatever is missing falls back to the fonts built into the toolkit.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let base = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.font_data.insert("phosphor".into(), Arc::new(egui_phosphor::Variant::Regular.font_data()));
    fonts.families.insert(FontFamily::Name(ICONS.into()), vec!["phosphor".to_string()]);
    let [regular, semibold, light] = crate::platform::font_candidates();
    let mut loaded = Vec::new();
    for (name, paths) in [("ui", regular), ("ui-semibold", semibold), ("ui-light", light)] {
        if let Some(bytes) = paths.iter().find_map(|p| std::fs::read(p).ok()) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
            loaded.push(name);
        }
    }
    let chain = |first: &str| -> Vec<String> {
        let mut v = Vec::new();
        for name in [first, "ui"] {
            if loaded.contains(&name) && !v.iter().any(|x| x == name) {
                v.push(name.to_string());
            }
        }
        v.extend(base.iter().cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain("ui"));
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), chain("ui-semibold"));
    fonts.families.insert(FontFamily::Name(LIGHT.into()), chain("ui-light"));
    ctx.set_fonts(fonts);
}

// ──────────────────────────── textures ────────────────────────────

/// Small pictures made once at start: gradients, grain and the logo.
#[derive(Clone)]
pub struct Tex {
    /// White that fades out from top to bottom.
    pub grad: TextureHandle,
    /// A soft round spot of light.
    pub blob: TextureHandle,
    pub noise: TextureHandle,
    pub logo: TextureHandle,
}

impl Tex {
    pub fn new(ctx: &Context) -> Tex {
        let white = |a: f32| {
            let v = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
            Color32::from_rgba_premultiplied(v, v, v, v)
        };
        let mut grad = ColorImage::new([2, 128], Color32::TRANSPARENT);
        for y in 0..128 {
            let c = white((1.0 - y as f32 / 127.0).powf(1.8));
            grad.pixels[y * 2] = c;
            grad.pixels[y * 2 + 1] = c;
        }
        let mut blob = ColorImage::new([128, 128], Color32::TRANSPARENT);
        for y in 0..128 {
            for x in 0..128 {
                let d = (((x as f32 - 63.5).powi(2) + (y as f32 - 63.5).powi(2)).sqrt() / 63.5).min(1.0);
                let f = 1.0 - d * d * (3.0 - 2.0 * d);
                blob.pixels[y * 128 + x] = white(f * f);
            }
        }
        // Fine grain keeps the smooth gradients from showing bands.
        let mut noise = ColorImage::new([128, 128], Color32::TRANSPARENT);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for p in noise.pixels.iter_mut() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let n = (seed >> 40) as u8; // 0..255
            *p = if n & 1 == 0 {
                let a = n / 22;
                Color32::from_rgba_premultiplied(a, a, a, a)
            } else {
                Color32::from_rgba_premultiplied(0, 0, 0, n / 22)
            };
        }
        let mut logo = ColorImage::new([72, 72], Color32::TRANSPARENT);
        for (p, c) in logo.pixels.iter_mut().zip(crate::icon::render(72).chunks_exact(4)) {
            let m = |v: u8| (v as u16 * c[3] as u16 / 255) as u8;
            *p = Color32::from_rgba_premultiplied(m(c[0]), m(c[1]), m(c[2]), c[3]);
        }
        let repeat = TextureOptions { wrap_mode: TextureWrapMode::Repeat, ..TextureOptions::NEAREST };
        Tex {
            grad: ctx.load_texture("grad", grad, TextureOptions::LINEAR),
            blob: ctx.load_texture("blob", blob, TextureOptions::LINEAR),
            noise: ctx.load_texture("noise", noise, repeat),
            logo: ctx.load_texture("logo", logo, TextureOptions::LINEAR),
        }
    }
}

/// What a widget needs to paint itself.
#[derive(Clone)]
pub struct Look {
    pub pal: Pal,
    pub tex: Tex,
}

// ───────────────────────────── glass ─────────────────────────────

pub fn cr(radius: f32) -> CornerRadius {
    CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8)
}

/// How much a surface stands out.
#[derive(Clone, Copy, PartialEq)]
pub enum Depth {
    /// A card floating over the background, with a shadow.
    Card,
    /// A control lying on a card.
    Control,
}

/// The shapes of one glass surface: shadow, body, light on the top and rim.
pub fn glass_shapes(l: &Look, rect: Rect, radius: f32, depth: Depth, body: Color32) -> Vec<Shape> {
    let p = &l.pal;
    let mut out = Vec::with_capacity(5);
    if depth == Depth::Card {
        let shadow = Shadow { offset: [0, 18], blur: 46, spread: 0, color: p.shadow };
        out.push(shadow.as_shape(rect, cr(radius)).into());
        if p.dark < 0.5 {
            out.push(Shape::rect_stroke(rect, cr(radius), Stroke::new(1.0_f32, p.hairline), StrokeKind::Outside));
        }
    }
    out.push(RectShape::filled(rect, cr(radius), body).into());
    let sheen = if depth == Depth::Card { p.sheen } else { fade(p.sheen, 0.6) };
    out.push(RectShape::filled(rect, cr(radius), sheen).with_texture(l.tex.grad.id(), UV01).into());
    out.push(rim_shape(rect, radius, p.rim, p.rim_low));
    out
}

/// A one-pixel rim that is bright at the top and fades towards the bottom,
/// the way an edge of glass catches the light.
pub fn rim_shape(rect: Rect, radius: f32, top: Color32, bottom: Color32) -> Shape {
    let mut points = Vec::new();
    rounded_rectangle(&mut points, rect.shrink(0.5), CornerRadiusF32::same((radius - 0.5).max(0.0)));
    let stroke = PathStroke::new_uv(1.0_f32, move |bounds: Rect, pos: egui::Pos2| {
        let t = ((pos.y - bounds.top()) / bounds.height().max(1.0)).clamp(0.0, 1.0);
        mix(top, bottom, t * t * (3.0 - 2.0 * t))
    });
    Shape::Path(PathShape::closed_line(points, stroke))
}

pub fn paint_glass(painter: &egui::Painter, l: &Look, rect: Rect, radius: f32, depth: Depth, body: Color32) {
    painter.extend(glass_shapes(l, rect, radius, depth, body));
}

/// The backdrop behind the cards: a quiet gradient with three soft lights.
pub fn paint_background(ctx: &Context, l: &Look) {
    let p = ctx.layer_painter(LayerId::background());
    let r = ctx.screen_rect();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(r.left_top(), l.pal.bg_top);
    mesh.colored_vertex(r.right_top(), l.pal.bg_top);
    mesh.colored_vertex(r.left_bottom(), l.pal.bg_bottom);
    mesh.colored_vertex(r.right_bottom(), l.pal.bg_bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    p.add(Shape::mesh(mesh));
    let unit = r.width().max(r.height());
    let blob = |cx: f32, cy: f32, radius: f32, color: Color32| {
        let c = pos2(r.left() + r.width() * cx, r.top() + r.height() * cy);
        p.image(l.tex.blob.id(), Rect::from_center_size(c, vec2(radius * 2.0, radius * 2.0)), UV01, color);
    };
    blob(0.10, 0.02, unit * 0.52, l.pal.blobs[0]);
    blob(0.98, 0.30, unit * 0.46, l.pal.blobs[1]);
    blob(0.48, 1.12, unit * 0.50, l.pal.blobs[2]);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(r.width() / 128.0, r.height() / 128.0));
    p.image(l.tex.noise.id(), r, uv, l.pal.grain);
}

/// Makes the toolkit's own parts (text cursor, selection, scroll bars,
/// hints) follow the palette.
pub fn apply_visuals(ctx: &Context, pal: &Pal) {
    let mut v = if pal.dark > 0.5 { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.override_text_color = Some(pal.text);
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = pal.popup;
    v.window_stroke = Stroke::new(1.0_f32, pal.hairline);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(10);
    v.popup_shadow = Shadow { offset: [0, 10], blur: 28, spread: 0, color: pal.shadow };
    v.window_shadow = v.popup_shadow;
    v.selection.bg_fill = fade(pal.accent, 0.38);
    v.selection.stroke = Stroke::new(1.0_f32, pal.accent);
    v.text_cursor.stroke = Stroke::new(1.6_f32, pal.accent);
    v.hyperlink_color = pal.accent;
    v.extreme_bg_color = Color32::TRANSPARENT;
    for (w, k) in [(&mut v.widgets.inactive, 0.20), (&mut v.widgets.hovered, 0.32), (&mut v.widgets.active, 0.42)] {
        w.bg_fill = fade(pal.text, k);
        w.weak_bg_fill = fade(pal.text, k);
        w.fg_stroke = Stroke::new(1.0_f32, fade(pal.text, k + 0.2));
        w.bg_stroke = Stroke::NONE;
    }
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.text);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.hairline);
    ctx.set_visuals(v);
}

pub fn apply_style(ctx: &Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 0.0);
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.45;
        s.animation_time = 0.12;
    });
    ctx.options_mut(|o| {
        o.zoom_with_keyboard = false;
    });
}
