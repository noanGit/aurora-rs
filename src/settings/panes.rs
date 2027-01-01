use std::collections::{BTreeMap, HashMap};

use eframe::egui::emath::GuiRounding as _;
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, Ui, Vec2,
};

use super::*;
use crate::i18n;
use crate::images::{IconColor, ImageCache};
use crate::model::*;
use crate::state::{App, NoteLevel, NoteScope};
use crate::theme::{self, Theme};
use crate::widgets;

// ---------------------------------------------------------------------------
// Pane dispatch
// ---------------------------------------------------------------------------

pub(super) fn draw_pane(app: &mut App, ui: &mut Ui, theme: &Theme, pane: &str) -> bool {
    match pane {
        "playback" => pane_playback(app, ui, theme),
        "lyrics" => pane_lyrics(app, ui, theme),
        "library" => pane_library(app, ui, theme),
        "home" => pane_home(app, ui, theme),
        "downloads" => pane_downloads(app, ui, theme),
        "made" => pane_made(app, ui, theme),
        "lastfm" => pane_lastfm(app, ui, theme),
        "discord" => pane_discord(app, ui, theme),
        "radar" => pane_radar(app, ui, theme),
        "appearance" => pane_appearance(app, ui, theme),
        "translation" => pane_translation(app, ui, theme),
        "developer" => pane_developer(app, ui, theme),
        "about" => pane_about(app, ui, theme),
        _ => pane_servers(app, ui, theme),
    }
}

// ---------------------------------------------------------------------------
// Small pane-local helpers
// ---------------------------------------------------------------------------

fn clear_scope_note(app: &mut App, scope: NoteScope) {
    if app.note_scope == scope {
        app.set_note_scoped(String::new(), NoteLevel::Info, NoteScope::General);
    }
}

fn plain_icon_button(
    ui: &mut Ui,
    theme: &Theme,
    images: &mut ImageCache,
    rect: Rect,
    key: &str,
    icon: &str,
    icon_size: f32,
    enabled: bool,
) -> bool {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_iconbtn", key)),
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
    if t > 0.001 {
        theme::fill_rrect(
            ui.painter(),
            rect,
            rect.height().min(rect.width()) * 0.5,
            surface(theme, (0x14 as f32 * t).round() as u8),
        );
    }
    widgets::paint_icon_centered(
        ui,
        images,
        rect,
        icon,
        icon_size,
        IconColor::Custom(if enabled { theme.text_dim } else { theme.faint }),
    );
    enabled && resp.clicked()
}

fn card_separator(ui: &mut Ui, theme: &Theme) {
    let w = ui.available_width().max(40.0);
    let (_, r) = ui.allocate_space(Vec2::new(w, 1.0));
    ui.painter().rect_filled(r, 0.0, surface(theme, 0x0F));
}

// ---------------------------------------------------------------------------
// Servers
// ---------------------------------------------------------------------------

enum ServerAction {
    None,
    Use,
    Edit,
}

fn server_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    name: &str,
    detail: &str,
    active: bool,
    connected: bool,
    last: bool,
) -> ServerAction {
    let w = ui.available_width().max(120.0);
    let title_font = widgets::medium_font(14.0);
    let detail_font = widgets::font(12.0);
    let title_lh = line_height(ui, &title_font);
    let detail_lh = line_height(ui, &detail_font);
    let text_h = title_lh + 2.0 + detail_lh;
    let edit_w = button_width(ui, "Edit");
    let status_w = if active {
        (text_width(ui, i18n::t("Online"), &detail_font) + 4.0)
            .max(text_width(ui, i18n::t("Offline"), &detail_font) + 4.0)
    } else {
        0.0
    };
    let row_h = (text_h.max(BTN_H) + ROW_PAD_Y * 2.0).max(54.0);
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let edit_r = Rect::from_min_size(
        Pos2::new(r.right() - ROW_PAD_X - edit_w, r.center().y - BTN_H / 2.0),
        Vec2::new(edit_w, BTN_H),
    );
    let status_right = edit_r.left() - 10.0;
    let status_left = status_right - status_w;
    let main_right = if active {
        (status_left - 12.0).max(r.left() + 100.0)
    } else {
        edit_r.left() - 8.0
    };
    let main_rect = Rect::from_min_max(r.min, Pos2::new(main_right, r.max.y));
    let main_resp = ui.interact(
        main_rect,
        ui.make_persistent_id(("settings_server_row", key)),
        if active {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    if !active && main_resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let t = if active {
        0.0
    } else {
        theme::animate_hover(ui.ctx(), main_resp.id, main_resp.hovered())
    };
    if t > 0.001 {
        theme::fill_rrect(
            ui.painter(),
            r.shrink2(Vec2::new(2.0, 1.0)),
            8.0,
            surface(theme, (0x0A as f32 * t).round() as u8),
        );
    }

    // Leading radio / checkmark.
    let indicator = Rect::from_center_size(
        Pos2::new(r.left() + ROW_PAD_X + 8.0, r.center().y),
        Vec2::splat(17.0),
    );
    let p = ui.painter().clone();
    if active {
        p.circle_filled(indicator.center(), 8.5, theme.accent);
        let cr = Rect::from_center_size(indicator.center(), Vec2::splat(10.0));
        draw_check(ui, cr, Color32::from_rgb(0, 0, 0), 2.0);
    } else {
        p.circle_stroke(
            indicator.center(),
            7.5,
            Stroke::new(1.3_f32, theme.text_dim.gamma_multiply(0.55)),
        );
    }

    let text_left = r.left() + ROW_PAD_X + 17.0 + 10.0;
    let text_right = (main_right - 8.0).max(text_left + 30.0);
    let block_top = r.center().y - text_h / 2.0;
    widgets::paint_text(
        ui,
        Rect::from_min_size(
            Pos2::new(text_left, block_top),
            Vec2::new((text_right - text_left).max(10.0), title_lh),
        ),
        name,
        title_font,
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    widgets::paint_text(
        ui,
        Rect::from_min_size(
            Pos2::new(text_left, block_top + title_lh + 2.0),
            Vec2::new((text_right - text_left).max(10.0), detail_lh),
        ),
        detail,
        detail_font.clone(),
        theme.text_dim,
        Align2::LEFT_CENTER,
        true,
    );

    if active {
        let status_text = if connected {
            i18n::t("Online")
        } else {
            i18n::t("Offline")
        };
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                Pos2::new(status_left, r.top()),
                Vec2::new(status_w, r.height()),
            ),
            status_text,
            detail_font,
            if connected {
                OK_COLOR
            } else {
                destructive_color(theme)
            },
            Align2::RIGHT_CENTER,
            true,
        );
    }

    let mut action = ServerAction::None;
    if draw_button(
        ui,
        theme,
        edit_r,
        &format!("{}:edit", key),
        "Edit",
        BtnKind::Secondary,
        true,
    ) {
        action = ServerAction::Edit;
    }
    if !active && main_resp.clicked() {
        action = ServerAction::Use;
    }
    if !last {
        row_separator(ui, theme, w, ROW_PAD_X);
    }
    action
}

fn pane_servers(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    pane_heading(ui, "Servers", theme);
    let mut edit_id = temp_string(ui, "settings.server.edit_id");
    let delete_confirm_id = egui::Id::new("settings_server_delete_confirm");
    let mut delete_confirm = ui
        .data(|d| d.get_temp::<bool>(delete_confirm_id))
        .unwrap_or(false);
    if edit_id.is_empty() {
        delete_confirm = false;
    }

    let servers = app.cfg.servers.clone();
    let current = app.cfg.current_server.clone();
    let connected = app.connected;
    let mut use_request: Option<String> = None;
    let mut edit_request: Option<String> = None;

    card_section(ui, theme, Some("Saved Servers"), None, |ui| {
        if servers.is_empty() {
            let w = ui.available_width().max(120.0);
            let font = widgets::font(14.0);
            let lh = line_height(ui, &font);
            let (_, r) = ui.allocate_space(Vec2::new(w, lh + ROW_PAD_Y * 2.0));
            widgets::paint_text(
                ui,
                Rect::from_min_max(
                    Pos2::new(r.left() + ROW_PAD_X, r.top()),
                    Pos2::new(r.right() - ROW_PAD_X, r.bottom()),
                ),
                i18n::t("No servers configured yet."),
                font,
                theme.text_dim,
                Align2::LEFT_CENTER,
                true,
            );
            return;
        }
        for (i, s) in servers.iter().enumerate() {
            let name = s.display_name();
            let mut sub = s.url.clone();
            if !s.username.trim().is_empty() {
                sub.push_str("  ·  ");
                sub.push_str(&s.username);
            }
            let active = s.id == current;
            let last = i + 1 == servers.len();
            match server_row(
                ui,
                theme,
                &format!("server:{}", s.id),
                &name,
                &sub,
                active,
                connected,
                last,
            ) {
                ServerAction::Use => use_request = Some(s.id.clone()),
                ServerAction::Edit => edit_request = Some(s.id.clone()),
                ServerAction::None => {}
            }
        }
    });

    if let Some(id) = use_request {
        app.use_server(&id);
    }
    if let Some(id) = edit_request {
        if let Some(srv) = app.cfg.servers.iter().find(|x| x.id == id).cloned() {
            let name = if srv.friendly_name == "Server" {
                String::new()
            } else {
                srv.friendly_name.clone()
            };
            let pass = app
                .secrets
                .get(&id)
                .map(|s| s.password.clone())
                .unwrap_or_default();
            edit_id = id.clone();
            clear_scope_note(app, NoteScope::Servers);
            ui.data_mut(|d| d.insert_temp(delete_confirm_id, false));
            delete_confirm = false;
            set_temp_string(ui, "settings.server.edit_id", edit_id.clone());
            set_temp_string(ui, "settings.server.name", name);
            set_temp_string(ui, "settings.server.url", srv.url);
            set_temp_string(ui, "settings.server.user", srv.username);
            set_temp_string(ui, "settings.server.pass", pass);
        }
    }

    let form_title = if edit_id.is_empty() {
        "Add server"
    } else {
        "Edit server"
    };
    let form_note: Option<(String, Color32)> = if app.connecting {
        Some((
            i18n::t("Connecting to server...").to_string(),
            theme.text_dim,
        ))
    } else if app.note_scope == NoteScope::Servers && !app.note.trim().is_empty() {
        Some((
            app.note.trim().to_string(),
            scoped_note_color(theme, app.note_level),
        ))
    } else {
        None
    };

    let mut name = temp_string(ui, "settings.server.name");
    let mut url = temp_string(ui, "settings.server.url");
    let mut user = temp_string(ui, "settings.server.user");
    let mut pass = temp_string(ui, "settings.server.pass");
    let mut do_save = false;
    let mut do_cancel = false;
    let mut do_ping = false;
    let mut do_delete = false;

    {
        let footer = form_note.as_ref().map(|(t, c)| FooterNote {
            text: t.as_str(),
            color: *c,
            translate: false,
        });
        card_section_with(ui, theme, Some(form_title), footer, |ui| {
            if row_field_tr(
                ui,
                theme,
                "settings.server.name",
                "Server name",
                "",
                &mut name,
                "Friendly name",
                false,
                220.0,
                false,
            ) {
                set_temp_string(ui, "settings.server.name", name.clone());
            }
            if row_field_tr(
                ui,
                theme,
                "settings.server.url",
                "Server URL",
                "",
                &mut url,
                "https://music.example.com",
                false,
                220.0,
                false,
            ) {
                set_temp_string(ui, "settings.server.url", url.clone());
            }
            if row_field_tr(
                ui,
                theme,
                "settings.server.user",
                "Username",
                "",
                &mut user,
                "Username",
                false,
                220.0,
                false,
            ) {
                set_temp_string(ui, "settings.server.user", user.clone());
            }
            if row_field_tr(
                ui,
                theme,
                "settings.server.pass",
                "Password",
                "",
                &mut pass,
                "Password",
                true,
                220.0,
                false,
            ) {
                set_temp_string(ui, "settings.server.pass", pass.clone());
            }
            let del_label = if delete_confirm { "Confirm?" } else { "Delete" };
            let mut specs: Vec<BtnSpec> = vec![BtnSpec {
                label: "Save server",
                kind: BtnKind::Primary,
                enabled: true,
            }];
            if !edit_id.is_empty() {
                specs.push(BtnSpec {
                    label: "Cancel",
                    kind: BtnKind::Secondary,
                    enabled: true,
                });
                specs.push(BtnSpec {
                    label: "Ping",
                    kind: BtnKind::Secondary,
                    enabled: true,
                });
                specs.push(BtnSpec {
                    label: del_label,
                    kind: BtnKind::Destructive,
                    enabled: true,
                });
            }
            if let Some(idx) =
                buttons_row_prepared(ui, theme, "settings:servers:actions", "", "", &specs, true)
            {
                match idx {
                    0 => do_save = true,
                    1 => do_cancel = true,
                    2 => do_ping = true,
                    3 => {
                        if delete_confirm {
                            do_delete = true;
                        } else {
                            ui.data_mut(|d| d.insert_temp(delete_confirm_id, true));
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    if do_save {
        let url_trim = url.trim().to_string();
        let user_trim = user.trim().to_string();
        if url_trim.is_empty() || user_trim.is_empty() {
            app.set_note_error_scoped(
                i18n::t("Server URL and username are required.").to_string(),
                NoteScope::Servers,
            );
        } else if edit_id.is_empty() {
            app.save_new_server(url_trim, user_trim, pass, name.trim());
            clear_scope_note(app, NoteScope::Servers);
            for k in [
                "settings.server.name",
                "settings.server.url",
                "settings.server.user",
                "settings.server.pass",
            ] {
                set_temp_string(ui, k, String::new());
            }
        } else {
            match app.update_server(&edit_id, &name, &url_trim, &user_trim, Some(&pass)) {
                Ok(()) => {
                    edit_id.clear();
                    ui.data_mut(|d| d.insert_temp(delete_confirm_id, false));
                    set_temp_string(ui, "settings.server.edit_id", String::new());
                    for k in [
                        "settings.server.name",
                        "settings.server.url",
                        "settings.server.user",
                        "settings.server.pass",
                    ] {
                        set_temp_string(ui, k, String::new());
                    }
                }
                Err(msg) => {
                    app.set_note_error_scoped(msg, NoteScope::Servers);
                }
            }
        }
    }
    if do_ping && !edit_id.is_empty() {
        app.ping_server(&edit_id);
    }
    if do_delete && !edit_id.is_empty() {
        let _ = app.delete_server(&edit_id);
        ui.data_mut(|d| d.insert_temp(delete_confirm_id, false));
        set_temp_string(ui, "settings.server.edit_id", String::new());
        for k in [
            "settings.server.name",
            "settings.server.url",
            "settings.server.user",
            "settings.server.pass",
        ] {
            set_temp_string(ui, k, String::new());
        }
    }
    if do_cancel {
        ui.data_mut(|d| d.insert_temp(delete_confirm_id, false));
        set_temp_string(ui, "settings.server.edit_id", String::new());
        for k in [
            "settings.server.name",
            "settings.server.url",
            "settings.server.user",
            "settings.server.pass",
        ] {
            set_temp_string(ui, k, String::new());
        }
        clear_scope_note(app, NoteScope::Servers);
    }
    false
}

// ---------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------

fn nearest_crossfade(sec: i32) -> i32 {
    [3, 6, 9, 12]
        .iter()
        .copied()
        .min_by_key(|o| (sec - *o).abs())
        .unwrap_or(3)
}

fn nearest_threshold_percent(v: f64) -> &'static str {
    let mut best = "50";
    let mut best_diff = f64::MAX;
    for (label, val) in [("50", 0.5_f64), ("75", 0.75), ("90", 0.9)] {
        let d = (v - val).abs();
        if d < best_diff {
            best_diff = d;
            best = label;
        }
    }
    best
}

fn eq_preset_bands(preset: &str) -> [f64; 5] {
    match preset.trim().to_ascii_lowercase().as_str() {
        "bass boost" => [10.0, 7.0, 0.0, -1.0, -2.0],
        "treble boost" => [-2.0, -1.0, 0.0, 7.0, 10.0],
        "vocal" => [-4.0, 0.0, 8.0, 6.0, 2.0],
        "rock" => [8.0, 4.0, -2.0, 6.0, 8.0],
        "pop" => [-2.0, 4.0, 8.0, 4.0, -2.0],
        "jazz" => [6.0, 2.0, -2.0, 2.0, 6.0],
        "electronic" => [10.0, 6.0, 0.0, 4.0, 8.0],
        "classical" => [6.0, 2.0, 0.0, 2.0, 6.0],
        "hip-hop" => [10.0, 8.0, 2.0, 0.0, 4.0],
        "r&b" => [6.0, 10.0, 4.0, -2.0, 2.0],
        "acoustic" => [4.0, 2.0, 0.0, 4.0, 4.0],
        "late night" => [6.0, 4.0, 2.0, 0.0, -2.0],
        "loudness" => [8.0, 4.0, -4.0, 4.0, 2.0],
        "small speakers" => [10.0, 8.0, 4.0, 2.0, 4.0],
        _ => [0.0; 5],
    }
}

fn eq_effective_bands(preset: &str, custom: &[f64]) -> [f64; 5] {
    if preset.trim().eq_ignore_ascii_case("custom") {
        let mut out = [0.0; 5];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = custom.get(i).copied().unwrap_or(0.0).clamp(-12.0, 12.0);
        }
        out
    } else {
        eq_preset_bands(preset)
    }
}

fn format_db(g: f64) -> String {
    if g.abs() < 1e-9 {
        return i18n::t("0 dB").to_string();
    }
    let sign = if g < 0.0 { "−" } else { "+" };
    let a = g.abs();
    let whole = a.floor() as i32;
    let frac = ((a - whole as f64) * 10.0).round() as i32;
    if frac == 0 {
        i18n::tf("{} dB", &[&format!("{}{}", sign, whole)])
    } else {
        i18n::tf("{} dB", &[&format!("{}{}.{}", sign, whole, frac)])
    }
}

fn eq_faders(ui: &mut Ui, theme: &Theme, gains: [f64; 5]) -> Option<([f64; 5], bool)> {
    let w = ui.available_width().max(160.0);
    let value_h = 16.0_f32;
    let gap = 6.0_f32;
    let fader_h = 150.0_f32;
    let label_gap = 6.0_f32;
    let label_h = 16.0_f32;
    let total_h = value_h + gap + fader_h + label_gap + label_h;
    let (_, area) = ui.allocate_space(Vec2::new(w, total_h));
    let col_w = w / 5.0;
    let fader_top = area.top() + value_h + gap;
    let p = ui.painter().clone();
    let ppp = ui.ctx().pixels_per_point();
    let zero_y = widgets::line_center(fader_top + fader_h / 2.0, 1.0, ppp);
    p.line_segment(
        [
            Pos2::new(area.left(), zero_y),
            Pos2::new(area.right(), zero_y),
        ],
        Stroke::new((ppp.round() / ppp).max(1.0 / ppp), surface(theme, 0x1E)),
    );
    let labels = ["60", "230", "910", "3.6k", "14k"];
    let mut out = gains;
    let mut any_changed = false;
    let mut finished = false;
    let pad = 8.0_f32;
    for i in 0..5 {
        let col = Rect::from_min_size(
            Pos2::new(area.left() + col_w * i as f32, area.top()),
            Vec2::new(col_w, total_h),
        );
        let fader_rect =
            Rect::from_min_size(Pos2::new(col.left(), fader_top), Vec2::new(col_w, fader_h));
        let val = out[i];
        let vcol = if val.abs() > 1e-9 {
            theme.text
        } else {
            theme.muted
        };
        widgets::paint_text(
            ui,
            Rect::from_min_size(col.min, Vec2::new(col_w, value_h)),
            &format_db(val),
            widgets::medium_font(11.0),
            vcol,
            Align2::CENTER_CENTER,
            false,
        );
        widgets::paint_text(
            ui,
            Rect::from_min_size(
                Pos2::new(col.left(), col.bottom() - label_h),
                Vec2::new(col_w, label_h),
            ),
            labels[i],
            widgets::font(11.0),
            theme.text_dim,
            Align2::CENTER_CENTER,
            false,
        );
        let resp = ui.interact(
            fader_rect,
            ui.make_persistent_id(("settings_eqfader", i)),
            Sense::click_and_drag(),
        );
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let mut gain = val;
        if resp.double_clicked() {
            gain = 0.0;
            if (gain - val).abs() > 1e-6 {
                out[i] = gain;
                any_changed = true;
                finished = true;
            }
        } else if let Some(pos) = resp.interact_pointer_pos() {
            if resp.dragged() || resp.clicked() || resp.is_pointer_button_down_on() {
                let frac = 1.0
                    - ((pos.y - (fader_rect.top() + pad)) / (fader_rect.height() - 2.0 * pad))
                        .clamp(0.0, 1.0);
                let raw = (-12.0 + frac * 24.0) as f64;
                gain = (raw * 2.0).round() / 2.0;
                if (gain - val).abs() > 1e-6 {
                    out[i] = gain;
                    any_changed = true;
                }
            }
        }
        if resp.drag_stopped() || resp.clicked() {
            finished = true;
        }
        let track_w = 4.0_f32;
        let cx = widgets::line_center(fader_rect.center().x, track_w, ppp);
        let track_w = track_w.round_to_pixels(ppp);
        let track = Rect::from_min_max(
            Pos2::new(cx - track_w / 2.0, fader_top),
            Pos2::new(cx + track_w / 2.0, fader_top + fader_h),
        );
        theme::fill_rrect(&p, track, 2.0, surface(theme, 0x1E));
        let usable = fader_h - 2.0 * pad;
        let y_for = |g: f64| -> f32 { zero_y - (g / 24.0).clamp(-0.5, 0.5) as f32 * usable };
        let knob_y = y_for(gain);
        if gain.abs() > 1e-6 {
            let (top, bot) = if zero_y < knob_y {
                (zero_y, knob_y)
            } else {
                (knob_y, zero_y)
            };
            theme::fill_rrect(
                &p,
                Rect::from_min_max(
                    Pos2::new(cx - track_w / 2.0, top),
                    Pos2::new(cx + track_w / 2.0, bot),
                ),
                2.0,
                theme.accent,
            );
        }
        widgets::paint_knob(
            &p,
            Pos2::new(cx, knob_y),
            7.0,
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            Stroke::NONE,
        );
    }
    if any_changed || finished {
        Some((out, finished))
    } else {
        None
    }
}

fn pane_playback(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Playback", theme);

    // Streaming Quality
    card_section(ui, theme, Some("Streaming Quality"), None, |ui| {
        let opts = [
            ("low", "Low (128kbps)"),
            ("medium", "Medium (192kbps)"),
            ("high", "High (320kbps)"),
            ("lossless", "Lossless (Original)"),
        ];
        for (i, (val, label)) in opts.iter().enumerate() {
            let selected = app.cfg.stream_quality.eq_ignore_ascii_case(val);
            let last = i + 1 == opts.len();
            if select_row(
                ui,
                theme,
                &format!("stream_quality:{}", val),
                label,
                "",
                selected,
                last,
            ) && !selected
            {
                let (q, br) = normalize_stream_quality(val);
                app.cfg.stream_quality = q.to_string();
                app.cfg.max_bitrate = br;
                dirty = true;
            }
        }
    });

    // Sound
    card_section(ui, theme, Some("Sound"), None, |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "playback:replaygain",
            "ReplayGain",
            "Every song at the same loudness",
            app.cfg.replay_gain,
            false,
        ) {
            app.cfg.replay_gain = !app.cfg.replay_gain;
            dirty = true;
        }
        let cross_sec = if app.cfg.crossfade {
            nearest_crossfade(app.cfg.crossfade_sec)
        } else {
            0
        };
        let sel = cross_sec.to_string();
        let opts = [
            ("0", "Off"),
            ("3", "3 s"),
            ("6", "6 s"),
            ("9", "9 s"),
            ("12", "12 s"),
        ];
        if let Some(v) = row_picker_tr(
            ui,
            theme,
            "playback:crossfade",
            "Crossfade",
            "",
            &opts,
            &sel,
            true,
        ) {
            let sec: i32 = v.parse().unwrap_or(0);
            if sec <= 0 {
                app.cfg.crossfade = false;
            } else {
                app.cfg.crossfade = true;
                app.cfg.crossfade_sec = sec;
            }
            dirty = true;
        }
    });

    // Scrobble
    card_section(ui, theme, Some("Scrobble"), None, |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "playback:scrobble",
            "Scrobble",
            "",
            app.cfg.scrobble_enabled,
            !app.cfg.scrobble_enabled,
        ) {
            app.cfg.scrobble_enabled = !app.cfg.scrobble_enabled;
            dirty = true;
        }
        if app.cfg.scrobble_enabled {
            let sel = nearest_threshold_percent(app.cfg.scrobble_threshold).to_string();
            let opts = [("50", "50%"), ("75", "75%"), ("90", "90%")];
            if let Some(v) = row_chips_tr(
                ui,
                theme,
                "playback:scrobble_after",
                "Scrobble After",
                "",
                &opts,
                &sel,
                true,
            ) {
                if let Ok(n) = v.parse::<f64>() {
                    app.cfg.scrobble_threshold = n / 100.0;
                    dirty = true;
                }
            }
        }
    });

    // Queue (Aurora extra)
    card_section(
        ui,
        theme,
        Some("Queue"),
        Some(
            "The next songs in the queue are downloaded ahead of time, so playback doesn't have to wait for them. 0 turns this off.",
        ),
        |ui| {
            let val = app.cfg.preload_count() as i32;
            let txt = val.to_string();
            if let Some(v) = row_stepper_tr(
                ui,
                theme,
                "playback:preload",
                "Songs to preload",
                "",
                Some(&txt),
                val,
                0,
                crate::model::MAX_PRELOAD_TRACKS,
                1,
                true,
            ) {
                app.cfg.preload_tracks = v;
                dirty = true;
            }
        },
    );

    // Output (Aurora extra)
    card_section(
        ui,
        theme,
        Some("Output"),
        Some(
            "Automatic matches each song's own sample rate. A larger buffer prevents dropouts when the computer is busy, at the cost of a slower reaction to volume and other controls.",
        ),
        |ui| {
            let rate_opts = [
                ("0", "Automatic"),
                ("44100", "44.1 kHz"),
                ("48000", "48 kHz"),
                ("96000", "96 kHz"),
                ("192000", "192 kHz"),
                ("384000", "384 kHz"),
            ];
            let rate_sel = app.cfg.output_rate().to_string();
            if let Some(v) = row_picker_tr(
                ui,
                theme,
                "playback:rate",
                "Output Sample Rate",
                "",
                &rate_opts,
                &rate_sel,
                false,
            ) {
                app.cfg.output_sample_rate = v.parse().unwrap_or(0);
                dirty = true;
            }
            let buf_opts = [("50", "Normal"), ("100", "Large"), ("200", "Very large")];
            let buf_sel = app.cfg.output_buffer().to_string();
            if let Some(v) = row_picker_tr(
                ui,
                theme,
                "playback:buffer",
                "Output Buffer",
                "",
                &buf_opts,
                &buf_sel,
                false,
            ) {
                app.cfg.output_buffer_ms = v.parse().unwrap_or(0);
                dirty = true;
            }
            let fade = app.cfg.fade_ms;
            let fade_txt = i18n::tf("{} ms", &[&fade.to_string()]);
            if let Some(v) = row_stepper_tr(
                ui,
                theme,
                "playback:fade",
                "Play/pause fade",
                "",
                Some(&fade_txt),
                fade,
                0,
                1000,
                10,
                true,
            ) {
                app.cfg.fade_ms = v;
                dirty = true;
            }
        },
    );

    // Equalizer (Aurora extra, laid out like Aura's Mac equalizer).
    let current_preset = EQ_PRESET_NAMES
        .iter()
        .find(|p| p.eq_ignore_ascii_case(app.cfg.eq_preset.trim()))
        .copied()
        .unwrap_or("Custom");
    let preset_options: Vec<(&str, &str)> = EQ_PRESET_NAMES.iter().map(|p| (*p, *p)).collect();
    card_section(
        ui,
        theme,
        Some("Equalizer"),
        Some("Five bands from 60 Hz to 14 kHz. Changes apply instantly."),
        |ui| {
            if let Some(v) = row_picker_tr(
                ui,
                theme,
                "playback:eq_preset",
                "Preset",
                "",
                &preset_options,
                current_preset,
                false,
            ) {
                app.cfg.eq_preset = v.clone();
                app.ui.eq_preset = v;
                dirty = true;
            }
            let gains = eq_effective_bands(&app.cfg.eq_preset, &app.cfg.eq_custom_bands);
            let w = ui.available_width().max(160.0);
            let top = ui.cursor().top();
            let fader_rect = Rect::from_min_size(
                Pos2::new(ui.cursor().left() + 14.0, top + 14.0),
                Vec2::new((w - 28.0).max(120.0), 194.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(fader_rect));
            child.set_clip_rect(fader_rect.expand(2.0).intersect(ui.clip_rect()));
            if let Some((new_gains, finished)) = eq_faders(&mut child, theme, gains) {
                app.cfg.eq_custom_bands = new_gains.to_vec();
                app.cfg.eq_preset = "Custom".to_string();
                app.ui.eq_preset = "Custom".to_string();
                app.ui.eq_faders =
                    std::array::from_fn(|i| ((new_gains[i] + 12.0) / 24.0).clamp(0.0, 1.0) as f32);
                dirty |= finished;
            }
            ui.allocate_space(Vec2::new(w, 14.0 + 194.0 + 12.0));
        },
    );

    dirty
}

// ---------------------------------------------------------------------------
// Lyrics
// ---------------------------------------------------------------------------

fn pane_lyrics(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Lyrics", theme);

    card_section(ui, theme, None, None, |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "lyrics:karaoke",
            "Word-by-Word Lyrics",
            "",
            app.cfg.beta_karaoke_lyrics,
            false,
        ) {
            app.cfg.beta_karaoke_lyrics = !app.cfg.beta_karaoke_lyrics;
            dirty = true;
        }
        let mut tenths = (app.cfg.lyrics_offset.clamp(-2.0, 2.0) * 10.0).round() as i32;
        let off_text = if tenths == 0 {
            i18n::t("In sync").to_string()
        } else {
            let sign = if tenths > 0 { "+" } else { "−" };
            let abs = tenths.abs();
            i18n::tf(
                "{}{}.{} s",
                &[sign, &(abs / 10).to_string(), &(abs % 10).to_string()],
            )
        };
        if let Some(delta) = timing_row(
            ui,
            theme,
            "lyrics:timing",
            "Lyrics Timing",
            &off_text,
            tenths > -20,
            tenths < 20,
            true,
        ) {
            tenths = (tenths + delta).clamp(-20, 20);
            app.cfg.lyrics_offset = tenths as f64 / 10.0;
            dirty = true;
        }
    });

    if !app.cfg.beta_features_enabled {
        return dirty;
    }

    let server_on = app.cfg.lyrics_server_enabled;
    let server_footer = if server_on {
        Some(
            "Navidrome can't write files, so the lyrics go through File Browser on the same machine. Aurora uses your server's address and sign-in unless you set others.",
        )
    } else {
        None
    };
    card_section(ui, theme, None, server_footer, |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "lyrics:server_enabled",
            "Save Synced Lyrics to the Server",
            "",
            server_on,
            true,
        ) {
            app.cfg.lyrics_server_enabled = !app.cfg.lyrics_server_enabled;
            dirty = true;
        }
    });

    if !app.cfg.lyrics_server_enabled {
        return dirty;
    }

    let mut do_test = false;
    let checking = app.lyrics_server_testing;
    let result_note: Option<(String, Color32)> = if checking {
        Some((i18n::t("Checking...").to_string(), theme.text_dim))
    } else if app.lyrics_server_check_ok {
        Some((
            i18n::t("File Browser accepted the sign-in.").to_string(),
            OK_COLOR,
        ))
    } else if !app.lyrics_server_check_error.trim().is_empty() {
        Some((app.lyrics_server_check_error.trim().to_string(), WARN_COLOR))
    } else {
        None
    };
    {
        let footer = result_note.as_ref().map(|(t, c)| FooterNote {
            text: t.as_str(),
            color: *c,
            translate: false,
        });
        card_section_with(ui, theme, Some("File Browser Sign-In"), footer, |ui| {
            if row_field_tr(
                ui,
                theme,
                "lyrics.addr",
                "File Browser",
                "",
                &mut app.cfg.lyrics_server_address,
                "https://music.example.com",
                false,
                240.0,
                false,
            ) {
                dirty = true;
            }
            if row_field_tr(
                ui,
                theme,
                "lyrics.user",
                "Username",
                "",
                &mut app.cfg.lyrics_server_user,
                "Username",
                false,
                240.0,
                false,
            ) {
                dirty = true;
            }
            let mut pass = app
                .secrets
                .entry("_app".to_string())
                .or_default()
                .lyrics_server_password
                .clone();
            if row_field_tr(
                ui,
                theme,
                "lyrics.pass",
                "Password",
                "",
                &mut pass,
                "Password",
                true,
                240.0,
                false,
            ) {
                app.secrets
                    .entry("_app".to_string())
                    .or_default()
                    .lyrics_server_password = pass;
                dirty = true;
            }
            let label = if checking {
                "Checking..."
            } else {
                "Test Sign-In"
            };
            if let Some(0) = buttons_row_prepared(
                ui,
                theme,
                "lyrics:server:test_btn",
                i18n::t("Test Sign-In"),
                "",
                &[BtnSpec {
                    label,
                    kind: BtnKind::Secondary,
                    enabled: !checking,
                }],
                true,
            ) {
                do_test = true;
            }
        });
    }
    if do_test {
        app.persist_config();
        app.test_lyrics_server_signin();
    }
    dirty
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

fn pane_library(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Library", theme);

    let folders = app.ui.music_folders.clone();
    let all_ids: Vec<i32> = folders.iter().map(|f| f.id).collect();
    let selected_ids = app.cfg.selected_music_folder_ids.clone();

    if folders.len() > 1 {
        card_section(ui, theme, Some("Music Folders"), None, |ui| {
            for (i, f) in folders.iter().enumerate() {
                let selected = selected_ids.is_empty() || selected_ids.contains(&f.id);
                let title = if f.name.trim().is_empty() {
                    i18n::tf("Folder {}", &[&f.id.to_string()])
                } else {
                    f.name.clone()
                };
                let last = i + 1 == folders.len();
                if row_toggle_raw(
                    ui,
                    theme,
                    &format!("library:folder:{}", f.id),
                    &title,
                    "",
                    selected,
                    last,
                ) {
                    let mut ids = selected_ids.clone();
                    if ids.is_empty() {
                        ids = all_ids.clone();
                    }
                    if selected {
                        ids.retain(|x| *x != f.id);
                    } else if !ids.contains(&f.id) {
                        ids.push(f.id);
                    }
                    if !ids.is_empty() {
                        if ids.len() == all_ids.len() {
                            ids.clear();
                        }
                        app.cfg.selected_music_folder_ids = ids;
                        dirty = true;
                    }
                }
            }
        });
    } else if !selected_ids.is_empty() {
        card_section(ui, theme, Some("Music Folders"), None, |ui| {
            let list = selected_ids
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let filter = i18n::tf("Saved folder filter: {}", &[&list]);
            info_row(
                ui,
                theme,
                &mut app.images,
                None,
                &filter,
                theme.text_dim,
                false,
                false,
            );
            if action_row(
                ui,
                theme,
                "library:folders:all",
                "Use All Folders",
                theme.accent,
                true,
                true,
                false,
            ) {
                app.cfg.selected_music_folder_ids.clear();
                dirty = true;
            }
        });
    }

    let lastfm_configured = !app.cfg.lastfm_username.trim().is_empty()
        && app
            .secrets
            .get("_app")
            .map(|s| !s.lastfm_api_key.trim().is_empty())
            .unwrap_or(false);
    let wrapped_note = if lastfm_configured {
        "Your year & month in music, from your Last.fm scrobbles. When shown on Home, it appears around the end of each period."
    } else {
        "Your year & month in music. Connect Last.fm above for full history, or it uses this device's play log. When shown on Home, it appears around the end of each period."
    };
    card_section(ui, theme, Some("Wrapped"), Some(wrapped_note), |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "library:wrapped_home",
            "Show on Home",
            "",
            app.cfg.wrapped_show_on_home,
            true,
        ) {
            app.cfg.wrapped_show_on_home = !app.cfg.wrapped_show_on_home;
            dirty = true;
        }
    });

    // Sidebar tabs (Aurora extra).
    card_section(
        ui,
        theme,
        Some("Sidebar Tabs"),
        Some("Settings and the server picker always stay available."),
        |ui| {
            let hidden = app.cfg.sidebar_hidden.clone();
            let mut items: Vec<(&str, String)> = Vec::new();
            for (label, _icon, route, section) in crate::chrome::NAV_ITEMS.iter() {
                if *section {
                    continue;
                }
                if let Some(route) = route {
                    items.push((label, route.key()));
                }
            }
            let n = items.len();
            for (i, (label, key)) in items.into_iter().enumerate() {
                let visible = !hidden.iter().any(|k| k == &key);
                if row_toggle_tr(
                    ui,
                    theme,
                    &format!("library:sidebar:{}", key),
                    label,
                    "",
                    visible,
                    i + 1 == n,
                ) {
                    if visible {
                        if !app.cfg.sidebar_hidden.contains(&key) {
                            app.cfg.sidebar_hidden.push(key);
                        }
                    } else {
                        app.cfg.sidebar_hidden.retain(|k| k != &key);
                    }
                    dirty = true;
                }
            }
            if action_row(
                ui,
                theme,
                "library:sidebar:show_all",
                "Show All",
                theme.accent,
                true,
                true,
                true,
            ) {
                app.cfg.sidebar_hidden.clear();
                dirty = true;
            }
        },
    );

    card_section(ui, theme, Some("Library Scan"), None, |ui| {
        let specs = [
            BtnSpec {
                label: "Refresh Server",
                kind: BtnKind::Secondary,
                enabled: true,
            },
            BtnSpec {
                label: "Reload Library",
                kind: BtnKind::Secondary,
                enabled: true,
            },
        ];
        match buttons_row_tr(ui, theme, "library:scan", "Library Scan", "", &specs, true) {
            Some(0) => app.refresh_server(),
            Some(1) => app.reload_library(),
            _ => {}
        }
    });

    dirty
}

// ---------------------------------------------------------------------------
// Home
// ---------------------------------------------------------------------------

fn default_home_sections() -> Vec<String> {
    [
        "favoriteArtists",
        "favoriteSongs",
        "recentlyAdded",
        "recentlyPlayed",
        "frequentlyPlayed",
        "randomAlbums",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect()
}

fn home_section_label(id: &str) -> &str {
    match id {
        "recentlyPlayed" => "Recently Played",
        "recentlyAdded" => "Recently Added",
        "frequentlyPlayed" => "Frequently Played",
        "randomAlbums" => "Random Albums",
        "favoriteSongs" => "Favorite Songs",
        "favoriteArtists" => "Favorite Artists",
        _ => id,
    }
}

fn home_section_icon(id: &str) -> &'static str {
    match id {
        "favoriteArtists" => "person",
        "favoriteSongs" => "heart-filled",
        "recentlyAdded" => "sparkle",
        "recentlyPlayed" => "clock",
        "frequentlyPlayed" => "star",
        "randomAlbums" => "shuffle",
        _ => "grid",
    }
}

fn pane_home(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Home", theme);

    let style = {
        let s = app.cfg.home_title_style.trim().to_ascii_lowercase();
        if s.is_empty() {
            "server".to_string()
        } else {
            s
        }
    };
    card_section(ui, theme, Some("Home Screen"), None, |ui| {
        let opts = [
            ("server", "Server"),
            ("home", "Home"),
            ("custom", "Custom"),
            ("none", "None"),
        ];
        if let Some(v) = row_chips_tr(
            ui,
            theme,
            "home:title_style",
            "Title",
            "",
            &opts,
            &style,
            false,
        ) {
            if !style.eq_ignore_ascii_case(&v) {
                app.cfg.home_title_style = v;
                dirty = true;
            }
        }
        if style == "custom" {
            if row_field_tr(
                ui,
                theme,
                "home.custom_title",
                "Your title",
                "",
                &mut app.cfg.home_custom_title,
                "Your title",
                false,
                220.0,
                false,
            ) {
                dirty = true;
            }
        }
        if row_toggle_tr(
            ui,
            theme,
            "home:stats",
            "Library Stats",
            "",
            app.cfg.show_stats_on_home,
            true,
        ) {
            app.cfg.show_stats_on_home = !app.cfg.show_stats_on_home;
            dirty = true;
        }
    });

    // Section Order with drag reordering.
    let mut order = if app.cfg.home_section_order.is_empty() {
        default_home_sections()
    } else {
        app.cfg.home_section_order.clone()
    };
    let mut reset_order = false;
    card_section(
        ui,
        theme,
        Some("Section Order"),
        Some("Drag to reorder home sections"),
        |ui| {
            let w = ui.available_width().max(160.0);
            vspace(ui, 4.0);
            let list_top = ui.cursor().top();
            let row_h = 34.0_f32;
            let drag_state_id = egui::Id::new("settings_home_drag_key");
            let mut dragged_key: Option<String> = ui
                .data(|d| d.get_temp::<String>(drag_state_id))
                .filter(|s| !s.is_empty());
            let mut start_drag: Option<String> = None;
            for (idx, id) in order.iter().enumerate() {
                let row_r = Rect::from_min_size(
                    Pos2::new(ui.cursor().left() + 4.0, list_top + idx as f32 * row_h),
                    Vec2::new((w - 8.0).max(60.0), row_h),
                );
                let (_, _) = ui.allocate_space(Vec2::new(w, row_h));
                let resp = ui.interact(
                    row_r,
                    ui.make_persistent_id(("settings_home_order_row", id.as_str())),
                    Sense::click_and_drag(),
                );
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(if resp.dragged() {
                        CursorIcon::Grabbing
                    } else {
                        CursorIcon::Grab
                    });
                }
                if resp.drag_started() {
                    start_drag = Some(id.clone());
                }
                let is_dragged = dragged_key.as_deref() == Some(id.as_str())
                    || start_drag.as_deref() == Some(id.as_str());
                let hover_t: f32 = if is_dragged {
                    1.0_f32
                } else {
                    theme::animate_hover(ui.ctx(), resp.id, resp.hovered())
                };
                if hover_t > 0.001 {
                    let base: f32 = if is_dragged { 18.0 } else { 10.0 };
                    let alpha = (base * hover_t.clamp(0.0_f32, 1.0_f32)).round() as u8;
                    theme::fill_rrect(ui.painter(), row_r, 7.0, surface(theme, alpha));
                }
                let icon_r = Rect::from_min_size(
                    Pos2::new(row_r.left() + 8.0, row_r.top()),
                    Vec2::new(20.0, row_h),
                );
                widgets::paint_icon_centered(
                    ui,
                    &mut app.images,
                    icon_r,
                    home_section_icon(id),
                    13.0,
                    IconColor::Custom(theme.accent),
                );
                widgets::paint_text(
                    ui,
                    Rect::from_min_max(
                        Pos2::new(icon_r.right() + 10.0, row_r.top()),
                        Pos2::new(row_r.right() - 24.0, row_r.bottom()),
                    ),
                    i18n::t(home_section_label(id)),
                    widgets::medium_font(14.0),
                    theme.text,
                    Align2::LEFT_CENTER,
                    true,
                );
                let handle_r = Rect::from_center_size(
                    Pos2::new(row_r.right() - 13.0, row_r.center().y),
                    Vec2::splat(15.0),
                );
                widgets::paint_icon_centered(
                    ui,
                    &mut app.images,
                    handle_r,
                    "menu",
                    12.0,
                    IconColor::Custom(theme.faint),
                );
            }
            vspace(ui, 4.0);

            if let Some(k) = start_drag {
                dragged_key = Some(k.clone());
                ui.data_mut(|d| d.insert_temp(drag_state_id, k));
            }
            let pointer_down = ui.input(|i| i.pointer.primary_down());
            if !pointer_down {
                if dragged_key.is_some() {
                    ui.data_mut(|d| d.insert_temp(drag_state_id, String::new()));
                }
            } else if let (Some(key), Some(pos)) =
                (dragged_key.clone(), ui.ctx().pointer_interact_pos())
            {
                if let Some(cur_idx) = order.iter().position(|x| x == &key) {
                    let rel = (pos.y - list_top) / row_h;
                    let target = (rel.floor() as i32).clamp(0, order.len() as i32 - 1) as usize;
                    if target != cur_idx {
                        let item = order.remove(cur_idx);
                        order.insert(target, item);
                        app.cfg.home_section_order = order.clone();
                        dirty = true;
                    }
                }
            }

            if action_row(
                ui,
                theme,
                "home:reset_order",
                "Reset to Default",
                theme.accent,
                true,
                true,
                true,
            ) {
                reset_order = true;
            }
        },
    );
    if reset_order {
        order = default_home_sections();
        app.cfg.home_section_order = order;
        dirty = true;
    }

    dirty
}

// ---------------------------------------------------------------------------
// Downloads (settings pane)
// ---------------------------------------------------------------------------

fn cache_size_bytes_cached(ui: &Ui) -> i64 {
    let now = ui.input(|i| i.time);
    let id = egui::Id::new("settings_cache_size_bytes");
    if let Some((t, v)) = ui.data(|d| d.get_temp::<(f64, i64)>(id)) {
        if now >= t && now - t < 2.0 {
            return v;
        }
    }
    let v = crate::audio::stream_cache_size().min(i64::MAX as u64) as i64;
    ui.data_mut(|d| d.insert_temp(id, (now, v)));
    v
}

fn pane_downloads(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Downloads", theme);

    let metas = crate::pages_special::load_downloads_meta(ui, &app.paths.downloads_dir);
    let mut meta_by_id: HashMap<String, crate::pages_special::DlMeta> = HashMap::new();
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
    let suppress_fallback = ui
        .data(|d| d.get_temp::<bool>(egui::Id::new("aura_downloads_suppress_fallback")))
        .unwrap_or(false);
    let mut completed = 0usize;
    let mut storage: i64 = 0;
    let total = if suppress_fallback && app.downloads.is_empty() {
        0
    } else {
        app.downloads.len().max(metas.len())
    };
    if app.downloads.is_empty() && !metas.is_empty() && !suppress_fallback {
        for m in &metas {
            if m.status.eq_ignore_ascii_case("completed") {
                completed += 1;
                storage += if m.done_bytes > 0 {
                    m.done_bytes
                } else {
                    m.total_bytes
                };
            }
        }
    } else {
        for j in &app.downloads {
            if j.status.eq_ignore_ascii_case("completed") {
                completed += 1;
                if let Some(m) = crate::pages_special::dl_meta_for(&meta_by_id, &j.id, &j.song_id) {
                    storage += if m.done_bytes > 0 {
                        m.done_bytes
                    } else {
                        m.total_bytes
                    };
                }
            }
        }
    }
    if storage == 0 && completed > 0 {
        storage = crate::pages_special::downloads_dir_bytes(ui, &app.paths.downloads_dir);
    }

    card_section(ui, theme, Some("Downloads"), None, |ui| {
        let opts = [
            ("low", "Low (128kbps)"),
            ("medium", "Medium (256kbps)"),
            ("high", "High (320kbps)"),
            ("lossless", "Lossless (Original)"),
        ];
        let cur = normalize_download_quality(&app.cfg.download_quality).to_string();
        if let Some(v) = row_picker_tr(
            ui,
            theme,
            "downloads:quality",
            "Download Quality",
            "",
            &opts,
            &cur,
            false,
        ) {
            app.cfg.download_quality = normalize_download_quality(&v).to_string();
            dirty = true;
        }
        if row_toggle_tr(
            ui,
            theme,
            "downloads:offline",
            "Offline Mode",
            "",
            app.cfg.offline_mode,
            false,
        ) {
            app.cfg.offline_mode = !app.cfg.offline_mode;
            dirty = true;
        }
        row_value(ui, theme, "Downloaded Songs", &completed.to_string(), false);
        row_value(
            ui,
            theme,
            "Storage Used",
            &format_bytes(storage),
            total == 0,
        );
        if total > 0 {
            let confirming = app.ui.settings_delete_downloads_confirm;
            let label = if confirming { "Confirm?" } else { "Delete All" };
            if let Some(0) = buttons_row_tr(
                ui,
                theme,
                "downloads:delete_all",
                "Delete All Downloads",
                "",
                &[BtnSpec {
                    label,
                    kind: BtnKind::Destructive,
                    enabled: true,
                }],
                true,
            ) {
                if confirming {
                    app.ui.settings_delete_downloads_confirm = false;
                    ui.data_mut(|d| {
                        d.insert_temp(egui::Id::new("aura_downloads_suppress_fallback"), true);
                    });
                    app.download_delete_all();
                } else {
                    app.ui.settings_delete_downloads_confirm = true;
                }
            }
        }
    });

    let cache_enabled = app.cfg.cache_enabled;
    let cache_bytes = if cache_enabled {
        cache_size_bytes_cached(ui)
    } else {
        0
    };
    let footer_text = if app.ui.settings_cache_cleared {
        Some(("Cache cleared.", OK_COLOR))
    } else if cache_enabled {
        Some((
            "Your downloads are not touched when you clear the cache.",
            theme.text_dim,
        ))
    } else {
        None
    };
    {
        let footer = footer_text.map(|(t, c)| FooterNote {
            text: t,
            color: c,
            translate: true,
        });
        card_section_with(ui, theme, Some("Storage & Cache"), footer, |ui| {
            if row_toggle_tr(
                ui,
                theme,
                "downloads:cache_enabled",
                "Cache Enabled",
                "",
                cache_enabled,
                !cache_enabled,
            ) {
                app.cfg.cache_enabled = !app.cfg.cache_enabled;
                dirty = true;
            }
            if cache_enabled {
                let max_mb = app.cfg.cache_max_size_mb;
                let title = i18n::tf(
                    "Max Cache: {} GB",
                    &[&format!("{:.1}", max_mb as f64 / 1024.0)],
                );
                if let Some(v) = row_stepper_raw_title(
                    ui,
                    theme,
                    "downloads:cache_size",
                    &title,
                    "",
                    max_mb,
                    512,
                    8192,
                    512,
                    false,
                ) {
                    app.cfg.cache_max_size_mb = v;
                    dirty = true;
                }
                row_value(ui, theme, "Audio Cache", &format_bytes(cache_bytes), false);
                let confirming = app.ui.settings_clear_cache_confirm;
                let label = if confirming { "Confirm?" } else { "Clear" };
                if let Some(0) = buttons_row_tr(
                    ui,
                    theme,
                    "downloads:clear_cache",
                    "Clear Cache",
                    "",
                    &[BtnSpec {
                        label,
                        kind: BtnKind::Destructive,
                        enabled: !app.clearing_cache,
                    }],
                    true,
                ) {
                    if confirming {
                        app.ui.settings_clear_cache_confirm = false;
                        app.clear_cache();
                        ui.data_mut(|d| {
                            d.insert_temp(
                                egui::Id::new("settings_cache_size_bytes"),
                                (0.0_f64, 0_i64),
                            );
                        });
                        app.ui.settings_cache_cleared = true;
                    } else {
                        app.ui.settings_clear_cache_confirm = true;
                    }
                }
            }
        });
    }

    dirty
}

// ---------------------------------------------------------------------------
// Made For You
// ---------------------------------------------------------------------------

fn library_genre_counts(app: &App) -> Vec<(String, i32)> {
    let mut counts: BTreeMap<String, (String, i32)> = BTreeMap::new();
    for g in &app.ui.available_genres {
        let v = g.value.trim();
        if v.is_empty() {
            continue;
        }
        let entry = counts
            .entry(v.to_lowercase())
            .or_insert_with(|| (v.to_string(), 0));
        entry.1 = entry.1.max(g.song_count);
    }
    let mut out: Vec<(String, i32)> = if counts.is_empty() {
        app.library.genres()
    } else {
        counts.into_values().collect()
    };
    out.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    out
}

fn pane_made(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Made For You", theme);

    card_section(
        ui,
        theme,
        Some("Mixes"),
        Some("The time of day mix follows the hour: morning, afternoon, evening or late night."),
        |ui| {
            let rows = [
                ("made:time_of_day", "Time of Day Mix", 0usize),
                ("made:chill", "Chill Mix", 1),
                ("made:focus", "Focus Mix", 2),
                ("made:feel_good", "Feel Good Mix", 3),
                ("made:energy", "Energy Mix", 4),
                ("made:genre_mixes", "Genre Mixes", 5),
                ("made:discover", "New Discoveries", 6),
            ];
            for (i, (key, title, which)) in rows.iter().enumerate() {
                let on = match which {
                    0 => app.cfg.mix_preferences.time_of_day,
                    1 => app.cfg.mix_preferences.mood_chill,
                    2 => app.cfg.mix_preferences.mood_focus,
                    3 => app.cfg.mix_preferences.mood_feel_good,
                    4 => app.cfg.mix_preferences.mood_energy,
                    5 => app.cfg.mix_preferences.genre_mixes,
                    _ => app.cfg.mix_preferences.discover,
                };
                if row_toggle_tr(ui, theme, key, title, "", on, i + 1 == rows.len()) {
                    match which {
                        0 => app.cfg.mix_preferences.time_of_day = !on,
                        1 => app.cfg.mix_preferences.mood_chill = !on,
                        2 => app.cfg.mix_preferences.mood_focus = !on,
                        3 => app.cfg.mix_preferences.mood_feel_good = !on,
                        4 => app.cfg.mix_preferences.mood_energy = !on,
                        5 => app.cfg.mix_preferences.genre_mixes = !on,
                        _ => app.cfg.mix_preferences.discover = !on,
                    }
                    dirty = true;
                }
            }
        },
    );

    let genre_mixes = app.cfg.mix_preferences.genre_mixes;
    let all_genres = library_genre_counts(app);
    let genres: Vec<(String, i32)> = all_genres.iter().filter(|g| g.1 >= 8).cloned().collect();

    if genre_mixes {
        card_section(
            ui,
            theme,
            Some("Genres"),
            Some(
                "Automatic makes a mix for each of the four genres you play and like most. Tick genres to choose them yourself.",
            ),
            |ui| {
                let automatic = app.cfg.mix_preferences.genres.is_empty();
                if select_row(
                    ui,
                    theme,
                    "made:auto_genres",
                    "Automatic",
                    "",
                    automatic,
                    genres.is_empty(),
                ) && !automatic
                {
                    app.cfg.mix_preferences.genres.clear();
                    dirty = true;
                }
                for (i, (value, _count)) in genres.iter().enumerate() {
                    let checked = app.cfg.mix_preferences.genres.iter().any(|g| g == value);
                    let last = i + 1 == genres.len();
                    if select_row_raw(
                        ui,
                        theme,
                        &format!("made:genre:{}", value),
                        value,
                        "",
                        checked,
                        last,
                    ) {
                        let list = &mut app.cfg.mix_preferences.genres;
                        if checked {
                            list.retain(|g| g != value);
                        } else if !list.iter().any(|g| g == value) {
                            list.push(value.clone());
                        }
                        dirty = true;
                    }
                }
            },
        );
    }

    let excluded = app.cfg.mix_preferences.excluded_genres.clone();
    let mut all_names: Vec<String> = all_genres.iter().map(|(v, _)| v.clone()).collect();
    all_names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    all_names.dedup();
    let available_names: Vec<String> = all_names
        .iter()
        .filter(|v| !excluded.iter().any(|e| e == *v))
        .cloned()
        .collect();
    card_section(
        ui,
        theme,
        Some("Left Out of Mixes"),
        Some("Songs in these genres never play in a mix."),
        |ui| {
            for (i, g) in excluded.iter().enumerate() {
                let last = false;
                // The final row is the "Leave Out a Genre" picker, so every
                // excluded row keeps its hairline separator.
                if removable_row(
                    ui,
                    theme,
                    &mut app.images,
                    &format!("made:excl:{}:{}", i, g),
                    g,
                    last,
                ) {
                    app.cfg.mix_preferences.excluded_genres.retain(|x| x != g);
                    dirty = true;
                }
            }
            let add_opts: Vec<(&str, &str)> = available_names
                .iter()
                .map(|s| (s.as_str(), s.as_str()))
                .collect();
            let menu_key = "made:exclude_menu";
            let enabled = !add_opts.is_empty();
            if add_menu_row(
                ui,
                theme,
                &mut app.images,
                "made:add_excluded",
                menu_key,
                "Leave Out a Genre",
                &add_opts,
                enabled,
                true,
            ) {
                // Row handled the popup selection itself via return value? It
                // returns the picked genre through the temp slot instead.
            }
            if let Some(picked) = take_temp_pick(ui, menu_key) {
                app.cfg.mix_preferences.excluded_genres.push(picked);
                dirty = true;
            }
        },
    );

    let less_artists = app.cfg.suggested_less_artists.clone();
    card_section(
        ui,
        theme,
        Some("Suggested Less"),
        Some("These artists are left out of Random and Made For You mixes."),
        |ui| {
            if less_artists.is_empty() {
                row_raw(
                    ui,
                    theme,
                    i18n::t("Use Suggest Less on a track, album or artist to hide them here."),
                    "",
                    true,
                    Vec2::ZERO,
                    |_, _| (),
                );
            } else {
                let mut remove: Option<usize> = None;
                for (i, artist) in less_artists.iter().enumerate() {
                    let label = if artist.name.trim().is_empty() {
                        artist.id.trim()
                    } else {
                        artist.name.trim()
                    };
                    let last = i + 1 == less_artists.len();
                    if removable_row(
                        ui,
                        theme,
                        &mut app.images,
                        &format!("made:suggested_less:{}:{}", i, artist.id),
                        label,
                        last,
                    ) {
                        remove = Some(i);
                    }
                }
                if let Some(i) = remove {
                    app.cfg.suggested_less_artists.remove(i);
                    app.suggested_less_changed();
                    app.regenerate_mixes();
                    dirty = true;
                }
            }
        },
    );

    let mut regen = false;
    card_section(
        ui,
        theme,
        None,
        Some("Mixes are made again every eight hours, and when the time of day changes."),
        |ui| {
            let len = app.cfg.mix_preferences.length;
            let sel = if [25, 50, 100].contains(&len) {
                len.to_string()
            } else {
                [25, 50, 100]
                    .iter()
                    .copied()
                    .min_by_key(|c| (len - *c).abs())
                    .unwrap_or(50)
                    .to_string()
            };
            let opts = [("25", "25"), ("50", "50"), ("100", "100")];
            if let Some(v) = row_chips_tr(
                ui,
                theme,
                "made:length",
                "Songs per Mix",
                "",
                &opts,
                &sel,
                false,
            ) {
                if let Ok(n) = v.parse::<i32>() {
                    app.cfg.mix_preferences.length = n;
                    dirty = true;
                }
            }
            let loading = app.mixes_loading;
            if row_tr(
                ui,
                theme,
                "Make New Mixes Now",
                "",
                true,
                Vec2::new(32.0, BTN_H),
                |ui, rect| {
                    icon_push_button(
                        ui,
                        theme,
                        &mut app.images,
                        rect,
                        "made:regenerate_icon",
                        "refresh",
                        14.0,
                        !loading,
                    )
                },
            ) {
                regen = true;
            }
        },
    );
    if regen {
        app.regenerate_mixes();
    }

    dirty
}

fn removable_row(
    ui: &mut Ui,
    theme: &Theme,
    images: &mut ImageCache,
    key: &str,
    title: &str,
    last: bool,
) -> bool {
    row_raw(
        ui,
        theme,
        title,
        "",
        last,
        Vec2::new(24.0, 24.0),
        |ui, rect| plain_icon_button(ui, theme, images, rect, key, "xmark-circle", 15.0, true),
    )
}

fn icon_push_button(
    ui: &mut Ui,
    theme: &Theme,
    images: &mut ImageCache,
    rect: Rect,
    key: &str,
    icon: &str,
    icon_size: f32,
    enabled: bool,
) -> bool {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(("settings_icon_push", key)),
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
        theme::lerp_color(surface(theme, 0x18), surface(theme, 0x24), t)
    } else {
        surface(theme, 0x0A)
    };
    let p = ui.painter().clone();
    theme::fill_rrect(&p, rect, 6.5, fill);
    theme::stroke_rrect(&p, rect.shrink(0.5), 6.0, 1.0, surface(theme, 0x16));
    widgets::paint_icon_centered(
        ui,
        images,
        rect,
        icon,
        icon_size,
        IconColor::Custom(if enabled { theme.text_dim } else { theme.faint }),
    );
    enabled && resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn add_menu_row(
    ui: &mut Ui,
    theme: &Theme,
    images: &mut ImageCache,
    key: &str,
    menu_key: &str,
    title: &str,
    opts: &[(&str, &str)],
    enabled: bool,
    last: bool,
) -> bool {
    let picked_slot = format!("{}:pick", menu_key);
    row_tr(
        ui,
        theme,
        title,
        "",
        last,
        Vec2::new(24.0, 24.0),
        |ui, rect| {
            let resp = ui.interact(
                rect,
                ui.make_persistent_id(("settings_addmenu", key)),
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
                    rect,
                    rect.width().min(rect.height()) * 0.5,
                    surface(theme, (0x14 as f32 * t).round() as u8),
                );
            }
            widgets::paint_icon_centered(
                ui,
                images,
                rect,
                "plus",
                14.0,
                IconColor::Custom(if enabled { theme.text_dim } else { theme.faint }),
            );
            let open = popup_is_open(ui.ctx(), menu_key);
            let mut is_open = open;
            if enabled && resp.clicked() {
                is_open = !open;
                popup_set_open(ui.ctx(), if is_open { Some(menu_key) } else { None });
            }
            if is_open && enabled {
                if let Some(v) = draw_popup_menu(ui.ctx(), rect, menu_key, opts, None, theme, false)
                {
                    ui.data_mut(|d| {
                        d.insert_temp(
                            egui::Id::new(("settings_menu_pick", picked_slot.as_str())),
                            v,
                        );
                    });
                }
            }
            false
        },
    )
}

fn take_temp_pick(ui: &Ui, menu_key: &str) -> Option<String> {
    let slot = format!("{}:pick", menu_key);
    let id = egui::Id::new(("settings_menu_pick", slot.as_str()));
    let val = ui.data(|d| d.get_temp::<String>(id));
    if val.is_some() {
        ui.data_mut(|d| d.remove::<String>(id));
    }
    val
}

// ---------------------------------------------------------------------------
// Last.fm
// ---------------------------------------------------------------------------

fn pane_lastfm(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Last.fm", theme);
    let key_present = app
        .secrets
        .get("_app")
        .map(|s| !s.lastfm_api_key.trim().is_empty())
        .unwrap_or(false);
    let configured = !app.cfg.lastfm_username.trim().is_empty() && key_present;

    // A successful check collapses the editing form, as on Aura's Mac panel.
    if app.ui.settings_lastfm_editing
        && configured
        && app.note_scope == NoteScope::LastFm
        && app.note_level == NoteLevel::Success
        && !app.note.trim().is_empty()
    {
        app.ui.settings_lastfm_editing = false;
        clear_scope_note(app, NoteScope::LastFm);
    }

    let editing = app.ui.settings_lastfm_editing || !configured;
    if !editing {
        let username = app.cfg.lastfm_username.clone();
        let detail = i18n::t("Connected — powers your Wrapped");
        let mut do_change = false;
        let mut do_disconnect = false;
        card_section(ui, theme, None, None, |ui| {
            if let Some(idx) = buttons_row_prepared(
                ui,
                theme,
                "lastfm:connected",
                &username,
                detail,
                &[
                    BtnSpec {
                        label: "Change",
                        kind: BtnKind::Secondary,
                        enabled: true,
                    },
                    BtnSpec {
                        label: "Disconnect",
                        kind: BtnKind::Destructive,
                        enabled: true,
                    },
                ],
                true,
            ) {
                if idx == 0 {
                    do_change = true;
                } else if idx == 1 {
                    do_disconnect = true;
                }
            }
        });
        if do_change {
            app.ui.settings_lastfm_editing = true;
            clear_scope_note(app, NoteScope::LastFm);
            app.ui.settings_init.insert("lastfm_user".into(), true);
            app.ui.settings_init.insert("lastfm_key".into(), true);
            set_temp_string(ui, "settings.lastfm.user", app.cfg.lastfm_username.clone());
            set_temp_string(ui, "settings.lastfm.key", String::new());
        }
        if do_disconnect {
            app.cfg.lastfm_username.clear();
            if let Some(s) = app.secrets.get_mut("_app") {
                s.lastfm_api_key.clear();
            }
            app.ui.settings_lastfm_editing = false;
            clear_scope_note(app, NoteScope::LastFm);
            set_temp_string(ui, "settings.lastfm.user", String::new());
            set_temp_string(ui, "settings.lastfm.key", String::new());
            dirty = true;
        }
        return dirty;
    }

    {
        let user_default = app.cfg.lastfm_username.clone();
        prefill_temp(
            app,
            ui,
            "lastfm_user",
            "settings.lastfm.user",
            &user_default,
        );
        prefill_temp(app, ui, "lastfm_key", "settings.lastfm.key", "");
    }
    let mut user = temp_string(ui, "settings.lastfm.user");
    let mut key = temp_string(ui, "settings.lastfm.key");
    let checking = app.note_scope == NoteScope::LastFm
        && app.note_level == NoteLevel::Info
        && !app.note.trim().is_empty();
    let note = show_scoped_note(app, NoteScope::LastFm, theme).map(|(t, c)| (t.to_string(), c));
    let footer: (String, Color32) = if let Some((t, c)) = note {
        (t, c)
    } else {
        (
            i18n::t("Both fields are required: the API key identifies the app, the username says whose scrobbles to read. Create a free API key at last.fm/api/account/create.").to_string(),
            theme.text_dim,
        )
    };
    let can_save = !user.trim().is_empty()
        && (configured || !key.trim().is_empty())
        && !checking
        && !app.cfg.offline_mode;
    let hint = if configured {
        "Keep the saved key"
    } else {
        "API Key"
    };
    let mut do_connect = false;
    let mut do_cancel = false;
    {
        let footer_note = FooterNote {
            text: footer.0.as_str(),
            color: footer.1,
            translate: false,
        };
        card_section_with(ui, theme, None, Some(footer_note), |ui| {
            if row_field_tr(
                ui,
                theme,
                "lastfm.user",
                "Username",
                "",
                &mut user,
                "Username",
                false,
                240.0,
                false,
            ) {
                set_temp_string(ui, "settings.lastfm.user", user.clone());
            }
            if row_field_tr(
                ui,
                theme,
                "lastfm.key",
                "API Key",
                "",
                &mut key,
                hint,
                true,
                240.0,
                false,
            ) {
                set_temp_string(ui, "settings.lastfm.key", key.clone());
            }
            let mut specs: Vec<BtnSpec> = Vec::new();
            if app.ui.settings_lastfm_editing {
                specs.push(BtnSpec {
                    label: "Cancel",
                    kind: BtnKind::Secondary,
                    enabled: true,
                });
            }
            specs.push(BtnSpec {
                label: if checking { "Checking..." } else { "Connect" },
                kind: BtnKind::Primary,
                enabled: can_save,
            });
            let title = if checking { "Checking..." } else { "Connect" };
            if let Some(idx) = buttons_row_prepared(
                ui,
                theme,
                "lastfm:form_actions",
                i18n::t(title),
                "",
                &specs,
                true,
            ) {
                if app.ui.settings_lastfm_editing && idx == 0 {
                    do_cancel = true;
                } else {
                    do_connect = true;
                }
            }
        });
    }
    if do_cancel {
        app.ui.settings_lastfm_editing = false;
        clear_scope_note(app, NoteScope::LastFm);
        set_temp_string(ui, "settings.lastfm.key", String::new());
    }
    if do_connect {
        let u = user.trim().to_string();
        let k = key.trim().to_string();
        if !u.is_empty() && (configured || !k.is_empty()) {
            app.cfg.lastfm_username = u;
            if !k.is_empty() {
                app.secrets
                    .entry("_app".to_string())
                    .or_default()
                    .lastfm_api_key = k;
            }
            app.ui.settings_lastfm_editing = true;
            dirty = true;
            app.ping_lastfm();
        }
    }
    dirty
}

// ---------------------------------------------------------------------------
// Discord RPC
// ---------------------------------------------------------------------------

fn pane_discord(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Discord RPC", theme);
    let footer = if !app.cfg.discord_enabled {
        "Incognito Mode is on, so Discord RPC stays hidden."
    } else {
        "Show the track you're listening to in Discord."
    };
    card_section(ui, theme, Some("Discord RPC"), Some(footer), |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "discord:enabled",
            "Enable Discord RPC",
            "",
            app.cfg.discord_rpc_enabled,
            true,
        ) {
            app.cfg.discord_rpc_enabled = !app.cfg.discord_rpc_enabled;
            dirty = true;
        }
    });
    dirty
}

// ---------------------------------------------------------------------------
// Release Radar
// ---------------------------------------------------------------------------

fn pane_radar(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Release Radar", theme);
    card_section(
        ui,
        theme,
        None,
        Some(
            "New releases from the artists you play most, found in Deezer's public catalogue. Only artist names are sent.",
        ),
        |ui| {
            if row_toggle_tr(
                ui,
                theme,
                "radar:enabled",
                "Enable Radar",
                "",
                app.cfg.radar_enabled,
                true,
            ) {
                app.cfg.radar_enabled = !app.cfg.radar_enabled;
                dirty = true;
            }
        },
    );

    let unfollowed = app.radar_unfollowed.clone();
    if !unfollowed.is_empty() {
        let mut follow: Option<(String, String)> = None;
        card_section(
            ui,
            theme,
            Some("Unfollowed Artists"),
            Some("Their new releases come back to the radar at its next daily pass."),
            |ui| {
                for (i, artist) in unfollowed.iter().enumerate() {
                    let last = i + 1 == unfollowed.len();
                    if let Some(0) = buttons_row_prepared(
                        ui,
                        theme,
                        &format!("radar:unfollowed:{}:{}", i, artist.id),
                        &artist.name,
                        "",
                        &[BtnSpec {
                            label: "Follow",
                            kind: BtnKind::Secondary,
                            enabled: true,
                        }],
                        last,
                    ) {
                        follow = Some((artist.id.clone(), artist.name.clone()));
                    }
                }
            },
        );
        if let Some((id, name)) = follow {
            app.radar_follow_artist(&id, &name);
        }
    }
    dirty
}

// ---------------------------------------------------------------------------
// Appearance
// ---------------------------------------------------------------------------

fn pane_appearance(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Appearance", theme);

    let current_accent = app.cfg.accent.clone();
    card_section(ui, theme, Some("Accent"), None, |ui| {
        let w = ui.available_width().max(120.0);
        let slot = 34.0_f32;
        let gap = 10.0_f32;
        let per_row = (((w - 28.0 + gap) / (slot + gap)).floor() as usize).max(1);
        let rows = (ACCENT_PRESETS.len() + per_row - 1) / per_row;
        let row_gap = 6.0_f32;
        let content_h = rows as f32 * slot + rows.saturating_sub(1) as f32 * row_gap;
        let (_, area) = ui.allocate_space(Vec2::new(w, content_h + 24.0));
        let mut picked: Option<String> = None;
        let p = ui.painter().clone();
        for (i, (name, hex)) in ACCENT_PRESETS.iter().enumerate() {
            let col = i % per_row;
            let row = i / per_row;
            let slot_r = Rect::from_min_size(
                Pos2::new(
                    area.left() + 14.0 + col as f32 * (slot + gap),
                    area.top() + 12.0 + row as f32 * (slot + row_gap),
                ),
                Vec2::splat(slot),
            );
            let resp = ui
                .interact(
                    slot_r,
                    ui.make_persistent_id(("settings_accent", i)),
                    Sense::click(),
                )
                .on_hover_text(i18n::t(name));
            if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let (ar, ag, ab) = theme::parse_accent(hex);
            let swatch = Color32::from_rgb(
                (ar * 255.0).round() as u8,
                (ag * 255.0).round() as u8,
                (ab * 255.0).round() as u8,
            );
            let center = Pos2::new(slot_r.center().x, slot_r.center().y);
            p.circle_filled(center, 13.0, swatch);
            if current_accent.eq_ignore_ascii_case(hex) {
                p.circle_stroke(center, 15.75, Stroke::new(2.5_f32, theme.text));
            } else {
                let ht = theme::animate_hover(ui.ctx(), resp.id, resp.hovered());
                if ht > 0.001 {
                    p.circle_stroke(
                        center,
                        15.75,
                        Stroke::new(1.5_f32, surface(theme, (0x40 as f32 * ht).round() as u8)),
                    );
                }
            }
            if resp.clicked() {
                picked = Some((*hex).to_string());
            }
        }
        if let Some(hex) = picked {
            if !current_accent.eq_ignore_ascii_case(&hex) {
                app.cfg.accent = hex;
                dirty = true;
            }
        }
    });

    card_section(ui, theme, Some("Appearance"), None, |ui| {
        let cur_theme = {
            let s = app.cfg.appearance.trim().to_ascii_lowercase();
            if s.is_empty() { "dark".to_string() } else { s }
        };
        let theme_opts = [("system", "System"), ("light", "Light"), ("dark", "Dark")];
        if let Some(v) = row_chips_tr(
            ui,
            theme,
            "appearance:theme",
            "Theme",
            "",
            &theme_opts,
            &cur_theme,
            false,
        ) {
            if cur_theme != v {
                app.cfg.appearance = v;
                dirty = true;
            }
        }
        let cur_cover = app.cfg.cover_size.trim().to_ascii_lowercase();
        let cover_opts = [("small", "Small"), ("medium", "Medium"), ("large", "Large")];
        if let Some(v) = row_chips_tr(
            ui,
            theme,
            "appearance:cover",
            "Cover Size",
            "",
            &cover_opts,
            &cur_cover,
            false,
        ) {
            if cur_cover != v {
                app.cfg.cover_size = v;
                dirty = true;
            }
        }
        let cur_lang = match app.cfg.language.trim().to_ascii_lowercase().as_str() {
            "ru" => "ru",
            "en" => "en",
            _ => "system",
        };
        let lang_opts = [
            ("system", "System default"),
            ("en", "English"),
            ("ru", "Русский"),
        ];
        if let Some(v) = row_chips_tr(
            ui,
            theme,
            "appearance:language",
            "Language",
            "",
            &lang_opts,
            cur_lang,
            false,
        ) {
            if cur_lang != v {
                app.cfg.language = if v == "system" { "system".into() } else { v };
                i18n::init(&app.cfg.language);
                app.on_language_changed();
                dirty = true;
            }
        }
        #[cfg(target_os = "linux")]
        let has_mac_bar = true;
        #[cfg(not(target_os = "linux"))]
        let has_mac_bar = false;
        if row_toggle_tr(
            ui,
            theme,
            "appearance:startup_anim",
            "Startup Animation",
            "Show the Aurora launch animation when the app opens",
            app.cfg.startup_animation_enabled,
            !has_mac_bar,
        ) {
            app.cfg.startup_animation_enabled = !app.cfg.startup_animation_enabled;
            dirty = true;
        }
        #[cfg(target_os = "linux")]
        if row_toggle_tr(
            ui,
            theme,
            "appearance:mac_titlebar",
            "macOS-Style Title Bar",
            "Use a custom MacOS stylized window bar on Linux",
            app.cfg.mac_titlebar,
            true,
        ) {
            app.cfg.mac_titlebar = !app.cfg.mac_titlebar;
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Decorations(!app.cfg.mac_titlebar));
            dirty = true;
        }
    });

    dirty
}

// ---------------------------------------------------------------------------
// Lyrics Translation
// ---------------------------------------------------------------------------

fn pane_translation(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Lyrics Translation", theme);

    // Hero header, centred like the Form header row on Mac.
    {
        let w = ui.available_width().max(200.0);
        let title_font = widgets::medium_font(18.0);
        let title_text = i18n::t("Every Line, Understood");
        let title_lh = line_height(ui, &title_font);
        let desc_text = i18n::t(
            "Gemini reads the whole song before translating it, so the meaning comes through: idioms, double negatives, slang and creoles. Each translation sits under its sung line.",
        );
        let desc_font = widgets::font(14.0);
        let desc_w = w.min(430.0).max(120.0);
        let desc_galley =
            ui.painter()
                .layout(desc_text.to_string(), desc_font, theme.text_dim, desc_w);
        let total_h = 64.0 + 10.0 + title_lh + 6.0 + desc_galley.size().y;
        let (_, area) = ui.allocate_space(Vec2::new(w, total_h));
        let icon_r = Rect::from_min_size(
            Pos2::new(area.center().x - 32.0, area.top()),
            Vec2::splat(64.0),
        );
        let top_col = theme::lerp_color(theme.accent, Color32::WHITE, 0.22);
        theme::rounded_gradient_mesh(ui.painter(), icon_r, [16.0; 4], top_col, theme.accent);
        widgets::paint_icon_centered(
            ui,
            &mut app.images,
            icon_r,
            "translate",
            30.0,
            IconColor::Custom(Color32::WHITE),
        );
        let ty = icon_r.bottom() + 10.0;
        widgets::paint_text(
            ui,
            Rect::from_min_size(Pos2::new(area.left(), ty), Vec2::new(w, title_lh)),
            title_text,
            title_font,
            theme.text,
            Align2::CENTER_CENTER,
            true,
        );
        let dy = ty + title_lh + 6.0;
        let desc_rect = Rect::from_min_size(
            Pos2::new(area.left(), dy),
            Vec2::new(w, desc_galley.size().y),
        );
        let p = ui.painter().with_clip_rect(desc_rect.expand(2.0));
        p.galley(
            Pos2::new(area.center().x - desc_galley.size().x / 2.0, dy),
            desc_galley,
            theme.text_dim,
        );
        vspace(ui, 22.0);
    }

    let has_key = app
        .secrets
        .get("_app")
        .map(|s| !s.gemini_api_key.trim().is_empty())
        .unwrap_or(false);

    if has_key {
        let mut check_key = false;
        let mut remove_key = false;
        let status = if app.note_scope == NoteScope::Gemini && !app.note.trim().is_empty() {
            Some((
                app.note.trim().to_string(),
                scoped_note_color(theme, app.note_level),
                app.note_level == NoteLevel::Info,
            ))
        } else {
            None
        };
        let (status_text, status_color, checking) = match status.clone() {
            Some((t, c, info)) => (t, c, info),
            None => (i18n::t("Key saved").to_string(), theme.text, false),
        };
        card_section(
            ui,
            theme,
            Some("Gemini"),
            Some("Press the translate button beside the lyrics to translate a song."),
            |ui| {
                let icon = if checking { "sparkle" } else { "key" };
                info_row(
                    ui,
                    theme,
                    &mut app.images,
                    Some(icon),
                    &status_text,
                    status_color,
                    false,
                    false,
                );
                if action_row(
                    ui,
                    theme,
                    "translation:check_key",
                    "Check the Key",
                    theme.accent,
                    !checking && !app.cfg.offline_mode,
                    false,
                    false,
                ) {
                    check_key = true;
                }
                if action_row(
                    ui,
                    theme,
                    "translation:remove_key",
                    "Remove the Key",
                    destructive_color(theme),
                    true,
                    true,
                    false,
                ) {
                    remove_key = true;
                }
            },
        );
        if check_key {
            app.ping_gemini();
        }
        if remove_key {
            if let Some(s) = app.secrets.get_mut("_app") {
                s.gemini_api_key.clear();
            }
            clear_scope_note(app, NoteScope::Gemini);
            dirty = true;
        }
    } else {
        let mut key = temp_string(ui, "settings.gemini.key");
        let mut do_save = false;
        {
            card_section(
                ui,
                theme,
                Some("Set Up — Free, About a Minute"),
                Some("A Google account is all it takes: no card, no subscription."),
                |ui| {
                    let _ = step_link_row(
                        ui,
                        theme,
                        "translation:step1",
                        "1",
                        "Open Google AI Studio",
                        "https://aistudio.google.com/apikey",
                        false,
                    );
                    let _ = step_text_row(
                        ui,
                        theme,
                        "2",
                        "Sign in, click Create API key, then copy it.",
                        false,
                    );
                    let mut changed = false;
                    let _ = step_field_row(
                        ui,
                        theme,
                        "translation:step3",
                        "3",
                        &mut key,
                        "Paste the key",
                        true,
                        &mut changed,
                    );
                    if changed {
                        set_temp_string(ui, "settings.gemini.key", key.clone());
                    }
                    if action_row(
                        ui,
                        theme,
                        "translation:save_key",
                        "Save the Key",
                        theme.accent,
                        !key.trim().is_empty(),
                        true,
                        false,
                    ) {
                        do_save = true;
                    }
                },
            );
        }
        if do_save {
            let k = key.trim().to_string();
            if !k.is_empty() {
                app.secrets
                    .entry("_app".to_string())
                    .or_default()
                    .gemini_api_key = k;
                set_temp_string(ui, "settings.gemini.key", String::new());
                dirty = true;
                app.ping_gemini();
            }
        }
    }

    card_section(
        ui,
        theme,
        Some("Translated Into"),
        Some("Songs already in it aren't translated."),
        |ui| {
            let language_label = crate::translation::target_language_label();
            row_value(ui, theme, "Language", &language_label, true);
        },
    );

    card_section(
        ui,
        theme,
        Some("Privacy"),
        Some("On Google's free tier, what you send may be used to improve Google's products."),
        |ui| {
            info_row(
                ui,
                theme,
                &mut app.images,
                Some("lyrics"),
                "Only the lyrics you translate go to Google, with the song's title and artist.",
                theme.text,
                true,
                false,
            );
            info_row(
                ui,
                theme,
                &mut app.images,
                Some("download"),
                "A song translated once is kept and comes back offline.",
                theme.text,
                true,
                false,
            );
            info_row(
                ui,
                theme,
                &mut app.images,
                Some("key"),
                "The key stays in your system keychain or secrets store.",
                theme.text,
                true,
                true,
            );
        },
    );

    dirty
}

fn step_badge(ui: &Ui, p: &egui::Painter, rect: Rect, num: &str, theme: &Theme) {
    p.circle_filled(
        rect.center(),
        rect.width().min(rect.height()) * 0.5,
        theme::with_alpha(theme.accent, 0x26),
    );
    widgets::paint_text(
        ui,
        rect,
        num,
        widgets::bold_font(12.0),
        theme.accent,
        Align2::CENTER_CENTER,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn step_link_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    num: &str,
    label: &str,
    url: &str,
    last: bool,
) -> bool {
    let w = ui.available_width().max(120.0);
    let font = widgets::medium_font(14.0);
    let lh = line_height(ui, &font);
    let row_h = lh.max(24.0) + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let resp = ui.interact(
        r,
        ui.make_persistent_id(("settings_step_link", key)),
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
    let badge = Rect::from_min_size(
        Pos2::new(r.left() + ROW_PAD_X, r.center().y - 11.0),
        Vec2::splat(22.0),
    );
    step_badge(ui, ui.painter(), badge, num, theme);
    widgets::paint_text(
        ui,
        Rect::from_min_max(
            Pos2::new(badge.right() + 12.0, r.top()),
            Pos2::new(r.right() - ROW_PAD_X - 24.0, r.bottom()),
        ),
        i18n::t(label),
        font,
        theme.text,
        Align2::LEFT_CENTER,
        true,
    );
    let ar = Rect::from_center_size(
        Pos2::new(r.right() - ROW_PAD_X - 8.0, r.center().y),
        Vec2::splat(13.0),
    );
    draw_arrow_up_right_local(ui.painter(), ar, theme.text_dim);
    if resp.clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
    if !last {
        row_separator_local(ui, theme, w);
    }
    resp.clicked()
}

fn draw_arrow_up_right_local(p: &egui::Painter, r: Rect, color: Color32) {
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

fn row_separator_local(ui: &mut Ui, theme: &Theme, width: f32) {
    let (_, r) = ui.allocate_space(Vec2::new(width, 1.0));
    ui.painter().rect_filled(
        Rect::from_min_max(
            Pos2::new(r.left() + ROW_PAD_X, r.top()),
            Pos2::new(r.right(), r.bottom()),
        ),
        0.0,
        surface(theme, 0x0F),
    );
}

fn step_text_row(ui: &mut Ui, theme: &Theme, num: &str, text: &str, last: bool) -> bool {
    let w = ui.available_width().max(120.0);
    let font = widgets::font(14.0);
    let lh = line_height(ui, &font);
    let wrap_w = (w - ROW_PAD_X * 2.0 - 22.0 - 12.0).max(40.0);
    let galley = ui
        .painter()
        .layout(i18n::t(text).to_string(), font, theme.text, wrap_w);
    let text_h = galley.size().y.max(lh);
    let row_h = text_h.max(24.0) + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let badge = Rect::from_min_size(
        Pos2::new(
            r.left() + ROW_PAD_X,
            r.top() + ROW_PAD_Y + (lh - 22.0).max(0.0) / 2.0,
        ),
        Vec2::splat(22.0),
    );
    step_badge(ui, ui.painter(), badge, num, theme);
    let p = ui.painter().with_clip_rect(r.expand(2.0));
    p.galley(
        Pos2::new(badge.right() + 12.0, r.top() + ROW_PAD_Y),
        galley,
        theme.text,
    );
    if !last {
        row_separator_local(ui, theme, w);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn step_field_row(
    ui: &mut Ui,
    theme: &Theme,
    key: &str,
    num: &str,
    value: &mut String,
    hint: &str,
    password: bool,
    changed_out: &mut bool,
) -> bool {
    let w = ui.available_width().max(120.0);
    let row_h = FIELD_H + ROW_PAD_Y * 2.0;
    let (_, r) = ui.allocate_space(Vec2::new(w, row_h));
    let badge = Rect::from_min_size(
        Pos2::new(r.left() + ROW_PAD_X, r.center().y - 11.0),
        Vec2::splat(22.0),
    );
    step_badge(ui, ui.painter(), badge, num, theme);
    let field_r = Rect::from_min_max(
        Pos2::new(badge.right() + 12.0, r.center().y - FIELD_H / 2.0),
        Pos2::new(r.right() - ROW_PAD_X, r.center().y + FIELD_H / 2.0),
    );
    let id = ui.make_persistent_id(("settings_step_field", key));
    let resp = field_control(ui, field_r, id, value, i18n::t(hint), password, theme);
    if resp.changed() {
        *changed_out = true;
    }
    row_separator_local(ui, theme, w);
    false
}

// ---------------------------------------------------------------------------
// Developer
// ---------------------------------------------------------------------------

fn pane_developer(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    let mut dirty = false;
    pane_heading(ui, "Developer", theme);

    card_section(ui, theme, None, None, |ui| {
        if row_toggle_tr(
            ui,
            theme,
            "dev:beta",
            "Developer Options",
            "",
            app.cfg.beta_features_enabled,
            false,
        ) {
            app.cfg.beta_features_enabled = !app.cfg.beta_features_enabled;
            dirty = true;
        }
        if row_toggle_tr(
            ui,
            theme,
            "dev:debug_overlay",
            "Enable Debug Overlay",
            "",
            app.cfg.debug_overlay_enabled,
            true,
        ) {
            app.cfg.debug_overlay_enabled = !app.cfg.debug_overlay_enabled;
            app.sync_debug_hud();
            dirty = true;
        }
    });

    let port_default = if app.cfg.external_service_port > 0 {
        app.cfg.external_service_port
    } else {
        5030
    };
    {
        card_section(ui, theme, Some("slskd Connection"), None, |ui| {
            if row_field_tr(
                ui,
                theme,
                "dev:slskd_host",
                "Host",
                "",
                &mut app.cfg.external_service_url,
                "IP address",
                false,
                220.0,
                false,
            ) {
                dirty = true;
            }
            prefill_temp(
                app,
                ui,
                "slskd_port",
                "settings.slskd.port",
                &port_default.to_string(),
            );
            let mut port_s = temp_string(ui, "settings.slskd.port");
            if row_field_tr(
                ui,
                theme,
                "dev:slskd_port",
                "Port",
                "",
                &mut port_s,
                "Port",
                false,
                90.0,
                false,
            ) {
                set_temp_string(ui, "settings.slskd.port", port_s.clone());
                if let Ok(p) = port_s.trim().parse::<i32>() {
                    if p > 0 && p <= 65535 {
                        app.cfg.external_service_port = p;
                        dirty = true;
                    }
                }
            }
            if row_field_tr(
                ui,
                theme,
                "dev:slskd_user",
                "Username",
                "",
                &mut app.cfg.slskd_username,
                "slskd",
                false,
                220.0,
                false,
            ) {
                dirty = true;
            }
            let mut pass = app
                .secrets
                .entry("_app".to_string())
                .or_default()
                .slskd_password
                .clone();
            if row_field_tr(
                ui,
                theme,
                "dev:slskd_pass",
                "Password",
                "slskd's own web sign-in, not your Soulseek account.",
                &mut pass,
                "Password",
                true,
                220.0,
                true,
            ) {
                app.secrets
                    .entry("_app".to_string())
                    .or_default()
                    .slskd_password = pass;
                dirty = true;
            }
        });
    }

    if app.cfg.beta_features_enabled {
        let logs: Vec<(String, String)> = app
            .logs
            .iter()
            .rev()
            .map(|e| (e.time.clone(), e.message.clone()))
            .collect();
        let has_logs = !logs.is_empty();
        let mut copy_all = false;
        let mut clear_all = false;
        let footer_note = if app.ui.settings_copied {
            Some(("Logs copied", OK_COLOR))
        } else {
            None
        };
        {
            let footer = footer_note.map(|(t, c)| FooterNote {
                text: t,
                color: c,
                translate: true,
            });
            card_section_with(ui, theme, Some("View Logs"), footer, |ui| {
                let w = ui.available_width().max(160.0);
                let log_h = 240.0_f32;
                let (_, area) = ui.allocate_space(Vec2::new(w, log_h));
                let inner = Rect::from_min_max(
                    Pos2::new(area.left() + 14.0, area.top() + 14.0),
                    Pos2::new(area.right() - 14.0, area.bottom() - 14.0),
                );
                if logs.is_empty() {
                    widgets::paint_text(
                        ui,
                        inner,
                        i18n::t("No logs yet"),
                        widgets::font(14.0),
                        theme.text_dim,
                        Align2::LEFT_TOP,
                        true,
                    );
                } else {
                    in_clip(ui, inner, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("settings:dev:logs")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                let cw = ui.available_width().max(60.0);
                                for (time, msg) in &logs {
                                    let (_, tr) = ui.allocate_space(Vec2::new(cw, 14.0));
                                    widgets::paint_text(
                                        ui,
                                        tr,
                                        time,
                                        widgets::font(11.0),
                                        theme.text_dim,
                                        Align2::LEFT_CENTER,
                                        true,
                                    );
                                    let (_, mr) = ui.allocate_space(Vec2::new(cw, 17.0));
                                    widgets::paint_text(
                                        ui,
                                        mr,
                                        msg,
                                        FontId::monospace(12.0),
                                        theme.text,
                                        Align2::LEFT_CENTER,
                                        true,
                                    );
                                    ui.allocate_space(Vec2::new(cw, 7.0));
                                }
                            });
                    });
                }
                card_separator(ui, theme);
                let button_h = BTN_H;
                let bar_h = button_h + 20.0;
                let (_, bar) = ui.allocate_space(Vec2::new(w, bar_h));
                let copy_w = button_width(ui, "Copy All");
                let clear_w = button_width(ui, "Clear Logs");
                let copy_r = Rect::from_min_size(
                    Pos2::new(bar.left() + 14.0, bar.center().y - button_h / 2.0),
                    Vec2::new(copy_w, button_h),
                );
                let clear_r = Rect::from_min_size(
                    Pos2::new(
                        bar.right() - 14.0 - clear_w,
                        bar.center().y - button_h / 2.0,
                    ),
                    Vec2::new(clear_w, button_h),
                );
                if draw_button(
                    ui,
                    theme,
                    copy_r,
                    "dev:logs:copy",
                    "Copy All",
                    BtnKind::Secondary,
                    has_logs,
                ) {
                    copy_all = true;
                }
                if draw_button(
                    ui,
                    theme,
                    clear_r,
                    "dev:logs:clear",
                    "Clear Logs",
                    BtnKind::Destructive,
                    has_logs,
                ) {
                    clear_all = true;
                }
            });
        }
        if copy_all {
            let joined = logs
                .iter()
                .map(|(t, m)| format!("{} {}", t, m))
                .collect::<Vec<_>>()
                .join("\n");
            ui.ctx().copy_text(joined);
            app.ui.settings_copied = true;
        }
        if clear_all {
            app.logs.clear();
            app.set_note(String::new());
            app.ui.settings_copied = false;
        }
    }

    dirty
}

// ---------------------------------------------------------------------------
// About
// ---------------------------------------------------------------------------

fn pane_about(app: &mut App, ui: &mut Ui, theme: &Theme) -> bool {
    pane_heading(ui, "About", theme);

    let copied_id = egui::Id::new("settings_about_copied_at");
    let now = ui.input(|i| i.time);
    let copied_at = ui.data(|d| d.get_temp::<f64>(copied_id)).unwrap_or(-1.0);
    let show_copied = now - copied_at < 2.0;
    if show_copied {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }

    let mut copy_version = false;
    let mut check_updates = false;
    let checking = app.ui.about_update_checking;
    let downloading = app.update_downloading;
    let update_status = app.ui.about_update_status.clone();
    let update_error = app.ui.about_update_status_error;
    let update_detail = if checking {
        i18n::t("Checking for updates...").to_string()
    } else if downloading {
        i18n::t("Downloading update...").to_string()
    } else {
        String::new()
    };
    let update_footer: Option<(String, Color32)> = if !update_status.trim().is_empty() {
        Some((
            update_status.trim().to_string(),
            if update_error { WARN_COLOR } else { OK_COLOR },
        ))
    } else if show_copied {
        Some((i18n::t("Version copied").to_string(), OK_COLOR))
    } else {
        None
    };
    {
        let footer = update_footer.as_ref().map(|(t, c)| FooterNote {
            text: t.as_str(),
            color: *c,
            translate: false,
        });
        card_section_with(ui, theme, None, footer, |ui| {
            let copy_w = 24.0_f32;
            let title = i18n::t("Your music. Your server.");
            let detail = i18n::tf("Version {}", &[APP_VERSION]);
            let version_row = row_prepared_mixed(
                ui,
                theme,
                title,
                &detail,
                false,
                Vec2::new(copy_w, copy_w),
                |ui, rect| {
                    plain_icon_button(
                        ui,
                        theme,
                        &mut app.images,
                        rect,
                        "about:copy_version",
                        "copy",
                        14.0,
                        true,
                    )
                },
            );
            if version_row {
                copy_version = true;
            }
            info_row(
                ui,
                theme,
                &mut app.images,
                None,
                "Aurora. Based on Aura.",
                theme.text,
                true,
                false,
            );
            info_row(
                ui,
                theme,
                &mut app.images,
                None,
                "Unofficial cross-platform Rust port of Aura by adrbn.",
                theme.text_dim,
                true,
                false,
            );
            if let Some(0) = buttons_row_prepared(
                ui,
                theme,
                "about:updates",
                i18n::t("Updates"),
                &update_detail,
                &[BtnSpec {
                    label: if checking {
                        "Checking..."
                    } else {
                        "Check for updates"
                    },
                    kind: BtnKind::Secondary,
                    enabled: !checking && !downloading,
                }],
                true,
            ) {
                check_updates = true;
            }
        });
    }
    if copy_version {
        ui.ctx().copy_text(format!("Aurora {}", APP_VERSION));
        ui.data_mut(|d| d.insert_temp(copied_id, now));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
    if check_updates {
        app.start_update_check();
    }

    let songs = app.library.song_count();
    let albums = app.library.album_count();
    let artists = app.library.artist_count();
    let playlists = app.playlists.len();
    card_section(ui, theme, Some("Server Statistics"), None, |ui| {
        row_value(ui, theme, "Songs", &songs.to_string(), false);
        row_value(ui, theme, "Albums", &albums.to_string(), false);
        row_value(ui, theme, "Artists", &artists.to_string(), false);
        row_value(ui, theme, "Playlists", &playlists.to_string(), true);
    });

    card_section(ui, theme, None, None, |ui| {
        link_row(
            ui,
            theme,
            "about:source",
            "Source & updates",
            "https://github.com/noanGit/aurora-rs",
            false,
        );
        link_row(
            ui,
            theme,
            "about:privacy",
            "Privacy Policy",
            "https://github.com/noanGit/aurora-rs/blob/aurora/PRIVACY.md",
            false,
        );
        link_row(
            ui,
            theme,
            "about:official",
            "Official Aura app",
            "https://github.com/adrbn/aura",
            true,
        );
    });

    let confirming = app.ui.settings_logout_confirm;
    let label = if confirming {
        "Confirm Log Out?"
    } else {
        "Log Out"
    };
    let mut do_logout = false;
    card_section(ui, theme, None, None, |ui| {
        if let Some(0) = buttons_row_tr(
            ui,
            theme,
            "about:logout",
            "Log Out",
            "",
            &[BtnSpec {
                label,
                kind: BtnKind::Destructive,
                enabled: true,
            }],
            true,
        ) {
            do_logout = true;
        }
    });
    if do_logout {
        if confirming {
            app.ui.settings_logout_confirm = false;
            app.logout();
        } else {
            app.ui.settings_logout_confirm = true;
        }
    }
    false
}

/// Row helper for a title with a localized detail string supplied already; used
/// by the About version row where the version is dynamic.
fn row_prepared_mixed<R>(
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
