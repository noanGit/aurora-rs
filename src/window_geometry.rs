//! Window geometry persistence helpers.
//!
//! Geometry is stored in native logical pixels (physical pixels divided by the
//! monitor scale factor), independent of egui's zoom factor. At startup eframe
//! creates the winit window while egui's zoom factor is still 1.0, and the
//! saved UI zoom is restored right afterwards, so keeping zoom out of the
//! saved geometry avoids shrinking/growing the window when zoom changes.
//!
//! Saved positions and sizes are validated against the available monitor work
//! areas before the window is created so a stale monitor layout can never put
//! the window completely off-screen.

use crate::model::Config;

pub const MIN_WINDOW_WIDTH: i32 = 800;
pub const MIN_WINDOW_HEIGHT: i32 = 600;
pub const DEFAULT_WINDOW_WIDTH: i32 = 1440;
pub const DEFAULT_WINDOW_HEIGHT: i32 = 900;
/// Hard upper bound for saved geometry; absurd values are ignored/replaced.
pub const MAX_WINDOW_DIMENSION: i32 = 16384;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkArea {
    /// Native logical pixels (physical pixels divided by monitor scale).
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowGeometry {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: i32,
    pub height: i32,
}

impl WindowGeometry {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            x: cfg.window_x,
            y: cfg.window_y,
            width: cfg.window_width,
            height: cfg.window_height,
        }
    }

    pub fn apply_to_config(self, cfg: &mut Config) {
        cfg.window_x = self.x;
        cfg.window_y = self.y;
        cfg.window_width = self.width;
        cfg.window_height = self.height;
    }
}

pub fn normalize_window_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "maximized" => "maximized",
        "fullscreen" => "fullscreen",
        _ => "windowed",
    }
}

fn valid_work_areas(work_areas: &[WorkArea]) -> Vec<WorkArea> {
    work_areas
        .iter()
        .copied()
        .filter(|a| {
            a.x.is_finite()
                && a.y.is_finite()
                && a.width.is_finite()
                && a.height.is_finite()
                && a.width > 1.0
                && a.height > 1.0
        })
        .collect()
}

fn overlap_area(rect: (f32, f32, f32, f32), area: WorkArea) -> f32 {
    let (x, y, w, h) = rect;
    let left = x.max(area.x);
    let top = y.max(area.y);
    let right = (x + w).min(area.x + area.width);
    let bottom = (y + h).min(area.y + area.height);
    (right - left).max(0.0) * (bottom - top).max(0.0)
}

fn distance_sq_to_area(rect: (f32, f32, f32, f32), area: WorkArea) -> f32 {
    let (x, y, w, h) = rect;
    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    let dx = if cx < area.x {
        area.x - cx
    } else if cx > area.x + area.width {
        cx - (area.x + area.width)
    } else {
        0.0
    };
    let dy = if cy < area.y {
        area.y - cy
    } else if cy > area.y + area.height {
        cy - (area.y + area.height)
    } else {
        0.0
    };
    dx * dx + dy * dy
}

/// Clamp saved geometry into an available monitor work area, clamping the
/// window size to the chosen monitor as well. When no position is saved, or
/// all monitors are unknown, the result still has a sane size and an optional
/// centered position.
pub fn clamp_geometry(geometry: WindowGeometry, work_areas: &[WorkArea]) -> WindowGeometry {
    let mut width = if geometry.width > 0 {
        geometry.width
    } else {
        DEFAULT_WINDOW_WIDTH
    };
    let mut height = if geometry.height > 0 {
        geometry.height
    } else {
        DEFAULT_WINDOW_HEIGHT
    };
    width = width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIMENSION);
    height = height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIMENSION);

    let areas = valid_work_areas(work_areas);
    if areas.is_empty() {
        let (x, y) = match (geometry.x, geometry.y) {
            (Some(x), Some(y)) if x.abs() <= MAX_WINDOW_DIMENSION && y.abs() <= MAX_WINDOW_DIMENSION => {
                (Some(x), Some(y))
            }
            _ => (None, None),
        };
        return WindowGeometry { x, y, width, height };
    }

    let saved_pos = match (geometry.x, geometry.y) {
        (Some(x), Some(y)) => Some((x as f32, y as f32)),
        _ => None,
    };

    let chosen = if let Some((x, y)) = saved_pos {
        let rect = (x, y, width as f32, height as f32);
        let mut best = areas[0];
        let mut best_overlap = overlap_area(rect, best);
        let mut best_primary = best.primary;
        for &area in areas.iter().skip(1) {
            let overlap = overlap_area(rect, area);
            if overlap > best_overlap + 0.5
                || ((overlap - best_overlap).abs() <= 0.5 && area.primary && !best_primary)
            {
                best = area;
                best_overlap = overlap;
                best_primary = area.primary;
            }
        }
        if best_overlap > 0.0 {
            best
        } else {
            // The window was on a monitor that is no longer connected (or its
            // position is otherwise stale): use the nearest available monitor.
            let mut nearest = areas[0];
            let mut nearest_dist = distance_sq_to_area(rect, nearest);
            let mut nearest_primary = nearest.primary;
            for &area in areas.iter().skip(1) {
                let dist = distance_sq_to_area(rect, area);
                if dist < nearest_dist - 0.5
                    || ((dist - nearest_dist).abs() <= 0.5 && area.primary && !nearest_primary)
                {
                    nearest = area;
                    nearest_dist = dist;
                    nearest_primary = area.primary;
                }
            }
            nearest
        }
    } else {
        areas
            .iter()
            .copied()
            .find(|a| a.primary)
            .unwrap_or(areas[0])
    };

    let area_width_i = chosen.width.floor().max(1.0) as i32;
    let area_height_i = chosen.height.floor().max(1.0) as i32;
    let min_w = MIN_WINDOW_WIDTH.min(area_width_i);
    let min_h = MIN_WINDOW_HEIGHT.min(area_height_i);
    width = width.clamp(min_w, area_width_i.max(min_w));
    height = height.clamp(min_h, area_height_i.max(min_h));

    let min_x = chosen.x.ceil() as i32;
    let max_x = (chosen.x + chosen.width - width as f32).floor() as i32;
    let min_y = chosen.y.ceil() as i32;
    let max_y = (chosen.y + chosen.height - height as f32).floor() as i32;
    let (x, y) = match saved_pos {
        Some((px, py)) => (
            (px.round() as i32).clamp(min_x, max_x.max(min_x)),
            (py.round() as i32).clamp(min_y, max_y.max(min_y)),
        ),
        None => (
            (chosen.x + (chosen.width - width as f32) / 2.0).round() as i32,
            (chosen.y + (chosen.height - height as f32) / 2.0).round() as i32,
        ),
    };

    WindowGeometry {
        x: Some(x),
        y: Some(y),
        width,
        height,
    }
}

pub fn restore_geometry(cfg: &Config, work_areas: &[WorkArea]) -> WindowGeometry {
    clamp_geometry(WindowGeometry::from_config(cfg), work_areas)
}

/// Query monitor work areas (excluding taskbars/docks where the platform
/// exposes them) in native logical pixels.
#[cfg(target_os = "windows")]
pub fn detect_work_areas() -> Vec<WorkArea> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForMonitor, SetProcessDpiAwareness, SetProcessDpiAwarenessContext,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
        PROCESS_PER_MONITOR_DPI_AWARE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    // Winit enables DPI awareness later when it creates the event loop. Make
    // sure monitor rectangles are queried in physical pixels now, before the
    // per-monitor scale factor converts them back to logical units.
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
            let _ = SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE);
        }
    }

    unsafe extern "system" fn enum_monitor(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> i32 {
        unsafe {
            let areas = &mut *(lparam as *mut Vec<WorkArea>);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let mut dpi_x = 96u32;
                let mut dpi_y = 96u32;
                let scale = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
                    >= 0
                    && dpi_x > 0
                {
                    dpi_x as f32 / 96.0
                } else {
                    1.0
                };
                let rc = info.rcWork;
                let width = (rc.right - rc.left) as f32 / scale;
                let height = (rc.bottom - rc.top) as f32 / scale;
                if width > 1.0 && height > 1.0 {
                    areas.push(WorkArea {
                        x: rc.left as f32 / scale,
                        y: rc.top as f32 / scale,
                        width,
                        height,
                        primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
                    });
                }
            }
        }
        1
    }

    let mut areas = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_monitor),
            (&mut areas as *mut Vec<WorkArea>) as LPARAM,
        );
    }
    areas
}

#[cfg(target_os = "linux")]
fn x11_scale_factor(conn: &impl x11rb::connection::Connection) -> f32 {
    if let Ok(raw) = std::env::var("WINIT_X11_SCALE_FACTOR") {
        if let Ok(scale) = raw.trim().parse::<f64>() {
            if scale.is_finite() && scale > 0.0 && scale <= 20.0 {
                return scale as f32;
            }
        }
    }
    if let Ok(Some(db)) = x11rb::resource_manager::new_from_resource_manager(conn) {
        if let Some(dpi) = db
            .get_string("Xft.dpi", "")
            .and_then(|s| s.trim().parse::<f64>().ok())
        {
            if dpi.is_finite() && dpi > 0.0 {
                let scale = (dpi / 96.0) as f32;
                if scale.is_finite() && scale > 0.0 {
                    return scale;
                }
            }
        }
    }
    1.0
}

#[cfg(target_os = "linux")]
fn x11_work_area(
    conn: &impl x11rb::connection::Connection,
    root: x11rb::protocol::xproto::Window,
) -> Option<(f32, f32, f32, f32)> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

    let atom = conn
        .intern_atom(false, b"_NET_WORKAREA")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, atom, AtomEnum::CARDINAL, 0, 4)
        .ok()?
        .reply()
        .ok()?;
    let values: Vec<u32> = reply.value32()?.take(4).collect();
    if values.len() < 4 || values[2] == 0 || values[3] == 0 {
        return None;
    }
    Some((
        values[0] as f32,
        values[1] as f32,
        values[2] as f32,
        values[3] as f32,
    ))
}

#[cfg(target_os = "linux")]
pub fn detect_work_areas() -> Vec<WorkArea> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::randr::ConnectionExt as _;

    // Wayland does not expose global window positions or monitor work areas;
    // the compositor decides placement, so there is nothing to clamp against.
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("WAYLAND_SOCKET").is_some()
    {
        return Vec::new();
    }

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let root = screen.root;
    let scale = x11_scale_factor(&conn).max(0.01);
    let work_area = x11_work_area(&conn, root);

    let monitors = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.monitors)
        .unwrap_or_default();

    let mut raw: Vec<(f32, f32, f32, f32, bool)> = monitors
        .iter()
        .map(|m| {
            (
                m.x as f32,
                m.y as f32,
                m.width as f32,
                m.height as f32,
                m.primary,
            )
        })
        .collect();
    if raw.is_empty() {
        raw.push((
            0.0,
            0.0,
            screen.width_in_pixels as f32,
            screen.height_in_pixels as f32,
            true,
        ));
    }

    let mut areas = Vec::with_capacity(raw.len());
    for (x, y, w, h, primary) in raw {
        let (x, y, w, h) = if let Some((wx, wy, ww, wh)) = work_area {
            let left = x.max(wx);
            let top = y.max(wy);
            let right = (x + w).min(wx + ww);
            let bottom = (y + h).min(wy + wh);
            if right > left && bottom > top {
                (left, top, right - left, bottom - top)
            } else {
                (x, y, w, h)
            }
        } else {
            (x, y, w, h)
        };
        if w > 1.0 && h > 1.0 {
            areas.push(WorkArea {
                x: x / scale,
                y: y / scale,
                width: w / scale,
                height: h / scale,
                primary,
            });
        }
    }
    areas
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn detect_work_areas() -> Vec<WorkArea> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f32, y: f32, width: f32, height: f32, primary: bool) -> WorkArea {
        WorkArea {
            x,
            y,
            width,
            height,
            primary,
        }
    }

    fn geom(x: Option<i32>, y: Option<i32>, width: i32, height: i32) -> WindowGeometry {
        WindowGeometry {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn preserves_valid_secondary_monitor_geometry() {
        let areas = [
            area(0.0, 0.0, 1920.0, 1040.0, true),
            area(1920.0, 0.0, 2560.0, 1400.0, false),
        ];
        let g = geom(Some(2200), Some(120), 1400, 800);
        assert_eq!(clamp_geometry(g, &areas), g);
    }

    #[test]
    fn clamps_off_screen_position_into_nearest_monitor() {
        let areas = [area(0.0, 0.0, 1920.0, 1040.0, true)];
        let g = geom(Some(5000), Some(900), 1000, 700);
        let out = clamp_geometry(g, &areas);
        assert_eq!(out, geom(Some(920), Some(340), 1000, 700));
    }

    #[test]
    fn clamps_oversized_window_to_work_area() {
        let areas = [area(0.0, 0.0, 1920.0, 1040.0, true)];
        let out = clamp_geometry(geom(Some(100), Some(100), 4000, 3000), &areas);
        assert_eq!(out, geom(Some(0), Some(0), 1920, 1040));
    }

    #[test]
    fn centers_when_position_is_missing() {
        let areas = [area(0.0, 0.0, 1920.0, 1040.0, true)];
        let out = clamp_geometry(geom(None, None, 1200, 800), &areas);
        assert_eq!(out, geom(Some(360), Some(120), 1200, 800));
    }

    #[test]
    fn picks_monitor_with_largest_overlap_when_straddling() {
        let areas = [
            area(0.0, 0.0, 1920.0, 1080.0, true),
            area(1920.0, 0.0, 1920.0, 1080.0, false),
        ];
        let out = clamp_geometry(geom(Some(1850), Some(100), 800, 600), &areas);
        assert_eq!(out, geom(Some(1920), Some(100), 800, 600));
    }

    #[test]
    fn snaps_removed_monitor_geometry_to_remaining_monitor() {
        let areas = [area(0.0, 0.0, 1920.0, 1040.0, true)];
        let out = clamp_geometry(geom(Some(4000), Some(0), 1200, 800), &areas);
        assert_eq!(out, geom(Some(720), Some(0), 1200, 800));
    }

    #[test]
    fn supports_negative_monitor_coordinates() {
        let areas = [
            area(-1920.0, 0.0, 1920.0, 1080.0, false),
            area(0.0, 0.0, 1920.0, 1080.0, true),
        ];
        let g = geom(Some(-1900), Some(50), 1000, 700);
        assert_eq!(clamp_geometry(g, &areas), g);
    }

    #[test]
    fn shrinks_below_min_size_for_tiny_work_area() {
        let areas = [area(0.0, 0.0, 640.0, 480.0, true)];
        let out = clamp_geometry(geom(None, None, 1200, 800), &areas);
        assert_eq!(out, geom(Some(0), Some(0), 640, 480));
    }

    #[test]
    fn empty_work_areas_still_sanitize_size_and_position() {
        let out = clamp_geometry(geom(Some(120), Some(80), 10, 99999), &[]);
        assert_eq!(out, geom(Some(120), Some(80), MIN_WINDOW_WIDTH, MAX_WINDOW_DIMENSION));
        let missing_half = clamp_geometry(geom(Some(120), None, 1200, 700), &[]);
        assert_eq!(missing_half.x, None);
        assert_eq!(missing_half.y, None);
    }

    #[test]
    fn normalizes_window_modes() {
        assert_eq!(normalize_window_mode("Maximized"), "maximized");
        assert_eq!(normalize_window_mode(" fullscreen "), "fullscreen");
        assert_eq!(normalize_window_mode("windowed"), "windowed");
        assert_eq!(normalize_window_mode("minimized"), "windowed");
        assert_eq!(normalize_window_mode("garbage"), "windowed");
    }
}
