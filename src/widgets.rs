use std::borrow::Cow;
use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Response, RichText, Sense, Stroke, Ui, Vec2};
use eframe::egui::emath::GuiRounding as _;

use crate::images::{IconColor, ImageCache};
use crate::model::default_cover_colors;
use crate::theme::{self, bold_family, heading_family, Theme};

pub fn font(size: f32) -> FontId { FontId::new(size, FontFamily::Proportional) }
pub fn heading_font(size: f32) -> FontId { FontId::new(size, heading_family()) }
pub fn bold_font(size: f32) -> FontId { FontId::new(size, bold_family()) }
pub fn medium_font(size: f32) -> FontId { FontId::new(size, theme::medium_family()) }
pub fn cover_title_font(size: f32) -> FontId { FontId::new(size, theme::cover_title_family()) }
pub fn cover_label_font(size: f32) -> FontId { FontId::new(size, theme::cover_label_family()) }
pub fn cover_wide_font(size: f32) -> FontId { FontId::new(size, theme::cover_wide_family()) }

// Text measurement/truncation caches. Text labels are re-measured every frame
// in immediate mode; caching the results keeps the hot paint paths free of
// repeated shaping and temporary string allocations. Both maps are bounded and
// cleared wholesale when they grow past their cap.
const TEXT_CACHE_CAP: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TextKey {
    family: u64,
    size_bits: u32,
    text_hash: u64,
    text_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TruncKey {
    text: TextKey,
    width_bits: u32,
}

#[derive(Clone, Default)]
struct TextMetricCache {
    sizes: HashMap<TextKey, Vec2>,
    truncated: HashMap<TruncKey, String>,
}

fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

fn hash_text(text: &str) -> u64 {
    fnv1a_bytes(0xcbf2_9ce4_8422_2325, text.as_bytes())
}

fn font_family_hash(family: &FontFamily) -> u64 {
    match family {
        FontFamily::Proportional => 1,
        FontFamily::Monospace => 2,
        FontFamily::Name(name) => fnv1a_bytes(0x9e37_79b9_7f4a_7c15, name.as_bytes()),
    }
}

fn text_key(text: &str, font_id: &FontId) -> TextKey {
    TextKey {
        family: font_family_hash(&font_id.family),
        size_bits: font_id.size.to_bits(),
        text_hash: hash_text(text),
        text_len: text.len() as u64,
    }
}

/// Must be called when the fonts change, since that can change text widths.
pub fn clear_text_metrics(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<TextMetricCache>(egui::Id::new("aura_text_metric_cache")));
}

fn cached_text_size(ui: &Ui, text: &str, font_id: &FontId) -> Vec2 {
    let key = text_key(text, font_id);
    let hit = ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<TextMetricCache>(egui::Id::new("aura_text_metric_cache"))
            .sizes
            .get(&key)
            .copied()
    });
    if let Some(v) = hit {
        return v;
    }
    let size = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font_id.clone(), Color32::WHITE).size());
    ui.ctx().data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<TextMetricCache>(egui::Id::new("aura_text_metric_cache"));
        if cache.sizes.len() >= TEXT_CACHE_CAP {
            cache.sizes.clear();
        }
        cache.sizes.insert(key, size);
    });
    size
}

pub fn text_size(ui: &Ui, text: &str, font_id: FontId) -> Vec2 {
    cached_text_size(ui, text, &font_id)
}

pub fn truncate_to_width(ui: &Ui, text: &str, font_id: FontId, max_w: f32) -> String {
    if max_w <= 4.0 { return String::new(); }
    if cached_text_size(ui, text, &font_id).x <= max_w { return text.to_string(); }
    let tkey = text_key(text, &font_id);
    let key = TruncKey { text: tkey, width_bits: max_w.to_bits() };
    if let Some(cached) = ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<TextMetricCache>(egui::Id::new("aura_text_metric_cache"))
            .truncated
            .get(&key)
            .cloned()
    }) {
        return cached;
    }
    // Walk UTF-8 character boundaries without allocating a Vec<char> or a
    // fresh candidate string for every binary-search probe.
    let mut bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    bounds.push(text.len());
    let count = bounds.len() - 1;
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut cand = String::with_capacity(bounds[mid] + 3);
        cand.push_str(&text[..bounds[mid]]);
        cand.push('…');
        if cached_text_size(ui, &cand, &font_id).x <= max_w { lo = mid; } else { hi = mid - 1; }
    }
    let mut s = String::with_capacity(bounds[lo] + 3);
    s.push_str(&text[..bounds[lo]]);
    s.push('…');
    ui.ctx().data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<TextMetricCache>(egui::Id::new("aura_text_metric_cache"));
        if cache.truncated.len() >= TEXT_CACHE_CAP {
            cache.truncated.clear();
        }
        cache.truncated.insert(key, s.clone());
    });
    s
}

pub fn truncate_to_width_cow<'a>(ui: &Ui, text: &'a str, font_id: FontId, max_w: f32) -> Cow<'a, str> {
    if max_w <= 4.0 { return Cow::Borrowed(""); }
    if cached_text_size(ui, text, &font_id).x <= max_w {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(truncate_to_width(ui, text, font_id, max_w))
    }
}

/// Where a row of text has to start for its capital letters to sit in the
/// middle of `rect` as it is drawn, like an icon in the same rect.
pub fn row_text_top(ctx: &egui::Context, rect: Rect, font_id: &FontId) -> f32 {
    let capital = ctx.fonts_mut(|f| f.layout_no_wrap("H".to_owned(), font_id.clone(), Color32::WHITE));
    let middle = capital
        .rows
        .first()
        .and_then(|row| row.glyphs.first())
        .map_or(capital.size().y / 2.0, |g| g.pos.y + g.uv_rect.offset.y + g.uv_rect.size.y / 2.0);
    (snap_to_pixels(ctx, rect).center().y - middle).round_to_pixels(ctx.pixels_per_point())
}

/// A single line of text in the vertical middle of `rect`.
pub fn paint_row_text(painter: &egui::Painter, rect: Rect, text: &str, font_id: FontId, color: Color32, align: egui::Align) {
    let x = rect.left() + rect.width() * align.to_factor();
    let y = row_text_top(painter.ctx(), rect, &font_id);
    painter.text(Pos2::new(x, y), Align2([align, egui::Align::Min]), text, font_id, color);
}

pub fn paint_text(ui: &Ui, rect: Rect, text: &str, font_id: FontId, color: Color32, align: Align2, truncate: bool) {
    if text.is_empty() || rect.width() <= 1.0 || rect.height() <= 1.0 { return; }
    let painter = ui.painter().with_clip_rect(rect);
    let shown: Cow<'_, str> = if truncate { truncate_to_width_cow(ui, text, font_id.clone(), rect.width()) } else { Cow::Borrowed(text) };
    if align.y() == egui::Align::Center && !shown.contains('\n') {
        paint_row_text(&painter, rect, shown.as_ref(), font_id, color, align.x());
        return;
    }
    let pos = match (align.x(), align.y()) {
        (egui::Align::Min, egui::Align::Min) => rect.left_top(),
        (egui::Align::Max, egui::Align::Min) => rect.right_top(),
        (egui::Align::Center, egui::Align::Min) => Pos2::new(rect.center().x, rect.top()),
        (egui::Align::Min, egui::Align::Center) => Pos2::new(rect.left(), rect.center().y),
        (egui::Align::Max, egui::Align::Center) => Pos2::new(rect.right(), rect.center().y),
        (egui::Align::Center, egui::Align::Center) => rect.center(),
        (egui::Align::Min, egui::Align::Max) => rect.left_bottom(),
        (egui::Align::Max, egui::Align::Max) => rect.right_bottom(),
        (egui::Align::Center, egui::Align::Max) => Pos2::new(rect.center().x, rect.bottom()),
    };
    painter.text(pos, align, shown.as_ref(), font_id, color);
}

pub fn paint_text_wrapped(ui: &Ui, rect: Rect, text: &str, font_id: FontId, color: Color32, align: Align2) {
    if text.is_empty() || rect.width() <= 1.0 || rect.height() <= 1.0 { return; }
    let painter = ui.painter().with_clip_rect(rect);
    let galley = painter.layout(text.to_string(), font_id, color, rect.width());
    let pos = match align.x() {
        egui::Align::Center => Pos2::new(rect.center().x - galley.size().x / 2.0, rect.top()),
        egui::Align::Max => Pos2::new(rect.right() - galley.size().x, rect.top()),
        _ => rect.left_top(),
    };
    painter.galley(pos, galley, color);
}

/// `rect` moved to whole physical pixels, so that a texture made for its size
/// is drawn one texel per pixel.
pub fn snap_to_pixels(ctx: &egui::Context, rect: Rect) -> Rect {
    rect.round_to_pixels(ctx.pixels_per_point())
}

/// Snap a cover rect to whole pixels without letting its size change with its
/// position. Rounding both corners separately makes a fractional-size cover
/// alternate between two heights while scrolling, which shimmers.
pub fn snap_cover_rect(ctx: &egui::Context, rect: Rect) -> Rect {
    snap_cover_rect_at(rect, ctx.pixels_per_point().max(1.0))
}

pub(crate) fn snap_cover_rect_at(rect: Rect, ppp: f32) -> Rect {
    // Tiny epsilon keeps a size that lands exactly on a half pixel from
    // flipping between two integers due to f32 rounding of max - min.
    const EPS: f32 = 1.0e-4;
    let min_px = Pos2::new((rect.min.x * ppp).round(), (rect.min.y * ppp).round());
    let size_px = Vec2::new(
        (rect.width() * ppp + EPS).round().max(1.0),
        (rect.height() * ppp + EPS).round().max(1.0),
    );
    Rect::from_min_size(Pos2::new(min_px.x / ppp, min_px.y / ppp), size_px / ppp)
}

fn apply_hover_glass(painter: &egui::Painter, rect: Rect, radius: f32, amount: f32) {
    if amount <= 0.001 {
        return;
    }
    let ctx = painter.ctx();
    let Some(th) = ctx.data(|d| d.get_temp::<Theme>(egui::Id::new("aurora_theme"))) else {
        return;
    };
    let mut glass = painter.clone();
    glass.multiply_opacity(amount.clamp(0.0, 1.0));
    theme::glass_control(&glass, rect, radius, &th);
}

pub fn paint_cover(ui: &mut Ui, images: &mut ImageCache, rect: Rect, title: &str, key: &str, cover_id: &str, radius: f32, hover: f32) {
    paint_cover_inner(ui, images, rect, title, key, cover_id, radius, hover, None, true);
}

/// Cover with an explicit stable hover animation id (one per card occurrence)
/// so identical albums/songs shown in several sections do not fight over the
/// same animation state. `glass_on_hover` toggles the liquid-glass overlay
/// while keeping the darkening effect.
#[allow(clippy::too_many_arguments)]
pub fn paint_cover_salted(
    ui: &mut Ui,
    images: &mut ImageCache,
    rect: Rect,
    title: &str,
    key: &str,
    cover_id: &str,
    radius: f32,
    hover: f32,
    salt: egui::Id,
    glass_on_hover: bool,
) {
    paint_cover_inner(ui, images, rect, title, key, cover_id, radius, hover, Some(salt), glass_on_hover);
}

#[allow(clippy::too_many_arguments)]
fn paint_cover_inner(
    ui: &mut Ui,
    images: &mut ImageCache,
    rect: Rect,
    title: &str,
    key: &str,
    cover_id: &str,
    radius: f32,
    hover: f32,
    hover_salt: Option<egui::Id>,
    glass_on_hover: bool,
) {
    let painter = ui.painter().clone();
    // Hover shading is opt-in for interactive covers/cards/rows; decorative
    // covers pass 0.0 and stay untouched under the pointer. Keep the
    // animation id independent of the scroll position so its state survives
    // scrolling instead of restarting on every moved pixel.
    let hovered = hover > 0.001;
    let hover_id = match hover_salt {
        Some(salt) => egui::Id::new(("cover_hover", salt)),
        None => egui::Id::new(("cover_hover", key, cover_id, title, rect.min.x.to_bits())),
    };
    let anim = theme::animate_hover(ui.ctx(), hover_id, hovered);
    let rect = snap_cover_rect(ui.ctx(), rect);
    if let Some(tex) = images.cover(ui.ctx(), cover_id, rect.width()) {
        let corner = CornerRadius::same(radius.clamp(0.0, 255.0) as u8);
        let shape = egui::epaint::RectShape::filled(rect, corner, Color32::WHITE)
            .with_texture(tex, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)));
        painter.with_clip_rect(rect.expand(1.0)).add(shape);
    } else {
        let (top, bot) = default_cover_colors(if key.is_empty() { title } else { key });
        let rad = radius.clamp(0.0, rect.width().min(rect.height()) * 0.5);
        // Single rounded gradient mesh: two half-rects left the first rect's
        // square bottom corners visible, clipping round avatars oddly.
        theme::rounded_gradient_mesh(&painter, rect, [rad, rad, rad, rad], top, bot);
        let hl = Rect::from_min_max(Pos2::new(rect.min.x + rect.width() * 0.25, rect.min.y + rect.height() / 6.0), Pos2::new(rect.max.x - rect.width() * 0.25, rect.min.y + rect.height() / 2.0));
        painter.rect_filled(hl, CornerRadius::same((rect.width() * 0.25) as u8), Color32::from_white_alpha(0x0E));
        let ini = initials(title);
        let fsize = if ini.chars().count() <= 1 { rect.width() * 0.32 } else { rect.width() * 0.26 };
        painter.text(rect.center(), Align2::CENTER_CENTER, ini, heading_font(fsize), Color32::from_white_alpha(0xCC));
    }
    if anim > 0.001 {
        let amount = anim.clamp(0.0, 1.0);
        painter.rect_filled(rect, CornerRadius::same(radius.clamp(0.0, 255.0) as u8), Color32::from_black_alpha((0x52 as f32 * amount) as u8));
        if glass_on_hover {
            apply_hover_glass(&painter, rect, radius, amount);
        }
    }
    theme::stroke_rrect(&painter, rect.shrink(0.5), radius, 1.0, Color32::from_white_alpha(0x18));
}

pub fn paint_cover_url(ui: &mut Ui, images: &mut ImageCache, rect: Rect, url: &str, title: &str, key: &str, radius: f32, hover: f32) {
    let painter = ui.painter().clone();
    let hovered = hover > 0.001;
    let hover_id = egui::Id::new(("cover_url_hover", key, title, rect.min.x.to_bits()));
    let anim = theme::animate_hover(ui.ctx(), hover_id, hovered);
    let rect = snap_cover_rect(ui.ctx(), rect);
    if let Some(tex) = images.remote(ui.ctx(), url, rect.width()) {
        let corner = CornerRadius::same(radius.clamp(0.0, 255.0) as u8);
        let shape = egui::epaint::RectShape::filled(rect, corner, Color32::WHITE)
            .with_texture(tex, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)));
        painter.with_clip_rect(rect.expand(1.0)).add(shape);
    } else {
        let (top, bot) = default_cover_colors(if key.is_empty() { title } else { key });
        let rad = radius.clamp(0.0, rect.width().min(rect.height()) * 0.5);
        theme::rounded_gradient_mesh(&painter, rect, [rad, rad, rad, rad], top, bot);
        let ini = initials(title);
        let fsize = if ini.chars().count() <= 1 { rect.width() * 0.32 } else { rect.width() * 0.26 };
        painter.text(rect.center(), Align2::CENTER_CENTER, ini, heading_font(fsize), Color32::from_white_alpha(0xCC));
    }
    if anim > 0.001 {
        let amount = anim.clamp(0.0, 1.0);
        painter.rect_filled(rect, CornerRadius::same(radius.clamp(0.0, 255.0) as u8), Color32::from_black_alpha((0x52 as f32 * amount) as u8));
        apply_hover_glass(&painter, rect, radius, amount);
    }
    theme::stroke_rrect(&painter, rect.shrink(0.5), radius, 1.0, Color32::from_white_alpha(0x18));
}

pub fn initials(title: &str) -> String {
    let words: Vec<&str> = title.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() { return "?".into(); }
    let mut out = String::new();
    for w in words {
        if let Some(c) = w.chars().next() { out.extend(c.to_uppercase()); }
        if out.chars().count() >= 2 { break; }
    }
    if out.is_empty() { "?".into() } else { out }
}

/// Where to draw a `px` pixel wide icon around `center` (in pixels): the first
/// whole pixel, and whether to move the icon half a pixel further.
fn icon_start(center: f32, px: f32) -> (f32, u32) {
    let halves = ((center - px / 2.0) * 2.0).round();
    let shift = halves.rem_euclid(2.0);
    ((halves - shift) / 2.0, shift as u32)
}

pub fn paint_icon(ui: &mut Ui, images: &mut ImageCache, rect: Rect, name: &str, color: IconColor) {
    let ppp = ui.ctx().pixels_per_point();
    // The texture covers whole pixels, or the filtering would blur it. An icon
    // that belongs between two pixels gets a texture made for that.
    let px = (rect.width() * ppp).round().max(1.0);
    let (x, shift_x) = icon_start(rect.center().x * ppp, px);
    let (y, shift_y) = icon_start(rect.center().y * ppp, px);
    let Some(tex) = images.icon(ui.ctx(), name, rect.width(), [shift_x, shift_y]) else { return };
    let size = Vec2::new(px + shift_x as f32, px + shift_y as f32);
    let rect = Rect::from_min_size(Pos2::new(x, y) / ppp, size / ppp);
    let mut mesh = egui::Mesh::with_texture(tex);
    mesh.add_rect_with_uv(rect, Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)), color.tint());
    ui.painter().add(egui::Shape::mesh(mesh));
}

pub fn paint_icon_centered(ui: &mut Ui, images: &mut ImageCache, center_rect: Rect, name: &str, size: f32, color: IconColor) {
    // The middle of the button as it is drawn, which egui does on whole pixels.
    let center = snap_to_pixels(ui.ctx(), center_rect).center();
    paint_icon(ui, images, Rect::from_center_size(center, Vec2::splat(size)), name, color);
}

pub fn paint_icon_centered_alpha(ui: &mut Ui, images: &mut ImageCache, center_rect: Rect, name: &str, size: f32, color: Color32, alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.001 { return; }
    paint_icon_centered(ui, images, center_rect, name, size, IconColor::Custom(color.gamma_multiply(alpha)));
}

pub fn icon_button(ui: &mut Ui, images: &mut ImageCache, rect: Rect, icon: &str, icon_size: f32, color: IconColor, theme: &Theme, active: Option<bool>) -> Response {
    let resp = ui.allocate_rect(rect, Sense::click());
    let painter = ui.painter();
    let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered() || resp.is_pointer_button_down_on());
    if t > 0.001 && active != Some(true) {
        painter.rect_filled(rect, CornerRadius::same((rect.height() * 0.28) as u8), theme::hover_alpha(theme, (0x18 as f32 * t).round() as u8));
    }
    if active == Some(true) {
        painter.rect_filled(rect, CornerRadius::same((rect.height() * 0.3) as u8), theme::with_alpha(theme.accent, 0x28));
    }
    paint_icon_centered(ui, images, rect, icon, icon_size, color);
    resp
}

pub fn accent_pill_button(ui: &mut Ui, rect: Rect, label: &str, icon: Option<&str>, images: &mut ImageCache, theme: &Theme) -> Response {
    let resp = ui.allocate_rect(rect, Sense::click());
    let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered() || resp.is_pointer_button_down_on());
    let mut bg = theme::lerp_color(theme.accent, theme.text, 0.10 * t);
    if resp.is_pointer_button_down_on() { bg = theme::lerp_color(bg, theme.base, 0.12); }
    theme::fill_rrect(ui.painter(), rect, 7.0, bg);
    if let Some(ic) = icon {
        let isize = 15.0;
        let tx = rect.min.x + rect.width() / 2.0 - 28.0;
        paint_icon_centered(ui, images, Rect::from_center_size(Pos2::new(tx, rect.center().y), Vec2::splat(isize)), ic, isize, IconColor::Custom(theme.accent_fg));
        paint_text(ui, Rect::from_min_size(Pos2::new(tx + 16.0, rect.min.y), Vec2::new(rect.max.x - tx - 16.0, rect.height())), label, font(15.0), theme.accent_fg, Align2::LEFT_CENTER, true);
    } else {
        paint_text(ui, rect, label, font(15.0), theme.accent_fg, Align2::CENTER_CENTER, true);
    }
    resp
}

pub fn secondary_button(ui: &mut Ui, rect: Rect, label: &str, icon: Option<&str>, images: &mut ImageCache, theme: &Theme) -> Response {
    let resp = ui.allocate_rect(rect, Sense::click());
    let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered() || resp.is_pointer_button_down_on());
    let bg = theme::card_fill(theme, t);
    theme::fill_rrect(ui.painter(), rect, 7.0, bg);
    if let Some(ic) = icon {
        let isize = 15.0;
        let total_w = text_size(ui, label, font(15.0)).x + isize + 8.0;
        let x0 = rect.center().x - total_w / 2.0;
        paint_icon_centered(ui, images, Rect::from_center_size(Pos2::new(x0 + isize / 2.0, rect.center().y), Vec2::splat(isize)), ic, isize, IconColor::Light);
        paint_text(ui, Rect::from_min_size(Pos2::new(x0 + isize + 8.0, rect.min.y), Vec2::new(total_w - isize - 8.0, rect.height())), label, font(15.0), theme.text, Align2::LEFT_CENTER, true);
    } else {
        paint_text(ui, rect, label, font(15.0), theme.text, Align2::CENTER_CENTER, true);
    }
    resp
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SliderEvent {
    pub value: Option<f32>,
    pub dragging: bool,
    pub released: Option<f32>,
}

/// Center of a line of `width` drawn around `center` on whole physical
/// pixels. egui moves lines and rectangles there by itself, but not circles,
/// so a knob has to be placed on this instead of `center` to look centered.
pub fn line_center(center: f32, width: f32, ppp: f32) -> f32 {
    let width = (width * ppp).round().max(1.0);
    ((center * ppp - width / 2.0).round() + width / 2.0) / ppp
}

/// Round slider knob with an optional outline around it.
pub fn paint_knob(painter: &egui::Painter, center: Pos2, radius: f32, fill: Color32, outline: Stroke) {
    // Half pixels keep the knob symmetric on lines of odd and even width.
    let center = center.round_to_pixels(painter.pixels_per_point() * 2.0);
    let outer = radius + outline.width;
    // The same on every side: an offset shadow makes the knob look shifted.
    let shadow = egui::Shadow { offset: [0, 0], blur: 4, spread: 1, color: Color32::from_black_alpha(0x60) };
    let rect = Rect::from_center_size(center, Vec2::splat(outer * 2.0));
    painter.add(shadow.as_shape(rect, CornerRadius::same(outer.ceil() as u8)).with_round_to_pixels(false));
    // A larger disc below rather than a ring around, which would leave a gap
    // of see-through pixels between the two.
    if !outline.is_empty() {
        painter.circle_filled(center, outer, outline.color);
    }
    painter.circle_filled(center, radius, fill);
}

pub fn draw_slider_events(ui: &mut Ui, rect: Rect, value: f32, theme: &Theme, enabled: bool) -> SliderEvent {
    let resp = ui.allocate_rect(rect, if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let cy = rect.center().y;
    let t_hover = theme::animate_hover(ui.ctx(), resp.id, resp.hovered() || resp.dragged());
    let thumb_r = 6.5_f32 + (7.2_f32 - 6.5_f32) * t_hover;
    let left = rect.min.x + thumb_r; let right = rect.max.x - thumb_r;
    let track_h = 4.0_f32;
    let ppp = ui.ctx().pixels_per_point();
    let cy = line_center(cy, track_h, ppp);
    let track_h = track_h.round_to_pixels(ppp);
    let track = Rect::from_min_max(Pos2::new(left, cy - track_h / 2.0), Pos2::new(right, cy + track_h / 2.0));
    ui.painter().rect_filled(track, CornerRadius::same(2), theme.track_bg);
    let v = value.clamp(0.0, 1.0);
    let tx = left + (right - left) * v;
    if tx > left + 0.5 && enabled {
        let active = Rect::from_min_max(track.min, Pos2::new(tx, track.max.y));
        ui.painter().rect_filled(active, CornerRadius::same(2), theme::with_alpha(theme.accent, 0xF0));
    }
    let knob_col = if enabled { Color32::from_rgb(0xF7, 0xF7, 0xFA) } else { Color32::from_rgb(0x7A, 0x7A, 0x82) };
    paint_knob(ui.painter(), Pos2::new(tx, cy), thumb_r, knob_col, Stroke::NONE);
    let mut ev = SliderEvent::default();
    if enabled {
        let px = ui.ctx().pointer_interact_pos().map(|p| p.x).unwrap_or(tx);
        let f = ((px - left) / (right - left).max(1.0)).clamp(0.0, 1.0);
        if resp.is_pointer_button_down_on() || resp.dragged() {
            ev.value = Some(f);
            ev.dragging = true;
        }
        if resp.clicked() || resp.drag_stopped() {
            ev.value = Some(f);
            ev.released = Some(f);
        }
    }
    ev
}

pub fn draw_slider(ui: &mut Ui, rect: Rect, value: f32, theme: &Theme, enabled: bool) -> Option<f32> {
    let ev = draw_slider_events(ui, rect, value, theme, enabled);
    ev.value
}

pub fn draw_toggle_switch(ui: &mut Ui, rect: Rect, on: bool, theme: &Theme) -> Response {
    let resp = ui.allocate_rect(rect, Sense::click());
    let rect = snap_to_pixels(ui.ctx(), rect);
    let t = theme::animate_hover(ui.ctx(), resp.id, on);
    let on_col = theme.accent;
    let off_col = theme::surface_alpha(theme, 0x26);
    let track = theme::lerp_color(off_col, on_col, t);
    ui.painter().rect_filled(rect, CornerRadius::same((rect.height() / 2.0) as u8), track);
    let inset = rect.height() / 2.0;
    let x0 = rect.min.x + inset;
    let x1 = rect.max.x - inset;
    let knob = Pos2::new(x0 + (x1 - x0) * t, rect.center().y);
    ui.painter().circle_filled(knob, inset - 2.5, Color32::from_rgb(0xF7, 0xF5, 0xFA));
    resp
}

pub fn heading_ui(ui: &mut Ui, text: &str, size: f32, color: Color32) -> Response {
    ui.label(RichText::new(text).family(heading_family()).size(size).color(color))
}

pub fn body_ui(ui: &mut Ui, text: &str, size: f32, color: Color32, bold: bool) -> Response {
    let mut r = RichText::new(text).size(size).color(color);
    if bold { r = r.strong(); }
    ui.label(r)
}

pub fn clip_round(ui: &mut Ui, rect: Rect, radius: f32, draw: impl FnOnce(&mut Ui)) {
    let painter = ui.painter().clone();
    let _ = painter;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    // egui clipped painting for child; rounded clipping isn't built-in, use rectangular clip.
    child.set_clip_rect(rect);
    draw(&mut child);
    let _ = radius;
}

pub fn in_rect<R>(ui: &mut egui::Ui, rect: Rect, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.set_clip_rect(rect);
        add(ui)
    }).inner
}

pub fn response_clicked(ui: &mut egui::Ui, rect: Rect) -> bool {
    ui.allocate_rect(rect, Sense::click()).clicked()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_centered_to_the_half_pixel() {
        for px in [13.0_f32, 16.0, 21.0] {
            for button in [26.0_f32, 41.0, 42.0] {
                for start in [-7.0_f32, 0.0, 100.0] {
                    let (first, shift) = icon_start(start + button / 2.0, px);
                    assert_eq!(first.fract(), 0.0);
                    let before = first + shift as f32 / 2.0 - start;
                    assert_eq!(before, button - before - px, "{px} in {button}");
                }
            }
        }
    }

    #[test]
    fn snapped_cover_size_stays_stable_while_scrolling() {
        for ppp in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for size in [27.0_f32, 168.0, 202.0] {
                let mut expected = None;
                for step in 0..120 {
                    let y = 10.0 + step as f32 * 0.07;
                    let rect = Rect::from_min_size(Pos2::new(37.3, y), Vec2::splat(size));
                    let snapped = snap_cover_rect_at(rect, ppp);
                    let px = [
                        snapped.min.x * ppp,
                        snapped.min.y * ppp,
                        snapped.width() * ppp,
                        snapped.height() * ppp,
                    ];
                    for value in px {
                        assert!((value - value.round()).abs() < 0.01, "{value} at ppp {ppp}");
                    }
                    let physical_size = (px[2].round() as i32, px[3].round() as i32);
                    assert_eq!(*expected.get_or_insert(physical_size), physical_size, "size {size} at ppp {ppp}");
                }
            }
        }
    }

    #[test]
    fn line_centers_match_where_egui_draws_them() {
        for ppp in [1.0_f32, 1.1, 1.25, 1.5, 2.0, 2.5] {
            for step in 0..40 {
                let wanted = 100.0 + step as f32 * 0.13;
                for width in [1.0_f32, 4.0] {
                    let px = (width * ppp).round();
                    let center = line_center(wanted, width, ppp);
                    // Both edges on whole pixels, and no more than half a pixel away.
                    let edge = center * ppp - px / 2.0;
                    assert!((edge - edge.round()).abs() < 0.01, "{wanted} {width} at {ppp}");
                    assert!((center - wanted).abs() * ppp < 0.51, "{wanted} {width} at {ppp}");
                }
            }
        }
    }

    #[test]
    fn cache_keys_distinguish_text_font_size_and_width() {
        let a = FontId::proportional(14.0);
        let b = FontId::proportional(15.0);
        let c = FontId::new(14.0, bold_family());
        assert_eq!(text_key("hello", &a), text_key("hello", &a));
        assert_ne!(text_key("hello", &a), text_key("hellp", &a));
        assert_ne!(text_key("hello", &a), text_key("hello", &b));
        assert_ne!(text_key("hello", &a), text_key("hello", &c));
        let tk = text_key("hello", &a);
        let k1 = TruncKey { text: tk, width_bits: 100.0f32.to_bits() };
        let k2 = TruncKey { text: tk, width_bits: 101.0f32.to_bits() };
        assert_ne!(k1, k2);
        assert_eq!(k1, TruncKey { text: tk, width_bits: 100.0f32.to_bits() });
    }
}
