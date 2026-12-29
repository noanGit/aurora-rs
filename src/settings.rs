//! Settings page, laid out after Aura's Mac settings panel.
//!
//! The visual grammar is deliberately small: rounded cards filled with
//! `.primary.opacity(0.05)` and outlined at 0.07, rows padded 14×11 with a
//! hairline separator, section titles above cards and footers below them,
//! capsule chips, native-looking switches and compact push buttons.

mod panes;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Id, Margin, Pos2, Rect, Sense, Stroke, Ui, Vec2,
};

use crate::i18n;
use crate::images::IconColor;
use crate::state::{App, NoteLevel, NoteScope};
use crate::theme::{self, Theme};
use crate::widgets;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BtnKind {
    Primary,
    Secondary,
    Destructive,
    Flat,
}

pub(super) const OK_COLOR: Color32 = Color32::from_rgb(0x32, 0xD7, 0x4B);
pub(super) const WARN_COLOR: Color32 = Color32::from_rgb(0xFF, 0x9F, 0x0A);

pub(super) const SIDEBAR_W: f32 = 230.0;
const CARD_GAP: f32 = 22.0;
const ROW_PAD_X: f32 = 14.0;
const ROW_PAD_Y: f32 = 11.0;
const BTN_H: f32 = 26.0;
const FIELD_H: f32 = 30.0;
const CHIP_H: f32 = 25.0;

pub(super) const SETTINGS_PANES: &[(&str, &str, &str)] = &[
    ("servers", "Servers", "server"),
    ("playback", "Playback", "play"),
    ("lyrics", "Lyrics", "lyrics"),
    ("library", "Library", "grid"),
    ("home", "Home", "home"),
    ("downloads", "Downloads", "download"),
    ("made", "Made For You", "sparkle"),
    ("lastfm", "Last.fm", "heart"),
    ("discord", "Discord RPC", "discord"),
    ("radar", "Release Radar", "radar"),
    ("appearance", "Appearance", "gear"),
    ("translation", "Lyrics Translation", "translate"),
    ("developer", "Developer", "menu"),
    ("about", "About", "disc"),
];

pub(super) const ACCENT_PRESETS: &[(&str, &str)] = &[
    ("Pink", "#FF2E54"),
    ("Red", "#FF453A"),
    ("Orange", "#FF8A3D"),
    ("Yellow", "#FFC84A"),
    ("Green", "#35C77A"),
    ("Teal", "#2FD6C3"),
    ("Blue", "#2FB8FF"),
    ("Indigo", "#8B6CFF"),
    ("Purple", "#E85DD8"),
];

pub(super) const EQ_PRESET_NAMES: &[&str] = &[
    "Flat",
    "Bass Boost",
    "Treble Boost",
    "Vocal",
    "Rock",
    "Pop",
    "Jazz",
    "Electronic",
    "Classical",
    "Hip-Hop",
    "R&B",
    "Acoustic",
    "Late Night",
    "Loudness",
    "Small Speakers",
    "Custom",
];

// ---------------------------------------------------------------------------
// Small painting / layout helpers
// ---------------------------------------------------------------------------

fn in_clip<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let clip = rect.expand(2.0).intersect(ui.clip_rect());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(clip);
    add(&mut child)
}

fn in_clip_bleed<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let clip = rect.expand2(Vec2::new(14.0, 2.0)).intersect(ui.clip_rect());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(clip);
    add(&mut child)
}

fn panel_slot(ui: &Ui) -> (egui::Painter, egui::layers::ShapeIdx) {
    let p = ui
        .painter()
        .with_clip_rect(ui.clip_rect().expand2(Vec2::new(14.0, 10.0)));
    let idx = p.add(egui::Shape::Noop);
    (p, idx)
}

pub(super) fn vspace(ui: &mut Ui, h: f32) {
    let w = ui.available_width().max(0.0);
    ui.allocate_space(Vec2::new(w, h.max(0.0)));
}

fn line_height(ui: &Ui, font: &FontId) -> f32 {
    ui.fonts_mut(|f| f.row_height(font))
}

fn text_width(ui: &Ui, text: &str, font: &FontId) -> f32 {
    widgets::text_size(ui, text, font.clone()).x
}

fn surface(theme: &Theme, alpha: u8) -> Color32 {
    theme::surface_alpha(theme, alpha)
}

fn destructive_color(theme: &Theme) -> Color32 {
    if theme.dark {
        Color32::from_rgb(0xFF, 0x45, 0x3A)
    } else {
        Color32::from_rgb(0xD7, 0x00, 0x15)
    }
}

pub(super) fn temp_string(ui: &Ui, key: &str) -> String {
    ui.data_mut(|d| {
        d.get_temp_mut_or_default::<String>(Id::new(("settings_tmp", key)))
            .clone()
    })
}

pub(super) fn set_temp_string(ui: &Ui, key: &str, val: String) {
    ui.data_mut(|d| {
        *d.get_temp_mut_or_default::<String>(Id::new(("settings_tmp", key))) = val;
    });
}

pub(super) fn prefill_temp(app: &mut App, ui: &Ui, init_key: &str, temp_key: &str, value: &str) {
    if app.ui.settings_init.get(init_key).copied().unwrap_or(false) {
        return;
    }
    app.ui.settings_init.insert(init_key.to_string(), true);
    set_temp_string(ui, temp_key, value.to_string());
}

fn draw_check(ui: &Ui, r: Rect, color: Color32, width: f32) {
    let p = ui.painter();
    let x0 = r.left() + r.width() * 0.16;
    let x1 = r.left() + r.width() * 0.41;
    let x2 = r.left() + r.width() * 0.86;
    let y0 = r.top() + r.height() * 0.24;
    let y1 = r.top() + r.height() * 0.55;
    let y2 = r.top() + r.height() * 0.78;
    p.line_segment(
        [Pos2::new(x0, y1), Pos2::new(x1, y2)],
        Stroke::new(width, color),
    );
    p.line_segment(
        [Pos2::new(x1, y2), Pos2::new(x2, y0)],
        Stroke::new(width, color),
    );
}

fn row_separator(ui: &mut Ui, theme: &Theme, width: f32, leading: f32) {
    let w = width.max(1.0);
    let (_, r) = ui.allocate_space(Vec2::new(w, 1.0));
    let x0 = r.left() + leading.min(w);
    if x0 < r.right() {
        ui.painter().rect_filled(
            Rect::from_min_max(Pos2::new(x0, r.top()), Pos2::new(r.right(), r.bottom())),
            0.0,
            surface(theme, 0x0F),
        );
    }
}

// ---------------------------------------------------------------------------
// Card sections
// ---------------------------------------------------------------------------

pub(super) struct FooterNote<'a> {
    pub text: &'a str,
    pub color: Color32,
    pub translate: bool,
}

fn footer_text(ui: &mut Ui, text: &str, color: Color32) {
    let full_w = ui.available_width().max(80.0);
    let wrap_w = (full_w - 8.0).max(40.0);
    let font = widgets::font(12.0);
    let galley = ui.painter().layout(text.to_string(), font, color, wrap_w);
    let h = galley.size().y.max(14.0);
    let (_, r) = ui.allocate_space(Vec2::new(full_w, h));
    let p = ui.painter().with_clip_rect(r.expand(2.0));
    p.galley(Pos2::new(r.left() + 4.0, r.top()), galley, color);
}

pub(super) fn card_title(ui: &mut Ui, theme: &Theme, title: &str) {
    let title = i18n::t(title);
    let font = widgets::medium_font(12.0);
    let lh = line_height(ui, &font).max(14.0);
    let w = ui.available_width().max(80.0);
    let (_, r) = ui.allocate_space(Vec2::new(w, lh));
    widgets::paint_text(
        ui,
        Rect::from_min_size(
            Pos2::new(r.left() + 4.0, r.top()),
            Vec2::new((w - 4.0).max(10.0), lh),
        ),
        title,
        font,
        theme.text_dim,
        Align2::LEFT_CENTER,
        true,
    );
}

pub(super) fn card_section<R>(
    ui: &mut Ui,
    theme: &Theme,
    title: Option<&str>,
    footer: Option<&str>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let footer = footer.map(|f| FooterNote {
        text: f,
        color: theme.text_dim,
        translate: true,
    });
    card_section_with(ui, theme, title, footer, add)
}

pub(super) fn card_section_with<R>(
    ui: &mut Ui,
    theme: &Theme,
    title: Option<&str>,
    footer: Option<FooterNote<'_>>,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        card_title(ui, theme, t);
        vspace(ui, 8.0);
    }
    let (slot_painter, slot) = panel_slot(ui);
    let resp = egui::Frame::new()
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let w = ui.available_width().max(80.0);
            ui.set_min_width(w);
            add(ui)
        });
    let rect = resp.response.rect;
    slot_painter.set(
        slot,
        egui::Shape::Vec(theme::glass_panel_shapes(rect, 12.0, theme)),
    );
    if let Some(f) = footer {
        let text = if f.translate { i18n::t(f.text) } else { f.text };
        vspace(ui, 8.0);
        footer_text(ui, text, f.color);
    }
    vspace(ui, CARD_GAP);
    resp.inner
}

pub(super) fn pane_heading(ui: &mut Ui, title: &str, theme: &Theme) {
    let title = i18n::t(title);
    let w = ui.available_width().max(60.0);
    let font = widgets::heading_font(52.0);
    let galley = ui.painter().layout(title.to_string(), font, theme.text, w);
    let h = galley.size().y + 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, h));
    ui.painter()
        .with_clip_rect(r.expand2(Vec2::new(0.0, 8.0)))
        .galley(r.left_top(), galley, theme.text);
    vspace(ui, 22.0);
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn row_impl<R>(
    ui: &mut Ui,
    theme: &Theme,
    title: &str,
    detail: &str,
    last: bool,
    ctrl: Vec2,
    add: impl FnOnce(&mut Ui, Rect) -> R,
) -> R {
    let w = ui.available_width().max(60.0);
    let title_font = widgets::medium_font(14.0);
    let detail_font = widgets::font(12.0);
    let title_lh = line_height(ui, &title_font);
    let detail_lh = line_height(ui, &detail_font);
    let has_detail = !detail.is_empty();
    let text_w = text_width(ui, title, &title_font).max(if has_detail {
        text_width(ui, detail, &detail_font)
    } else {
        0.0
    });
    let text_h = title_lh + if has_detail { 2.0 + detail_lh } else { 0.0 };
    let has_ctrl = ctrl.x > 0.0 && ctrl.y > 0.0;
    let inline = !has_ctrl || (w - ROW_PAD_X * 2.0 - ctrl.x - 16.0) >= text_w;

    let content_h = if !has_ctrl {
        text_h
    } else if inline {
        text_h.max(ctrl.y)
    } else {
        text_h + 8.0 + ctrl.y
    };
    let row_h = content_h + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));

    let (text_rect, ctrl_rect) = if !has_ctrl {
        (
            Rect::from_min_size(
                Pos2::new(r.left() + ROW_PAD_X, r.center().y - text_h / 2.0),
                Vec2::new((w - ROW_PAD_X * 2.0).max(10.0), text_h),
            ),
            Rect::from_min_size(Pos2::new(r.left(), r.top()), Vec2::ZERO),
        )
    } else if inline {
        let ctrl_rect = Rect::from_min_size(
            Pos2::new(r.right() - ROW_PAD_X - ctrl.x, r.center().y - ctrl.y / 2.0),
            ctrl,
        );
        let text_right = (ctrl_rect.left() - 16.0).max(r.left() + ROW_PAD_X + 10.0);
        (
            Rect::from_min_max(
                Pos2::new(r.left() + ROW_PAD_X, r.center().y - text_h / 2.0),
                Pos2::new(text_right, r.center().y + text_h / 2.0),
            ),
            ctrl_rect,
        )
    } else {
        let text_top = r.top() + ROW_PAD_Y;
        let text_rect = Rect::from_min_max(
            Pos2::new(r.left() + ROW_PAD_X, text_top),
            Pos2::new(r.right() - ROW_PAD_X, text_top + text_h),
        );
        let ctrl_rect = Rect::from_min_size(
            Pos2::new(r.left() + ROW_PAD_X, text_rect.bottom() + 8.0),
            Vec2::new((w - ROW_PAD_X * 2.0).max(10.0), ctrl.y),
        );
        (text_rect, ctrl_rect)
    };

    if !title.is_empty() {
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                text_rect.min,
                Vec2::new(text_rect.width().max(1.0), title_lh),
            ),
            title,
            title_font,
            theme.text,
            Align2::LEFT_CENTER,
            true,
        );
    }
    if has_detail {
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                Pos2::new(text_rect.left(), text_rect.top() + title_lh + 2.0),
                Vec2::new(text_rect.width().max(1.0), detail_lh),
            ),
            detail,
            detail_font,
            theme.text_dim,
            Align2::LEFT_CENTER,
            true,
        );
    }

    let out = if has_ctrl {
        add(ui, ctrl_rect)
    } else {
        add(
            ui,
            Rect::from_min_size(Pos2::new(r.left(), r.top()), Vec2::ZERO),
        )
    };

    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
    out
}

fn row_tr<R>(
    ui: &mut Ui,
    theme: &Theme,
    title: &str,
    detail: &str,
    last: bool,
    ctrl: Vec2,
    add: impl FnOnce(&mut Ui, Rect) -> R,
) -> R {
    row_impl(ui, theme, i18n::t(title), i18n::t(detail), last, ctrl, add)
}

fn row_raw<R>(
    ui: &mut Ui,
    theme: &Theme,
    title: &str,
    detail: &str,
    last: bool,
    ctrl: Vec2,
    add: impl FnOnce(&mut Ui, Rect) -> R,
) -> R {
    row_impl(ui, theme, title, detail, last, ctrl, add)
}

// ---------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------

fn draw_switch(ui: &mut Ui, rect: Rect, key: &str, on: bool, theme: &Theme) -> egui::Response {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_switch", key)),
        Sense::click(),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let r = widgets::snap_to_pixels(ui.ctx(), rect);
    let t = theme::animate_hover(ui.ctx(), resp.id, on);
    let off = surface(theme, 0x26);
    let track = theme::lerp_color(off, theme.accent, t);
    let p = ui.painter().clone();
    theme::fill_rrect(&p, r, r.height() * 0.5, track);
    let inset = r.height() * 0.5;
    let x0 = r.left() + inset;
    let x1 = r.right() - inset;
    let knob = Pos2::new(x0 + (x1 - x0) * t, r.center().y);
    widgets::paint_knob(
        &p,
        knob,
        inset - 2.5,
        Color32::from_rgb(0xF7, 0xF5, 0xFA),
        Stroke::NONE,
    );
    resp
}

pub(super) fn row_toggle_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    on: bool,
    last: bool,
) -> bool {
    row_tr(
        ui,
        theme,
        title,
        detail,
        last,
        Vec2::new(38.0, 22.0),
        |ui, rect| draw_switch(ui, rect, key, on, theme).clicked(),
    )
}

pub(super) fn row_toggle_raw(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    on: bool,
    last: bool,
) -> bool {
    row_raw(
        ui,
        theme,
        title,
        detail,
        last,
        Vec2::new(38.0, 22.0),
        |ui, rect| draw_switch(ui, rect, key, on, theme).clicked(),
    )
}

fn draw_button_shape(
    ui: &mut Ui,
    rect: Rect,
    key: &str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    translate: bool,
    theme: &Theme,
) -> bool {
    let shown = if translate { i18n::t(label) } else { label };
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_btn", key)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let t = if enabled {
        theme::animate_hover(ui.ctx(), resp.id, hovered || pressed)
    } else {
        0.0
    };
    let p = ui.painter().clone();
    let radius = 6.5_f32;
    let (fg, fill, stroke) = match kind {
        BtnKind::Primary => {
            let mut bg = theme::lerp_color(theme.accent, Color32::WHITE, 0.08 * t);
            if pressed {
                bg = theme::lerp_color(bg, theme.base, 0.12);
            }
            if !enabled {
                bg = theme::with_alpha(theme.accent, 0x66);
            }
            let fg = if enabled {
                theme.accent_fg
            } else {
                theme::with_alpha(theme.accent_fg, 0x8C)
            };
            (fg, bg, None)
        }
        BtnKind::Secondary => {
            let base = surface(
                theme,
                if theme.dark {
                    (0x18 as f32 + (0x24 - 0x18) as f32 * t).round() as u8
                } else {
                    (0x10 as f32 + (0x18 - 0x10) as f32 * t).round() as u8
                },
            );
            let mut fill = base;
            if pressed {
                fill = surface(theme, 0x10);
            }
            if !enabled {
                fill = surface(theme, 0x0A);
            }
            let border = surface(theme, if enabled { 0x16 } else { 0x0C });
            (
                if enabled { theme.text } else { theme.faint },
                fill,
                Some(border),
            )
        }
        BtnKind::Destructive => {
            let red = destructive_color(theme);
            let base = surface(theme, 0x16);
            let mut fill = if t > 0.001 {
                theme::lerp_color(base, theme::with_alpha(red, 0x3A), t)
            } else {
                base
            };
            if pressed {
                fill = theme::with_alpha(red, 0x2C);
            }
            if !enabled {
                fill = surface(theme, 0x0A);
            }
            let border = if t > 0.001 {
                theme::lerp_color(surface(theme, 0x16), theme::with_alpha(red, 0x66), t)
            } else {
                surface(theme, 0x16)
            };
            (if enabled { red } else { theme.faint }, fill, Some(border))
        }
        BtnKind::Flat => {
            let fill = if enabled && t > 0.001 {
                surface(theme, (0x12 as f32 * t).round() as u8)
            } else {
                Color32::TRANSPARENT
            };
            (
                if enabled { theme.text_dim } else { theme.faint },
                fill,
                None,
            )
        }
    };
    if kind != BtnKind::Flat || fill.a() > 0 {
        if fill.a() > 0 {
            theme::fill_rrect(&p, rect, radius, fill);
        }
        if let Some(col) = stroke {
            theme::stroke_rrect(&p, rect.shrink(0.5), radius - 0.5, 1.0, col);
        }
    }
    widgets::paint_text(
        ui,
        rect.shrink2(Vec2::new(6.0, 0.0)),
        shown,
        widgets::medium_font(13.0),
        fg,
        Align2::CENTER_CENTER,
        true,
    );
    enabled && resp.clicked()
}

pub(super) fn button_width(ui: &Ui, label: &str) -> f32 {
    let font = widgets::medium_font(13.0);
    (text_width(ui, i18n::t(label), &font) + 22.0).max(40.0)
}

pub(super) fn draw_button(
    ui: &mut Ui,
    theme: &Theme,
    rect: Rect,
    key: &str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
) -> bool {
    draw_button_shape(ui, rect, key, label, kind, enabled, true, theme)
}

pub(super) struct BtnSpec<'a> {
    pub label: &'a str,
    pub kind: BtnKind,
    pub enabled: bool,
}

/// Row with one or more push buttons on the trailing side. `title` and
/// `detail` must already be localized; button labels are translated.
pub(super) fn buttons_row_prepared(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    specs: &[BtnSpec<'_>],
    last: bool,
) -> Option<usize> {
    if specs.is_empty() {
        row_impl(ui, theme, title, detail, last, Vec2::ZERO, |_, _| None)
    } else {
        let mut total = 0.0_f32;
        for (i, spec) in specs.iter().enumerate() {
            if i > 0 {
                total += 8.0;
            }
            total += button_width(ui, spec.label);
        }
        row_impl(
            ui,
            theme,
            title,
            detail,
            last,
            Vec2::new(total, BTN_H),
            |ui, rect| {
                let mut x = rect.left();
                let mut clicked = None;
                for (i, spec) in specs.iter().enumerate() {
                    let bw = button_width(ui, spec.label);
                    let br =
                        Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(bw, rect.height()));
                    if draw_button(
                        ui,
                        theme,
                        br,
                        &format!("{}:{}", key, i),
                        spec.label,
                        spec.kind,
                        spec.enabled,
                    ) {
                        clicked = Some(i);
                    }
                    x += bw + 8.0;
                }
                clicked
            },
        )
    }
}

pub(super) fn buttons_row_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    specs: &[BtnSpec<'_>],
    last: bool,
) -> Option<usize> {
    buttons_row_prepared(ui, theme, key, i18n::t(title), i18n::t(detail), specs, last)
}

fn draw_chip(ui: &mut Ui, rect: Rect, key: &str, label: &str, active: bool, theme: &Theme) -> bool {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_chip", key)),
        Sense::click(),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter().clone();
    let radius = rect.height() * 0.5;
    if active {
        theme::fill_rrect(&p, rect, radius, theme.accent);
    } else {
        let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered());
        let fill = theme::lerp_color(surface(theme, 0x12), surface(theme, 0x20), t);
        theme::fill_rrect(&p, rect, radius, fill);
    }
    let (font, color) = if active {
        (
            widgets::bold_font(13.0),
            Color32::from_rgb(0x00, 0x00, 0x00),
        )
    } else {
        (widgets::font(13.0), theme.text)
    };
    widgets::paint_text(ui, rect, label, font, color, Align2::CENTER_CENTER, true);
    resp.clicked()
}

fn wrap_chip_positions(widths: &[f32], max_w: f32, gap: f32) -> (Vec<Pos2>, f32) {
    let mut pos = Vec::with_capacity(widths.len());
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    for &cw in widths {
        if x > 0.0 && x + cw > max_w {
            x = 0.0;
            y += CHIP_H + gap;
        }
        pos.push(Pos2::new(x, y));
        x += cw + gap;
    }
    let total_h = if widths.is_empty() { 0.0 } else { y + CHIP_H };
    (pos, total_h)
}

fn chips_row_impl(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    options: &[(&str, &str)],
    selected: &str,
    last: bool,
    translate: bool,
) -> Option<String> {
    let title = if translate { i18n::t(title) } else { title };
    let detail = if translate { i18n::t(detail) } else { detail };
    let chip_font = widgets::bold_font(13.0);
    let mut labels: Vec<(&str, &str, f32)> = Vec::with_capacity(options.len());
    for (val, label) in options {
        let label_t = if translate { i18n::t(label) } else { label };
        let cw = (text_width(ui, label_t, &chip_font) + 20.0).max(28.0);
        labels.push((val, label_t, cw));
    }
    let widths: Vec<f32> = labels.iter().map(|l| l.2).collect();
    let gap = 4.0_f32;
    let full_w: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let title_font = widgets::medium_font(14.0);
    let detail_font = widgets::font(12.0);
    let text_w = text_width(ui, title, &title_font).max(if detail.is_empty() {
        0.0
    } else {
        text_width(ui, detail, &detail_font)
    });
    let w = ui.available_width().max(60.0);
    let inline = (w - ROW_PAD_X * 2.0 - full_w - 16.0) >= text_w;
    let ctrl_size = if inline {
        Vec2::new(full_w, CHIP_H)
    } else {
        let max_w = (w - ROW_PAD_X * 2.0).max(40.0);
        let (_, total_h) = wrap_chip_positions(&widths, max_w, gap);
        Vec2::new(max_w, total_h)
    };
    row_impl(ui, theme, title, detail, last, ctrl_size, |ui, rect| {
        let max_w = rect.width().max(20.0);
        let (positions, _) = if inline {
            let mut p = Vec::with_capacity(widths.len());
            let mut x = 0.0;
            for &cw in &widths {
                p.push(Pos2::new(x, 0.0));
                x += cw + gap;
            }
            (p, CHIP_H)
        } else {
            wrap_chip_positions(&widths, max_w, gap)
        };
        let mut picked = None;
        for (i, (_val, label, cw)) in labels.iter().enumerate() {
            let pos = positions.get(i).copied().unwrap_or(Pos2::ZERO);
            let cr = Rect::from_min_size(
                Pos2::new(rect.left() + pos.x, rect.top() + pos.y),
                Vec2::new(*cw, CHIP_H),
            );
            let active = labels[i].0 == selected;
            if draw_chip(ui, cr, &format!("{}:{}", key, i), label, active, theme) {
                picked = Some(labels[i].0.to_string());
            }
        }
        picked
    })
}

pub(super) fn row_chips_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    options: &[(&str, &str)],
    selected: &str,
    last: bool,
) -> Option<String> {
    chips_row_impl(ui, theme, key, title, detail, options, selected, last, true)
}

// ---------------------------------------------------------------------------
// Popup menus (native-looking pickers / pop-up buttons)
// ---------------------------------------------------------------------------

fn popup_open_key() -> Id {
    Id::new("settings_open_popup")
}

fn popup_is_open(ctx: &egui::Context, key: &str) -> bool {
    ctx.data(|d| {
        d.get_temp::<String>(popup_open_key())
            .map(|s| s == key)
            .unwrap_or(false)
    })
}

/// True while one of Settings' own pop-up menus (pickers, genre menu) is open.
/// The app's Escape handler checks this so Escape closes the menu rather than
/// navigating away from Settings.
pub(crate) fn popup_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<String>(popup_open_key())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    })
}

pub(super) fn popup_set_open(ctx: &egui::Context, key: Option<&str>) {
    ctx.data_mut(|d| match key {
        Some(k) => {
            d.insert_temp(popup_open_key(), k.to_string());
        }
        None => {
            d.remove::<String>(popup_open_key());
        }
    });
}

pub(super) fn draw_popup_menu(
    ctx: &egui::Context,
    trigger: Rect,
    key: &str,
    options: &[(&str, &str)],
    current: Option<&str>,
    theme: &Theme,
    translate: bool,
) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let screen = ctx.content_rect();
    let esc = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let row_h = 28.0_f32;
    let pad = 5.0_f32;
    let font = widgets::font(14.0);
    let mut max_w = 0.0_f32;
    let labels: Vec<(&str, &str)> = options
        .iter()
        .map(|(val, label)| (*val, if translate { i18n::t(label) } else { *label }))
        .collect();
    for (_, label) in &labels {
        let w = ctx.fonts_mut(|f| {
            f.layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE)
                .size()
                .x
        });
        max_w = max_w.max(w);
    }
    let panel_w = (max_w + 64.0)
        .max(trigger.width())
        .max(110.0)
        .min((screen.width() - 16.0).max(110.0));
    let desired_h = pad * 2.0 + labels.len() as f32 * row_h;
    let space_below = (screen.bottom() - trigger.bottom() - 8.0).max(0.0);
    let space_above = (trigger.top() - screen.top() - 8.0).max(0.0);
    let place_below = space_below >= desired_h || space_below >= space_above;
    let avail = if place_below {
        space_below
    } else {
        space_above
    };
    let panel_h = desired_h
        .min(avail.max(row_h + pad * 2.0))
        .max(row_h + pad * 2.0)
        .min(screen.height().max(row_h + pad * 2.0));
    let panel_x = (trigger.right() - panel_w)
        .max(screen.left() + 8.0)
        .min((screen.right() - 8.0 - panel_w).max(screen.left() + 8.0));
    let panel_y = if place_below {
        (trigger.bottom() + 4.0).min((screen.bottom() - panel_h - 4.0).max(screen.top() + 4.0))
    } else {
        (trigger.top() - 4.0 - panel_h).max(screen.top() + 4.0)
    };
    let panel = Rect::from_min_size(Pos2::new(panel_x, panel_y), Vec2::new(panel_w, panel_h));

    let mut picked: Option<String> = None;
    let mut should_close = esc;
    egui::Area::new(Id::new(("settings_popup_area", key)))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .movable(false)
        .show(ctx, |ui| {
            let bg = ui.interact(screen, Id::new(("settings_popup_bg", key)), Sense::click());
            let pointer_in_panel = ctx
                .pointer_interact_pos()
                .is_some_and(|p| panel.contains(p));
            if (bg.clicked() || bg.secondary_clicked()) && !pointer_in_panel {
                should_close = true;
            }
            let _ = ui.interact(
                panel,
                Id::new(("settings_popup_panel", key)),
                Sense::click(),
            );
            theme::glass_dropdown_panel(ui.painter(), panel, 10.0, theme);
            let inner = panel.shrink(pad);
            let inner = Rect::from_min_size(
                inner.min,
                Vec2::new(inner.width().max(20.0), inner.height().max(10.0)),
            );
            in_clip(ui, inner, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("settings_popup_scroll", key))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let row_w = ui.available_width().max(40.0);
                        for (i, (val, label)) in labels.iter().enumerate() {
                            let (_, rr) = ui.allocate_space(Vec2::new(row_w, row_h));
                            let resp = ui.interact(
                                rr,
                                ui.make_persistent_id(("settings_popup_item", key, i)),
                                Sense::click(),
                            );
                            if resp.hovered() {
                                ctx.set_cursor_icon(CursorIcon::PointingHand);
                            }
                            let t = theme::animate_hover(ctx, resp.id, resp.hovered());
                            if t > 0.001 {
                                theme::fill_rrect(
                                    ui.painter(),
                                    rr.shrink2(Vec2::new(0.0, 1.0)),
                                    6.0,
                                    surface(theme, (0x0E as f32 * t).round() as u8),
                                );
                            }
                            let selected = current.is_some_and(|c| c == *val);
                            let check_w = if current.is_some() { 22.0 } else { 0.0 };
                            widgets::paint_text(
                                ui,
                                Rect::from_min_max(
                                    Pos2::new(rr.left() + 10.0, rr.top()),
                                    Pos2::new(
                                        (rr.right() - 10.0 - check_w).max(rr.left() + 20.0),
                                        rr.bottom(),
                                    ),
                                ),
                                label,
                                font.clone(),
                                theme.text,
                                Align2::LEFT_CENTER,
                                true,
                            );
                            if selected {
                                let cr = Rect::from_center_size(
                                    Pos2::new(rr.right() - 18.0, rr.center().y),
                                    Vec2::splat(12.0),
                                );
                                draw_check(ui, cr, theme.accent, 2.0);
                            }
                            if resp.clicked() {
                                picked = Some((*val).to_string());
                                should_close = true;
                            }
                        }
                    });
            });
        });
    if should_close {
        popup_set_open(ctx, None);
    }
    picked
}

fn draw_popup_button(
    ui: &mut Ui,
    rect: Rect,
    key: &str,
    label: &str,
    open: bool,
    theme: &Theme,
) -> egui::Response {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_popup_btn", key)),
        Sense::click(),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = theme::animate_hover(
        ui.ctx(),
        resp.id,
        resp.hovered() || resp.is_pointer_button_down_on() || open,
    );
    let fill = theme::lerp_color(surface(theme, 0x16), surface(theme, 0x26), t);
    let stroke = theme::lerp_color(surface(theme, 0x14), surface(theme, 0x24), t);
    let p = ui.painter().clone();
    theme::fill_rrect(&p, rect, 6.5, fill);
    theme::stroke_rrect(&p, rect.shrink(0.5), 6.0, 1.0, stroke);
    widgets::paint_text(
        ui,
        Rect::from_min_max(
            Pos2::new(rect.left() + 10.0, rect.top()),
            Pos2::new((rect.right() - 24.0).max(rect.left() + 16.0), rect.bottom()),
        ),
        label,
        widgets::font(14.0),
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    let cx = rect.right() - 13.0;
    let cy = rect.center().y;
    let col = theme.text_dim;
    let w = 4.0;
    let h = 2.6;
    p.line_segment(
        [Pos2::new(cx - w, cy - h), Pos2::new(cx, cy - h * 2.2)],
        Stroke::new(1.4_f32, col),
    );
    p.line_segment(
        [Pos2::new(cx, cy - h * 2.2), Pos2::new(cx + w, cy - h)],
        Stroke::new(1.4_f32, col),
    );
    p.line_segment(
        [Pos2::new(cx - w, cy + h), Pos2::new(cx, cy + h * 2.2)],
        Stroke::new(1.4_f32, col),
    );
    p.line_segment(
        [Pos2::new(cx, cy + h * 2.2), Pos2::new(cx + w, cy + h)],
        Stroke::new(1.4_f32, col),
    );
    resp
}

fn picker_row_impl(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    options: &[(&str, &str)],
    selected: &str,
    last: bool,
    translate: bool,
) -> Option<String> {
    let title = if translate { i18n::t(title) } else { title };
    let detail = if translate { i18n::t(detail) } else { detail };
    let labels: Vec<(&str, &str)> = options
        .iter()
        .map(|(val, label)| (*val, if translate { i18n::t(label) } else { *label }))
        .collect();
    let current_label = labels
        .iter()
        .find(|(val, _)| *val == selected)
        .map(|(_, label)| *label)
        .unwrap_or(selected);
    let font = widgets::font(14.0);
    let max_w = labels
        .iter()
        .map(|(_, label)| text_width(ui, label, &font))
        .fold(0.0_f32, f32::max);
    let ctrl_w = (max_w + 40.0).max(64.0);
    row_impl(
        ui,
        theme,
        title,
        detail,
        last,
        Vec2::new(ctrl_w, BTN_H),
        |ui, rect| {
            let open = popup_is_open(ui.ctx(), key);
            let resp = draw_popup_button(ui, rect, key, current_label, open, theme);
            let mut is_open = open;
            if resp.clicked() {
                is_open = !open;
                popup_set_open(ui.ctx(), if is_open { Some(key) } else { None });
            }
            if is_open {
                draw_popup_menu(
                    ui.ctx(),
                    rect,
                    key,
                    options,
                    Some(selected),
                    theme,
                    translate,
                )
            } else {
                None
            }
        },
    )
}

pub(super) fn row_picker_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    options: &[(&str, &str)],
    selected: &str,
    last: bool,
) -> Option<String> {
    picker_row_impl(ui, theme, key, title, detail, options, selected, last, true)
}

// ---------------------------------------------------------------------------
// Text fields
// ---------------------------------------------------------------------------

pub(super) fn field_control(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    value: &mut String,
    hint: &str,
    password: bool,
    theme: &Theme,
) -> egui::Response {
    let p = ui.painter().clone();
    let bg = surface(theme, 0x0D);
    let hovered = ui.rect_contains_pointer(rect);
    let focused = ui.memory(|m| m.has_focus(id));
    theme::fill_rrect(&p, rect, 6.0, bg);
    let stroke_col = if focused {
        theme.accent
    } else if hovered {
        surface(theme, 0x26)
    } else {
        surface(theme, 0x18)
    };
    theme::stroke_rrect(
        &p,
        rect.shrink(if focused { 0.75 } else { 0.5 }),
        6.0,
        if focused { 1.5 } else { 1.0 },
        stroke_col,
    );
    let font = widgets::font(14.0);
    let row_h = line_height(ui, &font).max(17.0);
    let inner = Rect::from_min_size(
        Pos2::new(rect.left() + 9.0, rect.center().y - row_h / 2.0),
        Vec2::new((rect.width() - 18.0).max(8.0), row_h),
    );
    in_clip(ui, inner, move |ui| {
        ui.add(
            egui::TextEdit::singleline(value)
                .id(id)
                .frame(egui::Frame::NONE)
                .password(password)
                .hint_text(
                    egui::RichText::new(hint)
                        .color(theme.muted)
                        .font(font.clone()),
                )
                .font(font)
                .text_color(theme.text)
                .margin(Margin::ZERO)
                .desired_width(f32::INFINITY)
                .vertical_align(egui::Align::Center),
        )
    })
}

pub(super) fn row_field_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    value: &mut String,
    hint: &str,
    password: bool,
    width: f32,
    last: bool,
) -> bool {
    let changed = row_tr(
        ui,
        theme,
        title,
        detail,
        last,
        Vec2::new(width, FIELD_H),
        |ui, rect| {
            let id = ui.make_persistent_id(("settings_field", key));
            field_control(ui, rect, id, value, i18n::t(hint), password, theme).changed()
        },
    );
    changed
}

// ---------------------------------------------------------------------------
// Native-looking stepper and step buttons
// ---------------------------------------------------------------------------

fn draw_stepper(
    ui: &mut Ui,
    rect: Rect,
    key: &str,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    theme: &Theme,
) -> Option<i32> {
    let p = ui.painter().clone();
    theme::fill_rrect(&p, rect, 6.0, surface(theme, 0x16));
    theme::stroke_rrect(&p, rect.shrink(0.5), 5.5, 1.0, surface(theme, 0x14));
    let mid_y = rect.center().y;
    let top_r = Rect::from_min_max(rect.min, Pos2::new(rect.max.x, mid_y - 0.5));
    let bot_r = Rect::from_min_max(Pos2::new(rect.min.x, mid_y + 0.5), rect.max);
    let mut out = None;
    for (is_up, hr) in [(true, top_r), (false, bot_r)] {
        let enabled = if is_up { value < max } else { value > min };
        let resp = ui.interact(
            hr,
            ui.make_persistent_id(("settings_step", key, is_up)),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if enabled && resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let t = theme::animate_hover(ui.ctx(), resp.id, true);
            if t > 0.001 {
                let col = surface(theme, (0x14 as f32 * t).round() as u8);
                let rr = Rect::from_center_size(
                    hr.center(),
                    Vec2::new((hr.width() - 2.0).max(4.0), (hr.height() - 1.0).max(4.0)),
                );
                theme::fill_rrect(&p, rr, 4.0, col);
            }
        }
        let col = if enabled { theme.text_dim } else { theme.faint };
        let cx = rect.center().x;
        let cy = hr.center().y;
        let w = (rect.width() * 0.26).max(3.2);
        let h = 2.6_f32;
        let (a, b) = if is_up {
            (cy + h * 0.45, cy - h * 0.75)
        } else {
            (cy - h * 0.45, cy + h * 0.75)
        };
        p.line_segment(
            [Pos2::new(cx - w, a), Pos2::new(cx, b)],
            Stroke::new(1.5_f32, col),
        );
        p.line_segment(
            [Pos2::new(cx, b), Pos2::new(cx + w, a)],
            Stroke::new(1.5_f32, col),
        );
        if enabled && resp.clicked() {
            out = Some(if is_up {
                (value + step).min(max)
            } else {
                (value - step).max(min)
            });
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stepper_row_impl(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    value_text: Option<&str>,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    last: bool,
    translate: bool,
) -> Option<i32> {
    let title = if translate { i18n::t(title) } else { title };
    let detail = if translate { i18n::t(detail) } else { detail };
    let value_font = widgets::font(14.0);
    let vw = value_text
        .map(|t| text_width(ui, t, &value_font))
        .unwrap_or(0.0);
    let ctrl_w = vw + if value_text.is_some() { 10.0 } else { 0.0 } + 24.0;
    row_impl(
        ui,
        theme,
        title,
        detail,
        last,
        Vec2::new(ctrl_w, FIELD_H),
        |ui, rect| {
            let step_w = 24.0_f32;
            let step_r = Rect::from_min_max(Pos2::new(rect.right() - step_w, rect.top()), rect.max);
            if let Some(vt) = value_text {
                widgets::paint_text(
                    ui,
                    Rect::from_min_max(
                        rect.min,
                        Pos2::new(
                            (step_r.left() - 10.0).max(rect.left() + 10.0),
                            rect.bottom(),
                        ),
                    ),
                    vt,
                    value_font.clone(),
                    theme.text_dim,
                    Align2::RIGHT_CENTER,
                    true,
                );
            }
            draw_stepper(ui, step_r, key, value, min, max, step, theme)
        },
    )
}

pub(super) fn row_stepper_tr(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    value_text: Option<&str>,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    last: bool,
) -> Option<i32> {
    stepper_row_impl(
        ui, theme, key, title, detail, value_text, value, min, max, step, last, true,
    )
}

pub(super) fn row_stepper_raw_title(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    last: bool,
) -> Option<i32> {
    stepper_row_impl(
        ui, theme, key, title, detail, None, value, min, max, step, last, false,
    )
}

fn draw_step_button(
    ui: &mut Ui,
    rect: Rect,
    key: &str,
    plus: bool,
    enabled: bool,
    theme: &Theme,
) -> bool {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_stepbtn", key)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = if enabled {
        theme::animate_hover(
            ui.ctx(),
            resp.id,
            resp.hovered() || resp.is_pointer_button_down_on(),
        )
    } else {
        0.0
    };
    let fill = if enabled {
        theme::lerp_color(surface(theme, 0x16), surface(theme, 0x2A), t)
    } else {
        surface(theme, 0x0E)
    };
    let p = ui.painter().clone();
    p.circle_filled(rect.center(), rect.width().min(rect.height()) * 0.5, fill);
    let col = if enabled { theme.text } else { theme.faint };
    let c = rect.center();
    let half = 4.0_f32;
    let stroke = Stroke::new(1.6_f32, col);
    p.line_segment(
        [Pos2::new(c.x - half, c.y), Pos2::new(c.x + half, c.y)],
        stroke,
    );
    if plus {
        p.line_segment(
            [Pos2::new(c.x, c.y - half), Pos2::new(c.x, c.y + half)],
            stroke,
        );
    }
    enabled && resp.clicked()
}

pub(super) fn timing_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    value_text: &str,
    can_minus: bool,
    can_plus: bool,
    last: bool,
) -> Option<i32> {
    row_tr(
        ui,
        theme,
        title,
        "",
        last,
        Vec2::new(132.0, 24.0),
        |ui, rect| {
            let minus = Rect::from_min_size(rect.min, Vec2::splat(24.0));
            let plus = Rect::from_min_size(
                Pos2::new(rect.right() - 24.0, rect.top()),
                Vec2::splat(24.0),
            );
            let mut delta = None;
            if draw_step_button(
                ui,
                minus,
                &format!("{}:minus", key),
                false,
                can_minus,
                theme,
            ) {
                delta = Some(-1);
            }
            if draw_step_button(ui, plus, &format!("{}:plus", key), true, can_plus, theme) {
                delta = Some(1);
            }
            widgets::paint_text(
                ui,
                Rect::from_min_max(
                    Pos2::new(minus.right() + 6.0, rect.top()),
                    Pos2::new(plus.left() - 6.0, rect.bottom()),
                ),
                value_text,
                widgets::medium_font(13.0),
                theme.text,
                Align2::CENTER_CENTER,
                true,
            );
            delta
        },
    )
}

// ---------------------------------------------------------------------------
// Selectable / action / info rows
// ---------------------------------------------------------------------------

fn select_row_impl(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    selected: bool,
    last: bool,
    translate: bool,
) -> bool {
    let title = if translate { i18n::t(title) } else { title };
    let detail = if translate { i18n::t(detail) } else { detail };
    let w = ui.available_width().max(60.0);
    let title_font = widgets::medium_font(14.0);
    let detail_font = widgets::font(12.0);
    let title_lh = line_height(ui, &title_font);
    let detail_lh = line_height(ui, &detail_font);
    let has_detail = !detail.is_empty();
    let text_h = title_lh + if has_detail { 2.0 + detail_lh } else { 0.0 };
    let row_h = text_h + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let resp = ui.interact(
        r,
        ui.make_persistent_id(("settings_select", key)),
        Sense::click(),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered());
    if t > 0.001 {
        let hr = r.shrink2(Vec2::new(2.0, 0.0));
        theme::fill_rrect(
            ui.painter(),
            hr,
            7.0,
            surface(theme, (0x0A as f32 * t).round() as u8),
        );
    }
    let text_right = r.right() - ROW_PAD_X - 24.0;
    let text_top = r.center().y - text_h / 2.0;
    widgets::paint_text(
        ui,
        Rect::from_min_size(
            Pos2::new(r.left() + ROW_PAD_X, text_top),
            Vec2::new((text_right - (r.left() + ROW_PAD_X)).max(10.0), title_lh),
        ),
        title,
        title_font,
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    if has_detail {
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                Pos2::new(r.left() + ROW_PAD_X, text_top + title_lh + 2.0),
                Vec2::new((text_right - (r.left() + ROW_PAD_X)).max(10.0), detail_lh),
            ),
            detail,
            detail_font,
            theme.text_dim,
            Align2::LEFT_CENTER,
            true,
        );
    }
    if selected {
        let cr = Rect::from_center_size(
            Pos2::new(r.right() - ROW_PAD_X - 7.0, r.center().y),
            Vec2::splat(13.0),
        );
        draw_check(ui, cr, theme.accent, 2.2);
    }
    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
    resp.clicked()
}

pub(super) fn select_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    selected: bool,
    last: bool,
) -> bool {
    select_row_impl(ui, theme, key, title, detail, selected, last, true)
}

pub(super) fn select_row_raw(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    title: &str,
    detail: &str,
    selected: bool,
    last: bool,
) -> bool {
    select_row_impl(ui, theme, key, title, detail, selected, last, false)
}

/// Full-width row whose label is plain text (accent or destructive). Used for
/// "Reset to Default", "Show All", "Check the Key" and similar form buttons.
#[allow(clippy::too_many_arguments)]
pub(super) fn action_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    label: &str,
    color: Color32,
    enabled: bool,
    last: bool,
    top_sep: bool,
) -> bool {
    let w = ui.available_width().max(60.0);
    if top_sep {
        row_separator(ui, theme, w, 0.0);
    }
    let font = widgets::medium_font(14.0);
    let lh = line_height(ui, &font);
    let row_h = lh + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let resp = ui.interact(
        r,
        ui.make_persistent_id(("settings_action", key)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = if enabled {
        theme::animate_hover(ui.ctx(), resp.id, resp.hovered())
    } else {
        0.0
    };
    if t > 0.001 {
        theme::fill_rrect(
            ui.painter(),
            r.shrink2(Vec2::new(2.0, 1.0)),
            7.0,
            surface(theme, (0x0A as f32 * t).round() as u8),
        );
    }
    widgets::paint_text(
        ui,
        Rect::from_min_max(
            Pos2::new(r.left() + ROW_PAD_X, r.top()),
            Pos2::new(r.right() - ROW_PAD_X, r.bottom()),
        ),
        i18n::t(label),
        font,
        if enabled { color } else { theme.faint },
        Align2::LEFT_CENTER,
        true,
    );
    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
    enabled && resp.clicked()
}

/// Info row with a small leading glyph (used in About/Translation privacy).
pub(super) fn info_row(
    ui: &mut Ui,
    theme: &Theme,
    images: &mut crate::images::ImageCache,
    icon: Option<&str>,
    text: &str,
    color: Color32,
    translate: bool,
    last: bool,
) {
    let text = if translate { i18n::t(text) } else { text };
    let w = ui.available_width().max(60.0);
    let font = widgets::font(14.0);
    let lh = line_height(ui, &font);
    let icon_w = if icon.is_some() { 24.0 } else { 0.0 };
    let wrap_w = (w - ROW_PAD_X * 2.0 - icon_w).max(40.0);
    let galley = ui.painter().layout(text.to_string(), font, color, wrap_w);
    let text_h = galley.size().y.max(lh);
    let row_h = text_h + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let block_top = r.center().y - text_h / 2.0;
    if let Some(ic) = icon {
        let ir = Rect::from_min_size(
            Pos2::new(r.left() + ROW_PAD_X, block_top + (lh - 15.0) / 2.0),
            Vec2::splat(15.0),
        );
        widgets::paint_icon_centered(ui, images, ir, ic, 15.0, IconColor::Custom(theme.accent));
    }
    let p = ui.painter().with_clip_rect(r.expand(2.0));
    p.galley(
        Pos2::new(r.left() + ROW_PAD_X + icon_w, block_top),
        galley,
        color,
    );
    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
}

pub(super) fn row_value(ui: &mut Ui, theme: &Theme, title: &str, value: &str, last: bool) {
    let font = widgets::font(14.0);
    let vw = text_width(ui, value, &font);
    row_tr(
        ui,
        theme,
        title,
        "",
        last,
        Vec2::new(vw + 2.0, line_height(ui, &font)),
        |ui, rect| {
            widgets::paint_text(
                ui,
                rect,
                value,
                font.clone(),
                theme.text_dim,
                Align2::RIGHT_CENTER,
                true,
            );
        },
    )
}

fn draw_arrow_up_right(p: &egui::Painter, r: Rect, color: Color32) {
    let w = (r.width() * 0.52).max(6.0);
    let cx = r.center().x;
    let cy = r.center().y;
    let x0 = cx - w / 2.0;
    let y0 = cy + w / 2.0;
    let x1 = cx + w / 2.0;
    let y1 = cy - w / 2.0;
    let stroke = Stroke::new(1.5_f32, color);
    p.line_segment([Pos2::new(x0, y0), Pos2::new(x1, y1)], stroke);
    p.line_segment([Pos2::new(x0 + w * 0.45, y1), Pos2::new(x1, y1)], stroke);
    p.line_segment([Pos2::new(x1, y1), Pos2::new(x1, y1 + w * 0.55)], stroke);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn link_row(ui: &mut Ui, theme: &Theme, key: &str, label: &str, url: &str, last: bool) {
    let w = ui.available_width().max(60.0);
    let font = widgets::medium_font(14.0);
    let lh = line_height(ui, &font);
    let row_h = lh + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let resp = ui.interact(
        r,
        ui.make_persistent_id(("settings_link", key)),
        Sense::click(),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = theme::animate_hover(ui.ctx(), resp.id, resp.hovered());
    if t > 0.001 {
        theme::fill_rrect(
            ui.painter(),
            r.shrink2(Vec2::new(2.0, 1.0)),
            7.0,
            surface(theme, (0x0A as f32 * t).round() as u8),
        );
    }
    widgets::paint_text(
        ui,
        Rect::from_min_max(
            Pos2::new(r.left() + ROW_PAD_X, r.top()),
            Pos2::new(r.right() - ROW_PAD_X - 22.0, r.bottom()),
        ),
        i18n::t(label),
        font,
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    let ar = Rect::from_center_size(
        Pos2::new(r.right() - ROW_PAD_X - 6.0, r.center().y),
        Vec2::splat(13.0),
    );
    draw_arrow_up_right(ui.painter(), ar, theme.text_dim);
    if resp.clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
}

pub(super) fn scoped_note_color(theme: &Theme, level: NoteLevel) -> Color32 {
    match level {
        NoteLevel::Success => OK_COLOR,
        NoteLevel::Error => WARN_COLOR,
        NoteLevel::Info => theme.text_dim,
    }
}

pub(super) fn show_scoped_note<'a>(
    app: &'a App,
    scope: NoteScope,
    theme: &Theme,
) -> Option<(&'a str, Color32)> {
    let n = app.note.trim();
    if n.is_empty() || app.note_scope != scope {
        None
    } else {
        Some((n, scoped_note_color(theme, app.note_level)))
    }
}

// ---------------------------------------------------------------------------
// Settings root
// ---------------------------------------------------------------------------

pub(crate) fn draw_settings(app: &mut App, ui: &mut Ui, rect: Rect) {
    let theme = app.theme();
    // Settings owns the whole page to the left of the player bar, flush with
    // the app sidebar and with no floating margins: the inner navigation reads
    // as a second sidebar column rather than a panel hanging in the page.
    let body = rect;
    if body.width() < 100.0 || body.height() < 70.0 {
        return;
    }
    if app.ui.settings_pane.is_empty()
        || !SETTINGS_PANES
            .iter()
            .any(|p| p.0 == app.ui.settings_pane.as_str())
    {
        app.ui.settings_pane = "servers".to_string();
    }

    let compact_chrome = app.ui.narrow || body.height() < 620.0;
    let header_top = body.top() + if compact_chrome { 24.0 } else { 78.0 };
    let mut nav_w = if body.width() < 620.0 {
        76.0
    } else {
        SIDEBAR_W
    };
    if nav_w > body.width() / 2.0 {
        nav_w = body.width() / 2.0;
    }
    let compact = nav_w < 120.0;
    let nav_rect = Rect::from_min_max(body.min, Pos2::new(body.left() + nav_w, body.max.y));

    // Full-height sidebar ground, a shade darker than the page beside it.
    {
        let p = ui.painter().clone();
        let bg = if theme.dark {
            Color32::from_rgba_unmultiplied(0, 0, 0, 0x4A)
        } else {
            surface(&theme, 0x0A)
        };
        p.rect_filled(
            Rect::from_min_max(
                Pos2::new(body.left(), body.top()),
                Pos2::new(nav_rect.right(), body.bottom()),
            ),
            0.0,
            bg,
        );
        p.rect_filled(
            Rect::from_min_max(
                Pos2::new(nav_rect.right(), body.top()),
                Pos2::new(nav_rect.right() + 1.0, body.bottom()),
            ),
            0.0,
            surface(&theme, 0x0F),
        );
    }

    // Sidebar title, lined up with the app's wordmark row.
    let nav_top;
    if compact {
        widgets::paint_icon_centered(
            ui,
            &mut app.images,
            Rect::from_min_size(
                Pos2::new(nav_rect.left(), header_top - 2.0),
                Vec2::new(nav_w, 40.0),
            ),
            "gear",
            18.0,
            IconColor::Custom(theme.text),
        );
        nav_top = header_top + 40.0;
    } else {
        let font = widgets::heading_font(39.0);
        let lh = line_height(ui, &font);
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                Pos2::new(nav_rect.left() + 22.0, header_top - 6.0),
                Vec2::new((nav_w - 32.0).max(40.0), lh + 12.0),
            ),
            i18n::t("Settings"),
            font,
            theme.text,
            Align2::LEFT_CENTER,
            true,
        );
        nav_top = header_top + lh + 14.0;
    }

    let nav_h = (body.bottom() - nav_top - 16.0).max(40.0);
    let nav_list_rect =
        Rect::from_min_size(Pos2::new(nav_rect.left(), nav_top), Vec2::new(nav_w, nav_h));

    in_clip_bleed(ui, nav_list_rect, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("settings:nav:scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let cw = ui.available_width().max(40.0);
                let row_h = 34.0_f32;
                let gap = 2.0_f32;
                for (idx, (id, label, icon)) in SETTINGS_PANES.iter().enumerate() {
                    let (_, slot) = ui.allocate_space(Vec2::new(cw, row_h));
                    let r = if compact {
                        let pad = 6.0_f32;
                        Rect::from_min_max(
                            Pos2::new(slot.left() + pad, slot.top()),
                            Pos2::new(slot.right() - pad, slot.bottom()),
                        )
                    } else {
                        Rect::from_min_max(
                            Pos2::new(slot.left() + 12.0, slot.top()),
                            Pos2::new(slot.right() - 12.0, slot.bottom()),
                        )
                    };
                    let active = app.ui.settings_pane.as_str() == *id;
                    let resp = ui.interact(
                        r,
                        ui.make_persistent_id(("settings_nav", *id)),
                        Sense::click(),
                    );
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let p = ui.painter().clone();
                    if active {
                        theme::fill_rrect(&p, r, 8.0, surface(&theme, 0x14));
                    } else {
                        let ht = theme::animate_hover(ui.ctx(), resp.id, resp.hovered());
                        if ht > 0.001 {
                            theme::fill_rrect(
                                &p,
                                r,
                                8.0,
                                surface(&theme, (0x0A as f32 * ht).round() as u8),
                            );
                        }
                    }
                    let tile_center = if compact {
                        r.center()
                    } else {
                        Pos2::new(r.left() + 8.0 + 12.0, r.center().y)
                    };
                    let icon_tile = Rect::from_center_size(tile_center, Vec2::splat(24.0));
                    let tile_fill = if active {
                        theme.accent
                    } else {
                        theme::with_alpha(theme.accent, 0x26)
                    };
                    theme::fill_rrect(&p, icon_tile, 6.0, tile_fill);
                    let icon_color = if active {
                        Color32::from_rgb(0, 0, 0)
                    } else {
                        theme.accent
                    };
                    widgets::paint_icon_centered(
                        ui,
                        &mut app.images,
                        icon_tile,
                        icon,
                        13.0,
                        IconColor::Custom(icon_color),
                    );
                    if !compact {
                        widgets::paint_text(
                            ui,
                            Rect::from_min_max(
                                Pos2::new(icon_tile.right() + 10.0, r.top()),
                                Pos2::new(r.right() - 8.0, r.bottom()),
                            ),
                            i18n::t(label),
                            widgets::medium_font(14.0),
                            theme.text,
                            Align2::LEFT_CENTER,
                            true,
                        );
                    }
                    if resp.clicked() && !active {
                        app.ui.settings_pane = (*id).to_string();
                        app.ui.settings_delete_downloads_confirm = false;
                        app.ui.settings_clear_cache_confirm = false;
                        app.ui.settings_cache_cleared = false;
                        app.ui.settings_logout_confirm = false;
                        app.ui.settings_genre_picker_open = false;
                        app.ui.settings_copied = false;
                        app.ui.settings_lastfm_editing = false;
                        popup_set_open(ui.ctx(), None);
                    }
                    let spacer = if idx + 1 < SETTINGS_PANES.len() {
                        gap
                    } else {
                        4.0
                    };
                    ui.allocate_space(Vec2::new(cw, spacer));
                }
            });
    });

    // Pane content starts just below the title row, as on Aura's Mac panel.
    let content_rect =
        Rect::from_min_max(Pos2::new(body.left() + nav_w + 1.0, body.top()), body.max);
    let pane_rect = Rect::from_min_max(
        Pos2::new(content_rect.left() + 32.0, header_top + 10.0),
        Pos2::new(content_rect.right() - 32.0, content_rect.bottom()),
    );
    if pane_rect.width() < 80.0 || pane_rect.height() < 40.0 {
        return;
    }
    let pane = app.ui.settings_pane.clone();
    let pane_scroll_rect = Rect::from_min_max(
        pane_rect.min,
        Pos2::new(rect.right().max(pane_rect.left()), pane_rect.max.y),
    );
    let pane_content_w = (pane_rect.width() - 24.0).max(60.0);
    let changed = in_clip_bleed(ui, pane_scroll_rect, |ui| {
        egui::ScrollArea::vertical()
            .id_salt(format!("settings:pane:{}", pane))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.set_max_width(pane_content_w);
                panes::draw_pane(app, ui, &theme, &pane)
            })
            .inner
    });
    if changed {
        app.persist_config();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_positions_wrap_within_width() {
        let widths = [60.0, 80.0, 70.0, 50.0];
        let gap = 4.0;
        let max_w = 150.0;
        let (pos, total_h) = wrap_chip_positions(&widths, max_w, gap);
        assert_eq!(pos.len(), widths.len());
        for (p, w) in pos.iter().zip(widths) {
            assert!(p.x + w <= max_w + 0.001, "{p:?} + {w}");
        }
        // 60+4+80 = 144 fits; 70 wraps; 70+4+50 = 124 fits on the second line.
        assert_eq!(total_h, CHIP_H * 2.0 + gap);
        assert_eq!(pos[0], Pos2::ZERO);
        assert_eq!(pos[1].y, 0.0);
        assert_eq!(pos[2], Pos2::new(0.0, CHIP_H + gap));
        assert_eq!(pos[3].y, CHIP_H + gap);
    }
}
