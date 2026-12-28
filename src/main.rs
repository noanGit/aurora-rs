#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod api;
mod app;
mod assets {
    include!(concat!(env!("OUT_DIR"), "/assets_gen.rs"));
}
mod audio;
mod chrome;
mod config;
mod diag;
mod discord;
mod discover;
mod i18n;
mod i18n_data;
mod images;
mod lyrics;
mod model;
mod mpris;
mod overlays;
mod pages_library;
mod platform;
mod pages_special;
mod splash;
mod state;
mod theme;
mod titlebar;
mod translation;
mod updater;
mod widgets;
mod window_geometry;

use std::sync::Arc;

use eframe::egui;
use model::Paths;

fn window_icon() -> Option<Arc<egui::IconData>> {
    let bytes = assets::asset_bytes("appicon/aurora_256.png")?;
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some(Arc::new(egui::IconData { rgba: img.into_raw(), width: w, height: h }))
}

fn main() -> eframe::Result {
    let paths = Paths::default_paths();
    paths.ensure();
    let mut cfg = config::load_config(&paths);
    let initial_zoom = cfg.zoom_factor;
    let mode = window_geometry::normalize_window_mode(&cfg.window_mode);
    let work_areas = window_geometry::detect_work_areas();
    let geometry = window_geometry::restore_geometry(&cfg, &work_areas);
    geometry.apply_to_config(&mut cfg);
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([geometry.width as f32, geometry.height as f32])
        .with_min_inner_size([
            window_geometry::MIN_WINDOW_WIDTH as f32,
            window_geometry::MIN_WINDOW_HEIGHT as f32,
        ])
        .with_maximized(mode == "maximized")
        .with_fullscreen(mode == "fullscreen")
        .with_app_id(model::APP_ID)
        .with_title(model::APP_NAME);
    if let (Some(x), Some(y)) = (geometry.x, geometry.y) {
        viewport = viewport.with_position([x as f32, y as f32]);
    }
    #[cfg(target_os = "linux")]
    {
        // Custom macOS-style title bar hides native decorations; disabling it
        // restores the desktop's native window chrome.
        viewport = viewport.with_decorations(!cfg.mac_titlebar);
    }
    if let Some(icon) = window_icon() { viewport = viewport.with_icon(icon); }

    let mut wgpu_cfg = eframe::egui_wgpu::WgpuConfiguration::default();
    // Explicit FIFO avoids AutoVsync selecting FifoRelaxed, and a single
    // queued frame keeps input/presentation latency low.
    wgpu_cfg.present_mode = eframe::wgpu::PresentMode::Fifo;
    wgpu_cfg.desired_maximum_frame_latency = Some(1);
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_cfg.wgpu_setup {
        // Use Vulkan on every platform, including Windows, so rendering and
        // presentation never fall back to DirectX/DX12.
        setup.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN;
        setup.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
    }
    // egui-wgpu's default only skips the frame, so an outdated swapchain stays
    // outdated and the app spins without ever presenting. Rebuild it instead.
    wgpu_cfg.on_surface_error = Arc::new(|err| match err {
        eframe::wgpu::SurfaceError::Outdated | eframe::wgpu::SurfaceError::Lost => {
            eframe::egui_wgpu::SurfaceErrorAction::RecreateSurface
        }
        _ => eframe::egui_wgpu::SurfaceErrorAction::SkipFrame,
    });
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: wgpu_cfg,
        ..Default::default()
    };
    eframe::run_native(
        model::APP_ID,
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "windows")]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = cc.window_handle() {
                    if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                        platform::skip_move_repaints(win32.hwnd.get());
                    }
                }
            }
            theme::install_fonts(&cc.egui_ctx);
            // Restore the user's saved egui zoom factor before the first pass.
            cc.egui_ctx.options_mut(|o| o.zoom_factor = initial_zoom);
            Ok(Box::new(state::App::new(paths, cfg)))
        }),
    )
}
