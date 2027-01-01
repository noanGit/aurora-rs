//! Editorial covers for Made For You mixes.
//!
//! Everything is drawn live from an artist photo (or the mix's first album
//! cover as a fallback) and localized type. Nothing generated here is written
//! to disk; only the existing artwork cache for the source image is used.

use eframe::egui::{self, Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, Ui, Vec2, pos2, vec2};
use std::sync::Arc;

use crate::i18n;
use crate::model::ArtistRef;
use crate::state::{App, Mix};
use crate::theme::{self, Theme};
use crate::widgets;

const BANDS: [u32; 9] = [
    0xF7E11B, 0xC6F432, 0x6FF0C4, 0x3DCBFF, 0x2F5BFF, 0x8C5CFF, 0xFF5FA8, 0xFF3B30, 0xFF7A1A,
];
const DUOTONES: [(u32, u32); 8] = [
    (0x1A1150, 0xFF6FB5),
    (0x0B2E24, 0xC6F432),
    (0x0E1B4D, 0x3DCBFF),
    (0x2B0A3D, 0xF7E11B),
    (0x3A0B0B, 0xFF7A1A),
    (0x0E1B4D, 0x6FF0C4),
    (0x161616, 0xFF3B30),
    (0x1B0B3A, 0x8C5CFF),
];
const COVER_RED: Color32 = Color32::from_rgb(0xFF, 0x3B, 0x54);

fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 1469598103934665603;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

fn luminance(color: Color32) -> f32 {
    0.2126 * color.r() as f32 / 255.0
        + 0.7152 * color.g() as f32 / 255.0
        + 0.0722 * color.b() as f32 / 255.0
}

fn ink_on(color: Color32) -> Color32 {
    if luminance(color) > 0.55 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

fn hashed_band(seed: &str) -> Color32 {
    rgb(BANDS[(stable_hash(seed) as usize) % BANDS.len()])
}

fn duotone(seed: &str) -> (Color32, Color32) {
    let (dark, light) = DUOTONES[(stable_hash(seed) as usize) % DUOTONES.len()];
    (rgb(dark), rgb(light))
}

enum Template {
    Mix { kicker: String, title: String },
    Genre { words: Vec<String> },
    Year { period: String },
    Nonstop,
}

fn template_for(mix: &Mix) -> Template {
    let kind = mix.kind.trim();
    let id = mix.id.trim();
    let seed = if mix.template_seed.trim().is_empty() {
        mix.title.trim()
    } else {
        mix.template_seed.trim()
    };
    if id == "aura.nonstop" || kind == "nonstop" {
        return Template::Nonstop;
    }
    match kind {
        "time" => {
            let title = match seed {
                "morning" => i18n::t("Morning"),
                "afternoon" => i18n::t("Afternoon"),
                "evening" => i18n::t("Evening"),
                _ => i18n::t("Late Night"),
            };
            Template::Mix {
                kicker: i18n::t("Mix").to_string(),
                title: title.to_string(),
            }
        }
        "mood" => {
            let title = match seed {
                "chill" => i18n::t("Chill"),
                "focus" => i18n::t("Focus"),
                "feel_good" => i18n::t("Feel Good"),
                _ => i18n::t("Energy"),
            };
            Template::Mix {
                kicker: i18n::t("Mix").to_string(),
                title: title.to_string(),
            }
        }
        "genre" => {
            let raw = if seed.is_empty() { mix.title.trim() } else { seed };
            let raw = raw.strip_suffix(" Mix").unwrap_or(raw);
            let words: Vec<String> = raw
                .split(|c: char| c == ' ' || c == '/')
                .filter(|s| !s.is_empty())
                .take(3)
                .map(|s| s.to_uppercase())
                .collect();
            Template::Genre {
                words: if words.is_empty() {
                    vec![mix.title.to_uppercase()]
                } else {
                    words
                },
            }
        }
        "discovery" => Template::Mix {
            kicker: i18n::t("For You").to_string(),
            title: i18n::t("Discoveries").to_string(),
        },
        "retrospective" => Template::Year {
            period: i18n::t("Retrospective").to_string(),
        },
        "radar" => Template::Mix {
            kicker: i18n::t("New Releases").to_string(),
            title: i18n::t("Radar").to_string(),
        },
        _ => {
            let raw = if mix.title.trim().is_empty() {
                "Mix"
            } else {
                mix.title.trim()
            };
            Template::Mix {
                kicker: i18n::t("Mix").to_string(),
                title: i18n::t(raw).to_string(),
            }
        }
    }
}

fn fit_font_size(painter: &Painter, text: &str, max_w: f32, max_cap_h: f32) -> f32 {
    if text.is_empty() || max_w <= 1.0 || max_cap_h <= 1.0 {
        return 1.0;
    }
    let probe = widgets::cover_title_font(100.0);
    let galley = painter.layout_no_wrap(text.to_string(), probe, Color32::WHITE);
    let width = galley.size().x.max(1.0);
    let by_width = 100.0 * max_w / width;
    let by_cap = max_cap_h / 0.72;
    by_width.min(by_cap).max(1.0)
}

fn fitted_galley(
    painter: &Painter,
    text: &str,
    max_w: f32,
    max_cap_h: f32,
    color: Color32,
) -> (Arc<egui::Galley>, f32) {
    let size = fit_font_size(painter, text, max_w, max_cap_h);
    let galley = painter.layout_no_wrap(text.to_string(), widgets::cover_title_font(size), color);
    (galley, size)
}

fn squish_galley_x(mut galley: Arc<egui::Galley>, sx: f32) -> Arc<egui::Galley> {
    if (sx - 1.0).abs() <= 0.001 {
        return galley;
    }
    let g = Arc::make_mut(&mut galley);
    g.rect.min.x *= sx;
    g.rect.max.x *= sx;
    g.mesh_bounds.min.x *= sx;
    g.mesh_bounds.max.x *= sx;
    for row in &mut g.rows {
        row.pos.x *= sx;
        let inner = Arc::make_mut(&mut row.row);
        for glyph in &mut inner.glyphs {
            glyph.pos.x *= sx;
            glyph.advance_width *= sx;
        }
        inner.size.x *= sx;
        inner.visuals.mesh_bounds.min.x *= sx;
        inner.visuals.mesh_bounds.max.x *= sx;
        for vertex in &mut inner.visuals.mesh.vertices {
            vertex.pos.x *= sx;
        }
    }
    galley
}

fn draw_lockup(
    painter: &Painter,
    rect: Rect,
    s: f32,
    label: &str,
    color: Color32,
    mark: Color32,
) {
    if s < 72.0 {
        return;
    }
    let margin = s * 0.06;
    let size = s * 0.042;
    let cap = size * 0.78;
    let x = rect.left() + margin;
    let cy = rect.top() + margin + cap * 0.65;
    let tri_w = cap * 0.95;
    let tri_h = cap * 1.12;
    let tri = vec![
        pos2(x + tri_w * 0.12, cy - tri_h * 0.5),
        pos2(x + tri_w, cy),
        pos2(x + tri_w * 0.12, cy + tri_h * 0.5),
    ];
    painter.add(egui::Shape::convex_polygon(tri, mark, Stroke::NONE));
    if !label.is_empty() {
        let shown = label.to_uppercase();
        let text_x = x + tri_w + cap * 0.55;
        painter.text(
            pos2(text_x, cy),
            Align2::LEFT_CENTER,
            shown,
            widgets::cover_label_font(size),
            color,
        );
    }
}

fn artists_line(
    painter: &Painter,
    names: &[String],
    max_w: f32,
    size: f32,
) -> Option<(Arc<egui::Galley>, String)> {
    if names.is_empty() || max_w <= 1.0 || size <= 0.5 {
        return None;
    }
    let count = names.len().min(3);
    for take in (1..=count).rev() {
        let line = names[..take].join(" · ").to_uppercase();
        let galley = painter.layout_no_wrap(line.clone(), widgets::cover_label_font(size), Color32::WHITE);
        if galley.size().x <= max_w {
            return Some((galley, line));
        }
    }
    None
}

/// The cover image actually painted behind an editorial mix card.
pub fn cover_id(library: &crate::library::Library, mix: &Mix) -> String {
    let candidates: Vec<ArtistRef> = if !mix.cover_candidates.is_empty() {
        mix.cover_candidates.clone()
    } else {
        crate::discover::cover_artists_ranked(&mix.songs)
    };
    let mut cover_id = mix.cover_artist_cover.trim().to_string();
    if cover_id.is_empty() {
        if let Some(lead) = candidates.first() {
            if !lead.id.is_empty() {
                if let Some(artist) = library.artist(&lead.id) {
                    cover_id = if artist.cover_art.trim().is_empty() {
                        artist.id
                    } else {
                        artist.cover_art
                    };
                }
            }
        }
    }
    if cover_id.is_empty() {
        if let Some(song) = mix.songs.first() {
            cover_id = song.cover_id();
        }
    }
    cover_id
}

pub fn paint(app: &mut App, ui: &mut Ui, th: &Theme, rect: Rect, mix: &Mix, radius: f32) {
    let s = rect.width().min(rect.height());
    if s <= 1.0 {
        return;
    }
    let seed = if mix.id.trim().is_empty() {
        mix.title.trim()
    } else {
        mix.id.trim()
    };

    let candidates: Vec<ArtistRef> = if !mix.cover_candidates.is_empty() {
        mix.cover_candidates.clone()
    } else {
        crate::discover::cover_artists_ranked(&mix.songs)
    };
    let cover_id = cover_id(&app.library, mix);
    let photo = if cover_id.is_empty() {
        None
    } else {
        app.images.cover(ui.ctx(), &cover_id, s)
    };
    let names: Vec<String> = candidates
        .iter()
        .map(|a| a.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .take(3)
        .collect();
    let infinity = app.images.icon(ui.ctx(), "infinity", (s * 0.64).max(8.0), [0, 0]);

    let painter = ui.painter().with_clip_rect(rect);
    let corner = CornerRadius::same(radius.clamp(0.0, 255.0) as u8);
    match template_for(mix) {
        Template::Nonstop => paint_nonstop(&painter, rect, s, th, photo, corner, infinity),
        Template::Genre { words } => {
            paint_genre(&painter, rect, s, seed, &words, photo, corner, radius)
        }
        Template::Year { period } => paint_year(&painter, rect, s, &period, photo, corner),
        Template::Mix { kicker, title } => paint_mix_template(
            &painter,
            rect,
            s,
            th,
            seed,
            &kicker,
            &title,
            &names,
            photo,
            corner,
        ),
    }
}

fn paint_photo(painter: &Painter, rect: Rect, corner: CornerRadius, tex: egui::TextureId, tint: Color32) {
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    painter.add(
        egui::epaint::RectShape::filled(rect, corner, tint).with_texture(tex, uv),
    );
}

fn paint_mix_template(
    painter: &Painter,
    rect: Rect,
    s: f32,
    _th: &Theme,
    seed: &str,
    kicker: &str,
    title: &str,
    names: &[String],
    photo: Option<egui::TextureId>,
    corner: CornerRadius,
) {
    let margin = s * 0.06;
    let column = (s - margin * 2.0).max(1.0);
    let band = hashed_band(seed);
    let with_photo = photo.is_some();
    if let Some(tex) = photo {
        paint_photo(painter, rect, corner, tex, Color32::WHITE);
        let scrim_h = s * 0.24;
        let scrim = Rect::from_min_size(rect.min, vec2(rect.width(), scrim_h));
        theme::rounded_gradient_mesh(
            painter,
            scrim,
            [corner.nw as f32, corner.ne as f32, 0.0, 0.0],
            Color32::from_black_alpha(0x62),
            Color32::TRANSPARENT,
        );
    } else {
        painter.rect_filled(rect, corner, band);
    }

    let field_ink = ink_on(band);
    let lock_color = if with_photo { Color32::WHITE } else { field_ink };
    let lock_mark = if with_photo { COVER_RED } else { field_ink };
    draw_lockup(painter, rect, s, kicker, lock_color, lock_mark);

    let shown_title = title.to_uppercase();
    let (title_galley, title_size) = fitted_galley(painter, &shown_title, column, s * 0.15, Color32::WHITE);
    let title_w = title_galley.size().x.min(column);
    let pad_y = s * 0.032;
    let band_h = title_galley.size().y.max(title_size * 0.82) + pad_y * 2.0;
    let band_w = (margin + title_w + s * 0.035).min(rect.width());
    let band_color = if with_photo { band } else { Color32::BLACK };
    let title_color = if with_photo { field_ink } else { band };
    let title_color = if band_color == title_color { Color32::WHITE } else { title_color };

    let strip_size = s * 0.032;
    let strip_line = artists_line(painter, names, (column - s * 0.04).max(1.0), strip_size);
    let strip_h = strip_line
        .as_ref()
        .map(|(g, _)| g.size().y.max(strip_size * 0.82) + s * 0.034)
        .unwrap_or(0.0);
    let strip_bottom = rect.bottom() - margin;
    let strip_top = strip_bottom - strip_h;
    let title_bottom = if strip_h > 0.0 { strip_top } else { rect.bottom() - margin };
    let title_top = title_bottom - band_h;
    let title_band = Rect::from_min_max(
        pos2(rect.left(), title_top),
        pos2(rect.left() + band_w, title_bottom),
    );
    painter.rect_filled(title_band, 0.0, band_color);
    let title_y = title_band.center().y - title_galley.size().y * 0.5;
    painter.galley(pos2(rect.left() + margin, title_y), title_galley, title_color);

    if let Some((galley, _)) = strip_line {
        if s >= 48.0 {
            let strip_w = (galley.size().x + s * 0.04).min(column);
            let strip = Rect::from_min_max(
                pos2(rect.left() + margin, strip_top),
                pos2(rect.left() + margin + strip_w, strip_bottom),
            );
            painter.rect_filled(strip, 0.0, Color32::BLACK);
            painter.galley(
                pos2(
                    strip.left() + s * 0.02,
                    strip.center().y - galley.size().y * 0.5,
                ),
                galley,
                Color32::WHITE,
            );
        }
    }
}

fn paint_genre(
    painter: &Painter,
    rect: Rect,
    s: f32,
    seed: &str,
    words: &[String],
    photo: Option<egui::TextureId>,
    corner: CornerRadius,
    radius: f32,
) {
    let (dark, light) = duotone(seed);
    painter.rect_filled(rect, corner, dark);
    if let Some(tex) = photo {
        paint_photo(painter, rect, corner, tex, light);
        let lower = Rect::from_min_max(
            pos2(rect.left(), rect.top() + rect.height() * 0.36),
            rect.max,
        );
        theme::rounded_gradient_mesh(
            painter,
            lower,
            [0.0, 0.0, radius, radius],
            Color32::from_rgba_unmultiplied(dark.r(), dark.g(), dark.b(), 0),
            dark,
        );
    }
    let margin = s * 0.06;
    let column = (s - margin * 2.0).max(1.0);
    let label_color = if luminance(light) > 0.75 && photo.is_some() {
        dark
    } else {
        light
    };
    draw_lockup(painter, rect, s, i18n::t("Mix"), label_color, label_color);

    // Fixed cap height for every genre word, left-anchored at the same axis.
    // Long words are condensed horizontally to the column instead of being
    // cropped or shrunk, so every card shares the same text height.
    let size = (s * 0.20) / 0.72;
    let line_h = size * 0.86;
    let gap = s * 0.022;
    let total_h = line_h * words.len() as f32 + gap * words.len().saturating_sub(1) as f32;
    let mut y = rect.bottom() - margin - total_h;
    for word in words {
        let galley = painter.layout_no_wrap(word.clone(), widgets::cover_title_font(size), light);
        let natural_w = galley.size().x.max(1.0);
        let sx = (column / natural_w).clamp(0.45, 1.0);
        let galley = squish_galley_x(galley, sx);
        painter.galley(pos2(rect.left() + margin, y), galley, light);
        y += line_h + gap;
    }
}

fn paint_year(
    painter: &Painter,
    rect: Rect,
    s: f32,
    period: &str,
    photo: Option<egui::TextureId>,
    corner: CornerRadius,
) {
    painter.rect_filled(rect, corner, rgb(0x311B92));
    theme::gradient_rrect(
        painter,
        rect,
        rect.width().min(rect.height()) * 0.08,
        rgb(0xFF6B2C),
        rgb(0x311B92),
    );
    if let Some(tex) = photo {
        paint_photo(
            painter,
            rect,
            corner,
            tex,
            Color32::from_rgba_unmultiplied(255, 255, 255, 95),
        );
    }
    let margin = s * 0.06;
    let column = (s - margin * 2.0).max(1.0);
    draw_lockup(painter, rect, s, i18n::t("Wrapped"), Color32::WHITE, Color32::WHITE);
    let shown = period.to_uppercase();
    let (galley, _) = fitted_galley(painter, &shown, column, s * 0.40, Color32::WHITE);
    let top = rect.top() + margin + s * 0.042 * 1.5 + s * 0.04;
    painter.galley(pos2(rect.left() + margin, top), galley, Color32::WHITE);
}

fn paint_nonstop(
    painter: &Painter,
    rect: Rect,
    s: f32,
    th: &Theme,
    photo: Option<egui::TextureId>,
    corner: CornerRadius,
    infinity: Option<egui::TextureId>,
) {
    let accent = th.accent;
    let base = theme::lerp_color(accent, th.base, 0.45);
    painter.rect_filled(rect, corner, base);
    if let Some(tex) = photo {
        paint_photo(
            painter,
            rect,
            corner,
            tex,
            Color32::from_rgba_unmultiplied(255, 255, 255, 150),
        );
    }
    painter.rect_filled(
        rect,
        corner,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), if photo.is_some() { 110 } else { 160 }),
    );
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), rect.height() * 0.5));
    theme::gradient_rrect(
        painter,
        top,
        0.0,
        Color32::from_white_alpha(0x30),
        Color32::TRANSPARENT,
    );

    let cx = rect.center().x;
    let cy = rect.center().y - s * 0.05;
    if let Some(tex) = infinity {
        let side = (s * 0.64).max(8.0);
        let icon_rect = Rect::from_center_size(pos2(cx, cy), Vec2::splat(side));
        paint_photo(painter, icon_rect, CornerRadius::ZERO, tex, Color32::WHITE);
    } else {
        painter.text(
            pos2(cx, cy),
            Align2::CENTER_CENTER,
            "∞",
            widgets::bold_font((s * 0.58).max(8.0)),
            Color32::WHITE,
        );
    }

    let label = i18n::t("Nonstop").to_uppercase();
    let size = (s * 0.060).max(1.0);
    painter.text(
        pos2(cx, rect.bottom() - s * 0.095),
        Align2::CENTER_CENTER,
        label,
        widgets::cover_wide_font(size),
        Color32::WHITE,
    );
    theme::stroke_rrect(
        painter,
        rect.shrink(1.0),
        radius_corner(corner),
        1.5,
        Color32::from_white_alpha(0x55),
    );
}

fn radius_corner(c: CornerRadius) -> f32 {
    c.nw as f32
}
