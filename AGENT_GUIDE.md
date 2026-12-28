# Aurora development guide

Aurora. Based on Aura. This is an unofficial Rust + egui 0.34 + wgpu (Vulkan) port of the
official Aura project: https://github.com/adrbn/aura

## Architecture

- `src/model.rs` — Subsonic/OpenSubsonic data/config/lyrics/route types.
- `src/state.rs` — `App`, `UiState`, `BackendMsg`, menus, downloads, mixes, Wrapped and history state.
- `src/theme.rs` — theme palette, fonts, background, panels, hover animation helpers.
- `src/images.rs` — cover/icon cache and texture loading.
- `assets/icons` — one white 256 px PNG per icon, resampled and tinted at runtime. After editing an SVG, re-render its PNG: `resvg -w 256 -h 256 heart.svg heart.png`.
- `src/widgets.rs` — shared buttons, sliders, covers, icons, text helpers.
- `src/api.rs` — Subsonic client, stream/download helpers and lyrics API.
- `src/config.rs` — config/secrets persistence.
- `src/audio.rs` — playback, seeking, crossfade, EQ and pitch.
- `src/app.rs`, `src/main.rs` — application wiring and welcome screen.
- `src/pages_library.rs` — Home, Songs, Albums, Artists, Favorites, Playlists, Search, Details, Made For You, Wrapped, Radar.
- `src/settings.rs`, `src/settings/panes.rs` — Settings root (sidebar, cards, rows, switches, chips, pickers, fields) and all Settings panes, laid out after Aura's Mac settings panel.
- `src/pages_special.rs` — Downloads page and the download metadata helpers shared with Settings.
- `src/chrome.rs` — Sidebar, player bar, queue/lyrics pane.
- `src/overlays.rs` — Now Playing, menus, modals, tuner.
- `src/platform.rs` — platform integration helpers (external links/folders).

UI conventions: dark `#121212` canvas, aurora glow background, 16dp grid, sidebar 258dp, player bar 108dp, Vavin Condensed headings, PNG icons, rounded glass panels, accent `#FF2E54` by default. On Linux config/cache paths remain `~/.config/aurora`, `~/.local/share/aurora`, `~/.cache/aurora` for compatibility with existing Aura setups; on Windows they use `%AppData%\aurora` and `%LocalAppData%\aurora` (XDG overrides are still honored).

Platform integration: Linux uses MPRIS2 via zbus (Linux-only dependency); other platforms use a no-op MPRIS stub. Discord RPC uses Unix sockets on Unix and `\\.\pipe\discord-ipc-N` named pipes on Windows. wgpu uses Vulkan only on Linux and Windows (never Direct3D/DX12).

App identity: **Aurora** in the UI, system integration, splash and sidebar wordmark. The longer **Aurora. Based on Aura.** credit appears only in the About pane and documentation, with a link to https://github.com/adrbn/aura.
