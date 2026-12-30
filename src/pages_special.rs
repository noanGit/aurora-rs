use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, Stroke, Vec2};

use crate::i18n;
use crate::images::{IconColor, ImageCache};
use crate::model::*;
use crate::state::{App, DownloadJob};
use crate::theme::{self, Theme};
use crate::widgets;

const ERR_COLOR: Color32 = Color32::from_rgb(0xFF, 0x8A, 0x9A);

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------


pub fn draw_special_page(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) -> bool {
    if app.route == Route::Settings {
        crate::settings::draw_settings(app, ui, rect);
        true
    } else if app.route == Route::Downloads {
        draw_downloads(app, ui, rect);
        true
    } else {
        false
    }
}


// ---------------------------------------------------------------------------
// Shared painting / layout helpers
// ---------------------------------------------------------------------------


/// Inner page inset matching the Go `pageInset` top and sides. The bottom
/// edge reaches the player bar so the list isn't clipped above a blank strip.
fn page_inset_rect(rect: Rect) -> Rect {
    // Go: pageInsetTop -> Top 92*uiScale, Left/Right 34.
    let scale = (rect.height() / 792.0).clamp(0.66, 1.0);
    let top = 92.0 * scale;
    let side = 34.0;
    Rect::from_min_max(
        Pos2::new(rect.left() + side, rect.top() + top),
        Pos2::new(rect.right() - side, rect.bottom()),
    )
}



fn in_clip_bleed<R>(ui: &mut egui::Ui, rect: Rect, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let clip = rect.expand2(Vec2::new(14.0, 2.0)).intersect(ui.clip_rect());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(clip);
    add(&mut child)
}


fn panel_slot(ui: &egui::Ui) -> (egui::Painter, egui::layers::ShapeIdx) {
    let p = ui.painter().with_clip_rect(ui.clip_rect().expand2(Vec2::new(14.0, 10.0)));
    let idx = p.add(egui::Shape::Noop);
    (p, idx)
}

fn vspace(ui: &mut egui::Ui, h: f32) {
    let w = ui.available_width().max(0.0);
    ui.allocate_space(Vec2::new(w, h.max(0.0)));
}


/// Replace a reserved placeholder shape with the glass-panel shapes, so the
/// background is painted *behind* already-drawn content at the placeholder's
/// z-order position.
fn set_panel(
    painter: &egui::Painter,
    slot: egui::layers::ShapeIdx,
    r: Rect,
    radius: f32,
    theme: &Theme,
) {
    painter.set(slot, egui::Shape::Vec(theme::glass_panel_shapes(r, radius, theme)));
}


/// Static empty-state card; `title`/`desc` are UI copy and are translated.
fn empty_state_card(ui: &mut egui::Ui, theme: &Theme, title: &str, desc: &str) {
    let title = i18n::t(title);
    let desc = i18n::t(desc);
    let w = ui.available_width().max(160.0);
    let (slot_painter, slot) = panel_slot(ui);
    let (_, rect) = ui.allocate_space(Vec2::new(w, 138.0));
    set_panel(&slot_painter, slot, rect, 12.0, theme);
    let pad = 24.0;
    widgets::paint_text(
        ui,
        Rect::from_min_size(
            Pos2::new(rect.left() + pad, rect.top() + 26.0),
            Vec2::new((w - pad * 2.0).max(40.0), 26.0),
        ),
        title,
        widgets::font(20.0),
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    let desc_rect = Rect::from_min_size(
        Pos2::new(rect.left() + pad, rect.top() + 58.0),
        Vec2::new((w - pad * 2.0).max(40.0), 60.0),
    );
    widgets::paint_text_wrapped(
        ui,
        desc_rect,
        desc,
        widgets::font(14.0),
        theme.text_dim,
        Align2::LEFT_TOP,
    );
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnKind {
    Accent,
    Secondary,
    Flat,
}


#[allow(clippy::too_many_arguments)]
fn button_at_size(
    ui: &mut egui::Ui,
    rect: Rect,
    key: &str,
    label: &str,
    icon: Option<&str>,
    kind: BtnKind,
    enabled: bool,
    images: &mut ImageCache,
    theme: &Theme,
    text_size: f32,
) -> bool {
    let label = i18n::t(label);
    let id = ui.make_persistent_id(("btn", key));
    let resp = ui.interact(
        rect,
        id,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hovered = enabled && resp.hovered();
    let hover_t = if enabled { theme::animate_hover(ui.ctx(), id, hovered) } else { 0.0 };
    let pressed = enabled && resp.is_pointer_button_down_on();
    let radius = 7.0_f32;
    let p = ui.painter().clone();
    match kind {
        BtnKind::Accent => {
            let mut bg = theme::lerp_color(theme.accent, theme.text, 0.10 * hover_t);
            if pressed {
                bg = theme::lerp_color(bg, theme.base, 0.12);
            }
            if !enabled {
                bg = theme::with_alpha(theme.accent, 0x66);
            }
            theme::fill_rrect(&p, rect, radius, bg);
        }
        BtnKind::Secondary => {
            if !enabled {
                theme::fill_rrect(&p, rect, radius, theme::surface_alpha(theme, 0x0E));
            } else {
                theme::fill_rrect(&p, rect, radius, theme::card_fill(theme, hover_t));
                if pressed {
                    theme::fill_rrect(&p, rect, radius, theme::surface_alpha(theme, 0x14));
                }
            }
        }
        BtnKind::Flat => {
            let a = if !enabled {
                0
            } else {
                let v = 0x14 as f32 * hover_t + if pressed { 0.06 } else { 0.0 };
                v.round().clamp(0.0, 255.0) as u8
            };
            if a > 0 {
                theme::fill_rrect(&p, rect, radius, theme::surface_alpha(theme, a));
            }
        }
    }
    let fg = match kind {
        BtnKind::Accent => {
            if enabled {
                theme.accent_fg
            } else {
                theme::with_alpha(theme.accent_fg, 0x8C)
            }
        }
        BtnKind::Flat => {
            if enabled {
                theme.text_dim
            } else {
                theme.faint
            }
        }
        BtnKind::Secondary => {
            if enabled {
                theme.text
            } else {
                theme.faint
            }
        }
    };
    let f = widgets::font(text_size);
    if let Some(ic) = icon {
        let isz = 14.0;
        let tw = widgets::text_size(ui, label, f.clone()).x;
        let total = (isz + 7.0 + tw).min((rect.width() - 8.0).max(20.0));
        let x0 = rect.center().x - total / 2.0;
        let ir =
            Rect::from_center_size(Pos2::new(x0 + isz / 2.0, rect.center().y), Vec2::splat(isz));
        widgets::paint_icon_centered(ui, images, ir, ic, isz, IconColor::Custom(fg));
        widgets::paint_text(
            ui,
            Rect::from_min_max(
                Pos2::new(x0 + isz + 7.0, rect.top()),
                Pos2::new(rect.right() - 4.0, rect.bottom()),
            ),
            label,
            f,
            fg,
            Align2::LEFT_CENTER,
            true,
        );
    } else {
        widgets::paint_text(
            ui,
            rect.shrink2(Vec2::new(4.0, 0.0)),
            label,
            f,
            fg,
            Align2::CENTER_CENTER,
            true,
        );
    }
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && resp.clicked()
}



fn section_heading_flow(ui: &mut egui::Ui, title: &str, theme: &Theme) -> Rect {
    let title = i18n::t(title);
    // Go sectionTitle: drawText(size 52, heading) in flow.
    let w = ui.available_width().max(60.0);
    let font = widgets::heading_font(52.0);
    let galley = ui.painter().layout(title.to_string(), font, theme.text, w);
    let h = galley.size().y;
    let (_, r) = ui.allocate_space(Vec2::new(w, h));
    ui.painter()
        .with_clip_rect(r.expand2(Vec2::new(0.0, 8.0)))
        .galley(r.left_top(), galley, theme.text);
    r
}


// ---------------------------------------------------------------------------
// Download helpers
// ---------------------------------------------------------------------------


fn dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(path) {
        for ent in rd.flatten() {
            let p = ent.path();
            if let Ok(md) = ent.metadata() {
                if md.is_dir() {
                    total = total.saturating_add(dir_size(&p));
                } else {
                    total = total.saturating_add(md.len());
                }
            }
        }
    }
    total
}

pub(crate) fn downloads_dir_bytes(ui: &egui::Ui, dir: &std::path::Path) -> i64 {
    let now = ui.input(|i| i.time);
    let id = egui::Id::new("aura_cached_downloads_dir_bytes");
    if let Some((t, v)) = ui.data_mut(|d| d.get_temp::<(f64, i64)>(id)) {
        if now >= t && now - t < 2.0 {
            return v;
        }
    }
    let v = dir_size(dir).min(i64::MAX as u64) as i64;
    ui.data_mut(|d| d.insert_temp(id, (now, v)));
    v
}


// ---------------------------------------------------------------------------
// Downloads page
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct DlMeta {
    pub(crate) id: String,
    pub(crate) song_id: String,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) cover_art: String,
    pub(crate) suffix: String,
    pub(crate) duration: i32,
    pub(crate) status: String,
    pub(crate) progress: f64,
    pub(crate) done_bytes: i64,
    pub(crate) total_bytes: i64,
    pub(crate) error: String,
}

/// Read-only view of Go's downloads.json (cached briefly) to recover byte
/// totals and durations that Rust's DownloadJob does not carry.
pub(crate) fn load_downloads_meta(ui: &egui::Ui, dir: &std::path::Path) -> Vec<DlMeta> {
    let now = ui.input(|i| i.time);
    let id = egui::Id::new("aura_downloads_json_meta");
    let cached = ui
        .data(|d| d.get_temp::<(f64, String)>(id))
        .filter(|(t, _)| now >= *t && now - *t < 1.0)
        .map(|(_, raw)| raw);
    let raw = cached.unwrap_or_else(|| {
        let text = std::fs::read_to_string(dir.join("downloads.json")).unwrap_or_default();
        ui.data_mut(|d| d.insert_temp(id, (now, text.clone())));
        text
    });
    let mut out = Vec::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return out;
    };
    let Some(jobs) = v.get("jobs").and_then(|j| j.as_array()) else {
        return out;
    };
    for j in jobs {
        let s = |k: &str| j.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        out.push(DlMeta {
            id: s("id"),
            song_id: s("song_id"),
            title: s("title"),
            artist: s("artist"),
            album: s("album"),
            cover_art: s("cover_art"),
            suffix: s("suffix"),
            duration: j.get("duration").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            status: s("status"),
            progress: j.get("progress").and_then(|x| x.as_f64()).unwrap_or(0.0),
            done_bytes: j.get("done_bytes").and_then(|x| x.as_i64()).unwrap_or(0),
            total_bytes: j.get("total_bytes").and_then(|x| x.as_i64()).unwrap_or(0),
            error: s("error"),
        });
    }
    out
}

fn status_title(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "completed" => i18n::t("Completed").to_string(),
        "downloading" => i18n::t("Downloading").to_string(),
        "waiting" => i18n::t("Waiting").to_string(),
        "paused" => i18n::t("Paused").to_string(),
        "failed" => i18n::t("Failed").to_string(),
        "cancelled" => i18n::t("Cancelled").to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn dl_meta_for<'a>(
    meta_by_id: &'a HashMap<String, DlMeta>,
    job_id: &str,
    song_id: &str,
) -> Option<&'a DlMeta> {
    meta_by_id.get(job_id).or_else(|| {
        if !song_id.is_empty() {
            meta_by_id.get(song_id)
        } else {
            None
        }
    })
}

fn dl_song_for_job(app: &App, job: &DownloadJob, meta_by_id: &HashMap<String, DlMeta>) -> Song {
    let sid = if job.song_id.is_empty() {
        job.id.as_str()
    } else {
        job.song_id.as_str()
    };
    if !sid.is_empty() {
        if let Some(s) = app.library.song(sid) {
            return s;
        }
    }
    let meta = dl_meta_for(meta_by_id, &job.id, &job.song_id);
    Song {
        id: sid.to_string(),
        title: job.title.clone(),
        artist: job.artist.clone(),
        album: job.album.clone(),
        cover_art: job.cover_art.clone(),
        duration: meta.map(|m| m.duration).unwrap_or(0),
        suffix: meta.map(|m| m.suffix.clone()).unwrap_or_default(),
        ..Default::default()
    }
}

/// Returns (albumX, artistX, ratingX, timeX) for the downloads table.
fn dl_track_columns(w: f32) -> (f32, f32, f32, f32) {
    crate::pages_library::track_columns_trailing(w, 0.0)
}

fn draw_star(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    if radius <= 0.0 {
        return;
    }
    let inner = radius * 0.42;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let r = if i % 2 == 0 { radius } else { inner };
        let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
        pts.push(Pos2::new(center.x + r * a.cos(), center.y + r * a.sin()));
    }
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn clear_download_delete_confirm(ui: &egui::Ui, app: &mut App) {
    app.ui.settings_delete_downloads_confirm = false;
    ui.data_mut(|d| {
        d.insert_temp(egui::Id::new("aura_downloads_confirm_all"), false);
        d.insert_temp(egui::Id::new("aura_downloads_delete_deadline"), 0.0_f64);
    });
}

fn draw_downloaded_table(app: &mut App, ui: &mut egui::Ui, theme: &Theme, songs: &[Song]) {
    // Sort the downloaded songs with the same cycling column headers as the
    // library track tables.
    let mut sorted_storage: Vec<Song>;
    let songs: &[Song] = if let Some(sort) = app.ui.song_sort.get("downloads").copied() {
        sorted_storage = songs.to_vec();
        crate::pages_library::sort_songs(&mut sorted_storage, sort, &app.ratings);
        &sorted_storage
    } else {
        songs
    };
    let w = ui.available_width().max(160.0);
    let (album_x, artist_x, rating_x, time_x) = dl_track_columns(w);

    // Allocate the 38px header row in the flow; when it scrolls above the
    // viewport top it is repainted pinned at the viewport top after the rows.
    let (_, head) = ui.allocate_space(Vec2::new(w, 38.0));
    let viewport_top = ui.clip_rect().top() + ui.visuals().clip_rect_margin;
    let table_bottom = head.bottom() + songs.len() as f32 * 40.0;
    let sticky_header = head.top() < viewport_top - 0.5
        && table_bottom > viewport_top + 38.0;
    let original_clip = ui.clip_rect();
    if sticky_header {
        let rows_top = viewport_top + 38.0;
        let clipped = Rect::from_min_max(
            Pos2::new(original_clip.left(), original_clip.top().max(rows_top)),
            original_clip.max,
        );
        ui.set_clip_rect(clipped);
    } else {
        crate::pages_library::draw_track_head_at(
            app,
            ui,
            theme,
            head.min,
            w,
            false,
            0.0,
            true,
            "downloads",
        );
    }

    let mut play_idx: Option<usize> = None;
    let mut fav_song: Option<Song> = None;
    let mut rate_change: Option<(Song, i32)> = None;
    let mut menu_song: Option<(Song, Pos2)> = None;
    let mut album_open: Option<Song> = None;

    for (idx, song) in songs.iter().enumerate() {
        let (_, row) = ui.allocate_space(Vec2::new(w, 40.0));
        let rid = ui.make_persistent_id(("downloads:songs", idx, song.id.clone()));
        let resp = ui.interact(row, rid, Sense::click());
        let hovered = resp.hovered();
        let row_ht = theme::animate_hover(ui.ctx(), resp.id, hovered);
        let starred = app.is_song_starred(song);
        let rating = app
            .ratings
            .get(&song.id)
            .copied()
            .unwrap_or(song.user_rating);
        let current = app
            .current_song
            .as_ref()
            .map(|c| !song.id.is_empty() && c.id == song.id)
            .unwrap_or(false);
        let pointer = ui.ctx().pointer_hover_pos();
        let heart_box = Rect::from_min_size(
            Pos2::new(row.left(), row.center().y - 10.0),
            Vec2::splat(20.0),
        );
        let heart_hover = pointer.map(|p| heart_box.contains(p)).unwrap_or(false);

        let painter = ui.painter().clone();
        if row_ht > 0.001 {
            theme::fill_rrect(&painter, row, 6.0, theme::hover_alpha(theme, (0x0C as f32 * row_ht).round() as u8));
        }
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(row.left(), row.bottom() - 1.0),
                row.right_bottom(),
            ),
            0.0,
            theme::surface_alpha(theme, 0x08),
        );

        // Favourite heart (20px box, 14px icon)
        let heart_ht = theme::animate_hover(ui.ctx(), egui::Id::new(("dl_heart_hover", idx, &song.id)), heart_hover);
        if heart_ht > 0.001 {
            painter.circle_filled(heart_box.center(), 10.0, theme::hover_alpha(theme, (0x14 as f32 * heart_ht).round() as u8));
        }
        let heart_color = if starred {
            theme.accent
        } else {
            theme.text_dim
        };
        widgets::paint_icon_centered(
            ui,
            &mut app.images,
            heart_box,
            if starred { "heart-filled" } else { "heart" },
            14.0,
            IconColor::Custom(heart_color),
        );

        // Cover (27px) or now-playing volume glyph
        let cover_size = 27.0_f32;
        let cover_rect = Rect::from_min_size(
            Pos2::new(row.left() + 24.0, row.center().y - cover_size / 2.0),
            Vec2::splat(cover_size),
        );
        if current {
            let slot = Rect::from_min_size(
                Pos2::new(row.left() + 24.0, row.top()),
                Vec2::new(cover_size, row.height()),
            );
            widgets::paint_icon_centered(
                ui,
                &mut app.images,
                slot,
                "volume",
                13.0,
                IconColor::Custom(theme.accent),
            );
        } else {
            let title_for_cover = if song.title.is_empty() {
                i18n::t("Unknown title")
            } else {
                song.title.as_str()
            };
            let cover_key = if !song.album_id.is_empty() {
                song.album_id.as_str()
            } else {
                song.id.as_str()
            };
            let cover_id = song.cover_id();
            widgets::paint_cover_salted(
                ui,
                &mut app.images,
                cover_rect,
                title_for_cover,
                cover_key,
                &cover_id,
                3.0,
                row_ht,
                rid,
                false,
            );
        }

        // Title
        let title_text = if song.title.is_empty() {
            i18n::t("Unknown title")
        } else {
            song.title.as_str()
        };
        let title_col = if current { theme.accent } else { theme.text };
        let title_x = 60.0_f32;
        let title_right = (album_x - 12.0).max(title_x + 40.0);
        widgets::paint_text(
            ui,
            Rect::from_min_max(
                Pos2::new(row.left() + title_x, row.top()),
                Pos2::new(row.left() + title_right, row.bottom()),
            ),
            title_text,
            widgets::font(15.0),
            title_col,
            Align2::LEFT_CENTER,
            true,
        );

        // Album link
        let album_clicked = if !song.album.trim().is_empty() {
            let album_right = (artist_x - 8.0).max(album_x + 20.0);
            let album_rect = Rect::from_min_max(
                Pos2::new(row.left() + album_x, row.top()),
                Pos2::new(row.left() + album_right, row.bottom()),
            );
            crate::pages_library::draw_album_link(ui, theme, album_rect, &song.album)
        } else {
            false
        };

        // Artist
        let artist_text = if !song.artist.trim().is_empty() {
            song.artist.clone()
        } else {
            song.artists_refs()
                .iter()
                .map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let artist_rect = Rect::from_min_max(
            Pos2::new(row.left() + artist_x, row.top()),
            Pos2::new(
                row.left() + (rating_x - 8.0).max(artist_x + 40.0),
                row.bottom(),
            ),
        );
        if artist_rect.width() > 10.0 && !artist_text.trim().is_empty() {
            widgets::paint_text(
                ui,
                artist_rect,
                &artist_text,
                widgets::font(14.0),
                theme.text_dim,
                Align2::LEFT_CENTER,
                true,
            );
        }

        // Rating stars (5 stars, step 16px, accent filled)
        let rating_left = row.left() + rating_x;
        if rating > 0 || row_ht > 0.001 {
            for s in 1..=5 {
                let center = Pos2::new(rating_left + 16.0 * (s - 1) as f32 + 8.0, row.center().y);
                if s <= rating {
                    draw_star(&painter, center, 5.0, theme.accent);
                } else if row_ht > 0.001 {
                    let faint = theme::fade_color(theme::surface_alpha(theme, 0x55), 0.8 * row_ht);
                    draw_star(&painter, center, 5.0, faint);
                }
            }
        }

        // Downloaded marker at the start of the duration column
        let badge = Rect::from_min_size(
            Pos2::new(row.left() + time_x, row.top()),
            Vec2::new(16.0, row.height()),
        );
        widgets::paint_icon_centered(
            ui,
            &mut app.images,
            badge,
            "download",
            13.0,
            IconColor::Custom(theme.accent),
        );

        // Duration
        widgets::paint_text(
            ui,
            Rect::from_min_max(
                Pos2::new(row.left() + time_x, row.top()),
                row.right_bottom(),
            ),
            &format_duration(song.duration as i64),
            widgets::font(13.0),
            theme.text_dim,
            Align2::RIGHT_CENTER,
            true,
        );

        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let click_pos = resp.interact_pointer_pos();
        if album_clicked {
            album_open = Some(song.clone());
        } else if resp.clicked() {
            if let Some(pos) = click_pos {
                if heart_box.contains(pos) {
                    fav_song = Some(song.clone());
                } else if pos.x >= rating_left && pos.x <= rating_left + 84.0 {
                    let rel = (pos.x - rating_left).max(0.0);
                    let idx_star = ((rel / 16.0).floor() as i32 + 1).clamp(1, 5);
                    let new_rating = if idx_star == rating { 0 } else { idx_star };
                    rate_change = Some((song.clone(), new_rating));
                } else {
                    play_idx = Some(idx);
                }
            }
        }
        if resp.secondary_clicked() {
            let pos = click_pos
                .or_else(|| ui.ctx().pointer_interact_pos())
                .unwrap_or(row.center());
            menu_song = Some((song.clone(), pos));
        }
    }

    if let Some(song) = album_open {
        app.open_album_for_song(&song);
    }
    if let Some(idx) = play_idx {
        app.play_list(songs, idx, false);
    }
    if let Some((song, pos)) = menu_song {
        app.open_track_menu(&song, pos);
    }
    if let Some(song) = fav_song {
        app.toggle_favorite(&song);
    }
    if let Some((song, r)) = rate_change {
        app.set_rating(&song, r);
    }
    if sticky_header {
        ui.set_clip_rect(original_clip);
        crate::pages_library::draw_track_head_at(
            app,
            ui,
            theme,
            Pos2::new(head.left(), viewport_top),
            w,
            false,
            0.0,
            true,
            "downloads",
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobAct {
    Pause,
    Resume,
    Cancel,
    Retry,
    Remove,
}

fn draw_job_card(app: &mut App, ui: &mut egui::Ui, theme: &Theme, job: &DownloadJob, index: usize) {
    let w = ui.available_width().max(200.0);
    let wide = w >= 720.0;
    let status = job.status.to_ascii_lowercase();
    let failed_with_error = status == "failed" && !job.error.trim().is_empty();
    let card_h = if wide {
        if failed_with_error {
            116.0_f32
        } else {
            100.0_f32
        }
    } else if failed_with_error {
        164.0_f32
    } else {
        146.0_f32
    };

    let (slot_painter, slot) = panel_slot(ui);
    let (_, rect) = ui.allocate_space(Vec2::new(w, card_h));
    set_panel(&slot_painter, slot, rect, 16.0, theme);

    let pad = 16.0_f32;
    let cover_size = 60.0_f32;
    let cover_y = if wide {
        rect.top() + (card_h - cover_size) / 2.0
    } else {
        rect.top() + pad
    };
    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + pad, cover_y),
        Vec2::splat(cover_size),
    );
    let title = if job.title.trim().is_empty() {
        i18n::t("Unknown title").to_string()
    } else {
        job.title.clone()
    };
    let cover_key = if !job.song_id.is_empty() {
        job.song_id.clone()
    } else if !job.id.is_empty() {
        job.id.clone()
    } else {
        title.clone()
    };
    let cover_id = if !job.cover_art.is_empty() {
        job.cover_art.clone()
    } else {
        cover_key.clone()
    };
    widgets::paint_cover(
        ui,
        &mut app.images,
        cover_rect,
        &title,
        &cover_key,
        &cover_id,
        9.0,
        0.0,
    );

    // Go downloadJobActions (completed jobs are rendered in the song table).
    let mut acts: Vec<(JobAct, &'static str, Option<&'static str>, BtnKind, f32)> = Vec::new();
    match status.as_str() {
        "downloading" | "waiting" => {
            acts.push((
                JobAct::Pause,
                "Pause",
                Some("pause"),
                BtnKind::Secondary,
                90.0,
            ));
            acts.push((JobAct::Cancel, "Cancel", None, BtnKind::Flat, 86.0));
        }
        "paused" => {
            acts.push((
                JobAct::Resume,
                "Resume",
                Some("play"),
                BtnKind::Secondary,
                98.0,
            ));
            acts.push((JobAct::Cancel, "Cancel", None, BtnKind::Flat, 86.0));
        }
        "failed" | "cancelled" => {
            acts.push((
                JobAct::Retry,
                "Retry",
                Some("repeat"),
                BtnKind::Secondary,
                94.0,
            ));
            acts.push((JobAct::Remove, "Remove", None, BtnKind::Flat, 92.0));
        }
        _ => {
            acts.push((JobAct::Remove, "Remove", None, BtnKind::Flat, 92.0));
        }
    }
    let gap = 8.0_f32;
    let actions_w: f32 =
        acts.iter().map(|a| a.4).sum::<f32>() + gap * (acts.len().saturating_sub(1) as f32);

    let text_x = rect.left() + pad + cover_size + 14.0;
    let text_right = if wide {
        let tr = rect.right() - pad - actions_w - 14.0;
        if tr > text_x + 140.0 {
            tr
        } else {
            rect.right() - pad
        }
    } else {
        rect.right() - pad
    };

    let title_y = rect.top() + if wide { pad + 2.0 } else { pad };
    let text_w = (text_right - text_x).max(20.0);
    widgets::paint_text(
        ui,
        Rect::from_min_size(Pos2::new(text_x, title_y), Vec2::new(text_w, 22.0)),
        &title,
        widgets::font(15.0),
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    let mut meta_parts: Vec<&str> = Vec::new();
    if !job.artist.trim().is_empty() {
        meta_parts.push(job.artist.trim());
    }
    if !job.album.trim().is_empty() {
        meta_parts.push(job.album.trim());
    }
    let meta = if meta_parts.is_empty() {
        i18n::t("Unknown artist").to_string()
    } else {
        meta_parts.join(" · ")
    };
    widgets::paint_text(
        ui,
        Rect::from_min_size(Pos2::new(text_x, title_y + 21.0), Vec2::new(text_w, 17.0)),
        &meta,
        widgets::font(13.0),
        theme.text_dim,
        Align2::LEFT_CENTER,
        true,
    );

    let prog = job.progress.clamp(0.0, 1.0);
    let pct = ((prog * 100.0) + 0.5).floor() as i32;
    let pct_s = pct.to_string();
    let (status_text, status_col) = match status.as_str() {
        "waiting" => (
            if pct > 0 {
                i18n::tf("Waiting · {}%", &[&pct_s])
            } else {
                i18n::t("Waiting").to_string()
            },
            theme.text_dim,
        ),
        "downloading" => (i18n::tf("Downloading · {}%", &[&pct_s]), theme.text_dim),
        "paused" => (
            if pct > 0 {
                i18n::tf("Paused · {}%", &[&pct_s])
            } else {
                i18n::t("Paused").to_string()
            },
            theme.text_dim,
        ),
        "completed" => (i18n::t("Completed").to_string(), theme.accent),
        "failed" => (i18n::t("Failed").to_string(), ERR_COLOR),
        "cancelled" => (i18n::t("Cancelled").to_string(), theme.text_dim),
        other => (
            if other.is_empty() {
                String::new()
            } else {
                other.to_string()
            },
            theme.text_dim,
        ),
    };
    let status_y = title_y + 40.0;
    if !status_text.is_empty() {
        widgets::paint_text(
            ui,
            Rect::from_min_size(Pos2::new(text_x, status_y), Vec2::new(text_w, 18.0)),
            &status_text,
            widgets::font(12.0),
            status_col,
            Align2::LEFT_CENTER,
            true,
        );
    }
    if failed_with_error {
        let err_text = i18n::tf("Download failed: {}", &[job.error.trim()]);
        widgets::paint_text(
            ui,
            Rect::from_min_size(Pos2::new(text_x, status_y + 17.0), Vec2::new(text_w, 19.0)),
            &err_text,
            widgets::font(12.0),
            ERR_COLOR,
            Align2::LEFT_CENTER,
            true,
        );
    }
    let show_progress = status == "downloading"
        || (status == "paused" && prog > 0.0)
        || (status == "waiting" && prog > 0.0);
    if show_progress && text_right > text_x + 20.0 {
        let bar_h = 6.0_f32;
        let bar_y = status_y + 22.0;
        let p = ui.painter().clone();
        let bar = Rect::from_min_size(Pos2::new(text_x, bar_y), Vec2::new(text_w, bar_h));
        theme::fill_rrect(&p, bar, bar_h / 2.0, Color32::from_white_alpha(0x22));
        let fill_w = (prog as f32 * text_w).floor();
        if fill_w > 0.5 {
            let fill = Rect::from_min_size(bar.min, Vec2::new(fill_w, bar_h));
            theme::fill_rrect(&p, fill, bar_h / 2.0, theme.accent);
        }
    }

    let actions_x = if wide {
        rect.right() - pad - actions_w
    } else {
        rect.left() + pad
    };
    let actions_y = if wide {
        rect.top() + (card_h - 32.0) / 2.0
    } else {
        rect.bottom() - pad - 32.0
    };
    let base_key = if job.id.is_empty() {
        format!("idx{}", index)
    } else {
        format!("{}-{}", job.id, index)
    };
    let mut chosen: Option<JobAct> = None;
    let mut ax = actions_x;
    for (ai, (act, label, icon, kind, aw)) in acts.iter().enumerate() {
        let br = Rect::from_min_size(Pos2::new(ax, actions_y), Vec2::new(*aw, 32.0));
        let key = format!("dljob:{}:{}", base_key, ai);
        if button_at_size(
            ui,
            br,
            &key,
            *label,
            *icon,
            *kind,
            true,
            &mut app.images,
            theme,
            13.0,
        ) {
            chosen = Some(*act);
        }
        ax += *aw + gap;
    }
    if let Some(act) = chosen {
        clear_download_delete_confirm(ui, app);
        match act {
            JobAct::Pause => app.download_pause(&job.id),
            JobAct::Resume => app.download_resume(&job.id),
            JobAct::Cancel => app.download_cancel(&job.id),
            JobAct::Retry => app.download_retry(&job.id),
            JobAct::Remove => app.download_remove(&job.id, false),
        }
    }
}

fn draw_downloads(app: &mut App, ui: &mut egui::Ui, rect: Rect) {
    let theme = app.theme();
    let body = page_inset_rect(rect);
    if body.width() < 80.0 || body.height() < 50.0 {
        return;
    }
    let deadline_id = egui::Id::new("aura_downloads_delete_deadline");
    let confirm_id = egui::Id::new("aura_downloads_confirm_all");
    let now = ui.input(|i| i.time);
    let mut dl_confirm = ui.data(|d| d.get_temp::<bool>(confirm_id)).unwrap_or(false);
    if dl_confirm {
        let deadline = ui.data(|d| d.get_temp::<f64>(deadline_id)).unwrap_or(0.0);
        if deadline > 0.0 && now >= deadline {
            dl_confirm = false;
            app.ui.settings_delete_downloads_confirm = false;
            ui.data_mut(|d| {
                d.insert_temp(confirm_id, false);
                d.insert_temp(deadline_id, 0.0_f64);
            });
        }
    }

    // Extend the scroll viewport to the page/viewport right edge so the
    // floating scrollbar is flush right; the content keeps its original
    // inset and width.
    let downloads_scroll_rect = Rect::from_min_max(
        body.min,
        Pos2::new(rect.right().max(body.left()), body.max.y),
    );
    let downloads_content_w = (body.width() - 24.0).max(160.0);
    in_clip_bleed(ui, downloads_scroll_rect, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("page:downloads")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                // Go scrollArea reserves an 8px bar + 6px gutter on the right.
                ui.set_max_width(downloads_content_w);
                let w = downloads_content_w;

                // Data: app.downloads is authoritative; fall back to Go's
                // downloads.json when the app has not loaded it yet.
                let metas = load_downloads_meta(ui, &app.paths.downloads_dir);
                let mut meta_by_id: HashMap<String, DlMeta> = HashMap::new();
                for m in &metas {
                    if !m.id.is_empty() {
                        meta_by_id.insert(m.id.clone(), m.clone());
                    }
                    if !m.song_id.is_empty() {
                        meta_by_id
                            .entry(m.song_id.clone())
                            .or_insert_with(|| m.clone());
                    }
                }
                let suppress_id = egui::Id::new("aura_downloads_suppress_fallback");
                let suppress_fallback = ui
                    .data(|d| d.get_temp::<bool>(suppress_id))
                    .unwrap_or(false);
                let mut jobs: Vec<DownloadJob> = app.downloads.clone();
                if !app.downloads.is_empty() {
                    ui.data_mut(|d| d.insert_temp(suppress_id, false));
                }
                if jobs.is_empty() && !metas.is_empty() && !suppress_fallback {
                    jobs = metas
                        .iter()
                        .map(|m| DownloadJob {
                            id: m.id.clone(),
                            song_id: m.song_id.clone(),
                            title: m.title.clone(),
                            artist: m.artist.clone(),
                            album: m.album.clone(),
                            cover_art: m.cover_art.clone(),
                            status: status_title(&m.status),
                            progress: m.progress,
                            error: m.error.clone(),
                        })
                        .collect();
                }
                let completed_n = jobs
                    .iter()
                    .filter(|j| j.status.eq_ignore_ascii_case("completed"))
                    .count();
                let active_n = jobs
                    .iter()
                    .filter(|j| j.status.eq_ignore_ascii_case("downloading"))
                    .count();
                let failed_n = jobs
                    .iter()
                    .filter(|j| j.status.eq_ignore_ascii_case("failed"))
                    .count();
                let total_n = jobs.len();
                let mut done_bytes: i64 = 0;
                let mut total_bytes: i64 = 0;
                for j in &jobs {
                    if let Some(m) = dl_meta_for(&meta_by_id, &j.id, &j.song_id) {
                        done_bytes += m.done_bytes.max(0);
                        total_bytes += m.total_bytes.max(0);
                    }
                }
                if done_bytes == 0 && total_bytes == 0 && completed_n > 0 {
                    let dirb = downloads_dir_bytes(ui, &app.paths.downloads_dir);
                    done_bytes = dirb;
                    total_bytes = dirb;
                }
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut sig = DefaultHasher::new();
                app.library_rev.hash(&mut sig);
                let mut active_jobs = Vec::new();
                let mut completed = Vec::with_capacity(completed_n);
                for job in &jobs {
                    if job.status.eq_ignore_ascii_case("completed") {
                        completed.push(job);
                        // Include the fallback fields used for songs absent from the library.
                        (&job.id, &job.song_id, &job.title, &job.artist, &job.album, &job.cover_art)
                            .hash(&mut sig);
                        dl_meta_for(&meta_by_id, &job.id, &job.song_id)
                            .map(|m| (m.duration, &m.suffix))
                            .hash(&mut sig);
                    } else {
                        active_jobs.push(job.clone());
                    }
                }
                let downloaded_songs = crate::pages_library::cached_snapshot(
                    ui.ctx(),
                    egui::Id::new("aura_downloaded_songs_snapshot"),
                    sig.finish(),
                    || completed.into_iter()
                        .map(|job| dl_song_for_job(app, job, &meta_by_id))
                        .collect::<Vec<_>>(),
                );

                // Header: title (Vavin 80) + 6px subtitle spacer + Delete all action.
                let title_font = widgets::heading_font(80.0);
                let title_h = {
                    let g = ui.painter().layout(
                        i18n::t("Downloads").to_string(),
                        title_font.clone(),
                        theme.text,
                        w,
                    );
                    g.size().y.max(56.0)
                };
                let actions_w = 180.0_f32.min(w);
                let actions_h = 38.0_f32;
                let inline_actions = w >= actions_w + 300.0;
                let page_header_h = title_h + 6.0;
                let actions_top = if inline_actions {
                    22.0
                } else {
                    page_header_h + 8.0
                };
                let header_h = page_header_h.max(actions_top + actions_h);
                let (_, hdr) = ui.allocate_space(Vec2::new(w, header_h));
                widgets::paint_text(
                    ui,
                    Rect::from_min_size(hdr.min, Vec2::new(w, title_h)),
                    i18n::t("Downloads"),
                    title_font,
                    theme.text,
                    Align2::LEFT_CENTER,
                    true,
                );
                let del_rect = if inline_actions {
                    Rect::from_min_size(
                        Pos2::new(hdr.right() - actions_w, hdr.top() + 22.0),
                        Vec2::new(actions_w, actions_h),
                    )
                } else {
                    Rect::from_min_size(
                        Pos2::new(hdr.left(), hdr.top() + page_header_h + 8.0),
                        Vec2::new(actions_w, actions_h),
                    )
                };
                let confirming = dl_confirm;
                let del_label = if confirming { "Confirm?" } else { "Delete all" };
                if button_at_size(
                    ui,
                    del_rect,
                    "downloads:delete-all",
                    del_label,
                    None,
                    if confirming {
                        BtnKind::Accent
                    } else {
                        BtnKind::Secondary
                    },
                    total_n > 0,
                    &mut app.images,
                    &theme,
                    14.0,
                ) {
                    if confirming {
                        clear_download_delete_confirm(ui, app);
                        ui.data_mut(|d| {
                            d.insert_temp(egui::Id::new("aura_downloads_suppress_fallback"), true);
                        });
                        app.download_delete_all();
                    } else {
                        app.ui.settings_delete_downloads_confirm = true;
                        ui.data_mut(|d| {
                            d.insert_temp(confirm_id, true);
                            d.insert_temp(deadline_id, now + 3.0_f64);
                        });
                    }
                }

                if total_n == 0 || (active_jobs.is_empty() && downloaded_songs.is_empty()) {
                    vspace(ui, 14.0);
                    empty_state_card(
                        ui,
                        &theme,
                        "No downloads yet",
                        "Download songs, albums, or playlists to listen offline.",
                    );
                    vspace(ui, 24.0);
                    return;
                }

                // Summary glass card (Go downloadsSummaryWidget): 16px pad, 4 columns.
                vspace(ui, 14.0);
                let pad = 16.0_f32;
                let cols = if w < 640.0 { 2usize } else { 4usize };
                let rows = (4 + cols - 1) / cols;
                let cell_h = 50.0_f32;
                let sum_h = pad * 2.0 + rows as f32 * cell_h;
                let (slot_painter, slot) = panel_slot(ui);
                let (_, sum_rect) = ui.allocate_space(Vec2::new(w, sum_h));
                set_panel(&slot_painter, slot, sum_rect, 16.0, &theme);
                let cell_w = (w - 2.0 * pad) / cols as f32;
                let bytes_value = if total_bytes > 0 {
                    format!(
                        "{} / {}",
                        format_bytes(done_bytes),
                        format_bytes(total_bytes)
                    )
                } else {
                    format_bytes(done_bytes)
                };
                let items: [(&str, String); 4] = [
                    (i18n::t("Completed"), format!("{} / {}", completed_n, total_n)),
                    (i18n::t("Active downloads"), format!("{}", active_n)),
                    (i18n::t("Failed"), format!("{}", failed_n)),
                    (i18n::t("Downloaded"), bytes_value),
                ];
                for (i, (label, value)) in items.iter().enumerate() {
                    let col = i % cols;
                    let row = i / cols;
                    let x = sum_rect.left() + pad + col as f32 * cell_w;
                    let y = sum_rect.top() + pad + row as f32 * cell_h;
                    let cell_w_inner = (cell_w - 8.0).max(20.0);
                    widgets::paint_text(
                        ui,
                        Rect::from_min_size(Pos2::new(x, y), Vec2::new(cell_w_inner, 18.0)),
                        label,
                        widgets::font(11.0),
                        theme.muted,
                        Align2::LEFT_CENTER,
                        true,
                    );
                    let vsize = if value.chars().count() > 14 {
                        15.0
                    } else {
                        22.0
                    };
                    widgets::paint_text(
                        ui,
                        Rect::from_min_size(
                            Pos2::new(x, y + 17.0),
                            Vec2::new(cell_w_inner, cell_h - 17.0),
                        ),
                        value,
                        widgets::font(vsize),
                        theme.text,
                        Align2::LEFT_CENTER,
                        true,
                    );
                }

                // Go vstack: summary -> 14 -> 2px spacer -> 14 -> next section.
                vspace(ui, 14.0);
                vspace(ui, 2.0);
                vspace(ui, 14.0);

                if !active_jobs.is_empty() {
                    for (i, job) in active_jobs.iter().enumerate() {
                        if i > 0 {
                            vspace(ui, 12.0);
                        }
                        draw_job_card(app, ui, &theme, job, i);
                    }
                    if !downloaded_songs.is_empty() {
                        vspace(ui, 14.0);
                    }
                }

                if !downloaded_songs.is_empty() {
                    section_heading_flow(ui, "Downloaded Songs", &theme);
                    vspace(ui, 14.0);
                    draw_downloaded_table(app, ui, &theme, &downloaded_songs);
                }
                vspace(ui, 24.0);
            });
    });
}
