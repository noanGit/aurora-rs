use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::api::{fetch_lyrics_sync, load_play_history, save_play_history, SubsonicClient};
use crate::audio::{AudioEngine, AudioEvent, PreloadTrack};
use crate::config::{apply_secret, load_secrets, save_config, save_secrets};
use crate::i18n;
use crate::images::ImageCache;
use crate::model::*;
use crate::state::*;
use crate::theme;
use crate::{chrome, discover, overlays, pages_library, pages_special, widgets};
pub use crate::state::App;

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

fn friendly_request_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        i18n::t("The request timed out.").to_string()
    } else {
        i18n::t("Couldn't reach the internet.").to_string()
    }
}

fn offline_note() -> String {
    i18n::t("This needs an internet connection.").to_string()
}

fn response_is_current(seq: u64, current_seq: u64, key: &str, current_key: &str) -> bool {
    seq == current_seq && key == current_key
}

fn parse_lastfm_ping(status: reqwest::StatusCode, text: &str, username: &str) -> StatusNote {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        let msg = i18n::t("Couldn't read the Last.fm response.");
        return StatusNote::error_in(
            NoteScope::LastFm,
            i18n::tf("Last.fm error: {}", &[msg]),
        );
    };
    if !status.is_success() || val.get("error").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
        let msg = val
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return StatusNote::error_in(
            NoteScope::LastFm,
            i18n::tf("Last.fm: {}", &[&msg]),
        );
    }
    let Some(user) = val.get("user") else {
        let msg = i18n::t("Couldn't read the Last.fm response.");
        return StatusNote::error_in(
            NoteScope::LastFm,
            i18n::tf("Last.fm error: {}", &[msg]),
        );
    };
    let name = user
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(username);
    let plays = user
        .get("playcount")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .or_else(|| v.as_i64())
        })
        .unwrap_or(0);
    StatusNote::success_in(
        NoteScope::LastFm,
        i18n::tf(
            "Last.fm connected: {} ({} scrobbles).",
            &[name, &plays.to_string()],
        ),
    )
}

fn make_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{:x}", (n as u64) ^ ((std::process::id() as u64) << 32))
}

struct SplitMix64(u64);
impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn shuffle_seed() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    time ^ (std::process::id() as u64).rotate_left(32) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// A randomized permutation of `0..len`. When `keep_first` is set, that index
/// stays first and only the remaining tracks are shuffled. Avoids returning
/// the identity order when another order is possible.
fn random_permutation(len: usize, seed: u64, keep_first: Option<usize>) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    let mut rng = SplitMix64(seed);
    let mut order: Vec<usize> = Vec::with_capacity(len);
    if let Some(first) = keep_first.filter(|&i| i < len) {
        order.push(first);
        let mut rest: Vec<usize> = (0..len).filter(|&i| i != first).collect();
        shuffle_indices(&mut rest, &mut rng);
        order.extend(rest);
    } else {
        order.extend(0..len);
        shuffle_indices(&mut order, &mut rng);
    }
    if len > 1 && order.iter().copied().eq(0..len) {
        if keep_first.is_some() && len > 2 {
            order.swap(1, 2);
        } else if keep_first.is_none() {
            order.swap(0, 1);
        }
    }
    order
}

fn shuffle_indices(items: &mut [usize], rng: &mut SplitMix64) {
    for i in (1..items.len()).rev() {
        let j = (rng.next() % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

fn reorder_songs(songs: &[Song], order: &[usize]) -> Vec<Song> {
    order.iter().filter_map(|&i| songs.get(i).cloned()).collect()
}

/// Helper to resolve a song's cover id without allocating a String.
fn cover_id_ref(song: &Song) -> &str {
    if !song.cover_art.is_empty() {
        &song.cover_art
    } else if !song.album_id.is_empty() {
        &song.album_id
    } else {
        &song.id
    }
}

fn library_cache_key(server: &Server) -> String {
    format!(
        "{}\0{}\0{}",
        server.id.trim(),
        server.base_url(),
        server.username.trim()
    )
}

#[derive(serde::Serialize)]
struct LibraryCacheRef<'a> {
    server_key: &'a str,
    songs: &'a [Song],
    albums: &'a [Album],
}

fn smooth01(t: f32) -> f32 { let t = t.clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }

/// Number of automatic reconnect attempts after an initial connection failure.
/// After the last attempt the error stays visible with a manual Retry button.
const MAX_AUTO_RECONNECT_ATTEMPTS: u32 = 5;
/// Safety net for a ping that never reports back (the HTTP client itself times
/// out at 30s, but this also covers thread panics and stale requests).
const CONNECT_STALL_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectFailureKind {
    InvalidUrl,
    Timeout,
    Certificate,
    NotFound,
    Auth,
    Unreachable,
    InvalidResponse,
    Other,
}

fn classify_connect_error(raw: &str) -> ConnectFailureKind {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return ConnectFailureKind::Other;
    }
    if s.contains("empty server url")
        || s.contains("invalid url")
        || s.contains("relative url")
        || s.contains("builder error")
        || s.contains("invalid port")
    {
        ConnectFailureKind::InvalidUrl
    } else if s.contains("timed out") || s.contains("timeout") || s.contains("deadline exceeded") {
        ConnectFailureKind::Timeout
    } else if s.contains("certificate")
        || s.contains("self-signed")
        || s.contains("self signed")
        || s.contains("unknown issuer")
        || s.contains("ssl")
        || s.contains("tls")
        || s.contains("handshake")
        || s.contains("secure connection")
    {
        ConnectFailureKind::Certificate
    } else if s.contains("failed to lookup")
        || s.contains("failed to resolve")
        || s.contains("dns")
        || s.contains("name or service not known")
        || s.contains("nodename nor servname")
        || s.contains("no such host")
        || s.contains("name resolution")
        || s.contains("server not found")
    {
        ConnectFailureKind::NotFound
    } else if s.contains("http 401")
        || s.contains("http 403")
        || s.contains("unauthorized")
        || s.contains("forbidden")
        || s.contains("username or password")
        || s.contains("authentication")
        || s.contains("not authorized")
        || s.contains("code 40")
        || s.contains("code 41")
        || s.contains("code 50")
        || s.contains("invalid password")
        || s.contains("invalid credentials")
        || s.contains("sign-in")
    {
        ConnectFailureKind::Auth
    } else if s.contains("connection refused")
        || s.contains("tcp connect")
        || s.contains("error sending request")
        || s.contains("connect error")
        || s.contains("connection reset")
        || s.contains("connection closed")
        || s.contains("broken pipe")
        || s.contains("unreachable")
        || s.contains("no route")
        || s.contains("network")
        || s.contains("request failed")
        || s.contains("connect")
    {
        ConnectFailureKind::Unreachable
    } else if s.contains("invalid response")
        || s.contains("decode")
        || s.contains("empty response")
        || s.contains("invalid json")
        || s.contains("unexpected")
        || s.contains("eof")
    {
        ConnectFailureKind::InvalidResponse
    } else {
        ConnectFailureKind::Other
    }
}

fn is_connectivity_failure(raw: &str) -> bool {
    matches!(
        classify_connect_error(raw),
        ConnectFailureKind::Timeout
            | ConnectFailureKind::Certificate
            | ConnectFailureKind::NotFound
            | ConnectFailureKind::Unreachable
    )
}

/// Turn raw transport/Subsonic errors into short, actionable localized copy.
fn friendly_connect_error(raw: &str) -> String {
    let raw = raw.trim();
    match classify_connect_error(raw) {
        ConnectFailureKind::InvalidUrl => i18n::t("Invalid server URL").to_string(),
        ConnectFailureKind::Timeout => i18n::t("Connection timed out — check the address").to_string(),
        ConnectFailureKind::Certificate => i18n::t("Server certificate is not trusted — try using http://").to_string(),
        ConnectFailureKind::NotFound => i18n::t("Server not found — check the address").to_string(),
        ConnectFailureKind::Auth => i18n::t("Server rejected the connection — check your credentials").to_string(),
        ConnectFailureKind::Unreachable => i18n::t("Cannot reach server — is it running?").to_string(),
        ConnectFailureKind::InvalidResponse => i18n::t(
            "The address answered with something Aura couldn't read. It may be a different app, or a reverse proxy sitting in front of the wrong service.",
        ).to_string(),
        ConnectFailureKind::Other => {
            if raw.is_empty() {
                i18n::t("The connection failed").to_string()
            } else {
                i18n::tf("Connection failed: {}", &[raw])
            }
        }
    }
}

/// Errors shown in page banners keep non-connection server messages verbatim,
/// but translate HTTP/transport failures into the same actionable wording.
fn localize_backend_error(raw: &str) -> String {
    if classify_connect_error(raw) == ConnectFailureKind::Other {
        raw.to_string()
    } else {
        friendly_connect_error(raw)
    }
}

/// Bounded exponential backoff: 2s, 4s, 8s, 16s, 30s (capped).
fn reconnect_delay(attempt: u32) -> Duration {
    let exp = attempt.saturating_sub(1).min(4);
    Duration::from_secs((2u64.saturating_mul(1u64 << exp)).min(30))
}

/// Page transition timing: 0.2 s total split into a fast fade-out and fade-in.
const ROUTE_FADE_OUT_SECS: f32 = 0.10;
const ROUTE_FADE_IN_SECS: f32 = 0.10;

// Go-compatible downloads storage (downloads/downloads.json)

fn downloads_json_path(paths: &Paths) -> PathBuf {
    paths.downloads_dir.join("downloads.json")
}

fn ui_status_to_go(s: &str) -> &'static str {
    match s.trim().to_lowercase().as_str() {
        "waiting" | "queued" => "waiting",
        "downloading" | "active" => "downloading",
        "paused" => "paused",
        "completed" | "complete" | "done" => "completed",
        "failed" | "error" => "failed",
        "cancelled" | "canceled" => "cancelled",
        _ => "waiting",
    }
}

fn go_status_to_ui(s: &str) -> String {
    ui_status_to_go(s).to_string()
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

fn sanitize_component(s: &str) -> String {
    let mapped: String = s.chars().map(|r| {
        if r < ' ' || r == '\u{7f}' || r.is_control() { '_' }
        else { match r { '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_', _ => r } }
    }).collect();
    let mut t = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    while t.contains("..") { t = t.replace("..", "."); }
    let mut out = t.trim_matches(|c| c == ' ' || c == '.').to_string();
    if out.len() > 150 {
        let mut cut = 150;
        while cut > 0 && !out.is_char_boundary(cut) { cut -= 1; }
        out = out[..cut].to_string();
        out = out.trim_end_matches(|c| c == ' ' || c == '.').to_string();
    }
    out
}

fn fetch_lastfm_album_image(api_key: &str, song: &Song) -> String {
    let api_key = api_key.trim();
    let album = song.album.trim();
    if api_key.is_empty() || album.is_empty() {
        return String::new();
    }
    let artist = song
        .artists
        .iter()
        .find_map(|a| {
            let n = a.name.trim();
            if n.is_empty() { None } else { Some(n.to_string()) }
        })
        .or_else(|| {
            song.artist
                .split(';')
                .map(|s| s.trim())
                .find(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    if artist.is_empty() {
        return String::new();
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return String::new();
    };
    let Ok(resp) = client
        .get("https://ws.audioscrobbler.com/2.0/")
        .query(&[
            ("method", "album.getinfo"),
            ("api_key", api_key),
            ("artist", artist.as_str()),
            ("album", album),
            ("format", "json"),
        ])
        .send()
    else {
        return String::new();
    };
    if !resp.status().is_success() {
        return String::new();
    }
    let Ok(value) = resp.json::<serde_json::Value>() else {
        return String::new();
    };
    let Some(images) = value.pointer("/album/image").and_then(|v| v.as_array()) else {
        return String::new();
    };
    for img in images.iter().rev() {
        if let Some(url) = img.get("#text").and_then(|v| v.as_str()) {
            let url = url.trim();
            if !url.is_empty() {
                return url.to_string();
            }
        }
    }
    String::new()
}

fn go_download_filename(job: &DownloadJob, suffix: &str) -> String {
    let title0 = sanitize_component(&job.title);
    let title = if title0.is_empty() {
        let sid = sanitize_component(&job.song_id);
        if sid.is_empty() { sanitize_component(&job.id) } else { sid }
    } else { title0 };
    let title = if title.is_empty() { "track".to_string() } else { title };
    let artist = sanitize_component(&job.artist);
    let base = if !artist.is_empty() && !artist.eq_ignore_ascii_case(&title) {
        format!("{} - {}", artist, title)
    } else { title };
    let mut base = sanitize_component(&base);
    if base.is_empty() { base = "track".into(); }
    let ext = {
        let e = suffix.trim().trim_start_matches('.').to_lowercase();
        if e.is_empty() || e.len() > 8 || !e.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) { "mp3".to_string() } else { e }
    };
    format!("{}.{}", base, ext)
}

fn read_downloads_file(paths: &Paths) -> Vec<serde_json::Value> {
    let Ok(raw) = std::fs::read(downloads_json_path(paths)) else { return Vec::new(); };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else { return Vec::new(); };
    value.get("jobs").and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

fn load_downloads_state(paths: &Paths) -> (Vec<DownloadJob>, HashMap<String, serde_json::Value>) {
    let mut download_raw: HashMap<String, serde_json::Value> = HashMap::new();
    let mut downloads: Vec<DownloadJob> = Vec::new();
    for job in read_downloads_file(paths) {
        let id = job.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let song_id0 = job.get("song_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let id = if id.is_empty() { song_id0.clone() } else { id };
        if id.is_empty() { continue; }
        let mut status = go_status_to_ui(job.get("status").and_then(|v| v.as_str()).unwrap_or("waiting"));
        if status == "downloading" { status = "waiting".into(); }
        let progress = job.get("progress").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let dj = DownloadJob {
            id: id.clone(),
            song_id: if song_id0.is_empty() { id.clone() } else { song_id0 },
            title: job.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            artist: job.get("artist").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            album: job.get("album").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            cover_art: job.get("cover_art").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            status,
            progress,
            error: job.get("error").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        };
        downloads.push(dj);
        download_raw.insert(id, job);
    }
    (downloads, download_raw)
}

fn radar_store_path_for(paths: &Paths, cfg: &Config) -> PathBuf {
    let server_id = cfg
        .servers
        .iter()
        .find(|s| s.id == cfg.current_server)
        .or_else(|| cfg.servers.first())
        .map(|s| {
            let id = s.id.trim();
            if id.is_empty() { "default".to_string() } else { id.to_string() }
        })
        .unwrap_or_else(|| "default".into());
    let mut h: u32 = 2166136261;
    for b in server_id.as_bytes() { h ^= *b as u32; h = h.wrapping_mul(16777619); }
    paths.data_dir.join(format!("radar-{:08x}.json", h))
}

fn load_radar_store_data(path: &std::path::Path) -> RadarStoreData {
    let mut data = RadarStoreData::default();
    let Ok(raw) = std::fs::read(path) else { return data; };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else { return data; };
    if let Some(arr) = value.get("hidden").and_then(|v| v.as_array()) {
        for id in arr { if let Some(s) = id.as_str() { data.hidden.insert(s.to_string()); } }
    }
    if let Some(arr) = value.get("unfollowed").and_then(|v| v.as_array()) {
        for a in arr {
            let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !id.is_empty() || !name.is_empty() { data.unfollowed.push(ArtistRef { id, name }); }
        }
    }
    if let Some(obj) = value.get("in_library").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if v.as_array().map(|a| !a.is_empty()).unwrap_or(false) || v.as_array().is_some() { data.in_library.insert(k.clone()); }
        }
    }
    let mut lacking_map: HashMap<String, i32> = HashMap::new();
    if let Some(obj) = value.get("lacking").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let n = v.as_i64().unwrap_or(0) as i32;
            if n > 0 { lacking_map.insert(k.clone(), n); }
        }
    }
    if let Some(arr) = value.get("releases").and_then(|v| v.as_array()) {
        for item in arr {
            let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let artist_name = item.pointer("/artist/name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let artist_id = item.pointer("/artist/id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let released = item.get("released").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("album").to_string();
            let cover = item.get("cover").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let link = item.get("link").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if id.is_empty() { continue; }
            if data.hidden.contains(&id) { continue; }
            let key = artist_name.trim().to_lowercase();
            if data.unfollowed.iter().any(|a| (!a.id.is_empty() && a.id == artist_id) || (!a.name.is_empty() && a.name.trim().to_lowercase() == key)) { continue; }
            let in_library = data.in_library.contains(&id);
            let lacking = lacking_map.get(&id).copied().unwrap_or(0);
            data.releases.push(RadarRelease { id, title, artist_name, artist_id, released, kind, cover, link, in_library, lacking });
        }
    }
    data.loaded = true;
    data
}

pub fn eq_gains_for(preset: &str, custom: &[f64]) -> [f64; 5] {
    let name = preset.trim().to_lowercase();
    let table: [(&str, [f64; 5]); 15] = [
        ("flat", [0.0, 0.0, 0.0, 0.0, 0.0]),
        ("bass boost", [10.0, 7.0, 0.0, -1.0, -2.0]),
        ("treble boost", [-2.0, -1.0, 0.0, 7.0, 10.0]),
        ("vocal", [-4.0, 0.0, 8.0, 6.0, 2.0]),
        ("rock", [8.0, 4.0, -2.0, 6.0, 8.0]),
        ("pop", [-2.0, 4.0, 8.0, 4.0, -2.0]),
        ("jazz", [6.0, 2.0, -2.0, 2.0, 6.0]),
        ("electronic", [10.0, 6.0, 0.0, 4.0, 8.0]),
        ("classical", [6.0, 2.0, 0.0, 2.0, 6.0]),
        ("hip-hop", [10.0, 8.0, 2.0, 0.0, 4.0]),
        ("r&b", [6.0, 10.0, 4.0, -2.0, 2.0]),
        ("acoustic", [4.0, 2.0, 0.0, 4.0, 4.0]),
        ("late night", [6.0, 4.0, 2.0, 0.0, -2.0]),
        ("loudness", [8.0, 4.0, -4.0, 4.0, 2.0]),
        ("small speakers", [10.0, 8.0, 4.0, 2.0, 4.0]),
    ];
    if name == "custom" {
        let mut out = [0.0f64; 5];
        for i in 0..5 {
            let v = custom.get(i).copied().unwrap_or(0.0);
            let v = if v.is_finite() { v.clamp(-12.0, 12.0) } else { 0.0 };
            out[i] = (v * 2.0).round() / 2.0;
        }
        return out;
    }
    for (n, gains) in table { if name == n { return gains; } }
    [0.0; 5]
}

fn radar_fold_name(s: &str) -> String {
    s.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

const RADAR_MAX_WORKERS: usize = 4;
const RADAR_REQUEST_INTERVAL: Duration = Duration::from_millis(120);
const RADAR_BREAKER_THRESHOLD: usize = 3;
const RADAR_BACKOFF_CAP: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct RadarRateLimiter {
    next: Arc<Mutex<Instant>>,
    gap: Duration,
}

impl RadarRateLimiter {
    fn new(gap: Duration) -> Self {
        Self { next: Arc::new(Mutex::new(Instant::now())), gap }
    }

    fn wait(&self) {
        let mut next = match self.next.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = Instant::now();
        if *next > now {
            std::thread::sleep(*next - now);
        }
        *next = Instant::now() + self.gap;
    }

    fn defer(&self, delay: Duration) {
        let until = Instant::now() + delay;
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        if until > *next {
            *next = until;
        }
    }
}

struct RadarBreaker {
    consecutive_failures: AtomicUsize,
    threshold: usize,
    open: AtomicBool,
}

impl RadarBreaker {
    fn new(threshold: usize) -> Self {
        Self {
            consecutive_failures: AtomicUsize::new(0),
            threshold,
            open: AtomicBool::new(false),
        }
    }

    fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    fn record_success(&self) {
        self.consecutive_failures.store(0, Ordering::Relaxed);
    }

    fn record_failure(&self) {
        let failures = self.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= self.threshold {
            self.open.store(true, Ordering::Release);
        }
    }
}

enum RadarFetchError {
    Network,
    Status { code: u16, retry_after: Option<Duration> },
    Decode,
    Api(String),
}

impl RadarFetchError {
    fn message(&self) -> String {
        match self {
            Self::Network => i18n::t("Deezer couldn't be reached").to_string(),
            Self::Status { code, .. } => format!("Deezer HTTP {}", code),
            Self::Decode => i18n::t("Deezer error").to_string(),
            Self::Api(message) => message.clone(),
        }
    }
}

fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let seconds = value?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds).min(RADAR_BACKOFF_CAP))
}

/// Retry only transient failures once with a short backoff. Client errors,
/// rate limits, and unreadable responses should fail straight away instead of
/// hammering the API.
fn radar_retry_delay(attempt: u64, err: &RadarFetchError) -> Option<Duration> {
    if attempt >= 1 {
        return None;
    }
    match err {
        RadarFetchError::Network => Some(Duration::from_millis(400)),
        RadarFetchError::Status { code, .. } if (500..600).contains(code) => {
            Some(Duration::from_millis(400))
        }
        _ => None,
    }
}

fn radar_json_get(
    client: &reqwest::blocking::Client,
    limiter: &RadarRateLimiter,
    breaker: &RadarBreaker,
    cancel: &AtomicBool,
    url: &str,
) -> Result<serde_json::Value, String> {
    let mut last_err = String::new();
    for attempt in 0..2u64 {
        if cancel.load(Ordering::Relaxed) || breaker.is_open() {
            return Err(i18n::t("Deezer couldn't be reached").to_string());
        }
        limiter.wait();
        if cancel.load(Ordering::Relaxed) || breaker.is_open() {
            return Err(i18n::t("Deezer couldn't be reached").to_string());
        }
        let parsed = (|| -> Result<serde_json::Value, RadarFetchError> {
            let resp = client
                .get(url)
                .header("Accept", "application/json")
                .send()
                .map_err(|_| RadarFetchError::Network)?;
            let status = resp.status();
            let retry_after = parse_retry_after(
                resp.headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()),
            );
            let body = resp.text().map_err(|_| RadarFetchError::Network)?;
            if !status.is_success() {
                return Err(RadarFetchError::Status {
                    code: status.as_u16(),
                    retry_after,
                });
            }
            let value: serde_json::Value =
                serde_json::from_str(&body).map_err(|_| RadarFetchError::Decode)?;
            if let Some(err) = value.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Deezer error");
                return Err(RadarFetchError::Api(msg.to_string()));
            }
            Ok(value)
        })();
        match parsed {
            Ok(value) => {
                breaker.record_success();
                return Ok(value);
            }
            Err(err) => {
                match &err {
                    RadarFetchError::Network => breaker.record_failure(),
                    RadarFetchError::Status { code: 429, retry_after } => {
                        let delay = retry_after
                            .unwrap_or(Duration::from_secs(5))
                            .min(RADAR_BACKOFF_CAP);
                        limiter.defer(delay);
                        breaker.record_failure();
                    }
                    RadarFetchError::Status { code, .. } if (500..600).contains(code) => {
                        breaker.record_failure()
                    }
                    _ => {}
                }
                last_err = err.message();
                if let Some(delay) = radar_retry_delay(attempt, &err) {
                    if !cancel.load(Ordering::Relaxed) && !breaker.is_open() {
                        std::thread::sleep(delay);
                        continue;
                    }
                }
                break;
            }
        }
    }
    Err(last_err)
}

fn radar_release_date(released: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(released.get(..10)?, "%Y-%m-%d").ok()
}

fn fetch_radar_artist(
    client: &reqwest::blocking::Client,
    limiter: &RadarRateLimiter,
    breaker: &RadarBreaker,
    cancel: &AtomicBool,
    key: &str,
    name: &str,
    hidden: &HashSet<String>,
    unf_ids: &HashSet<String>,
    cutoff: chrono::NaiveDate,
    today: chrono::NaiveDate,
) -> Result<Option<(String, Vec<RadarRelease>)>, String> {
    // Search the artist on Deezer. When several artists share the exact same
    // name, pick the one with the most fans (lowest id on ties) so repeated
    // refreshes resolve to the same discography instead of following whatever
    // order the search API returned that minute.
    let search_url = format!(
        "https://api.deezer.com/search/artist?q={}&limit=10",
        urlencode_query(name)
    );
    let search_json = radar_json_get(client, limiter, breaker, cancel, &search_url)?;
    let Some(data) = search_json.get("data").and_then(|v| v.as_array()) else {
        return Err(i18n::t("Deezer empty artist search").to_string());
    };
    let mut best_id: i64 = 0;
    let mut best_fans: i64 = -1;
    for hit in data {
        let hit_name = hit.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if radar_fold_name(hit_name) != key {
            continue;
        }
        let Some(id) = hit.get("id").and_then(|v| v.as_i64()) else {
            continue;
        };
        let fans = hit.get("nb_fan").and_then(|v| v.as_i64()).unwrap_or(0);
        if fans > best_fans || (fans == best_fans && (best_id == 0 || id < best_id)) {
            best_fans = fans;
            best_id = id;
        }
    }
    if best_id == 0 {
        return Ok(None);
    }
    let aid = best_id.to_string();
    if unf_ids.contains(&aid) {
        return Ok(None);
    }
    let albums_url = format!("https://api.deezer.com/artist/{}/albums?limit=300", aid);
    let albums_json = radar_json_get(client, limiter, breaker, cancel, &albums_url)?;
    let Some(albums_data) = albums_json.get("data").and_then(|v| v.as_array()) else {
        return Err(i18n::t("Deezer empty discography").to_string());
    };
    let mut found: Vec<(String, RadarRelease)> = Vec::new();
    for al in albums_data {
        let rel = al
            .get("release_date")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Some(date) = radar_release_date(&rel) else {
            continue;
        };
        if date < cutoff || date > today + chrono::Duration::days(1) {
            continue;
        }
        let id = al
            .get("id")
            .and_then(|v| v.as_i64())
            .map(|v| v.to_string())
            .unwrap_or_default();
        if id.is_empty() || hidden.contains(&id) {
            continue;
        }
        let title = al
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let kind = match al
            .get("record_type")
            .and_then(|v| v.as_str())
            .unwrap_or("album")
            .to_lowercase()
            .as_str()
        {
            "single" => "single",
            "ep" => "ep",
            "compile" => "compile",
            _ => "album",
        }
        .to_string();
        let cover = al
            .get("cover_medium")
            .or_else(|| al.get("cover_big"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let link = al
            .get("link")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        found.push((
            rel.clone(),
            RadarRelease {
                id,
                title,
                artist_name: name.to_string(),
                artist_id: aid.clone(),
                released: rel,
                kind,
                cover,
                link,
                in_library: false,
                lacking: 0,
            },
        ));
    }
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.title.to_lowercase().cmp(&b.1.title.to_lowercase()))
            .then(a.1.id.cmp(&b.1.id))
    });
    Ok(Some((aid, found.into_iter().map(|(_, rel)| rel).collect())))
}

fn fetch_radar_releases(
    songs: &[Song],
    albums: &[Album],
    records: &[PlayRecord],
    hidden: &HashSet<String>,
    unfollowed: &[ArtistRef],
    previous: &[RadarRelease],
    cancel: &AtomicBool,
) -> Result<(Vec<RadarRelease>, HashSet<String>), String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .user_agent("Aurora/1.0")
        .build()
        .map_err(|_| i18n::t("Deezer couldn't be reached").to_string())?;
    // Follow artists by play count from the library and local history.
    let mut weights: HashMap<String, i32> = HashMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    for s in songs {
        let name = if !s.artist.trim().is_empty() { s.artist.trim().to_string() } else { continue; };
        let key = radar_fold_name(&name);
        if key.is_empty() { continue; }
        names.entry(key.clone()).or_insert(name);
        *weights.entry(key).or_insert(0) += s.play_count.max(0) + 1;
    }
    for r in records {
        let name = r.artist.trim();
        if name.is_empty() { continue; }
        let key = radar_fold_name(name);
        names.entry(key.clone()).or_insert_with(|| name.to_string());
        *weights.entry(key).or_insert(0) += 4;
    }
    let unf_ids: HashSet<String> = unfollowed.iter().filter(|a| !a.id.is_empty()).map(|a| a.id.clone()).collect();
    let unf_names: HashSet<String> = unfollowed.iter().filter(|a| !a.name.trim().is_empty()).map(|a| radar_fold_name(&a.name)).collect();
    let mut ordered: Vec<(String, i32)> = weights.into_iter().filter(|(k, _)| !unf_names.contains(k)).collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    ordered.truncate(60);
    let artists: Vec<(String, String)> = ordered
        .into_iter()
        .filter_map(|(key, _)| names.get(&key).cloned().map(|name| (key, name)))
        .collect();
    let today = chrono::Local::now().date_naive();
    let cutoff = today - chrono::Duration::days(30);
    let mut releases: Vec<RadarRelease> = Vec::new();
    let mut per_artist: HashMap<String, usize> = HashMap::new();

    if !artists.is_empty() {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, RADAR_MAX_WORKERS)
            .min(artists.len());
        let limiter = RadarRateLimiter::new(RADAR_REQUEST_INTERVAL);
        let breaker = RadarBreaker::new(RADAR_BREAKER_THRESHOLD);
        let next_idx = AtomicUsize::new(0);
        type ArtistResult = Result<Option<(String, Vec<RadarRelease>)>, String>;
        let (result_tx, result_rx) = mpsc::channel::<(usize, ArtistResult)>();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let client = client.clone();
                let limiter = limiter.clone();
                let breaker = &breaker;
                let result_tx = result_tx.clone();
                let artists_ref = &artists;
                let next_idx = &next_idx;
                let hidden_ref = hidden;
                let unf_ids_ref = &unf_ids;
                scope.spawn(move || {
                    loop {
                        if cancel.load(Ordering::Relaxed) || breaker.is_open() {
                            break;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some((key, name)) = artists_ref.get(idx) else { break; };
                        let fetched = fetch_radar_artist(
                            &client,
                            &limiter,
                            breaker,
                            cancel,
                            key,
                            name,
                            hidden_ref,
                            unf_ids_ref,
                            cutoff,
                            today,
                        );
                        if result_tx.send((idx, fetched)).is_err() { break; }
                    }
                });
            }
        });
        drop(result_tx);
        let mut fetched: Vec<Option<ArtistResult>> =
            (0..artists.len()).map(|_| None).collect();
        for (idx, res) in result_rx {
            if let Some(slot) = fetched.get_mut(idx) {
                *slot = Some(res);
            }
        }
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut answered = 0usize;
        // Apply per-artist caps in the original deterministic artist order.
        // On a transient fetch error, keep that artist's previous releases so
        // one failed request does not change the list size between refreshes.
        for (idx, item) in fetched.into_iter().enumerate() {
            let (key, _) = &artists[idx];
            match item {
                Some(Ok(Some((aid, found)))) => {
                    answered += 1;
                    for rel in found {
                        if seen_ids.contains(&rel.id) { continue; }
                        let used = *per_artist.get(&aid).unwrap_or(&0);
                        if used >= 3 { break; }
                        seen_ids.insert(rel.id.clone());
                        per_artist.insert(aid.clone(), used + 1);
                        releases.push(rel);
                    }
                }
                Some(Ok(None)) => {
                    answered += 1;
                }
                _ => {
                    let mut prevs: Vec<&RadarRelease> = previous
                        .iter()
                        .filter(|r| {
                            radar_fold_name(&r.artist_name) == *key
                                && !hidden.contains(&r.id)
                                && (r.artist_id.is_empty() || !unf_ids.contains(&r.artist_id))
                                && radar_release_date(&r.released)
                                    .map(|d| d >= cutoff && d <= today + chrono::Duration::days(1))
                                    .unwrap_or(false)
                        })
                        .collect();
                    prevs.sort_by(|a, b| {
                        b.released
                            .cmp(&a.released)
                            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                            .then(a.id.cmp(&b.id))
                    });
                    for rel in prevs {
                        if seen_ids.contains(&rel.id) { continue; }
                        let aid = if rel.artist_id.is_empty() {
                            key.clone()
                        } else {
                            rel.artist_id.clone()
                        };
                        let used = *per_artist.get(&aid).unwrap_or(&0);
                        if used >= 3 { break; }
                        seen_ids.insert(rel.id.clone());
                        per_artist.insert(aid, used + 1);
                        releases.push(rel.clone());
                    }
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(i18n::t("Deezer couldn't be reached").to_string());
        }
        if answered == 0 {
            return Err(i18n::t("Deezer couldn't be reached").to_string());
        }
    }
    releases.sort_by(|a, b| {
        b.released
            .cmp(&a.released)
            .then(a.artist_name.to_lowercase().cmp(&b.artist_name.to_lowercase()))
            .then(a.title.cmp(&b.title))
            .then(a.id.cmp(&b.id))
    });
    // Match known album titles in the local library.
    let mut in_library: HashSet<String> = HashSet::new();
    let local_albums: Vec<(String, String)> = albums.iter().map(|a| (radar_fold_name(&a.name), radar_fold_name(&a.artist))).collect();
    let local_songs: Vec<(String, String)> = songs.iter().take(50000).map(|s| (radar_fold_name(&s.album), radar_fold_name(&s.artist))).collect();
    for r in &mut releases {
        let rt = radar_fold_name(&r.title);
        let ra = radar_fold_name(&r.artist_name);
        let matches = local_albums.iter().any(|(t, a)| *t == rt && (a.is_empty() || ra.is_empty() || a.contains(&ra) || ra.contains(a)))
            || local_songs.iter().any(|(t, a)| *t == rt && (a.contains(&ra) || ra.contains(a)));
        if matches { in_library.insert(r.id.clone()); r.in_library = true; }
    }
    Ok((releases, in_library))
}
pub const SEARCH_HISTORY_LIMIT: usize = 5;

pub fn remember_search(history: &mut Vec<String>, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    let key = q.to_lowercase();
    let before = history.clone();
    history.retain(|entry| entry.trim().to_lowercase() != key);
    history.insert(0, q.to_string());
    history.truncate(SEARCH_HISTORY_LIMIT);
    *history != before
}

pub fn forget_search(history: &mut Vec<String>, query: &str) -> bool {
    let key = query.trim().to_lowercase();
    let before = history.len();
    history.retain(|entry| entry.trim().to_lowercase() != key);
    history.len() != before
}

fn urlencode_query(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Where the audio of a song comes from.
enum SongSource {
    Local(PathBuf),
    Stream(PreloadTrack),
    NotDownloaded,
    Failed(String),
    Unreachable,
}

/// Queue indexes that play after `pos`, nearest first.
fn upcoming_tracks(pos: i32, len: usize, repeat: &str, count: usize) -> Vec<usize> {
    let pos = pos.max(0) as usize;
    if repeat == "one" || pos >= len { return Vec::new(); }
    let after = pos + 1..len;
    let wrapped = if repeat == "all" { 0..pos } else { 0..0 };
    after.chain(wrapped).take(count).collect()
}

impl App {
    pub fn new(paths: Paths, cfg: Config) -> Self {
        crate::i18n::init(&cfg.language);
        let (tx, rx) = mpsc::channel();
        let images = ImageCache::new(paths.clone());
        let mut audio = AudioEngine::new();
        audio.set_volume(cfg.volume as f32);
        let pitch_algorithm = PitchAlgorithm::from_setting(&cfg.pitch_algorithm);
        audio.set_pitch(pitch_algorithm, 0);
        let zoom = if cfg.zoom_factor.is_finite() && cfg.zoom_factor > 0.0 {
            cfg.zoom_factor
        } else {
            1.0
        };
        let narrow = (cfg.window_width as f32 / zoom) < 1000.0;
        let splash = if cfg.startup_animation_enabled {
            crate::splash::SplashState::default()
        } else {
            crate::splash::SplashState::disabled()
        };
        let mut ui = UiState::new(!narrow);
        {
            use chrono::Datelike;
            let now = chrono::Local::now();
            ui.wrapped_ref_year = now.year();
            ui.wrapped_ref_month = now.month();
        }
        let mut app = Self {
            paths: paths.clone(), cfg, secrets: HashMap::new(), client: None, connected: false, connecting: false, connect_error: String::new(), note: String::new(), note_level: NoteLevel::Info, note_scope: NoteScope::General, logs: Vec::new(),
            route: Route::Home, section_route: "home".into(), history: vec![Route::Home], history_idx: 0,
            detail: DetailState::default(), home: HomeState::default(), home_seq: 0,
            library_albums: vec![], library_artists: vec![], library_songs: vec![], library_snapshot: None, library_rev: 0, ratings_rev: 0, sorted_library_cache: None, song_view_cache: HashMap::new(), starred: Starred2::default(),
            albums_loaded: false, songs_loaded: false, artists_loaded: false, favorites_loaded: false, favorites_refresh_at: None, favorites_refresh_active: None, favorites_refresh_next: 0, favorites_rev: 0, prefetch_started: false, prefetch_seq: 0,
            playlists: vec![], playlists_loaded: false, playlists_loading: false, playlists_error: String::new(),
            search: SearchState::default(), search_seq: 0,
            fav_overrides: HashMap::new(), album_fav_overrides: HashMap::new(), artist_fav_overrides: HashMap::new(), starred_song_ids: HashSet::new(), starred_album_ids: HashSet::new(), starred_artist_ids: HashSet::new(), ratings: HashMap::new(),
            queue: vec![], queue_original: None, queue_pos: 0, shuffle: false, repeat: "off".into(), current_song: None, playing: false, track_loaded: false, playback_fail_streak: 0,
            position_ms: 0, duration_ms: 0, pitch_semitones: 0, pitch_algorithm, lyrics: LyricsState::default(), lyrics_loading_seq: 0, downloads: vec![], download_raw: HashMap::new(), download_cancel: HashMap::new(), mixes: vec![], mixes_ready: false, mixes_loading: false, mixes_nonce: 0, mixes_job_seq: 0, share_links_cache: HashMap::new(), share_links_loading: HashSet::new(), pending_copy_share_key: None,
            wrapped: WrappedState::default(), radar_releases: vec![], radar_loaded: false, radar_loading: false, radar_auto_requested: false, radar_error: String::new(), radar_refresh_seq: 0, radar_refresh_cancel: None, radar_in_library: HashSet::new(), radar_hidden: HashSet::new(), radar_unfollowed: Vec::new(), lyrics_server_testing: false, lyrics_server_test_seq: 0, lyrics_server_check_ok: false, lyrics_server_check_error: String::new(), lastfm_ping_seq: 0, gemini_ping_seq: 0, radar_track_lists: HashMap::new(), radar_track_loading: HashSet::new(), radar_track_errors: HashMap::new(), radar_store_seq: 0, startup_loaded: false, history_records: vec![], play_history_path: paths.data_dir.join("play-history.json"),
            images, audio, ui, tx, rx, connect_started: false, initial_connect_done: false,
            connect_generation: 0, connect_attempt: 0, reconnect_at: None, connect_started_at: None,
            connection_server_id: String::new(), offline_browsing: false,
            startup_time: Instant::now(), last_save: Instant::now(), config_dirty: false,
            cover_ready_seq: 0, pending_cover_size: CoverSize::Large, is_light: false, theme_synced: false,
            update_release: None, update_check_seq: 0, update_downloading: false, update_progress: 0, update_error: String::new(), update_quit_requested: false, tick_last: Instant::now(),
            listen_elapsed: 0.0, listen_last_tick: None, listen_song_id: String::new(), listen_recorded_index: None, listen_recorded_secs: 0, last_eq: [0.0; 5], last_audio_vol: 1.0, bg_tint_cache: HashMap::new(), mpris: None, discord: None, last_discord_enabled: false, discord_art_key: String::new(), discord_art_url: String::new(), debug_hud: None, debug_hud_rect: None, crossfade_next: false, preload_key: 0, splash,
        };
        app.last_audio_vol = app.cfg.volume as f32;
        app.ui.narrow = narrow;
        app.ui.sidebar_open = !narrow;
        app.ui.settings_pane = "servers".into();
        app.shuffle = app.cfg.shuffle;
        app.repeat = if app.cfg.repeat.is_empty() { "off".into() } else { app.cfg.repeat.clone() };
        if !app.cfg.last_queue.is_empty() {
            app.queue = app.cfg.last_queue.clone();
            if app.shuffle && !app.cfg.last_queue_original.is_empty() {
                app.queue_original = Some(app.cfg.last_queue_original.clone());
            }
            let idx = app.cfg.last_track.max(0) as usize;
            let idx = idx.min(app.queue.len() - 1);
            app.queue_pos = idx as i32;
            if let Some(song) = app.queue.get(idx).cloned() {
                app.duration_ms = song.duration as i64 * 1000;
                app.current_song = Some(song);
            }
        }
        app.ui.eq_preset = app.cfg.eq_preset.clone();
        for (i, v) in app.cfg.eq_custom_bands.iter().take(5).enumerate() { app.ui.eq_faders[i] = ((v + 12.0) / 24.0).clamp(0.0, 1.0) as f32; }
        app.images.configure(paths.clone(), None);
        let eq0 = eq_gains_for(&app.cfg.eq_preset, &app.cfg.eq_custom_bands);
        app.audio.set_eq(eq0);
        app.last_eq = eq0;

        // Local state (secrets, listening history, downloads, radar, Wrapped)
        // is read and parsed on a worker so the first splash frames are never
        // blocked by disk I/O or aggregation work.
        let history_path = app.play_history_path.clone();
        let radar_path = app.radar_store_path();
        let wrapped_kind = app.ui.wrapped_kind.clone();
        let wrapped_year = app.ui.wrapped_ref_year;
        let wrapped_month = app.ui.wrapped_ref_month;
        let startup_paths = app.paths.clone();
        let startup_tx = app.tx.clone();
        let _ = std::thread::Builder::new()
            .name("aurora-startup".into())
            .spawn(move || {
                let secrets = load_secrets(&startup_paths);
                let history_records = load_play_history(&history_path);
                let (downloads, download_raw) = load_downloads_state(&startup_paths);
                let radar = load_radar_store_data(&radar_path);
                let wrapped = App::compute_wrapped(&history_records, &wrapped_kind, wrapped_year, wrapped_month);
                let _ = startup_tx.send(BackendMsg::StartupData {
                    secrets,
                    history_records,
                    downloads,
                    download_raw,
                    wrapped,
                    radar,
                });
            });
        // Registering with the session D-Bus can block when the bus is slow;
        // do it off the UI thread and adopt the server once it is ready.
        let mpris_tx = app.tx.clone();
        let _ = std::thread::Builder::new()
            .name("aurora-mpris".into())
            .spawn(move || {
                let server = crate::mpris::MprisServer::start();
                let _ = mpris_tx.send(BackendMsg::MprisStarted(server));
            });
        if crate::updater::supported() && !app.cfg.offline_mode {
            let tx = app.tx.clone();
            let _ = std::thread::Builder::new()
                .name("aurora-update-check".into())
                .spawn(move || {
                    if let Ok(Some(rel)) = crate::updater::check_latest(env!("CARGO_PKG_VERSION")) {
                        let _ = tx.send(BackendMsg::UpdateAvailable(rel));
                    }
                });
        }
        app.sync_debug_hud();
        app
    }

    /// Start or stop the live performance HUD to match the config setting.
    pub fn sync_debug_hud(&mut self) {
        if self.cfg.debug_overlay_enabled {
            if self.debug_hud.is_none() {
                self.debug_hud = Some(crate::diag::DebugHud::new());
            }
        } else {
            self.debug_hud = None;
        }
    }

    pub fn start_update_check(&mut self) {
        if self.ui.about_update_checking || self.update_downloading {
            return;
        }
        self.ui.about_update_checking = true;
        self.ui.about_update_status.clear();
        self.ui.about_update_status_error = false;
        if self.cfg.offline_mode {
            self.ui.about_update_checking = false;
            self.ui.about_update_status = offline_note();
            self.ui.about_update_status_error = true;
            return;
        }
        self.update_check_seq = self.update_check_seq.wrapping_add(1);
        let seq = self.update_check_seq;
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-update-check".into())
            .spawn(move || {
                let result = crate::updater::check_latest(env!("CARGO_PKG_VERSION"));
                let _ = tx.send(BackendMsg::UpdateCheckDone { seq, result });
            });
        if let Err(e) = spawned {
            self.ui.about_update_checking = false;
            self.ui.about_update_status =
                i18n::tf("Update check failed: {}", &[&e.to_string()]);
            self.ui.about_update_status_error = true;
        }
    }

    pub fn start_update_download(&mut self) {
        if self.update_downloading {
            return;
        }
        let Some(rel) = self.update_release.clone() else { return; };
        if self.cfg.offline_mode {
            self.update_error = offline_note();
            return;
        }
        self.update_downloading = true;
        self.update_progress = 0;
        self.update_error.clear();
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-update-download".into())
            .spawn(move || {
                let mut last_pct = -1;
                let res = crate::updater::install(&rel, |done, total| {
                    let pct = if total > 0 {
                        let mut p = ((done as i64 * 100) / total) as i32;
                        if done as i64 >= total { p = 100; } else if p > 99 { p = 99; }
                        p
                    } else { 0 };
                    if pct != last_pct {
                        last_pct = pct;
                        let _ = tx.send(BackendMsg::UpdateProgress { percent: pct });
                    }
                });
                match res {
                    Ok(()) => { let _ = tx.send(BackendMsg::UpdateInstalled); }
                    Err(e) => { let _ = tx.send(BackendMsg::UpdateFailed(e)); }
                }
            });
        if let Err(e) = spawned {
            self.update_downloading = false;
            self.update_progress = 0;
            self.update_error = format!("{e}");
        }
    }

    pub fn close_update_modal(&mut self) {
        if !self.update_downloading {
            self.ui.update_modal_open = false;
            self.update_error.clear();
        }
    }

    fn make_client(&self, server: &Server) -> SubsonicClient {
        let mut srv = server.clone();
        if let Some(sec) = self.secrets.get(&srv.id) { apply_secret(&mut srv, sec); }
        SubsonicClient::new(srv, Some(self.paths.cache_dir.join("api")))
    }

    pub fn persist_config(&mut self) {
        self.config_dirty = true;
        self.flush_config();
    }
    pub fn flush_config(&mut self) {
        if !self.config_dirty { return; }
        let _ = save_config(&self.paths, &self.cfg);
        let _ = save_secrets(&self.paths, &self.secrets);
        self.last_save = Instant::now();
        self.config_dirty = false;
    }

    pub fn current_server_settings(&self) -> Option<Server> {
        self.current_server()
    }

    /// Drop everything that belongs to the connected server's library view,
    /// while keeping local state such as downloads, history and secrets.
    fn reset_server_data(&mut self) {
        self.library_albums.clear(); self.library_artists.clear(); self.library_songs.clear();
        self.library_snapshot = None;
        self.library_rev = self.library_rev.wrapping_add(1);
        self.ratings_rev = self.ratings_rev.wrapping_add(1);
        self.sorted_library_cache = None;
        self.song_view_cache.clear();
        self.starred = Starred2::default();
        self.starred_song_ids.clear(); self.starred_album_ids.clear(); self.starred_artist_ids.clear();
        self.fav_overrides.clear(); self.album_fav_overrides.clear(); self.artist_fav_overrides.clear(); self.ratings.clear();
        self.albums_loaded = false; self.songs_loaded = false; self.artists_loaded = false; self.favorites_loaded = false;
        self.cancel_favorites_refresh();
        self.prefetch_started = false;
        self.home = HomeState::default();
        self.playlists.clear(); self.playlists_loaded = false; self.playlists_loading = false; self.playlists_error.clear();
        self.detail = DetailState::default();
        self.search = SearchState::default();
        self.mixes.clear(); self.mixes_ready = false; self.mixes_loading = false;
        self.mixes_nonce = self.mixes_nonce.wrapping_add(1);
        self.mixes_job_seq = self.mixes_job_seq.wrapping_add(1);
        self.radar_auto_requested = false;
        self.radar_hidden.clear(); self.radar_unfollowed.clear();
        self.radar_store_seq = self.radar_store_seq.wrapping_add(1);
        self.radar_store_data_reset();
        self.ui.available_genres.clear();
        self.ui.music_folders.clear();
    }

    fn radar_store_data_reset(&mut self) {
        self.radar_releases.clear();
        self.radar_in_library.clear();
        self.radar_loaded = false;
        self.radar_loading = false;
        self.radar_error.clear();
        self.radar_track_lists.clear();
        self.radar_track_loading.clear();
        self.radar_track_errors.clear();
    }

    /// Cancel any in-flight connection result and start a fresh attempt.
    fn start_connect(&mut self, server: Server) {
        self.connect_attempt = 0;
        self.reconnect_at = None;
        if !self.connection_server_id.is_empty() && self.connection_server_id != server.id {
            // The active server changed outside use_server (for example a new
            // server was saved in Settings). Never show the previous server's
            // library while the new one is connecting.
            self.logout_cleanup();
        }
        self.start_connect_attempt(server);
    }

    fn start_connect_attempt(&mut self, server: Server) {
        self.connect_generation = self.connect_generation.wrapping_add(1);
        let generation = self.connect_generation;
        let was_connected = self.connected;
        let client = Arc::new(self.make_client(&server));
        self.client = Some(client.clone());
        self.images.configure(self.paths.clone(), Some(client.clone()));
        if was_connected {
            // Refreshing an already open library keeps the shell usable while
            // the probe runs instead of dropping back to the Welcome screen.
            self.offline_browsing = true;
        }
        self.connected = false;
        self.connecting = true;
        self.connect_started_at = Some(Instant::now());
        self.reconnect_at = None;
        self.connect_error.clear();
        self.connection_server_id = server.id.clone();
        // Results from requests made by the previous generation are ignored,
        // so clear their loading flags instead of leaving spinners stuck.
        self.home.loading = false;
        self.playlists_loading = false;
        self.search.loading = false;
        self.detail.loading = false;
        self.cancel_favorites_refresh();
        self.set_note(String::new());
        let tx = self.tx.clone();
        let sid = server.id.clone();
        std::thread::spawn(move || {
            let res = client.ping();
            let _ = tx.send(BackendMsg::PingDone { server_id: sid, generation, result: res });
        });
    }

    fn on_connect_success(&mut self, server_id: String) {
        self.connected = true;
        self.connecting = false;
        self.connect_started_at = None;
        self.offline_browsing = false;
        self.connect_error.clear();
        self.connect_attempt = 0;
        self.reconnect_at = None;
        self.connection_server_id = server_id;
        self.set_note(String::new());
        self.load_radar_store();
        self.resume_waiting_downloads();
        self.load_home();
        self.load_playlists();
        self.start_prefetch();
        self.maybe_auto_refresh_radar();
    }

    fn on_connect_failure(&mut self, raw: &str) {
        self.record_connect_failure(friendly_connect_error(raw));
    }

    fn record_connect_failure(&mut self, message: String) {
        self.connected = false;
        self.connecting = false;
        self.connect_started_at = None;
        self.client = None;
        self.images.configure(self.paths.clone(), None);
        self.connect_error = message.clone();
        self.connect_attempt = self.connect_attempt.saturating_add(1);
        if self.connect_attempt < MAX_AUTO_RECONNECT_ATTEMPTS {
            self.reconnect_at = Some(Instant::now() + reconnect_delay(self.connect_attempt));
        } else {
            self.reconnect_at = None;
        }
        // Offline Mode with local downloads should land directly in the shell;
        // otherwise the Welcome screen offers Retry and Open Downloads.
        if self.cfg.offline_mode && !self.downloads.is_empty() {
            self.offline_browsing = true;
        }
        // Log only the first and final failure so background retries do not
        // spam the log/notification with identical errors.
        let should_note = self.connect_attempt == 1
            || self.connect_attempt == MAX_AUTO_RECONNECT_ATTEMPTS;
        if should_note && (self.note != message || self.note_level != NoteLevel::Error || self.note_scope != NoteScope::Servers) {
            self.set_note_error_scoped(message, NoteScope::Servers);
        }
    }

    fn retry_connect_attempt(&mut self) {
        if self.connecting || self.connected {
            return;
        }
        let Some(server) = self.current_server().filter(|s| !s.url.trim().is_empty()) else {
            self.reconnect_at = None;
            return;
        };
        self.start_connect_attempt(server);
    }

    /// Manual "Retry" from the Welcome screen or server menu. Resets the
    /// backoff streak and probes immediately.
    pub fn retry_connection_now(&mut self) {
        self.connect_attempt = 0;
        self.reconnect_at = None;
        if let Some(server) = self.current_server().filter(|s| !s.url.trim().is_empty()) {
            self.start_connect(server);
        }
    }

    pub fn open_offline_downloads(&mut self) {
        self.offline_browsing = true;
        self.route = Route::Downloads;
        self.section_route = "downloads".into();
        self.ui.page_route = Route::Downloads;
        self.ui.route_fade = None;
        self.history = vec![Route::Downloads];
        self.history_idx = 0;
    }

    /// A background request failed with a transport error while we were
    /// connected. Move into the offline shell and start a bounded reconnect
    /// instead of leaving the UI pretending to be online.
    fn handle_background_failure(&mut self, raw: &str) {
        if self.connected && !self.connecting && is_connectivity_failure(raw) {
            self.offline_browsing = true;
            self.connect_attempt = 0;
            self.reconnect_at = None;
            if let Some(server) = self.current_server().filter(|s| !s.url.trim().is_empty()) {
                self.start_connect_attempt(server);
            } else {
                self.record_connect_failure(friendly_connect_error(raw));
            }
            self.set_note_error_scoped(i18n::t("Connection lost — reconnecting…").to_string(), NoteScope::Servers);
        }
    }

    /// Called every frame (including while minimized) to advance retries and
    /// recover from a connection probe that never reported a result.
    fn poll_connection(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        // Servers can also be removed from the Settings UI directly. If the
        // last server is gone (or the active id changed without a connect),
        // drop the now-orphaned connection state instead of showing a stale
        // "Connecting..." screen forever.
        if self.cfg.servers.is_empty() && self.cfg.current_server.is_empty()
            && (self.connected || self.connecting || self.client.is_some() || self.reconnect_at.is_some())
        {
            self.logout_cleanup();
        } else if self.connecting && !self.connection_server_id.is_empty()
            && self.connection_server_id != self.cfg.current_server
        {
            self.connect_generation = self.connect_generation.wrapping_add(1);
            self.connecting = false;
            self.connected = false;
            self.connect_started_at = None;
            self.reconnect_at = None;
            self.connect_error.clear();
            self.client = None;
            self.images.configure(self.paths.clone(), None);
        }
        if self.connecting {
            if let Some(started) = self.connect_started_at {
                if now.saturating_duration_since(started) >= CONNECT_STALL_TIMEOUT {
                    // Invalidate the stalled probe so a late result cannot
                    // revive an old connection attempt.
                    self.connect_generation = self.connect_generation.wrapping_add(1);
                    self.record_connect_failure(i18n::t("Connection timed out — check the address").to_string());
                }
            }
            if self.connecting {
                let until_retry = self.reconnect_at
                    .map(|t| t.saturating_duration_since(now))
                    .unwrap_or(Duration::from_millis(250));
                ctx.request_repaint_after(until_retry.min(Duration::from_millis(250)));
            }
        }
        if !self.connected && !self.connecting {
            if let Some(due) = self.reconnect_at {
                if now >= due {
                    self.reconnect_at = None;
                    self.retry_connect_attempt();
                } else {
                    let remaining = due.saturating_duration_since(now);
                    ctx.request_repaint_after(remaining.min(Duration::from_millis(250)));
                }
            }
        }
    }

    /// Returns a page slice of the library sorted by `sort`, caching the sorted
    /// copy so repaints while sorted do not re-sort the entire library.
    pub fn sorted_library_page(&mut self, sort: SongSort, start: usize, end: usize) -> Vec<Song> {
        let cache_valid = self.sorted_library_cache.as_ref().is_some_and(|cache| {
            cache.sort == sort
                && cache.library_rev == self.library_rev
                && cache.ratings_rev == self.ratings_rev
        });
        if !cache_valid {
            let mut songs = self.library_songs.clone();
            pages_library::sort_songs(&mut songs, sort, &self.ratings);
            self.sorted_library_cache = Some(SortedLibraryCache {
                sort,
                library_rev: self.library_rev,
                ratings_rev: self.ratings_rev,
                songs,
            });
        }
        let cache = self.sorted_library_cache.as_ref().unwrap();
        let len = cache.songs.len();
        let end = end.min(len);
        let start = start.min(end);
        cache.songs[start..end].to_vec()
    }

    fn song_slice_signature(songs: &[Song]) -> u64 {
        let mut hash: u64 = 1469598103934665603;
        let mix = |hash: &mut u64, bytes: &[u8]| {
            for b in bytes {
                *hash ^= *b as u64;
                *hash = hash.wrapping_mul(1099511628211);
            }
        };
        mix(&mut hash, &(songs.len() as u64).to_le_bytes());
        for song in songs {
            mix(&mut hash, song.id.as_bytes());
            mix(&mut hash, &[0]);
            mix(&mut hash, song.title.as_bytes());
            mix(&mut hash, &[0]);
            mix(&mut hash, song.artist.as_bytes());
            mix(&mut hash, &song.duration.to_le_bytes());
            mix(&mut hash, &song.user_rating.to_le_bytes());
        }
        hash
    }

    /// Returns a cached sorted copy for song tables (used for large tables so
    /// repaints do not re-sort the same slice every frame).
    pub fn sorted_songs_view(&mut self, key: &str, sort: SongSort, songs: &[Song]) -> Arc<Vec<Song>> {
        let signature = Self::song_slice_signature(songs);
        let valid = self.song_view_cache.get(key).is_some_and(|cache| {
            cache.sort == sort
                && cache.ratings_rev == self.ratings_rev
                && cache.signature == signature
        });
        if !valid {
            let mut sorted = songs.to_vec();
            pages_library::sort_songs(&mut sorted, sort, &self.ratings);
            self.song_view_cache.insert(
                key.to_string(),
                SortedSongsViewCache {
                    sort,
                    ratings_rev: self.ratings_rev,
                    signature,
                    songs: Arc::new(sorted),
                },
            );
        }
        self.song_view_cache.get(key).unwrap().songs.clone()
    }

    pub fn refresh_home(&mut self) {
        if self.cfg.offline_mode { return; }
        if let Some(client) = self.client.clone() {
            client.clear_api_cache();
        }
        self.set_note_info_scoped(i18n::t("Refreshing server..."), NoteScope::Servers);
        self.load_home();
        self.start_prefetch_preserving_favorites();
    }

    pub fn load_home(&mut self) {
        let Some(client) = self.client.clone() else {
            if self.offline_browsing || self.cfg.offline_mode {
                self.home.loading = false;
                if !self.home.loaded || self.home.error.is_empty() {
                    self.home.loaded = true;
                    self.home.error = i18n::t("Aura can't reach your server right now.").to_string();
                }
            }
            return;
        };
        self.home_seq += 1;
        let seq = self.home_seq;
        let generation = self.connect_generation;
        self.home.loading = true; self.home.error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let newest = client.get_album_list2("newest", 12, 0);
            let recent = client.get_album_list2("recent", 8, 0);
            let frequent = client.get_album_list2("frequent", 8, 0);
            // Random must bypass the persistent API response cache, otherwise
            // pressing Refresh returns the same cached list.
            let random = client.get_album_list2_fresh("random", 12, 0);
            let error = newest.as_ref().err().cloned();
            let _ = tx.send(BackendMsg::HomeLoaded {
                seq, generation, newest: newest.unwrap_or_default(), recent: recent.unwrap_or_default(), frequent: frequent.unwrap_or_default(), random: random.unwrap_or_default(), error,
            });
        });
    }

    pub fn load_playlists(&mut self) {
        let Some(client) = self.client.clone() else { return; };
        if self.playlists_loading { return; }
        let generation = self.connect_generation;
        self.playlists_loading = true; self.playlists_error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.get_playlists();
            let _ = tx.send(BackendMsg::PlaylistsLoaded { generation, result: res });
        });
    }

    fn library_cache_path_for_key(&self, key: &str) -> PathBuf {
        let hash = md5::compute(key.as_bytes());
        self.paths
            .data_dir
            .join(format!("library-{:x}.json", hash))
    }

    fn save_library_cache(&self, snapshot: Arc<LibrarySnapshot>) {
        if snapshot.server_key.is_empty() { return; }
        // Save to the cache path of the server that produced the snapshot,
        // never to whichever server happens to be selected right now.
        let path = self.library_cache_path_for_key(&snapshot.server_key);
        let _ = std::thread::Builder::new()
            .name("aurora-library-cache".into())
            .spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let cache = LibraryCacheRef {
                    server_key: &snapshot.server_key,
                    songs: &snapshot.songs,
                    albums: &snapshot.albums,
                };
                let Ok(bytes) = serde_json::to_vec(&cache) else { return; };
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            });
    }

    pub fn start_prefetch(&mut self) {
        self.start_prefetch_impl(false);
    }
    fn start_prefetch_preserving_favorites(&mut self) {
        // A home refresh should not blank the Favorites shelves while the new
        // favorite list is still loading; keep the old list until it arrives.
        self.start_prefetch_impl(true);
    }
    fn start_prefetch_impl(&mut self, preserve_favorites: bool) {
        let Some(client) = self.client.clone() else { return; };
        let server = client.server().clone();
        self.prefetch_seq += 1;
        let seq = self.prefetch_seq;
        let generation = self.connect_generation;
        self.prefetch_started = true;
        self.albums_loaded = false; self.songs_loaded = false; self.artists_loaded = false;
        if !preserve_favorites {
            self.favorites_loaded = false;
            self.starred = Starred2::default();
            self.starred_song_ids.clear();
            self.starred_album_ids.clear();
            self.starred_artist_ids.clear();
        }
        self.library_albums.clear(); self.library_artists.clear(); self.library_songs.clear();
        self.cancel_favorites_refresh();
        self.library_snapshot = None;
        // Keep the current mix shelf visible while a home refresh reloads the
        // library; clearing it changes the page height and makes the list jump.
        self.mixes_ready = false; self.mixes_loading = true;
        if !preserve_favorites { self.mixes.clear(); }
        self.mixes_job_seq = self.mixes_job_seq.wrapping_add(1);
        self.library_rev = self.library_rev.wrapping_add(1);

        let server_key = library_cache_key(&server);
        let cache_path = self.library_cache_path_for_key(&server_key);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // Reuse the persisted library snapshot across restarts: the cached
            // songs/albums are read and parsed off the UI thread, then sent to
            // the UI immediately while the background sync only checks newly
            // added albums for genuinely new tracks.
            let mut incremental = false;
            let mut known_album_counts: HashMap<String, i32> = HashMap::new();
            let mut known_song_ids: HashSet<String> = HashSet::new();
            let mut snapshot_songs: Vec<Song> = Vec::new();
            let mut snapshot_albums: Vec<Album> = Vec::new();
            let mut first_error: Option<String> = None;
            if let Ok(bytes) = std::fs::read(&cache_path) {
                match serde_json::from_slice::<LibraryCache>(&bytes) {
                    Ok(cache) if cache.matches_server(&server_key) => {
                        let LibraryCache { songs, albums, .. } = cache;
                        if !songs.is_empty() {
                            incremental = true;
                            known_album_counts = albums
                                .iter()
                                .filter(|a| !a.id.is_empty())
                                .map(|a| (a.id.clone(), a.song_count))
                                .collect();
                            known_song_ids = songs
                                .iter()
                                .filter(|s| !s.id.is_empty())
                                .map(|s| s.id.clone())
                                .collect();
                            // Clone here on the worker: one copy streams to the UI,
                            // one stays in the immutable snapshot for mix generation
                            // and cache serialization.
                            let _ = tx.send(BackendMsg::LibraryCacheLoaded {
                                seq,
                                generation,
                                songs: songs.clone(),
                                albums: albums.clone(),
                            });
                            snapshot_songs = songs;
                            snapshot_albums = albums;
                        }
                    }
                    _ => {
                        // Legacy caches (no server binding) and caches from a
                        // different server cannot be trusted; drop and rebuild.
                        let _ = std::fs::remove_file(&cache_path);
                    }
                }
            }
            match client.get_starred2() {
                Ok(starred) => { let _ = tx.send(BackendMsg::StarredLoaded { generation, starred }); }
                Err(e) => {
                    if first_error.is_none() { first_error = Some(e); }
                    let _ = tx.send(BackendMsg::StarredLoaded { generation, starred: Starred2::default() });
                }
            }
            match client.get_artists() {
                Ok(artists) => { let _ = tx.send(BackendMsg::ArtistsLoaded { generation, artists }); }
                Err(e) => { if first_error.is_none() { first_error = Some(e); } }
            }
            match client.get_playlists() {
                Ok(playlists) => { let _ = tx.send(BackendMsg::PlaylistsLoaded { generation, result: Ok(playlists) }); }
                Err(e) => {
                    if first_error.is_none() { first_error = Some(e.clone()); }
                    let _ = tx.send(BackendMsg::PlaylistsLoaded { generation, result: Err(e) });
                }
            }
            if incremental {
                let mut known_albums = known_album_counts;
                let mut known_songs = known_song_ids;
                let mut new_songs: Vec<Song> = Vec::new();
                let mut updated_albums: Vec<Album> = Vec::new();
                let mut offset = 0;
                loop {
                    let albums = match client.get_album_list2_fresh("newest", 500, offset) {
                        Ok(v) if !v.is_empty() => v,
                        Ok(_) => break,
                        Err(e) => {
                            if first_error.is_none() { first_error = Some(e); }
                            break;
                        }
                    };
                    let n = albums.len();
                    let mut found_change = false;
                    for album in albums {
                        let cached_count = known_albums.get(&album.id).copied();
                        if cached_count == Some(album.song_count) && !album.id.is_empty() {
                            continue;
                        }
                        found_change = true;
                        match client.get_album_fresh(&album.id) {
                            Ok(aw) => {
                                let mut meta = aw.album;
                                if meta.id.is_empty() {
                                    meta = album;
                                }
                                known_albums.insert(meta.id.clone(), meta.song_count);
                                for song in aw.songs {
                                    if song.id.is_empty() || known_songs.insert(song.id.clone()) {
                                        new_songs.push(song);
                                    }
                                }
                                updated_albums.push(meta);
                            }
                            Err(e) => { if first_error.is_none() { first_error = Some(e); } }
                        }
                    }
                    if n < 500 || !found_change {
                        break;
                    }
                    offset += 500;
                }
                if !new_songs.is_empty() || !updated_albums.is_empty() {
                    // Mirror the same delta merge the UI will perform so the
                    // worker-built snapshot matches library_songs/library_albums.
                    for album in &updated_albums {
                        if !album.id.is_empty() {
                            if let Some(existing) = snapshot_albums.iter_mut().find(|a| a.id == album.id) {
                                *existing = album.clone();
                                continue;
                            }
                        }
                        snapshot_albums.push(album.clone());
                    }
                    let mut known: HashSet<String> = snapshot_songs.iter().map(|s| s.id.clone()).filter(|id| !id.is_empty()).collect();
                    for song in &new_songs {
                        if song.id.is_empty() || known.insert(song.id.clone()) {
                            snapshot_songs.push(song.clone());
                        }
                    }
                    let _ = tx.send(BackendMsg::LibraryDelta {
                        seq,
                        generation,
                        songs: new_songs,
                        albums: updated_albums,
                    });
                }
                let _ = tx.send(BackendMsg::PrefetchAlbumsDone { seq, generation });
                let snapshot = Arc::new(LibrarySnapshot {
                    server_key: server_key.clone(),
                    songs: snapshot_songs,
                    albums: snapshot_albums,
                });
                let _ = tx.send(BackendMsg::PrefetchSongsDone { seq, generation, complete: true, snapshot, error: first_error });
            } else {
                let mut albums_complete = true;
                let mut offset = 0;
                loop {
                    match client.get_album_list2("alphabeticalByName", 500, offset) {
                        Ok(mut albums) => {
                            let n = albums.len();
                            snapshot_albums.extend(albums.iter().cloned());
                            let _ = tx.send(BackendMsg::AlbumsPage { seq, generation, albums: std::mem::take(&mut albums) });
                            if n < 500 { break; }
                            offset += 500;
                        }
                        Err(e) => {
                            albums_complete = false;
                            if first_error.is_none() { first_error = Some(e); }
                            break;
                        }
                    }
                }
                let _ = tx.send(BackendMsg::PrefetchAlbumsDone { seq, generation });
                let mut songs_complete = true;
                let mut offset = 0;
                loop {
                    match client.search3_offset("", 0, 0, 500, 0, 0, offset) {
                        Ok(mut res) => {
                            let n = res.songs.len();
                            snapshot_songs.extend(res.songs.iter().cloned());
                            let _ = tx.send(BackendMsg::SongsPage { seq, generation, songs: std::mem::take(&mut res.songs) });
                            if n < 500 { break; }
                            offset += 500;
                        }
                        Err(e) => {
                            songs_complete = false;
                            if first_error.is_none() { first_error = Some(e); }
                            break;
                        }
                    }
                }
                let snapshot = Arc::new(LibrarySnapshot {
                    server_key: server_key.clone(),
                    songs: snapshot_songs,
                    albums: snapshot_albums,
                });
                let _ = tx.send(BackendMsg::PrefetchSongsDone {
                    seq,
                    generation,
                    complete: albums_complete && songs_complete,
                    snapshot,
                    error: first_error,
                });
            }
        });
    }

    pub fn record_search_history(&mut self, query: &str) {
        if remember_search(&mut self.cfg.search_history, query) {
            self.persist_config();
        }
    }

    pub fn remove_search_history(&mut self, query: &str) {
        if forget_search(&mut self.cfg.search_history, query) {
            self.persist_config();
        }
    }

    pub fn clear_search_history(&mut self) {
        if !self.cfg.search_history.is_empty() {
            self.cfg.search_history.clear();
            self.persist_config();
        }
    }

    pub fn start_search(&mut self, query: &str) {
        let q = query.trim().to_string();
        self.ui.search_query = q.clone();
        self.search.query = q.clone();
        self.select_route(Route::Search);
        self.search_seq += 1;
        let seq = self.search_seq;
        if q.is_empty() { self.search.result = SearchResult3::default(); self.search.loading = false; self.search.loaded = false; return; }
        self.record_search_history(&q);
        let Some(client) = self.client.clone() else { self.search.error = i18n::t("not connected").into(); return; };
        let generation = self.connect_generation;
        self.search.loading = true; self.search.loaded = false; self.search.error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.search3(&q, 10, 20, 50);
            let _ = tx.send(BackendMsg::SearchDone { seq, generation, query: q, result: res });
        });
    }

    fn load_detail(&mut self, kind: DetailKind, id: String) {
        self.detail = DetailState { kind: Some(kind.clone()), id: id.clone(), loading: true, ..Default::default() };
        let Some(client) = self.client.clone() else { return; };
        let generation = self.connect_generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            match kind {
                DetailKind::Album => { let res = client.get_album(&id); let _ = tx.send(BackendMsg::DetailAlbum { generation, id, result: res }); }
                DetailKind::Artist => { let res = client.get_artist(&id); let _ = tx.send(BackendMsg::DetailArtist { generation, id, result: res }); }
                DetailKind::Playlist => { let res = client.get_playlist(&id); let _ = tx.send(BackendMsg::DetailPlaylist { generation, id, result: res }); }
            }
        });
    }
    pub fn open_album(&mut self, album: Album) {
        let id = album.id.clone();
        if id.is_empty() { return; }
        self.select_route(Route::Detail(DetailKind::Album, id));
    }
    pub fn open_album_by_id(&mut self, id: &str) {
        self.open_album(Album { id: id.to_string(), ..Default::default() });
    }
    pub fn open_song_album(&mut self, song: &Song) {
        if !song.album_id.is_empty() { self.open_album_by_id(&song.album_id); }
        else if !song.artist_id.is_empty() { self.open_artist_by_id(&song.artist_id); }
    }
    pub fn open_album_for_song(&mut self, song: &Song) {
        if !song.album_id.is_empty() {
            self.open_album_by_id(&song.album_id);
            return;
        }
        let album_name = song.album.trim();
        if album_name.is_empty() {
            return;
        }
        let fold = |s: &str| s.trim().to_lowercase();
        let target = fold(album_name);
        let artist = fold(&song.artist);
        let album = self
            .library_albums
            .iter()
            .find(|a| {
                fold(&a.name) == target
                    && (artist.is_empty()
                        || fold(&a.artist).contains(&artist)
                        || artist.contains(&fold(&a.artist)))
            })
            .or_else(|| {
                self.library_albums
                    .iter()
                    .find(|a| fold(&a.name) == target)
            })
            .cloned();
        if let Some(album) = album {
            self.open_album(album);
        }
    }
    pub fn open_playlist_rename(&mut self, id: &str, name: &str) { self.ui.menu = Some(MenuTarget::RenamePlaylist(id.to_string(), name.to_string())); }
    pub fn open_playlist_delete(&mut self, id: &str, name: &str) { self.ui.menu = Some(MenuTarget::DeletePlaylist(id.to_string(), name.to_string())); }
    pub fn open_track_menu(&mut self, song: &Song, pos: Pos2) { self.ui.menu = Some(MenuTarget::Track(song.clone())); self.ui.menu_pos = pos; }
    pub fn open_album_menu(&mut self, album: &Album, pos: Pos2) { self.ui.menu = Some(MenuTarget::Album(album.clone())); self.ui.menu_pos = pos; }
    pub fn open_artist_menu(&mut self, artist: &Artist, pos: Pos2) { self.ui.menu = Some(MenuTarget::Artist(artist.clone())); self.ui.menu_pos = pos; }
    pub fn open_artist(&mut self, artist: Artist) {
        let mut id = artist.id.clone();
        if id.is_empty() { id = self.find_artist_id(&artist.name); }
        if id.is_empty() { return; }
        self.select_route(Route::Detail(DetailKind::Artist, id));
    }
    pub fn open_artist_by_id(&mut self, id: &str) {
        self.open_artist(Artist { id: id.to_string(), ..Default::default() });
    }
    pub fn open_playlist(&mut self, id: String) {
        if id.is_empty() { return; }
        self.select_route(Route::Detail(DetailKind::Playlist, id));
    }

    fn enter_route(&mut self, route: &Route) {
        self.section_route = route.section().to_string();
        self.ui.page_route = route.clone();
        match route {
            Route::Home => {
                if !self.home.loaded || !self.home.error.is_empty() {
                    self.load_home();
                }
            }
            Route::Radar => { self.maybe_auto_refresh_radar(); }
            Route::Wrapped => { self.recompute_wrapped(); }
            Route::RecentlyPlayed | Route::FrequentlyPlayed | Route::Random => {
                if !self.home.loaded && !self.home.loading {
                    self.load_home();
                }
            }
            Route::Detail(kind, id) => { self.load_detail(kind.clone(), id.clone()); }
            _ => {}
        }
    }
    fn commit_route_change(&mut self, target: Route, history_target: Option<usize>) {
        if let Some(idx) = history_target {
            if idx >= self.history.len() { return; }
            self.history_idx = idx;
            self.route = self.history[idx].clone();
        } else {
            if self.route == target { return; }
            if self.history_idx + 1 < self.history.len() {
                self.history.truncate(self.history_idx + 1);
            }
            self.history.push(target);
            self.history_idx = self.history.len().saturating_sub(1);
            self.route = self.history[self.history_idx].clone();
        }
        let route = self.route.clone();
        self.enter_route(&route);
    }
    fn route_fade_alpha_at(fade: &crate::state::RouteFade, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(fade.start).as_secs_f32();
        match fade.phase {
            crate::state::RouteFadePhase::Out => {
                let t = (elapsed / ROUTE_FADE_OUT_SECS).clamp(0.0, 1.0);
                let e = t * t * (3.0 - 2.0 * t);
                fade.from_alpha * (1.0 - e)
            }
            crate::state::RouteFadePhase::In => {
                let t = (elapsed / ROUTE_FADE_IN_SECS).clamp(0.0, 1.0);
                let e = t * t * (3.0 - 2.0 * t);
                fade.from_alpha + (1.0 - fade.from_alpha) * e
            }
        }
    }
    fn begin_route_transition(&mut self, target: Route, history_target: Option<usize>) {
        let now = Instant::now();
        let active = self.ui.route_fade.clone();
        if history_target.is_none() && target == self.route {
            if let Some(fade) = active.clone() {
                if fade.phase == crate::state::RouteFadePhase::Out {
                    // Navigating back to the page that is currently fading out:
                    // cancel the switch and fade it back in.
                    let alpha = Self::route_fade_alpha_at(&fade, now);
                    self.ui.route_fade = Some(crate::state::RouteFade {
                        target: self.route.clone(),
                        phase: crate::state::RouteFadePhase::In,
                        start: now,
                        from_alpha: alpha,
                        history_target: None,
                    });
                }
            }
            return;
        }
        if crate::splash::motion_reduced(&self.cfg.motion) {
            self.ui.route_fade = None;
            self.commit_route_change(target, history_target);
            return;
        }
        let from_alpha = active
            .as_ref()
            .map(|fade| Self::route_fade_alpha_at(fade, now))
            .unwrap_or(1.0);
        self.ui.route_fade = Some(crate::state::RouteFade {
            target,
            phase: crate::state::RouteFadePhase::Out,
            start: now,
            from_alpha,
            history_target,
        });
    }
    /// Route that navigation UI should treat as active. During the fade-out
    /// half of a page transition the target is already chosen, so selectors
    /// can highlight it immediately instead of waiting for the fade to finish.
    pub fn displayed_route(&self) -> &Route {
        match &self.ui.route_fade {
            Some(fade) if fade.phase == crate::state::RouteFadePhase::Out => &fade.target,
            _ => &self.route,
        }
    }
    pub fn select_route(&mut self, route: Route) {
        self.begin_route_transition(route, None);
    }
    pub fn go_history(&mut self, delta: i32) {
        let target = self.history_idx as i32 + delta;
        if target < 0 || target as usize >= self.history.len() { return; }
        let new_idx = target as usize;
        if new_idx == self.history_idx { return; }
        let route = self.history[new_idx].clone();
        self.begin_route_transition(route, Some(new_idx));
    }
    pub fn back(&mut self) { self.go_history(-1); }
    pub fn forward(&mut self) { self.go_history(1); }
    pub fn go_back(&mut self) { self.go_history(-1); }
    pub fn go_forward(&mut self) { self.go_history(1); }
    pub fn can_go_back(&self) -> bool { self.history_idx > 0 }
    pub fn can_go_forward(&self) -> bool { self.history_idx + 1 < self.history.len() }
    pub fn play_album_shuffle(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return; };
        let id = id.to_string(); let tx = self.tx.clone();
        std::thread::spawn(move || { let res = client.get_album(&id); let _ = tx.send(BackendMsg::PlayAlbumLoaded { id, result: res, shuffle: true }); });
    }
    pub fn open_settings(&mut self) { self.select_route(Route::Settings); }
    pub fn close_now_playing(&mut self) { self.ui.now_playing_open = false; }
    pub fn toggle_now_playing(&mut self) {
        if self.ui.now_playing_open { self.ui.now_playing_open = false; return; }
        if self.current_song.is_none() { return; }
        self.ui.now_playing_open = true;
        self.ensure_lyrics();
    }
    pub fn toggle_lyrics(&mut self) {
        self.ui.lyrics_open = !self.ui.lyrics_open;
        if self.ui.lyrics_open { self.ui.queue_open = false; self.ensure_lyrics(); }
    }
    pub fn toggle_queue(&mut self) {
        self.ui.queue_open = !self.ui.queue_open;
        if self.ui.queue_open { self.ui.lyrics_open = false; }
    }
    pub fn toggle_tuner(&mut self) { self.ui.tuner_open = !self.ui.tuner_open; if self.ui.tuner_open { self.ui.menu = Some(MenuTarget::Tuner); } else if matches!(self.ui.menu, Some(MenuTarget::Tuner)) { self.ui.menu = None; } }
    pub fn set_pitch(&mut self, semitones: i32) {
        self.pitch_semitones = semitones.clamp(-6, 6);
        self.ui.tune_pitch_semitones = self.pitch_semitones;
        self.audio.set_pitch(self.pitch_algorithm, self.pitch_semitones);
    }
    pub fn set_pitch_algorithm(&mut self, algorithm: PitchAlgorithm) {
        if self.pitch_algorithm == algorithm {
            return;
        }
        self.pitch_algorithm = algorithm;
        self.cfg.pitch_algorithm = algorithm.as_setting().to_string();
        self.audio.set_pitch(algorithm, self.pitch_semitones);
        self.persist_config();
    }

    fn current_song_index_in(&self, songs: &[Song]) -> Option<usize> {
        let current = self.current_song.as_ref()?;
        if !current.id.is_empty() {
            if let Some(index) = songs.iter().position(|s| s.id == current.id) {
                return Some(index);
            }
        }
        songs.iter().position(|s| {
            s.title == current.title && s.artist == current.artist && s.album == current.album
        })
    }
    fn sync_last_queue_config(&mut self) {
        self.cfg.last_queue = self.queue.clone();
        self.cfg.last_track = self.queue_pos;
        self.cfg.last_queue_original = self.queue_original.clone().unwrap_or_default();
    }
    fn shuffle_current_queue(&mut self) {
        if self.queue.is_empty() {
            self.queue_original = None;
            return;
        }
        if self.queue_original.is_none() {
            self.queue_original = Some(self.queue.clone());
        }
        let base = self.queue_original.clone().unwrap_or_else(|| self.queue.clone());
        let keep_first = if self.current_song.is_some() {
            self.current_song_index_in(&base)
                .or_else(|| self.current_song_index_in(&self.queue))
        } else {
            None
        };
        let order = random_permutation(base.len(), shuffle_seed(), keep_first);
        self.queue = reorder_songs(&base, &order);
        self.queue_pos = 0;
    }
    fn restore_queue_order(&mut self) {
        let Some(original) = self.queue_original.take() else { return; };
        let current = self.current_song_index_in(&original);
        self.queue = original;
        if let Some(index) = current {
            self.queue_pos = index as i32;
        } else if self.queue.is_empty() {
            self.queue_pos = 0;
        } else {
            self.queue_pos = self.queue_pos.clamp(0, self.queue.len() as i32 - 1);
        }
    }
    pub fn set_shuffle(&mut self, on: bool) {
        if self.shuffle == on { return; }
        self.shuffle = on;
        self.cfg.shuffle = on;
        if on {
            self.shuffle_current_queue();
        } else {
            self.restore_queue_order();
        }
        self.sync_last_queue_config();
        self.persist_config();
    }
    pub fn play_list(&mut self, songs: &[Song], start: usize, shuffle: bool) {
        if songs.is_empty() { return; }
        let original = songs.to_vec();
        let start = start.min(original.len() - 1);
        if shuffle {
            self.shuffle = true;
            self.cfg.shuffle = true;
        }
        if self.shuffle {
            // The explicit Shuffle action starts with a fully random track;
            // playing from a regular Play button keeps the chosen track first.
            let keep_first = (!shuffle).then_some(start);
            let order = random_permutation(original.len(), shuffle_seed(), keep_first);
            self.queue = reorder_songs(&original, &order);
            self.queue_original = Some(original);
            self.queue_pos = 0;
        } else {
            self.queue = original;
            self.queue_original = None;
            self.queue_pos = start as i32;
        }
        self.play_current();
    }
    pub fn play_album_id(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return; };
        let id = id.to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.get_album(&id);
            let _ = tx.send(BackendMsg::PlayAlbumLoaded { id, result: res, shuffle: false });
        });
    }
    pub fn play_album(&mut self, album: &Album) {
        // If songs are already in library, filter them for instant playback.
        let songs: Vec<Song> = self.library_songs.iter().filter(|s| s.album_id == album.id).cloned().collect();
        if !songs.is_empty() { self.play_list(&songs, 0, false); } else { self.play_album_id(&album.id); }
    }
    fn song_matches_artist(song: &Song, artist: &Artist) -> bool {
        let id = artist.id.trim();
        if !id.is_empty()
            && (song.artist_id.trim() == id
                || song.artists.iter().any(|a| a.id.trim() == id))
        {
            return true;
        }
        let name = artist.name.trim();
        if name.is_empty() {
            return false;
        }
        song.artist.trim().eq_ignore_ascii_case(name)
            || song.artists.iter().any(|a| a.name.trim().eq_ignore_ascii_case(name))
            || song
                .artist
                .split(';')
                .any(|part| part.trim().eq_ignore_ascii_case(name))
    }
    pub fn artist_songs(&self, artist: &Artist) -> Vec<Song> {
        self.library_songs
            .iter()
            .filter(|s| Self::song_matches_artist(s, artist))
            .cloned()
            .collect()
    }
    pub fn play_artist(&mut self, artist: &Artist) {
        let songs = self.artist_songs(artist);
        if !songs.is_empty() { self.play_list(&songs, 0, false); return; }
        let Some(client) = self.client.clone() else { return; };
        let name = artist.name.clone(); let tx = self.tx.clone();
        let generation = self.connect_generation;
        std::thread::spawn(move || {
            let res = client.search3(&name, 0, 0, 50).map(|r| r.songs);
            let _ = tx.send(BackendMsg::PlayArtistLoaded { generation, name, result: res });
        });
    }
    pub fn queue_play_at(&mut self, idx: i32) {
        if idx < 0 || idx as usize >= self.queue.len() { return; }
        self.queue_pos = idx;
        self.play_current();
    }
    pub fn play_song_now(&mut self, song: &Song) { self.play_list(&[song.clone()], 0, false); }
    pub fn play_next(&mut self, song: &Song) { self.play_next_song(song); }
    pub fn play_next_song(&mut self, song: &Song) {
        let pos = (self.queue_pos + 1).clamp(0, self.queue.len() as i32) as usize;
        self.queue.insert(pos, song.clone());
        if let Some(original) = self.queue_original.as_mut() {
            let after = self
                .current_song
                .as_ref()
                .and_then(|cur| {
                    if cur.id.is_empty() { return None; }
                    original.iter().position(|s| s.id == cur.id).map(|i| i + 1)
                })
                .unwrap_or(original.len());
            original.insert(after.min(original.len()), song.clone());
        }
        self.sync_last_queue_config();
        self.config_dirty = true;
    }
    pub fn add_to_queue(&mut self, song: &Song) {
        self.queue.push(song.clone());
        if let Some(original) = self.queue_original.as_mut() {
            original.push(song.clone());
        }
        self.sync_last_queue_config();
        self.config_dirty = true;
    }
    pub fn play_current(&mut self) {
        let Some(song) = self.queue.get(self.queue_pos.max(0) as usize).cloned() else { return; };
        self.finalize_listen_session(true);
        self.current_song = Some(song.clone());
        self.pitch_semitones = 0;
        self.ui.tune_pitch_semitones = 0;
        // The audio engine resets the incoming player to 1.0; don't send a
        // global rate change here because during a crossfade the outgoing
        // player must keep its current pitch until it has faded out.
        self.begin_listen_session(&song);
        self.playing = true; self.track_loaded = false; self.position_ms = 0;
        self.duration_ms = song.duration as i64 * 1000;
        self.reset_lyrics_state();
        self.sync_last_queue_config();
        self.config_dirty = true;
        if self.ui.lyrics_open || self.ui.now_playing_open { self.ensure_lyrics(); }
        let keep_old = self.crossfade_next;
        self.crossfade_next = false;
        let fade_in_ms = if keep_old { (self.cfg.crossfade_sec.max(0) as u32) * 1000 } else { self.cfg.fade_ms.max(0) as u32 };
        self.preload_key = 0;
        match self.song_source(&song) {
            SongSource::Local(path) => {
                self.audio.play_url_with_fade(String::new(), vec![], Some(path), self.duration_ms, fade_in_ms, keep_old);
            }
            SongSource::Stream(track) => {
                self.audio.play_url_with_fade(track.url, track.headers, None, self.duration_ms, fade_in_ms, keep_old);
            }
            SongSource::NotDownloaded => {
                self.set_note_error(i18n::t("Offline mode: song is not downloaded"));
                self.playing = false;
                self.audio.stop();
            }
            SongSource::Failed(e) => { self.set_note_error(i18n::tf("Playback error: {}", &[&e])); self.playing = false; }
            SongSource::Unreachable => {
                self.set_note_error(i18n::t("Playback stopped — server unreachable"));
                self.playing = false;
            }
        }
        self.apply_audio_volume();
    }
    fn song_source(&self, song: &Song) -> SongSource {
        let ext = if song.suffix.is_empty() { "mp3".to_string() } else { song.suffix.clone() };
        let local = self.downloaded_path_for_song(&song.id);
        let local_opt = local.or_else(|| {
            let old = self.paths.downloads_dir.join(format!("{}.{}", song.id, ext));
            if old.exists() { Some(old) } else { None }
        }).filter(|p| {
            let e = p.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase();
            SubsonicClient::codec_native_playable(&e) || (e.is_empty() && SubsonicClient::codec_native_playable(&song.suffix))
        });
        if !song.preview_url.trim().is_empty() {
            SongSource::Stream(PreloadTrack { url: song.preview_url.clone(), headers: vec![] })
        } else if let Some(path) = local_opt {
            SongSource::Local(path)
        } else if self.cfg.offline_mode || (self.offline_browsing && self.client.is_none()) {
            SongSource::NotDownloaded
        } else if let Some(client) = &self.client {
            let stream_bitrate = stream_quality_bitrate(&self.cfg.stream_quality);
            match client.stream_url_for_suffix(&song.id, &song.suffix, &self.cfg.stream_quality, stream_bitrate) {
                Ok(url) => {
                    let headers = client.server().headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    SongSource::Stream(PreloadTrack { url, headers })
                }
                Err(e) => SongSource::Failed(e),
            }
        } else {
            SongSource::Unreachable
        }
    }
    /// Keep the next tracks of the queue downloading, so that playback does
    /// not have to wait for the network when it gets to them.
    fn update_preload(&mut self) {
        use std::hash::{Hash, Hasher};
        if !self.track_loaded { return; }
        let next = upcoming_tracks(self.queue_pos, self.queue.len(), &self.repeat, self.cfg.preload_count());
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for &i in &next {
            self.queue[i].id.hash(&mut hasher);
            self.queue[i].preview_url.hash(&mut hasher);
        }
        (&self.cfg.stream_quality, self.cfg.offline_mode, self.client.is_some(), self.connect_generation).hash(&mut hasher);
        let key = hasher.finish().max(1);
        if key == self.preload_key { return; }
        self.preload_key = key;
        let tracks = next.iter().filter_map(|&i| match self.song_source(&self.queue[i]) {
            SongSource::Stream(track) => Some(track),
            _ => None,
        }).collect();
        self.audio.preload(tracks);
    }
    pub fn toggle_play(&mut self) {
        if self.current_song.is_none() {
            if !self.queue.is_empty() { self.play_current(); }
            return;
        }
        if self.playing {
            self.tick_listen_session(); self.flush_listen_progress();
            self.audio.pause(); self.playing = false; self.position_ms = self.audio.position_ms();
        } else {
            if self.track_loaded { self.audio.play(); } else { self.play_current(); }
            self.playing = true;
        }
    }
    pub fn pause(&mut self) { if self.playing { self.tick_listen_session(); self.flush_listen_progress(); self.audio.pause(); self.playing = false; self.position_ms = self.audio.position_ms(); } }
    pub fn play(&mut self) { if !self.playing { if self.track_loaded { self.audio.play(); } else { self.play_current(); return; } self.playing = true; } }
    pub fn next_track(&mut self) {
        if self.queue.is_empty() { self.playing = false; self.audio.stop(); return; }
        if self.repeat == "one" { self.audio.seek_ms(0); self.play_current(); return; }
        if (self.queue_pos as usize + 1) < self.queue.len() { self.queue_pos += 1; self.play_current(); }
        else if self.repeat == "all" { self.queue_pos = 0; self.play_current(); }
        else { self.playing = false; self.audio.stop(); self.position_ms = 0; }
    }
    pub fn prev_track(&mut self) {
        if self.queue.is_empty() { return; }
        if self.audio.position_ms() > 3000 { self.audio.seek_ms(0); return; }
        if self.queue_pos > 0 { self.queue_pos -= 1; self.play_current(); }
        else { self.audio.seek_ms(0); }
    }
    pub fn toggle_shuffle(&mut self) { self.set_shuffle(!self.shuffle); }
    pub fn cycle_repeat(&mut self) {
        self.repeat = match self.repeat.as_str() { "off" => "all", "all" => "one", _ => "off" }.to_string();
        self.cfg.repeat = self.repeat.clone(); self.persist_config();
    }
    pub fn seek_fraction(&mut self, f: f32) {
        let dur = if self.duration_ms > 0 { self.duration_ms } else { self.current_song.as_ref().map(|s| s.duration as i64 * 1000).unwrap_or(0) };
        if dur > 0 { self.seek_ms((f.clamp(0.0, 1.0) as f64 * dur as f64) as i64); }
    }
    pub fn seek_ms(&mut self, ms: i64) {
        let ms = ms.max(0);
        self.position_ms = ms; self.audio.seek_ms(ms); self.audio_position_updated(ms);
    }
    fn audio_position_updated(&mut self, _ms: i64) { self.update_lyrics_active(); }
    pub fn set_volume(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.cfg.volume = v as f64;
        self.apply_audio_volume();
        if self.last_save.elapsed() > Duration::from_millis(300) { self.persist_config(); }
    }
    fn replay_gain_factor(&self) -> f32 {
        if !self.cfg.replay_gain { return 1.0; }
        let Some(song) = &self.current_song else { return 1.0; };
        let Some(rg) = &song.replay_gain else { return 1.0; };
        let mut gain = rg.track_gain;
        if gain == 0.0 { gain = rg.album_gain; }
        if gain == 0.0 || !gain.is_finite() { return 1.0; }
        let factor = 10f64.powf(gain / 20.0);
        if !factor.is_finite() { return 1.0; }
        factor.clamp(0.05, 1.0) as f32
    }
    fn apply_audio_volume(&mut self) {
        let target = (self.cfg.volume as f32 * self.replay_gain_factor()).clamp(0.0, 1.0);
        if target != self.last_audio_vol {
            self.last_audio_vol = target;
            self.audio.set_volume(target);
        }
    }

    fn apply_starred(&mut self, s: Starred2) {
        self.starred = s;
        self.starred_song_ids = self.starred.songs.iter().filter(|s| !s.id.is_empty()).map(|s| s.id.clone()).collect();
        self.starred_album_ids = self.starred.albums.iter().filter(|a| !a.id.is_empty()).map(|a| a.id.clone()).collect();
        self.starred_artist_ids = self.starred.artists.iter().filter(|a| !a.id.is_empty()).map(|a| a.id.clone()).collect();
        self.favorites_loaded = true;
    }
    fn cancel_favorites_refresh(&mut self) {
        self.favorites_refresh_at = None;
        self.favorites_refresh_active = None;
        self.favorites_refresh_next = self.favorites_refresh_next.wrapping_add(1);
        self.favorites_rev = self.favorites_rev.wrapping_add(1);
    }
    fn schedule_favorites_refresh(&mut self) {
        self.favorites_rev = self.favorites_rev.wrapping_add(1);
        if self.client.is_some() && !self.cfg.offline_mode {
            // Debounce/coalesce bursts of favourite toggles into one refresh.
            self.favorites_refresh_at = Some(Instant::now() + Duration::from_millis(700));
        }
    }
    fn poll_favorites_refresh(&mut self, ctx: &egui::Context) {
        if self.favorites_refresh_active.is_some() {
            return;
        }
        let Some(due) = self.favorites_refresh_at else { return; };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return;
        }
        self.favorites_refresh_at = None;
        if self.cfg.offline_mode { return; }
        let Some(client) = self.client.clone() else { return; };
        self.favorites_refresh_next = self.favorites_refresh_next.wrapping_add(1);
        let seq = self.favorites_refresh_next;
        self.favorites_refresh_active = Some(seq);
        let rev = self.favorites_rev;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = client.get_starred2();
            let _ = tx.send(BackendMsg::StarredRefreshed { seq, rev, result });
            ctx.request_repaint();
        });
    }
    pub fn toggle_favorite(&mut self, song: &Song) {
        let target = !self.is_song_starred(song);
        self.fav_overrides.insert(song.id.clone(), target);
        if target {
            self.starred_song_ids.insert(song.id.clone());
            if !self.starred.songs.iter().any(|s| s.id == song.id) {
                let mut s = song.clone();
                s.starred = "1".into();
                self.starred.songs.insert(0, s);
            }
            self.ui.page_favorites = 1;
        } else {
            self.starred_song_ids.remove(&song.id);
            self.starred.songs.retain(|s| s.id != song.id);
        }
        if let Some(cur) = &mut self.current_song { if cur.id == song.id { cur.starred = if target { "1".into() } else { String::new() }; } }
        if let Some(client) = self.client.clone() {
            let id = song.id.clone(); let tx = self.tx.clone(); let kind = "song".to_string();
            let generation = self.connect_generation;
            std::thread::spawn(move || {
                let res = if target { client.star(&id, &kind) } else { client.unstar(&id, &kind) };
                let _ = tx.send(BackendMsg::FavoriteDone { generation, kind, id, starred: target, result: res });
            });
        }
    }
    pub fn set_rating(&mut self, song: &Song, rating: i32) {
        let r = rating.clamp(0, 5);
        self.ratings.insert(song.id.clone(), r);
        self.ratings_rev = self.ratings_rev.wrapping_add(1);
        if let Some(client) = self.client.clone() { let id = song.id.clone(); std::thread::spawn(move || { let _ = client.set_rating(&id, r); }); }
    }
    pub fn toggle_album_favorite(&mut self, album: &Album) {
        let target = !self.is_album_starred(album);
        self.album_fav_overrides.insert(album.id.clone(), target);
        if target {
            self.starred_album_ids.insert(album.id.clone());
            if !self.starred.albums.iter().any(|a| a.id == album.id) {
                let mut a = album.clone();
                a.starred = "1".into();
                self.starred.albums.insert(0, a);
            }
            self.ui.page_favorites = 1;
        } else {
            self.starred_album_ids.remove(&album.id);
            self.starred.albums.retain(|a| a.id != album.id);
        }
        if let Some(client) = self.client.clone() { let id = album.id.clone(); let tx = self.tx.clone(); let generation = self.connect_generation; std::thread::spawn(move || { let res = if target { client.star(&id, "album") } else { client.unstar(&id, "album") }; let _ = tx.send(BackendMsg::FavoriteDone { generation, kind: "album".into(), id, starred: target, result: res }); }); }
    }
    pub fn toggle_artist_favorite(&mut self, artist: &Artist) {
        let target = !self.is_artist_starred(artist);
        self.artist_fav_overrides.insert(artist.id.clone(), target);
        if target {
            self.starred_artist_ids.insert(artist.id.clone());
            if !self.starred.artists.iter().any(|a| a.id == artist.id) {
                let mut a = artist.clone();
                a.starred = "1".into();
                self.starred.artists.insert(0, a);
            }
            self.ui.page_favorites = 1;
        } else {
            self.starred_artist_ids.remove(&artist.id);
            self.starred.artists.retain(|a| a.id != artist.id);
        }
        if let Some(client) = self.client.clone() { let id = artist.id.clone(); let tx = self.tx.clone(); let generation = self.connect_generation; std::thread::spawn(move || { let res = if target { client.star(&id, "artist") } else { client.unstar(&id, "artist") }; let _ = tx.send(BackendMsg::FavoriteDone { generation, kind: "artist".into(), id, starred: target, result: res }); }); }
    }

    fn gemini_api_key(&self) -> Option<String> {
        self.secrets
            .get("_app")
            .map(|sec| sec.gemini_api_key.trim().to_string())
            .filter(|key| !key.is_empty())
    }

    fn cancel_translation_in_flight(&mut self) {
        if let Some(token) = self.lyrics.translation_cancel.take() {
            token.store(true, Ordering::Relaxed);
        }
        self.lyrics.translation_seq = self.lyrics.translation_seq.wrapping_add(1);
        self.lyrics.translation_loading = false;
    }

    fn reset_lyrics_state(&mut self) {
        self.cancel_translation_in_flight();
        let seq = self.lyrics.translation_seq;
        self.lyrics = LyricsState::default();
        self.lyrics.translation_seq = seq;
    }

    fn translation_cache_identity(&self, song: &Song, target_code: &str) -> (String, String) {
        let fingerprint = crate::translation::lyrics_fingerprint(
            self.lyrics.doc.lines.iter().map(|line| line.text.as_str()),
        );
        let key = crate::translation::cache_key(
            &song.id,
            &song.title,
            &song.artist,
            &song.album,
            song.duration,
            target_code,
            &fingerprint,
        );
        (key, fingerprint)
    }

    fn load_translation_cache_if_needed(&mut self) {
        let Some(song) = self.current_song.clone() else { return; };
        if self.lyrics.doc.lines.is_empty() {
            return;
        }
        let (target_code, _) = crate::translation::target_language();
        let (key, fingerprint) = self.translation_cache_identity(&song, &target_code);
        if self.lyrics.translation_cache_key == key {
            return;
        }
        self.cancel_translation_in_flight();
        self.lyrics.translation_cache_key = key;
        self.lyrics.translation_error.clear();
        match crate::translation::load_cached(
            &self.paths.cache_dir,
            &song.id,
            &song.title,
            &song.artist,
            &song.album,
            song.duration,
            &target_code,
            &fingerprint,
        ) {
            Ok(cached) => self.lyrics.translation = cached,
            Err(err) => {
                self.lyrics.translation.clear();
                self.append_log(format!("Translation cache load failed: {}", err));
            }
        }
    }

    /// Re-evaluate cached translations after the interface language changed.
    /// Invalidates any in-flight request for the previous target language.
    pub fn on_language_changed(&mut self) {
        self.cancel_translation_in_flight();
        self.lyrics.translation_cache_key.clear();
        self.lyrics.translation.clear();
        self.lyrics.translation_error.clear();
        if self.current_song.is_some() && !self.lyrics.doc.lines.is_empty() {
            self.load_translation_cache_if_needed();
        }
    }

    pub fn toggle_translate_lyrics(&mut self) {
        let has_translation = self.lyrics.translation.values().any(|v| !v.is_empty());
        let on = self.cfg.translate_lyrics
            && (has_translation || self.lyrics.translation_loading);
        if on {
            if self.lyrics.translation_loading || self.lyrics.translation_cancel.is_some() {
                self.cancel_translation_in_flight();
            }
            self.cfg.translate_lyrics = false;
            self.persist_config();
            return;
        }
        if self.gemini_api_key().is_none() {
            if has_translation {
                // Cached translations do not need a key: let the reader turn
                // them on/off offline, only new lines need Gemini.
                self.cfg.translate_lyrics = true;
                self.persist_config();
                return;
            }
            self.set_note_error_scoped(i18n::t("Gemini API key is required. Add it in Settings → Lyrics Translation."), NoteScope::Gemini);
            return;
        }
        if !self.cfg.translate_lyrics {
            self.cfg.translate_lyrics = true;
            self.persist_config();
        }
        self.request_translation();
    }

    pub fn request_translation(&mut self) {
        self.load_translation_cache_if_needed();
        if self.lyrics.translation_loading {
            return;
        }
        if self.lyrics.doc.lines.is_empty() {
            self.set_note_error_scoped(i18n::t("Lyrics are not loaded yet."), NoteScope::Gemini);
            return;
        }
        if self.cfg.offline_mode {
            let msg = offline_note();
            self.lyrics.translation_error = msg.clone();
            self.set_note_error_scoped(msg, NoteScope::Gemini);
            return;
        }
        if crate::translation::request_in_flight() {
            self.set_note_info_scoped(
                i18n::t("Another translation is already in progress."),
                NoteScope::Gemini,
            );
            return;
        }
        let Some(key) = self.gemini_api_key() else {
            self.set_note_error_scoped(i18n::t("Gemini API key is required. Add it in Settings → Lyrics Translation."), NoteScope::Gemini);
            return;
        };
        let Some(song) = self.current_song.clone() else { return; };
        let (target_code, target_name) = crate::translation::target_language();
        let song_lines: Vec<String> = self
            .lyrics
            .doc
            .lines
            .iter()
            .filter(|line| !line.text.trim().is_empty())
            .map(|line| line.text.clone())
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut missing = Vec::new();
        for text in &song_lines {
            if !text.chars().any(|c| c.is_alphabetic()) {
                continue;
            }
            if self.lyrics.translation.contains_key(text) {
                continue;
            }
            if seen.insert(text.clone()) {
                missing.push(text.clone());
            }
        }
        if missing.is_empty() {
            return;
        }
        if let Some(old) = self.lyrics.translation_cancel.take() {
            old.store(true, Ordering::Relaxed);
        }
        self.lyrics.translation_seq = self.lyrics.translation_seq.wrapping_add(1);
        let seq = self.lyrics.translation_seq;
        let track_key = self.lyrics.track_key.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.lyrics.translation_cancel = Some(cancel.clone());
        self.lyrics.translation_loading = true;
        self.lyrics.translation_error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = crate::translation::translate_lines(
                &key,
                &song.title,
                &song.artist,
                &song_lines,
                &missing,
                &target_code,
                &target_name,
                &cancel,
            );
            let _ = tx.send(BackendMsg::LyricsTranslationDone {
                track_key,
                seq,
                result,
            });
        });
    }

    pub fn ensure_lyrics(&mut self) {
        let Some(song) = self.current_song.clone() else { return; };
        self.load_translation_cache_if_needed();
        let key = format!("{}|{}|{}|{}", song.title.trim().to_lowercase(), song.artist.trim().to_lowercase(), song.album.trim().to_lowercase(), song.duration);
        if self.lyrics.loading || (self.lyrics.track_key == key && !self.lyrics.doc.lines.is_empty()) { return; }
        self.cancel_translation_in_flight();
        self.lyrics_loading_seq += 1;
        let seq = self.lyrics_loading_seq;
        self.lyrics.track_key = key.clone(); self.lyrics.loading = true; self.lyrics.message.clear();
        let dir = self.paths.lyrics_dir.clone(); let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = fetch_lyrics_sync(&song, &dir);
            let _ = tx.send(BackendMsg::LyricsDone { seq, track_key: key, result: res });
        });
    }
    pub fn refetch_lyrics(&mut self) {
        self.reset_lyrics_state();
        self.ensure_lyrics();
    }
    pub fn update_lyrics_active(&mut self) {
        let doc = &self.lyrics.doc;
        if !doc.timed || doc.lines.is_empty() { self.lyrics.active = 0; return; }
        let sec = self.lyrics_time_sec();
        let mut active = 0;
        for (i, line) in doc.lines.iter().enumerate() {
            if line.time <= sec + 0.05 { active = i; } else { break; }
        }
        self.lyrics.active = active;
    }

    pub fn refresh_server(&mut self) {
        if let Some(client) = self.client.as_ref() { client.clear_api_cache(); }
        if let Some(server) = self.current_server().filter(|s| !s.url.trim().is_empty()) {
            self.start_connect(server);
        }
    }
    pub fn use_server(&mut self, id: &str) {
        let previous = self.cfg.current_server.clone();
        if let Some(server) = crate::config::activate_server(&mut self.cfg, &mut self.secrets, id) {
            let changed = previous != server.id;
            self.persist_config();
            if changed {
                self.logout_cleanup();
            }
            self.start_connect(server);
        }
    }
    /// Settings "Test connection": never changes the live connection state.
    pub fn ping_server(&mut self, id: &str) {
        let Some(server) = self.cfg.servers.iter().find(|s| s.id == id).cloned() else {
            self.set_note_error_scoped(i18n::t("Server not found.").to_string(), NoteScope::Servers);
            return;
        };
        let client = self.make_client(&server);
        let tx = self.tx.clone(); let sid = id.to_string();
        self.set_note_info_scoped(i18n::t("Testing connection…").to_string(), NoteScope::Servers);
        std::thread::spawn(move || {
            let res = client.ping();
            let _ = tx.send(BackendMsg::PingTestDone { server_id: sid, result: res });
        });
    }
    pub fn save_new_server(&mut self, url: impl Into<String>, user: impl Into<String>, pass: impl Into<String>, friendly: impl Into<String>) {
        let url = url.into();
        let user = user.into();
        let pass = pass.into();
        let friendly = friendly.into();
        let url = url.trim().to_string();
        if url.is_empty() || user.trim().is_empty() { self.set_note_error_scoped(i18n::t("Server URL and username are required."), NoteScope::Servers); return; }
        let url = if url.starts_with("http://") || url.starts_with("https://") { url } else { format!("http://{}", url) };
        let user = user.trim().to_string();
        let srv = crate::config::add_or_update_server(
            &mut self.cfg,
            &mut self.secrets,
            &url,
            &user,
            &pass,
            &friendly,
            make_id,
        );
        self.persist_config();
        self.start_connect(srv);
    }
    pub fn update_server(&mut self, id: &str, friendly: &str, url: &str, user: &str, pass: Option<&str>) -> Result<(), String> {
        let active_id = self.cfg.current_server.clone();
        crate::config::update_saved_server(&mut self.cfg, &mut self.secrets, id, friendly, url, user, pass)?;
        self.persist_config();
        if self.cfg.current_server == id || active_id == id {
            if let Some(client) = self.client.as_ref() {
                client.clear_api_cache();
            }
            if let Some(srv) = self.current_server() { self.start_connect(srv); }
        }
        self.set_note_success_scoped(i18n::t("Server updated."), NoteScope::Servers);
        Ok(())
    }
    pub fn delete_server(&mut self, id: &str) -> Result<(), String> {
        let Some(idx) = self.cfg.servers.iter().position(|s| s.id == id) else { return Err(i18n::t("Server not found.").into()); };
        let was_current = self.cfg.current_server == id;
        self.cfg.servers.remove(idx);
        self.secrets.remove(id);
        if was_current {
            self.cfg.current_server = self.cfg.servers.first().map(|s| s.id.clone()).unwrap_or_default();
            self.logout_cleanup();
        }
        self.persist_config();
        if was_current && !self.cfg.current_server.is_empty() {
            self.refresh_server();
        }
        self.set_note_success_scoped(i18n::t("Server removed."), NoteScope::Servers);
        Ok(())
    }
    fn logout_cleanup(&mut self) {
        self.connect_generation = self.connect_generation.wrapping_add(1);
        self.connected = false; self.connecting = false;
        self.connect_error.clear();
        self.connect_attempt = 0; self.reconnect_at = None; self.connect_started_at = None;
        self.connection_server_id.clear();
        self.offline_browsing = false;
        self.client = None; self.images.configure(self.paths.clone(), None);
        self.audio.stop(); self.playing = false; self.current_song = None; self.queue.clear(); self.queue_original = None; self.queue_pos = 0;
        self.reset_server_data();
        self.route = Route::Home; self.history = vec![Route::Home]; self.history_idx = 0; self.ui.route_fade = None;
    }
    pub fn logout(&mut self) {
        self.logout_cleanup();
        self.cfg.current_server.clear(); self.persist_config();
    }
    pub fn ping_lastfm(&mut self) {
        self.lastfm_ping_seq = self.lastfm_ping_seq.wrapping_add(1);
        let seq = self.lastfm_ping_seq;
        let username = self.cfg.lastfm_username.trim().to_string();
        let api_key = self.secrets.get("_app").map(|s| s.lastfm_api_key.trim().to_string()).unwrap_or_default();
        if username.is_empty() { self.set_note_error_scoped(i18n::t("Username is required."), NoteScope::LastFm); return; }
        if api_key.is_empty() { self.set_note_error_scoped(i18n::t("API key is required"), NoteScope::LastFm); return; }
        if self.cfg.offline_mode { self.set_note_error_scoped(offline_note(), NoteScope::LastFm); return; }
        self.set_note_info_scoped(i18n::t("Connecting to Last.fm..."), NoteScope::LastFm);
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-lastfm".into())
            .spawn(move || {
                let note = (|| -> StatusNote {
                    let client = match reqwest::blocking::Client::builder()
                        .connect_timeout(Duration::from_secs(8))
                        .timeout(Duration::from_secs(12))
                        .build()
                    {
                        Ok(c) => c,
                        Err(_) => {
                            return StatusNote::error_in(
                                NoteScope::LastFm,
                                i18n::tf("Last.fm error: {}", &[i18n::t("Couldn't reach the internet.")]),
                            )
                        }
                    };
                    let resp = match client
                        .get("https://ws.audioscrobbler.com/2.0/")
                        .query(&[
                            ("method", "user.getinfo"),
                            ("user", username.as_str()),
                            ("api_key", api_key.as_str()),
                            ("format", "json"),
                        ])
                        .send()
                    {
                        Ok(r) => r,
                        Err(e) => {
                            let msg = friendly_request_error(&e);
                            return StatusNote::error_in(
                                NoteScope::LastFm,
                                i18n::tf("Last.fm error: {}", &[&msg]),
                            );
                        }
                    };
                    let status = resp.status();
                    let text = match resp.text() {
                        Ok(t) => t,
                        Err(_) => {
                            return StatusNote::error_in(
                                NoteScope::LastFm,
                                i18n::tf(
                                    "Last.fm error: {}",
                                    &[i18n::t("Couldn't read the Last.fm response.")],
                                ),
                            )
                        }
                    };
                    parse_lastfm_ping(status, &text, &username)
                })();
                let _ = tx.send(BackendMsg::LastFmPingDone { seq, note });
            });
        if let Err(e) = spawned {
            self.set_note_error_scoped(
                i18n::tf("Last.fm error: {}", &[&e.to_string()]),
                NoteScope::LastFm,
            );
        }
    }
    pub fn ping_gemini(&mut self) {
        self.gemini_ping_seq = self.gemini_ping_seq.wrapping_add(1);
        let seq = self.gemini_ping_seq;
        let key = self.secrets.get("_app").map(|s| s.gemini_api_key.trim().to_string()).unwrap_or_default();
        if key.is_empty() { self.set_note_error_scoped(i18n::t("API key is required"), NoteScope::Gemini); return; }
        if self.cfg.offline_mode { self.set_note_error_scoped(offline_note(), NoteScope::Gemini); return; }
        self.set_note_info_scoped(i18n::t("Checking Gemini API key..."), NoteScope::Gemini);
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-gemini-check".into())
            .spawn(move || {
                let note = (|| -> StatusNote {
                    let client = match reqwest::blocking::Client::builder()
                        .connect_timeout(Duration::from_secs(8))
                        .timeout(Duration::from_secs(15))
                        .build()
                    {
                        Ok(c) => c,
                        Err(_) => {
                            return StatusNote::error_in(
                                NoteScope::Gemini,
                                i18n::tf("Gemini error: {}", &[i18n::t("Couldn't reach the internet.")]),
                            )
                        }
                    };
                    match client
                        .get("https://generativelanguage.googleapis.com/v1beta/models")
                        .header("x-goog-api-key", key)
                        .send()
                    {
                        Ok(r) if r.status().is_success() => StatusNote::success_in(
                            NoteScope::Gemini,
                            i18n::t("Gemini API key verified."),
                        ),
                        Ok(r) => {
                            let status = r.status();
                            let text = r.text().unwrap_or_default();
                            let msg = serde_json::from_str::<serde_json::Value>(&text)
                                .ok()
                                .and_then(|v| {
                                    v.pointer("/error/message")
                                        .and_then(|m| m.as_str())
                                        .map(|s| s.to_string())
                                })
                                .unwrap_or_else(|| text.chars().take(160).collect());
                            let text = if msg.trim().is_empty() {
                                i18n::tf("Gemini HTTP {}", &[&status.as_u16().to_string()])
                            } else {
                                i18n::tf(
                                    "Gemini HTTP {}: {}",
                                    &[&status.as_u16().to_string(), msg.trim()],
                                )
                            };
                            StatusNote::error_in(NoteScope::Gemini, text)
                        }
                        Err(e) => {
                            let msg = friendly_request_error(&e);
                            StatusNote::error_in(
                                NoteScope::Gemini,
                                i18n::tf("Gemini error: {}", &[&msg]),
                            )
                        }
                    }
                })();
                let _ = tx.send(BackendMsg::GeminiPingDone { seq, note });
            });
        if let Err(e) = spawned {
            self.set_note_error_scoped(
                i18n::tf("Gemini error: {}", &[&e.to_string()]),
                NoteScope::Gemini,
            );
        }
    }
    pub fn test_lyrics_server_signin(&mut self) {
        self.lyrics_server_test_seq = self.lyrics_server_test_seq.wrapping_add(1);
        let seq = self.lyrics_server_test_seq;
        let cfg = &self.cfg;
        let server = self.current_server();
        let mut address = cfg.lyrics_server_address.trim().to_string();
        if address.is_empty() {
            if let Some(s) = &server { address = s.url.trim().to_string(); }
        }
        if !address.is_empty() && !address.contains("://") { address = format!("http://{}", address); }
        let address = address.trim_end_matches('/').to_string();
        let configured_user = cfg.lyrics_server_user.trim().to_string();
        let mut user = configured_user.clone();
        if user.is_empty() { if let Some(s) = &server { user = s.username.trim().to_string(); } }
        let app_pw = self.secrets.get("_app").map(|s| s.lyrics_server_password.clone()).unwrap_or_default();
        let mut password = app_pw;
        if configured_user.is_empty() {
            if let Some(s) = &server {
                if let Some(sec) = self.secrets.get(&s.id) {
                    if !sec.password.trim().is_empty() { password = sec.password.clone(); }
                }
            }
        }
        if address.is_empty() {
            self.lyrics_server_testing = false; self.lyrics_server_check_ok = false;
            self.lyrics_server_check_error = i18n::t("server address is required").into();
            self.set_note_error(self.lyrics_server_check_error.clone());
            return;
        }
        if user.is_empty() || password.trim().is_empty() {
            self.lyrics_server_testing = false; self.lyrics_server_check_ok = false;
            self.lyrics_server_check_error = i18n::t("not signed in").into();
            self.set_note_error(self.lyrics_server_check_error.clone());
            return;
        }
        self.persist_config();
        if self.cfg.offline_mode {
            let msg = offline_note();
            self.lyrics_server_testing = false;
            self.lyrics_server_check_ok = false;
            self.lyrics_server_check_error = msg.clone();
            self.set_note_error(msg);
            return;
        }
        self.lyrics_server_testing = true; self.lyrics_server_check_ok = false; self.lyrics_server_check_error.clear();
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-lyrics-server-test".into())
            .spawn(move || {
                let result = (|| -> Result<(), String> {
                    let client = reqwest::blocking::Client::builder()
                        .connect_timeout(Duration::from_secs(8))
                        .timeout(Duration::from_secs(15))
                        .build()
                        .map_err(|_| i18n::t("Couldn't reach the internet.").to_string())?;
                    let resp = client.post(format!("{}/api/login", address))
                        .header("Content-Type", "application/json")
                        .header("Accept", "application/json")
                        .json(&serde_json::json!({"username": user, "password": password, "recaptcha": ""}))
                        .send().map_err(|e| friendly_request_error(&e))?;
                    let status = resp.status();
                    let body = resp.text().map_err(|e| friendly_request_error(&e))?;
                    if status.is_success() && !body.trim().is_empty() { Ok(()) }
                    else if !status.is_success() { Err(format!("HTTP {}", status.as_u16())) }
                    else { Err(i18n::t("empty response").to_string()) }
                })();
                let _ = tx.send(BackendMsg::LyricsServerTested { seq, result });
            });
        if let Err(e) = spawned {
            self.lyrics_server_testing = false;
            self.lyrics_server_check_ok = false;
            self.lyrics_server_check_error = format!("{e}");
            self.set_note_error(self.lyrics_server_check_error.clone());
        }
    }

    pub fn reload_library(&mut self) { self.refresh_server(); }
    pub fn clear_cache(&mut self) {
        for sub in ["api", "covers"] {
            let dir = self.paths.cache_dir.join(sub);
            if let Ok(rd) = std::fs::read_dir(&dir) { for e in rd.flatten() { let p = e.path(); if p.is_dir() { let _ = std::fs::remove_dir_all(p); } else { let _ = std::fs::remove_file(p); } } }
        }
        if let Ok(rd) = std::fs::read_dir(&self.paths.data_dir) {
            for e in rd.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("library-") && name.ends_with(".json") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        self.audio.clear_cache();
        self.images.clear_cover_memory();
        self.set_note_success(i18n::t("Cache cleared."));
    }

    fn save_downloads_file(&mut self) {
        let _ = std::fs::create_dir_all(&self.paths.downloads_dir);
        let mut jobs: Vec<serde_json::Value> = Vec::with_capacity(self.downloads.len());
        let now = now_rfc3339();
        for j in &self.downloads {
            let mut obj = match self.download_raw.get(&j.id) {
                Some(serde_json::Value::Object(m)) => m.clone(),
                _ => serde_json::Map::new(),
            };
            obj.insert("id".into(), serde_json::Value::String(j.id.clone()));
            if !j.song_id.is_empty() { obj.insert("song_id".into(), serde_json::Value::String(j.song_id.clone())); }
            obj.insert("title".into(), serde_json::Value::String(j.title.clone()));
            if !j.artist.is_empty() { obj.insert("artist".into(), serde_json::Value::String(j.artist.clone())); }
            if !j.album.is_empty() { obj.insert("album".into(), serde_json::Value::String(j.album.clone())); }
            if !j.cover_art.is_empty() { obj.insert("cover_art".into(), serde_json::Value::String(j.cover_art.clone())); }
            obj.insert("status".into(), serde_json::Value::String(ui_status_to_go(&j.status).to_string()));
            obj.insert("progress".into(), serde_json::json!(j.progress.clamp(0.0, 1.0) as f64));
            if j.error.is_empty() { obj.remove("error"); } else { obj.insert("error".into(), serde_json::Value::String(j.error.clone())); }
            obj.entry("created_at").or_insert_with(|| serde_json::Value::String(now.clone()));
            obj.insert("updated_at".into(), serde_json::Value::String(now.clone()));
            jobs.push(serde_json::Value::Object(obj));
        }
        let state = serde_json::json!({"version": 1, "jobs": jobs});
        if let Ok(bytes) = serde_json::to_vec_pretty(&state) {
            let path = downloads_json_path(&self.paths);
            let tmp = self.paths.downloads_dir.join(".downloads.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                }
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn downloaded_path_for_song(&self, song_id: &str) -> Option<PathBuf> {
        if song_id.trim().is_empty() { return None; }
        for j in &self.downloads {
            if ui_status_to_go(&j.status) != "completed" { continue; }
            if j.song_id != song_id && j.id != song_id { continue; }
            if let Some(raw) = self.download_raw.get(&j.id) {
                if let Some(fp) = raw.get("file_path").and_then(|v| v.as_str()) {
                    if !fp.trim().is_empty() {
                        let p = PathBuf::from(fp);
                        if p.is_file() { return Some(p); }
                    }
                }
                let suffix = raw.get("suffix").and_then(|v| v.as_str()).unwrap_or("mp3");
                let name = go_download_filename(j, suffix);
                let p = self.paths.downloads_dir.join(name);
                if p.is_file() { return Some(p); }
            }
        }
        None
    }

    fn allocate_download_path(&self, job: &DownloadJob, suffix: &str) -> PathBuf {
        let name = go_download_filename(job, suffix);
        let mut candidate = self.paths.downloads_dir.join(&name);
        if candidate.exists() {
            let base = name.rsplit_once('.').map(|(b, e)| (b.to_string(), e.to_string()));
            if let Some((b, e)) = base {
                for n in 2..10000 {
                    let cand = self.paths.downloads_dir.join(format!("{} ({}).{}", b, n, e));
                    if !cand.exists() { candidate = cand; break; }
                }
            }
        }
        candidate
    }

    fn spawn_download_job(&mut self, id: &str) -> bool {
        let Some(client) = self.client.clone() else { return false; };
        let Some(job) = self.downloads.iter().find(|j| j.id == id).cloned() else { return false; };
        let suffix = self.download_raw.get(id).and_then(|v| v.get("suffix")).and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "mp3".to_string());
        let dest = self.download_raw.get(id).and_then(|v| v.get("file_path")).and_then(|v| v.as_str()).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| self.allocate_download_path(&job, &suffix));
        {
            let obj = self.download_raw.entry(id.to_string()).or_insert_with(|| serde_json::json!({}));
            if let Some(m) = obj.as_object_mut() {
                m.insert("file_path".into(), serde_json::Value::String(dest.display().to_string()));
                m.insert("suffix".into(), serde_json::Value::String(suffix.clone()));
            }
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.download_cancel.insert(id.to_string(), cancel.clone());
        if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
            if ui_status_to_go(&j.status) != "paused" {
                j.status = "downloading".into();
            }
        }
        let quality = normalize_download_quality(&self.cfg.download_quality).to_string();
        let bitrate = download_quality_bitrate(&quality);
        let tx = self.tx.clone();
        let suffix_for_download = suffix.clone();
        let song_id = if job.song_id.is_empty() { id.to_string() } else { job.song_id.clone() };
        let jid = id.to_string();
        let partial = PathBuf::from(format!("{}.part", dest.display()));
        let _ = std::fs::create_dir_all(&self.paths.downloads_dir);
        std::thread::spawn(move || {
            let mut last_pct: i32 = -1;
            let res = client.download_stream_resumable(&song_id, &suffix_for_download, &quality, bitrate, &dest, &partial, &cancel, |done, total| {
                let pct = if total > 0 { ((done as f64 / total as f64) * 100.0).floor() as i32 } else { (done / 65536) as i32 };
                if pct != last_pct {
                    last_pct = pct;
                    let progress = if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) } else { 0.0 };
                    let _ = tx.send(BackendMsg::DownloadProgress { id: jid.clone(), progress, done, total });
                }
            });
            let _ = tx.send(BackendMsg::DownloadDone { id: jid, result: res.map(|_| ()) });
        });
        true
    }

    pub fn download_song(&mut self, song: &Song) {
        if self.client.is_none() { return; }
        let id = if song.id.is_empty() { make_id() } else { song.id.clone() };
        if let Some(existing) = self.downloads.iter().find(|j| j.id == id || j.song_id == song.id).cloned() {
            let st = ui_status_to_go(&existing.status);
            if st == "completed" && self.downloaded_path_for_song(&id).is_some() { return; }
            if st == "waiting" || st == "downloading" { return; }
            if let Some(j) = self.downloads.iter_mut().find(|j| j.id == existing.id) {
                j.status = "waiting".into(); j.progress = 0.0; j.error.clear();
            }
            let _ = self.spawn_download_job(&existing.id);
            self.save_downloads_file();
            return;
        }
        let job = DownloadJob {
            id: id.clone(),
            song_id: song.id.clone(),
            title: song.title.clone(),
            artist: song.artist.clone(),
            album: song.album.clone(),
            cover_art: song.cover_art.clone(),
            status: "waiting".into(),
            progress: 0.0,
            error: String::new(),
        };
        let quality = normalize_download_quality(&self.cfg.download_quality);
        let mut suffix = if song.suffix.trim().is_empty() { "mp3".to_string() } else { song.suffix.clone() };
        if quality != "lossless" || !SubsonicClient::codec_native_playable(&suffix) {
            suffix = "mp3".to_string();
        }
        let dest = self.allocate_download_path(&job, &suffix);
        let mut obj = serde_json::Map::new();
        obj.insert("song_id".into(), serde_json::Value::String(song.id.clone()));
        obj.insert("duration".into(), serde_json::json!(song.duration));
        obj.insert("suffix".into(), serde_json::Value::String(suffix));
        obj.insert("file_path".into(), serde_json::Value::String(dest.display().to_string()));
        obj.insert("total_bytes".into(), serde_json::json!(0));
        obj.insert("done_bytes".into(), serde_json::json!(0));
        obj.insert("created_at".into(), serde_json::Value::String(now_rfc3339()));
        obj.insert("updated_at".into(), serde_json::Value::String(now_rfc3339()));
        self.download_raw.insert(id.clone(), serde_json::Value::Object(obj));
        self.downloads.push(job);
        let _ = self.spawn_download_job(&id);
        self.save_downloads_file();
    }
    pub fn download_album(&mut self, album: &Album) {
        let songs: Vec<Song> = self.library_songs.iter().filter(|s| s.album_id == album.id).cloned().collect();
        if !songs.is_empty() {
            for s in &songs { self.download_song(s); }
            return;
        }
        let Some(client) = self.client.clone() else { return; };
        let id = album.id.clone(); let tx = self.tx.clone();
        let generation = self.connect_generation;
        std::thread::spawn(move || {
            if let Ok(a) = client.get_album(&id) { let _ = tx.send(BackendMsg::DownloadSongs { generation, songs: a.songs }); }
        });
    }
    pub fn download_playlist(&mut self, playlist: &Playlist) {
        let Some(client) = self.client.clone() else { return; };
        let id = playlist.id.clone(); let tx = self.tx.clone();
        let generation = self.connect_generation;
        std::thread::spawn(move || {
            if let Ok(pl) = client.get_playlist(&id) { let _ = tx.send(BackendMsg::DownloadSongs { generation, songs: pl.entries }); }
        });
    }
    pub fn download_pause(&mut self, id: &str) {
        if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
            if ui_status_to_go(&j.status) == "waiting" || ui_status_to_go(&j.status) == "downloading" {
                if let Some(flag) = self.download_cancel.get(id) { flag.store(true, std::sync::atomic::Ordering::Relaxed); }
                j.status = "paused".into();
            }
        }
        self.save_downloads_file();
    }
    pub fn download_resume(&mut self, id: &str) {
        let should = if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
            if ui_status_to_go(&j.status) == "paused" { j.status = "waiting".into(); true } else { false }
        } else { false };
        if should {
            let _ = self.spawn_download_job(id);
            self.save_downloads_file();
        }
    }
    pub fn download_cancel(&mut self, id: &str) {
        if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
            if let Some(flag) = self.download_cancel.get(id) { flag.store(true, std::sync::atomic::Ordering::Relaxed); }
            j.status = "cancelled".into();
        }
        if let Some(fp) = self.download_raw.get(id).and_then(|r| r.get("file_path")).and_then(|v| v.as_str()) {
            let _ = std::fs::remove_file(format!("{}.part", fp));
        }
        self.save_downloads_file();
    }
    pub fn download_retry(&mut self, id: &str) {
        let should = if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
            j.status = "waiting".into(); j.error.clear(); j.progress = 0.0; true
        } else { false };
        if should {
            let _ = self.spawn_download_job(id);
            self.save_downloads_file();
        }
    }
    pub fn resume_waiting_downloads(&mut self) {
        let ids: Vec<String> = self.downloads.iter()
            .filter(|j| matches!(ui_status_to_go(&j.status), "waiting" | "downloading"))
            .map(|j| j.id.clone()).collect();
        for id in ids {
            if !self.download_cancel.contains_key(&id) {
                let _ = self.spawn_download_job(&id);
            }
        }
        if !self.downloads.is_empty() { self.save_downloads_file(); }
    }

    pub fn download_remove(&mut self, id: &str, delete_file: bool) {
        if let Some(flag) = self.download_cancel.remove(id) { flag.store(true, std::sync::atomic::Ordering::Relaxed); }
        if let Some(pos) = self.downloads.iter().position(|j| j.id == id) {
            let j = self.downloads.remove(pos);
            let raw = self.download_raw.remove(id);
            if delete_file {
                let mut paths: Vec<PathBuf> = Vec::new();
                if let Some(raw) = raw.as_ref() {
                    if let Some(fp) = raw.get("file_path").and_then(|v| v.as_str()) { if !fp.is_empty() { paths.push(PathBuf::from(fp)); } }
                }
                let ext = raw.as_ref().and_then(|r| r.get("suffix")).and_then(|v| v.as_str()).unwrap_or("mp3");
                paths.push(self.paths.downloads_dir.join(go_download_filename(&j, ext)));
                let old_ext = self.library_songs.iter().find(|s| s.id == j.song_id).map(|s| s.suffix.clone()).unwrap_or_else(|| "mp3".into());
                paths.push(self.paths.downloads_dir.join(format!("{}.{}", j.song_id, old_ext)));
                for p in paths {
                    let _ = std::fs::remove_file(&p);
                    let _ = std::fs::remove_file(PathBuf::from(format!("{}.part", p.display())));
                }
            }
        }
        self.save_downloads_file();
    }
    pub fn download_clear_completed(&mut self) {
        let ids: Vec<String> = self.downloads.iter().filter(|j| ui_status_to_go(&j.status) == "completed").map(|j| j.id.clone()).collect();
        self.downloads.retain(|j| ui_status_to_go(&j.status) != "completed");
        for id in ids { self.download_raw.remove(&id); self.download_cancel.remove(&id); }
        self.save_downloads_file();
    }
    pub fn download_delete_all(&mut self) {
        for (_, flag) in self.download_cancel.drain() { flag.store(true, std::sync::atomic::Ordering::Relaxed); }
        let mut files: HashSet<PathBuf> = HashSet::new();
        for raw in self.download_raw.values() {
            if let Some(fp) = raw.get("file_path").and_then(|v| v.as_str()) {
                if !fp.trim().is_empty() { files.insert(PathBuf::from(fp)); }
            }
        }
        for j in &self.downloads {
            let suffix = self.download_raw.get(&j.id).and_then(|r| r.get("suffix")).and_then(|v| v.as_str()).unwrap_or("mp3");
            files.insert(self.paths.downloads_dir.join(go_download_filename(j, suffix)));
        }
        self.downloads.clear();
        self.download_raw.clear();
        if let Ok(rd) = std::fs::read_dir(&self.paths.downloads_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() {
                    if p.file_name().and_then(|n| n.to_str()) == Some("downloads.json") { continue; }
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        for p in files {
            let _ = std::fs::remove_file(&p);
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                let _ = std::fs::remove_file(p.with_file_name(format!("{}.part", name)));
            }
        }
        self.save_downloads_file();
    }

    pub fn add_to_playlist(&mut self, playlist_id: &str, song_id: &str) {
        let Some(client) = self.client.clone() else { return; };
        let pid = playlist_id.to_string(); let sid = song_id.to_string(); let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.update_playlist(&pid, None, None, None, &[sid], &[]);
            let note = if res.is_ok() { StatusNote::success(i18n::t("Added to playlist.")) } else { StatusNote::error(i18n::tf("Playlist error: {}", &[&res.unwrap_err().to_string()])) };
            let _ = tx.send(BackendMsg::PlaylistMutation { note, refresh: true });
        });
    }
    pub fn create_playlist(&mut self, name: impl Into<String>, comment: impl Into<String>, public: bool, song_id: Option<String>) {
        let Some(client) = self.client.clone() else { return; };
        let comment = comment.into();
        let name = name.into().trim().to_string();
        if name.is_empty() { self.set_note_error(i18n::t("Playlist name is required.")); return; }
        let song = song_id.into_iter().collect::<Vec<_>>(); let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.create_playlist(&name, &song, None);
            match res {
                Ok(opt) => {
                    if let Some(pl) = opt {
                        if !comment.trim().is_empty() || public {
                            let _ = client.update_playlist(&pl.id, None, Some(&comment), Some(public), &[], &[]);
                        }
                    }
                    let _ = tx.send(BackendMsg::PlaylistMutation { note: StatusNote::success(i18n::t("Playlist created.")), refresh: true });
                }
                Err(e) => { let _ = tx.send(BackendMsg::PlaylistMutation { note: StatusNote::error(i18n::tf("Playlist error: {}", &[&e.to_string()])), refresh: true }); }
            }
        });
    }
    pub fn rename_playlist(&mut self, id: &str, name: impl Into<String>, comment: impl Into<String>, public: bool) {
        let Some(client) = self.client.clone() else { return; };
        let name = name.into(); let comment = comment.into();
        let id = id.to_string(); let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.update_playlist(&id, Some(&name), Some(&comment), Some(public), &[], &[]);
            let note = if res.is_ok() { StatusNote::success(i18n::t("Playlist updated.")) } else { StatusNote::error(i18n::tf("Playlist error: {}", &[&res.unwrap_err().to_string()])) };
            let _ = tx.send(BackendMsg::PlaylistMutation { note, refresh: true });
        });
    }
    pub fn delete_playlist(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return; };
        let id = id.to_string(); let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = client.delete_playlist(&id);
            let note = if res.is_ok() { StatusNote::success(i18n::t("Playlist deleted.")) } else { StatusNote::error(i18n::tf("Playlist error: {}", &[&res.unwrap_err().to_string()])) };
            let _ = tx.send(BackendMsg::PlaylistMutation { note, refresh: true });
        });
    }

    // ---- Local listening history / Wrapped ----
    fn listen_threshold_secs(&self) -> f64 {
        let dur = if self.duration_ms > 0 { self.duration_ms as f64 / 1000.0 } else { self.current_song.as_ref().map(|s| s.duration as f64).unwrap_or(0.0) };
        if dur <= 0.0 { 60.0 } else if dur > 60.0 { 60.0 } else { (dur / 2.0).max(1.0) }
    }

    fn begin_listen_session(&mut self, _song: &Song) {
        self.listen_elapsed = 0.0;
        self.listen_last_tick = Some(Instant::now());
        self.listen_song_id = self.current_song.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        self.listen_recorded_index = None;
        self.listen_recorded_secs = 0;
    }

    fn tick_listen_session(&mut self) {
        let now = Instant::now();
        let Some(last) = self.listen_last_tick else {
            self.listen_last_tick = Some(now);
            return;
        };
        self.listen_last_tick = Some(now);
        if !self.playing { return; }
        let Some(song) = self.current_song.clone() else { return; };
        if !song.preview_url.trim().is_empty() {
            // Deezer previews are short samples and should not pollute history.
            return;
        }
        // Reset session when the active song changed without an explicit begin.
        if self.listen_song_id != song.id {
            self.listen_elapsed = 0.0;
            self.listen_recorded_index = None;
            self.listen_recorded_secs = 0;
            self.listen_song_id = song.id.clone();
        }
        if !self.cfg.discord_enabled {
            // Incognito Mode: do not qualify or record local history.
            return;
        }
        let dt = now.saturating_duration_since(last).as_secs_f64().min(1.0);
        self.listen_elapsed += dt;
        let threshold = self.listen_threshold_secs();
        if self.listen_recorded_index.is_none() && self.listen_elapsed >= threshold {
            let played = (self.listen_elapsed.floor() as i32).max(1);
            let rec = PlayRecord {
                song_id: song.id.clone(),
                title: song.title.clone(),
                artist: if song.artist.trim().is_empty() { i18n::t("Unknown Artist").into() } else { song.artist.clone() },
                artist_id: song.artist_id.clone(),
                album: song.album.clone(),
                album_id: song.album_id.clone(),
                genre: song.genre.clone(),
                cover_art: song.cover_art.clone(),
                duration: song.duration,
                played_seconds: played,
                played_at: now_secs(),
            };
            self.history_records.push(rec);
            if self.history_records.len() > 8000 {
                let drain = self.history_records.len() - 8000;
                self.history_records.drain(..drain);
            }
            self.listen_recorded_index = Some(self.history_records.len().saturating_sub(1));
            self.listen_recorded_secs = played;
            save_play_history(&self.play_history_path, &self.history_records);
            self.recompute_wrapped();
            if self.cfg.scrobble_enabled && !song.id.is_empty() && !self.cfg.offline_mode {
                if let Some(client) = self.client.clone() {
                    let id = song.id.clone();
                    std::thread::spawn(move || { let _ = client.scrobble(&id, false); });
                }
            }
        }
    }

    fn update_listen_record(&mut self, completed: bool) -> bool {
        let idx = self.listen_recorded_index;
        let Some(idx) = idx else { return false; };
        let Some(song) = self.current_song.clone() else { return false; };
        let dur = if self.duration_ms > 0 { self.duration_ms as f64 / 1000.0 } else { song.duration as f64 };
        let mut elapsed = self.listen_elapsed;
        if completed && dur > 0.0 { elapsed = dur; }
        if dur > 0.0 && elapsed > dur { elapsed = dur; }
        let played = (elapsed.floor() as i32).max(1);
        if played <= self.listen_recorded_secs { return false; }
        if let Some(rec) = self.history_records.get_mut(idx) {
            rec.played_seconds = played;
            self.listen_recorded_secs = played;
            true
        } else { false }
    }

    fn flush_listen_progress(&mut self) {
        if self.update_listen_record(false) {
            save_play_history(&self.play_history_path, &self.history_records);
            self.recompute_wrapped();
        }
    }

    pub fn finalize_listen_session(&mut self, completed: bool) {
        if self.listen_recorded_index.is_none() {
            self.listen_elapsed = 0.0;
            self.listen_recorded_index = None;
            self.listen_recorded_secs = 0;
            return;
        }
        if self.update_listen_record(completed) {
            save_play_history(&self.play_history_path, &self.history_records);
        }
        self.recompute_wrapped();
        self.listen_elapsed = 0.0;
        self.listen_recorded_index = None;
        self.listen_recorded_secs = 0;
        self.listen_last_tick = None;
    }

    pub fn set_wrapped_kind(&mut self, kind: &str) {
        self.ui.wrapped_kind = if kind == "month" { "month".into() } else { "year".into() };
        {
            use chrono::Datelike;
            let now = chrono::Local::now();
            self.ui.wrapped_ref_year = now.year();
            self.ui.wrapped_ref_month = now.month();
        }
        self.wrapped.kind = self.ui.wrapped_kind.clone();
        self.recompute_wrapped();
    }
    pub fn shift_wrapped_period(&mut self, delta: i32) {
        if delta == 0 { return; }
        use chrono::Datelike;
        let now = chrono::Local::now();
        if self.ui.wrapped_ref_year == 0 { self.ui.wrapped_ref_year = now.year(); self.ui.wrapped_ref_month = now.month(); }
        if self.ui.wrapped_ref_month == 0 { self.ui.wrapped_ref_month = now.month(); }
        if self.ui.wrapped_kind == "month" {
            let mut y = self.ui.wrapped_ref_year;
            let mut m = self.ui.wrapped_ref_month as i32;
            m += delta;
            while m < 1 { m += 12; y -= 1; }
            while m > 12 { m -= 12; y += 1; }
            self.ui.wrapped_ref_year = y;
            self.ui.wrapped_ref_month = m as u32;
        } else {
            self.ui.wrapped_ref_year += delta;
        }
        self.recompute_wrapped();
    }
    pub fn reset_wrapped_period(&mut self) {
        use chrono::Datelike;
        let now = chrono::Local::now();
        self.ui.wrapped_ref_year = now.year();
        self.ui.wrapped_ref_month = now.month();
        self.recompute_wrapped();
    }

    pub fn recompute_wrapped(&mut self) {
        self.wrapped = Self::compute_wrapped(
            &self.history_records,
            &self.ui.wrapped_kind,
            self.ui.wrapped_ref_year,
            self.ui.wrapped_ref_month,
        );
    }

    /// Pure Wrapped aggregation over the listening history. Kept free of UI
    /// state so startup can compute it on a worker thread.
    pub fn compute_wrapped(records: &[PlayRecord], wrapped_kind: &str, ref_year: i32, ref_month: u32) -> WrappedState {
        use chrono::{Datelike, TimeZone};
        let now = chrono::Local::now();
        let year = if ref_year == 0 { now.year() } else { ref_year };
        let month = if ref_month == 0 { now.month() } else { ref_month } as i32;
        let monthly = wrapped_kind == "month";

        #[derive(Default, Clone)]
        struct Agg { id: String, name: String, artist: String, artist_id: String, cover: String, plays: i32, seconds: i32 }
        let mut songs_map: HashMap<String, Agg> = HashMap::new();
        let mut artists_map: HashMap<String, Agg> = HashMap::new();
        let mut albums_map: HashMap<String, Agg> = HashMap::new();
        let mut genres_map: HashMap<String, Agg> = HashMap::new();
        let mut total_plays = 0i32;
        let mut total_secs = 0i64;

        for rec in records {
            let dt = chrono::Local.timestamp_opt(rec.played_at as i64, 0).single();
            let in_period = match dt {
                Some(dt) => dt.year() == year && (!monthly || dt.month() as i32 == month),
                None => false,
            };
            if !in_period { continue; }
            total_plays += 1;
            let secs = if rec.played_seconds > 0 { rec.played_seconds } else if rec.duration > 0 { rec.duration } else { 0 };
            total_secs += secs as i64;
            let artist_name = if rec.artist.trim().is_empty() { i18n::t("Unknown Artist").to_string() } else { rec.artist.trim().to_string() };
            let song_id = rec.song_id.trim().to_string();
            let song_key = if !song_id.is_empty() { format!("id:{}", song_id) } else { format!("name:{}|{}", rec.title.trim(), artist_name) };
            let song_id_disp = if !song_id.is_empty() { song_id } else { format!("{}|{}", rec.title.trim(), artist_name) };
            let e = songs_map.entry(song_key).or_insert_with(|| Agg { id: song_id_disp, name: rec.title.trim().to_string(), artist: artist_name.clone(), artist_id: rec.artist_id.trim().to_string(), cover: rec.cover_art.clone(), ..Default::default() });
            e.plays += 1; e.seconds += secs;
            if e.cover.is_empty() && !rec.cover_art.is_empty() { e.cover = rec.cover_art.clone(); }

            let artist_id = rec.artist_id.trim().to_string();
            let artist_key = if !artist_id.is_empty() { format!("id:{}", artist_id) } else { format!("name:{}", artist_name) };
            let artist_disp = if !artist_id.is_empty() { artist_id } else { artist_name.clone() };
            let e = artists_map.entry(artist_key).or_insert_with(|| Agg { id: artist_disp, name: artist_name.clone(), cover: rec.cover_art.clone(), ..Default::default() });
            e.plays += 1; e.seconds += secs;
            if e.cover.is_empty() && !rec.cover_art.is_empty() { e.cover = rec.cover_art.clone(); }

            let album_name = rec.album.trim().to_string();
            if !album_name.is_empty() {
                let album_id = rec.album_id.trim().to_string();
                let album_key = if !album_id.is_empty() { format!("id:{}", album_id) } else { format!("name:{}\0{}", album_name, artist_name) };
                let album_disp = if !album_id.is_empty() { album_id } else { format!("{}|{}", album_name, artist_name) };
                let e = albums_map.entry(album_key).or_insert_with(|| Agg { id: album_disp, name: album_name.clone(), artist: artist_name.clone(), artist_id: rec.artist_id.trim().to_string(), cover: rec.cover_art.clone(), ..Default::default() });
                e.plays += 1; e.seconds += secs;
                if e.cover.is_empty() && !rec.cover_art.is_empty() { e.cover = rec.cover_art.clone(); }
            }

            let genre_name = rec.genre.trim().to_string();
            if !genre_name.is_empty() {
                let genre_key = format!("name:{}", genre_name.to_lowercase());
                let e = genres_map.entry(genre_key).or_insert_with(|| Agg { id: genre_name.clone(), name: genre_name.clone(), ..Default::default() });
                e.plays += 1; e.seconds += secs;
            }
        }

        fn sorted_aggs(map: HashMap<String, Agg>) -> Vec<Agg> {
            let mut out: Vec<Agg> = map.into_values().collect();
            out.sort_by(|a, b| {
                b.plays.cmp(&a.plays)
                    .then(b.seconds.cmp(&a.seconds))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            });
            out
        }

        fn personality_for_genre(genre: &str) -> String {
            if genre.trim().is_empty() { return "The Explorer".into(); }
            let terms: &[(&str, f64)] = &[
                ("ambient", 0.15), ("classical", 0.18), ("piano", 0.2), ("acoustic", 0.22), ("folk", 0.25),
                ("ballad", 0.22), ("lo-fi", 0.24), ("lofi", 0.24), ("chill", 0.25), ("sleep", 0.15),
                ("meditation", 0.12), ("new age", 0.15), ("soundtrack", 0.3), ("jazz", 0.32), ("blues", 0.35),
                ("country", 0.32), ("soul", 0.38), ("r&b", 0.42), ("rnb", 0.42), ("indie", 0.48),
                ("pop", 0.52), ("rock", 0.65), ("funk", 0.68), ("disco", 0.72), ("hip-hop", 0.78),
                ("hip hop", 0.78), ("rap", 0.78), ("trap", 0.76), ("electronic", 0.8), ("electronica", 0.8),
                ("house", 0.85), ("techno", 0.88), ("trance", 0.85), ("edm", 0.9), ("dance", 0.85),
                ("metal", 0.92), ("punk", 0.9), ("hardcore", 0.95), ("dubstep", 0.88), ("drum and bass", 0.9), ("dnb", 0.9),
            ];
            let g = genre.to_lowercase();
            let mut sum = 0.0; let mut count = 0;
            for (term, value) in terms { if g.contains(term) { sum += value; count += 1; } }
            let energy = if count == 0 { 0.5 } else { sum / count as f64 };
            if energy < 0.3 { "The Calm Listener" } else if energy < 0.55 { "The Easy Rider" } else if energy < 0.75 { "The Groover" } else { "The Energizer" }.to_string()
        }

        let unique_songs = songs_map.len() as i32;
        let unique_artists = artists_map.len() as i32;
        let unique_albums = albums_map.len() as i32;
        let unique_genres = genres_map.len() as i32;

        let top_songs_all = sorted_aggs(songs_map);
        let top_artists_all = sorted_aggs(artists_map);
        let top_albums_all = sorted_aggs(albums_map);
        let top_genres_all = sorted_aggs(genres_map);

        let top_songs_detail: Vec<WrappedSong> = top_songs_all.iter().take(10).map(|a| WrappedSong { id: a.id.clone(), name: a.name.clone(), artist: a.artist.clone(), artist_id: a.artist_id.clone(), cover_art: a.cover.clone(), plays: a.plays, seconds: a.seconds }).collect();
        let top_artists_detail: Vec<WrappedArtist> = top_artists_all.iter().take(10).map(|a| WrappedArtist { id: a.id.clone(), name: a.name.clone(), cover_art: a.cover.clone(), plays: a.plays, seconds: a.seconds }).collect();
        let top_albums_detail: Vec<WrappedAlbum> = top_albums_all.iter().take(10).map(|a| WrappedAlbum { id: a.id.clone(), name: a.name.clone(), artist: a.artist.clone(), artist_id: a.artist_id.clone(), cover_art: a.cover.clone(), plays: a.plays, seconds: a.seconds }).collect();
        let top_genres_detail: Vec<WrappedGenre> = top_genres_all.iter().take(10).map(|a| WrappedGenre { id: a.id.clone(), name: a.name.clone(), plays: a.plays, seconds: a.seconds }).collect();
        let top_songs: Vec<(String, String, i32)> = top_songs_detail.iter().map(|x| (x.name.clone(), x.artist.clone(), x.plays)).collect();
        let top_artists: Vec<(String, i32)> = top_artists_detail.iter().map(|x| (x.name.clone(), x.plays)).collect();
        let top_albums: Vec<(String, String, i32)> = top_albums_detail.iter().map(|x| (x.name.clone(), x.artist.clone(), x.plays)).collect();
        let top_genres: Vec<(String, i32)> = top_genres_detail.iter().map(|x| (x.name.clone(), x.plays)).collect();
        let favorite_genre = top_genres_detail.first().map(|x| x.name.clone()).unwrap_or_default();
        let favorite_artist = top_artists_detail.first().map(|x| x.name.clone()).unwrap_or_default();
        let personality = personality_for_genre(&favorite_genre);

        WrappedState {
            kind: wrapped_kind.to_string(), year, month,
            total_plays, total_minutes: (total_secs / 60) as i32, total_duration_seconds: total_secs as i32,
            has_data: total_plays > 0,
            unique_songs, unique_artists, unique_albums, unique_genres,
            favorite_genre, favorite_artist, personality,
            top_songs, top_artists, top_albums, top_genres,
            top_songs_detail, top_artists_detail, top_albums_detail, top_genres_detail,
        }
    }

    pub fn request_share_links(
        &mut self,
        ctx: &egui::Context,
        kind: crate::song_links::ShareKind,
        title: &str,
        artist: &str,
    ) {
        let key = crate::song_links::cache_key(kind, title, artist);
        if self.share_links_cache.contains_key(&key) || !self.share_links_loading.insert(key.clone()) {
            return;
        }
        let title = title.to_string();
        let artist = artist.to_string();
        let loading_key = key.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-share-links".into())
            .spawn(move || {
                let links = crate::song_links::fetch_for_kind(kind, &title, &artist);
                let _ = tx.send(BackendMsg::ShareLinksLoaded { key, links });
                repaint_ctx.request_repaint();
            });
        if spawned.is_err() {
            self.share_links_loading.remove(&loading_key);
        }
    }
    pub fn request_copy_song_link(&mut self, ctx: &egui::Context, title: &str, artist: &str) {
        if title.trim().is_empty() && artist.trim().is_empty() {
            self.set_note_error(i18n::t("No link found for this song"));
            return;
        }
        let key = crate::song_links::cache_key(crate::song_links::ShareKind::Song, title, artist);
        if let Some(links) = self.share_links_cache.get(&key) {
            if let Some(url) = links.page_url.as_ref() {
                ctx.copy_text(url.clone());
                self.set_note_success(i18n::t("Link copied"));
            } else {
                self.set_note_error(i18n::t("No link found for this song"));
            }
            return;
        }
        self.pending_copy_share_key = Some(key);
        self.request_share_links(ctx, crate::song_links::ShareKind::Song, title, artist);
    }

    pub fn regenerate_mixes(&mut self) {
        self.mixes_nonce = self.mixes_nonce.wrapping_add(1);
        self.mixes_ready = false;
        self.mixes_loading = false;
        self.mixes.clear();
        // Cancels any older in-flight result before requesting a fresh one.
        self.generate_mixes();
    }
    pub fn generate_mixes(&mut self) {
        if self.mixes_ready || self.mixes_loading || self.library_songs.is_empty() { return; }
        let Some(snapshot) = self.library_snapshot.clone() else { return; };
        if snapshot.songs.is_empty() { return; }
        let mut seed = self.current_server().map(|s| if s.id.is_empty() { s.url.clone() } else { s.id.clone() }).unwrap_or_else(|| "aura".into());
        if self.mixes_nonce > 0 {
            seed = format!("{}:{}", seed, self.mixes_nonce);
        }
        self.mixes_job_seq = self.mixes_job_seq.wrapping_add(1);
        let seq = self.mixes_job_seq;
        let nonce = self.mixes_nonce;
        let prefs = self.cfg.mix_preferences.clone();
        let newest = self.home.newest.clone();
        let recent = self.home.recent.clone();
        let frequent = self.home.frequent.clone();
        let tx = self.tx.clone();
        self.mixes_loading = true;
        let spawned = std::thread::Builder::new()
            .name("aurora-mixes".into())
            .spawn(move || {
                let mixes = discover::generate(
                    &snapshot.songs,
                    &prefs,
                    &newest,
                    &recent,
                    &frequent,
                    &seed,
                );
                let _ = tx.send(BackendMsg::MixesGenerated { seq, nonce, mixes });
            });
        if spawned.is_err() {
            self.mixes_loading = false;
        }
    }

    fn radar_store_path(&self) -> PathBuf {
        radar_store_path_for(&self.paths, &self.cfg)
    }

    fn radar_save_store(&self, releases: &[RadarRelease], in_library: &HashSet<String>, fetched_at: &str) {
        let mut base = std::fs::read(self.radar_store_path()).ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        base.insert("version".into(), serde_json::json!(1));
        let server_id = self.current_server().map(|s| s.id.clone()).unwrap_or_default();
        base.insert("server_id".into(), serde_json::json!(server_id));
        base.insert("loaded".into(), serde_json::json!(true));
        base.insert("fetched_at".into(), serde_json::json!(fetched_at));
        base.insert("matched_at".into(), serde_json::json!(now_rfc3339()));
        let rels: Vec<serde_json::Value> = releases.iter().map(|r| {
            serde_json::json!({
                "id": r.id, "title": r.title,
                "artist": {"id": r.artist_id, "name": r.artist_name},
                "released": r.released, "type": r.kind, "cover": r.cover, "link": r.link
            })
        }).collect();
        base.insert("releases".into(), serde_json::Value::Array(rels));
        let mut inlib = serde_json::Map::new();
        for id in in_library { inlib.insert(id.clone(), serde_json::json!([])); }
        base.insert("in_library".into(), serde_json::Value::Object(inlib));
        base.insert("lacking".into(), serde_json::json!({}));
        base.insert("hidden".into(), serde_json::Value::Array(self.radar_hidden.iter().map(|s| serde_json::json!(s)).collect()));
        let unf: Vec<serde_json::Value> = self.radar_unfollowed.iter().map(|a| serde_json::json!({"id": a.id, "name": a.name})).collect();
        base.insert("unfollowed".into(), serde_json::Value::Array(unf));
        if let Ok(bytes) = serde_json::to_vec_pretty(&serde_json::Value::Object(base)) {
            let path = self.radar_store_path();
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() { let _ = std::fs::rename(&tmp, &path); }
        }
    }

    fn radar_save_overrides(&self) {
        let path = self.radar_store_path();
        let mut base = std::fs::read(&path).ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        base.insert("version".into(), serde_json::json!(1));
        base.insert("hidden".into(), serde_json::Value::Array(self.radar_hidden.iter().map(|s| serde_json::json!(s)).collect()));
        let unf: Vec<serde_json::Value> = self.radar_unfollowed.iter().map(|a| serde_json::json!({"id": a.id, "name": a.name})).collect();
        base.insert("unfollowed".into(), serde_json::Value::Array(unf));
        if let Ok(bytes) = serde_json::to_vec_pretty(&serde_json::Value::Object(base)) {
            if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
            let _ = std::fs::write(&path, bytes);
        }
    }

    fn apply_radar_store(&mut self, data: RadarStoreData) {
        self.radar_releases = data.releases;
        self.radar_in_library = data.in_library;
        self.radar_hidden = data.hidden;
        self.radar_unfollowed = data.unfollowed;
        self.radar_loaded = data.loaded;
        if !self.radar_loading {
            self.radar_error.clear();
        }
        self.radar_track_lists.clear(); self.radar_track_loading.clear(); self.radar_track_errors.clear();
    }

    pub fn load_radar_store(&mut self) {
        if let Some(cancel) = self.radar_refresh_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.radar_refresh_seq = self.radar_refresh_seq.wrapping_add(1);
        self.radar_releases.clear(); self.radar_in_library.clear(); self.radar_error.clear();
        self.radar_hidden.clear(); self.radar_unfollowed.clear();
        self.radar_loaded = false; self.radar_loading = false; self.radar_auto_requested = false;
        self.radar_track_lists.clear(); self.radar_track_loading.clear(); self.radar_track_errors.clear();
        self.radar_store_seq += 1;
        let seq = self.radar_store_seq;
        let generation = self.connect_generation;
        let path = self.radar_store_path();
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new()
            .name("aurora-radar-store".into())
            .spawn(move || {
                let data = load_radar_store_data(&path);
                let _ = tx.send(BackendMsg::RadarStoreLoaded { seq, generation, data });
            });
    }

    pub fn radar_hide_release(&mut self, id: &str) {
        self.radar_hidden.insert(id.to_string());
        self.radar_releases.retain(|r| r.id != id);
        if self.ui.radar_release_id == id { self.ui.radar_release_id.clear(); }
        self.radar_save_overrides();
    }

    pub fn radar_unfollow_artist(&mut self, artist: &ArtistRef) {
        let exists = self.radar_unfollowed.iter().any(|a| (!artist.id.is_empty() && a.id == artist.id) || (!artist.name.is_empty() && a.name.trim().to_lowercase() == artist.name.trim().to_lowercase()));
        if !exists && (!artist.id.is_empty() || !artist.name.is_empty()) {
            self.radar_unfollowed.push(artist.clone());
        }
        let aid = artist.id.clone();
        let key = artist.name.trim().to_lowercase();
        self.radar_releases.retain(|r| !((!aid.is_empty() && r.artist_id == aid) || (!key.is_empty() && r.artist_name.trim().to_lowercase() == key)));
        if !self.radar_releases.iter().any(|r| r.id == self.ui.radar_release_id) { self.ui.radar_release_id.clear(); }
        self.radar_save_overrides();
    }

    pub fn radar_follow_artist(&mut self, id: &str, name: &str) {
        let key = name.trim().to_lowercase();
        self.radar_unfollowed.retain(|a| {
            let id_match = !id.is_empty() && a.id == id;
            let name_match = !key.is_empty() && a.name.trim().to_lowercase() == key;
            !(id_match || name_match)
        });
        self.radar_save_overrides();
    }

    pub fn maybe_auto_refresh_radar(&mut self) {
        if !self.connected || !self.cfg.radar_enabled || self.radar_loading || self.radar_auto_requested {
            return;
        }
        if self.radar_loaded && !self.radar_releases.is_empty() {
            return;
        }
        self.radar_auto_requested = true;
        self.refresh_radar();
    }

    pub fn refresh_radar(&mut self) {
        if !self.cfg.radar_enabled { self.set_note_info(i18n::t("Radar is disabled.")); return; }
        if self.radar_loading { return; }
        self.radar_auto_requested = true;
        if self.cfg.offline_mode {
            self.radar_error = offline_note();
            return;
        }
        if let Some(old) = self.radar_refresh_cancel.take() {
            old.store(true, Ordering::Relaxed);
        }
        self.radar_refresh_seq = self.radar_refresh_seq.wrapping_add(1);
        let seq = self.radar_refresh_seq;
        let cancel = Arc::new(AtomicBool::new(false));
        self.radar_refresh_cancel = Some(cancel.clone());
        self.radar_loading = true;
        self.radar_error.clear();
        let tx = self.tx.clone();
        let generation = self.connect_generation;
        let songs = self.library_songs.clone();
        let albums = self.library_albums.clone();
        let records = self.history_records.clone();
        let hidden = self.radar_hidden.clone();
        let unfollowed = self.radar_unfollowed.clone();
        let previous = self.radar_releases.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-radar-refresh".into())
            .spawn(move || {
                let result = fetch_radar_releases(
                    &songs,
                    &albums,
                    &records,
                    &hidden,
                    &unfollowed,
                    &previous,
                    &cancel,
                );
                let _ = tx.send(BackendMsg::RadarRefreshDone { generation, seq, result });
            });
        if spawned.is_err() {
            self.radar_loading = false;
            self.radar_refresh_cancel = None;
            self.radar_error = i18n::t("Deezer couldn't be reached").to_string();
        }
    }

    pub fn ensure_radar_tracks(&mut self, id: &str) {
        if id.trim().is_empty() { return; }
        if self.radar_track_lists.contains_key(id) || self.radar_track_loading.contains(id) || self.radar_track_errors.contains_key(id) { return; }
        if self.cfg.offline_mode {
            self.radar_track_errors.insert(id.to_string(), offline_note());
            return;
        }
        self.radar_track_loading.insert(id.to_string());
        let id_owned = id.to_string();
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("aurora-radar-tracks".into())
            .spawn(move || {
                let result = (|| -> Result<Vec<RadarTrack>, String> {
                    let client = reqwest::blocking::Client::builder()
                        .connect_timeout(Duration::from_secs(8))
                        .timeout(Duration::from_secs(15))
                        .build()
                        .map_err(|_| i18n::t("Deezer couldn't be reached").to_string())?;
                    let url = format!("https://api.deezer.com/album/{}/tracks?limit=200", id_owned);
                    let resp = client
                        .get(&url)
                        .send()
                        .map_err(|_| i18n::t("Deezer couldn't be reached").to_string())?;
                    let status = resp.status();
                    let body = resp
                        .text()
                        .map_err(|_| i18n::t("Deezer couldn't be reached").to_string())?;
                    if !status.is_success() {
                        return Err(format!("Deezer HTTP {}", status.as_u16()));
                    }
                    let val: serde_json::Value = serde_json::from_str(&body)
                        .map_err(|_| i18n::t("Deezer error").to_string())?;
                    if let Some(err) = val
                        .get("error")
                        .and_then(|v| v.get("message"))
                        .and_then(|v| v.as_str())
                    {
                        return Err(err.to_string());
                    }
                    let mut out = Vec::new();
                    if let Some(data) = val.get("data").and_then(|v| v.as_array()) {
                        for t in data {
                            out.push(RadarTrack {
                                id: t.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                                title: t.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                duration: t.get("duration").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                preview: t.get("preview").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                artist: t.pointer("/artist/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                track_position: t.get("track_position").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                            });
                        }
                    }
                    if out.is_empty() {
                        return Err(i18n::t("Deezer lists no tracks for it").to_string());
                    }
                    Ok(out)
                })();
                let _ = tx.send(BackendMsg::RadarTracksLoaded { id: id_owned, result });
            });
        if spawned.is_err() {
            self.radar_track_loading.remove(id);
            self.radar_track_errors.insert(
                id.to_string(),
                i18n::t("Deezer couldn't be reached").to_string(),
            );
        }
    }

    fn handle_backend(&mut self, ctx: &egui::Context) {
        let msgs: Vec<BackendMsg> = self.rx.try_iter().collect();
        let had_msgs = !msgs.is_empty();
        for msg in msgs {
            match msg {
                BackendMsg::StartupData { secrets, history_records, downloads, download_raw, wrapped, radar } => {
                    self.secrets = secrets;
                    self.history_records = history_records;
                    self.downloads = downloads;
                    self.download_raw = download_raw;
                    self.wrapped = wrapped;
                    self.apply_radar_store(radar);
                    self.startup_loaded = true;
                }
                BackendMsg::MprisStarted(server) => { self.mpris = server; }
                BackendMsg::RadarStoreLoaded { seq, generation, data } => {
                    if generation == self.connect_generation && seq == self.radar_store_seq {
                        self.apply_radar_store(data);
                    }
                }
                BackendMsg::LibraryCacheLoaded { seq, generation, songs, albums } => {
                    if generation == self.connect_generation && seq == self.prefetch_seq {
                        self.library_songs = songs;
                        self.library_albums = albums;
                        self.songs_loaded = !self.library_songs.is_empty();
                        self.albums_loaded = !self.library_albums.is_empty();
                        self.library_rev = self.library_rev.wrapping_add(1);
                    }
                }
                BackendMsg::PingDone { server_id, generation, result } => {
                    let is_current = !self.cfg.current_server.is_empty()
                        && self.cfg.current_server == server_id
                        && generation == self.connect_generation;
                    if is_current {
                        match result {
                            Ok(()) => self.on_connect_success(server_id),
                            Err(e) => self.on_connect_failure(&e),
                        }
                    }
                    // Stale pings from an old server or generation are dropped.
                }
                BackendMsg::PingTestDone { server_id: _, result } => {
                    match result {
                        Ok(()) => self.set_note_success_scoped(i18n::t("Server ping OK.").to_string(), NoteScope::Servers),
                        Err(e) => {
                            let msg = friendly_connect_error(&e);
                            self.set_note_error_scoped(i18n::tf("Server ping failed: {}", &[&msg]), NoteScope::Servers);
                        }
                    }
                }
                BackendMsg::HomeLoaded { seq, generation, newest, recent, frequent, random, error } => {
                    if generation == self.connect_generation && seq == self.home_seq {
                        self.home.loading = false; self.home.loaded = true; self.home.newest = newest; self.home.recent = recent; self.home.frequent = frequent; self.home.random = random;
                        if let Some(raw) = error {
                            self.home.error = localize_backend_error(&raw);
                            self.handle_background_failure(&raw);
                        } else {
                            self.home.error.clear();
                        }
                    }
                }
                BackendMsg::StarredLoaded { generation, starred } => {
                    if generation == self.connect_generation { self.apply_starred(starred); }
                }
                BackendMsg::StarredRefreshed { seq, rev, result } => {
                    if self.favorites_refresh_active == Some(seq) {
                        self.favorites_refresh_active = None;
                        if rev == self.favorites_rev {
                            if let Ok(s) = result {
                                self.apply_starred(s);
                            }
                        }
                    }
                }
                BackendMsg::ArtistsLoaded { generation, artists } => {
                    if generation == self.connect_generation {
                        self.library_artists = artists;
                        self.artists_loaded = true;
                    }
                }
                BackendMsg::PlaylistsLoaded { generation, result } => {
                    if generation == self.connect_generation {
                        self.playlists_loading = false;
                        match result {
                            Ok(p) => { self.playlists = p; self.playlists_loaded = true; self.playlists_error.clear(); },
                            Err(raw) => {
                                self.playlists_error = localize_backend_error(&raw);
                                self.handle_background_failure(&raw);
                            }
                        }
                    }
                }
                BackendMsg::AlbumsPage { seq, generation, mut albums } => {
                    if generation == self.connect_generation && seq == self.prefetch_seq {
                        self.library_albums.append(&mut albums);
                    }
                }
                BackendMsg::LibraryDelta { seq, generation, songs, albums } => {
                    if generation == self.connect_generation && seq == self.prefetch_seq {
                        for album in albums {
                            if !album.id.is_empty() {
                                if let Some(existing) = self.library_albums.iter_mut().find(|a| a.id == album.id) {
                                    *existing = album;
                                    continue;
                                }
                            }
                            self.library_albums.push(album);
                        }
                        let mut known: HashSet<String> = self.library_songs.iter().map(|s| s.id.clone()).filter(|id| !id.is_empty()).collect();
                        for song in songs {
                            if song.id.is_empty() || known.insert(song.id.clone()) {
                                self.library_songs.push(song);
                            }
                        }
                        self.library_rev = self.library_rev.wrapping_add(1);
                    }
                }
                BackendMsg::PrefetchAlbumsDone { seq, generation } => {
                    if generation == self.connect_generation && seq == self.prefetch_seq {
                        self.albums_loaded = true;
                    }
                }
                BackendMsg::SongsPage { seq, generation, mut songs } => {
                    if generation == self.connect_generation && seq == self.prefetch_seq {
                        self.library_songs.append(&mut songs);
                        self.library_rev = self.library_rev.wrapping_add(1);
                    }
                }
                BackendMsg::PrefetchSongsDone { seq, generation, complete, snapshot, error } => {
                    let same_server = self
                        .current_server()
                        .is_some_and(|server| snapshot.server_key == library_cache_key(&server));
                    if generation == self.connect_generation && seq == self.prefetch_seq && same_server {
                        self.songs_loaded = true;
                        self.library_snapshot = Some(snapshot.clone());
                        self.mixes_loading = false;
                        self.generate_mixes();
                        if complete {
                            self.save_library_cache(snapshot);
                        }
                        if let Some(raw) = error {
                            self.handle_background_failure(&raw);
                        }
                    }
                }
                BackendMsg::MixesGenerated { seq, nonce, mixes } => {
                    if seq == self.mixes_job_seq && nonce == self.mixes_nonce {
                        self.mixes = mixes;
                        self.mixes_ready = true;
                        self.mixes_loading = false;
                    }
                }
                BackendMsg::ShareLinksLoaded { key, links } => {
                    self.share_links_loading.remove(&key);
                    while self.share_links_cache.len() >= 64 {
                        let Some(oldest) = self.share_links_cache.keys().find(|k| *k != &key).cloned() else {
                            break;
                        };
                        self.share_links_cache.remove(&oldest);
                    }
                    self.share_links_cache.insert(key.clone(), links.clone());
                    if self.pending_copy_share_key.as_deref() == Some(key.as_str()) {
                        self.pending_copy_share_key = None;
                        if let Some(url) = links.page_url.as_ref() {
                            ctx.copy_text(url.clone());
                            self.set_note_success(i18n::t("Link copied"));
                        } else {
                            self.set_note_error(i18n::t("No link found for this song"));
                        }
                    }
                }
                BackendMsg::SearchDone { seq, generation, query, result } => {
                    if generation == self.connect_generation && seq == self.search_seq && query == self.search.query {
                        self.search.loading = false; self.search.loaded = true;
                        match result {
                            Ok(r) => { self.search.result = r; self.search.error.clear(); },
                            Err(raw) => {
                                self.search.error = localize_backend_error(&raw);
                                self.handle_background_failure(&raw);
                            }
                        }
                    }
                }
                BackendMsg::DetailAlbum { generation, id, result } => {
                    if generation == self.connect_generation && self.detail.id == id {
                        self.detail.loading = false;
                        match result { Ok(a) => self.detail.album = Some(a), Err(raw) => { self.detail.error = localize_backend_error(&raw); self.handle_background_failure(&raw); } }
                    }
                }
                BackendMsg::DetailArtist { generation, id, result } => {
                    if generation == self.connect_generation && self.detail.id == id {
                        self.detail.loading = false;
                        match result { Ok(a) => self.detail.artist = Some(a), Err(raw) => { self.detail.error = localize_backend_error(&raw); self.handle_background_failure(&raw); } }
                    }
                }
                BackendMsg::DetailPlaylist { generation, id, result } => {
                    if generation == self.connect_generation && self.detail.id == id {
                        self.detail.loading = false;
                        match result { Ok(p) => self.detail.playlist = Some(p), Err(raw) => { self.detail.error = localize_backend_error(&raw); self.handle_background_failure(&raw); } }
                    }
                }
                BackendMsg::PlayAlbumLoaded { result, shuffle, .. } => {
                    if let Ok(a) = result { self.play_list(&a.songs, 0, shuffle); }
                }
                BackendMsg::PlayArtistLoaded { generation, result, .. } => {
                    if generation == self.connect_generation {
                        match result {
                            Ok(songs) => self.play_list(&songs, 0, false),
                            Err(raw) => {
                                self.set_note_error(localize_backend_error(&raw));
                                self.handle_background_failure(&raw);
                            }
                        }
                    }
                }
                BackendMsg::LyricsDone { seq, track_key, result } => {
                    if response_is_current(seq, self.lyrics_loading_seq, &track_key, &self.lyrics.track_key) {
                        self.lyrics.loading = false;
                        match result {
                            Ok(doc) => {
                                self.lyrics.doc = doc;
                                self.lyrics.message.clear();
                                self.update_lyrics_active();
                                if self.lyrics.doc.lines.is_empty() {
                                    self.cancel_translation_in_flight();
                                    self.lyrics.translation_cache_key.clear();
                                    self.lyrics.translation.clear();
                                    self.lyrics.translation_error.clear();
                                } else {
                                    self.load_translation_cache_if_needed();
                                }
                            }
                            Err(e) => { self.lyrics.message = e; }
                        }
                    }
                }
                BackendMsg::LyricsTranslationDone { track_key, seq, result } => {
                    if self.lyrics.track_key == track_key && self.lyrics.translation_seq == seq {
                        let token = self.lyrics.translation_cancel.take();
                        let active = token.as_ref().is_some_and(|t| !t.load(Ordering::Relaxed));
                        self.lyrics.translation_loading = false;
                        if active {
                            match result {
                                Ok(lines) => {
                                    let song = self.current_song.clone();
                                    let target = crate::translation::target_language().0;
                                    let identity = song.as_ref().map(|song| {
                                        self.translation_cache_identity(song, &target)
                                    });
                                    let cancelled = token
                                        .as_ref()
                                        .is_some_and(|t| t.load(Ordering::Relaxed));
                                    if cancelled {
                                        // Cancelled before storing: drop the result.
                                    } else if let (Some(song), Some((expected_key, fingerprint))) =
                                        (song, identity)
                                    {
                                        if expected_key != self.lyrics.translation_cache_key {
                                            // Lyrics or language changed while the request ran.
                                        } else {
                                            for (original, translation) in lines {
                                                self.lyrics.translation.insert(original, translation);
                                            }
                                            self.lyrics.translation_error.clear();
                                            let stored = crate::translation::store_cached(
                                                &self.paths.cache_dir,
                                                &song.id,
                                                &song.title,
                                                &song.artist,
                                                &song.album,
                                                song.duration,
                                                &target,
                                                &fingerprint,
                                                &self.lyrics.translation,
                                            );
                                            if let Err(err) = stored {
                                                self.append_log(format!(
                                                    "Translation cache save failed: {}",
                                                    err
                                                ));
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    self.lyrics.translation_error = e.clone();
                                    self.set_note_error_scoped(
                                        i18n::tf("Translation error: {}", &[&e]),
                                        NoteScope::Gemini,
                                    );
                                }
                            }
                        }
                    }
                }
                BackendMsg::PlaylistMutation { note, refresh } => { self.apply_status_note(note); if refresh { self.load_playlists(); } }
                BackendMsg::FavoriteDone { generation, kind, id, starred, result } => {
                    if generation == self.connect_generation {
                        match result {
                            Ok(()) => self.schedule_favorites_refresh(),
                            Err(raw) => {
                                self.set_note_error(i18n::tf("Could not update favorite: {}", &[&localize_backend_error(&raw)]));
                                match kind.as_str() { "song" => { self.fav_overrides.insert(id, !starred); }, "album" => { self.album_fav_overrides.insert(id, !starred); }, _ => { self.artist_fav_overrides.insert(id, !starred); } }
                                self.handle_background_failure(&raw);
                            }
                        }
                    }
                }
                BackendMsg::GenresLoaded { generation, genres } => {
                    if generation == self.connect_generation { self.ui.available_genres = genres; }
                }
                BackendMsg::MusicFoldersLoaded { generation, folders } => {
                    if generation == self.connect_generation { self.ui.music_folders = folders; }
                }
                BackendMsg::Note(n) => self.apply_status_note(n),
                BackendMsg::Audio(ev) => self.handle_audio_event(ev),
                BackendMsg::TrackStarted { duration_ms } => { self.duration_ms = duration_ms; self.track_loaded = true; }
                BackendMsg::DownloadProgress { id, progress, done, total } => {
                    if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
                        if ui_status_to_go(&j.status) == "downloading" || ui_status_to_go(&j.status) == "waiting" {
                            j.status = "downloading".into();
                        }
                        j.progress = progress;
                    }
                    if let Some(obj) = self.download_raw.get_mut(&id).and_then(|v| v.as_object_mut()) {
                        if total > 0 { obj.insert("total_bytes".into(), serde_json::json!(total)); }
                        if done > 0 { obj.insert("done_bytes".into(), serde_json::json!(done)); }
                    }
                }
                BackendMsg::DownloadDone { id, result } => {
                    self.download_cancel.remove(&id);
                    let mut changed = false;
                    let mut completed_now = false;
                    let mut failed_now: Option<String> = None;
                    if let Some(j) = self.downloads.iter_mut().find(|j| j.id == id) {
                        let st = ui_status_to_go(&j.status).to_string();
                        match result {
                            Ok(()) => {
                                if st != "paused" && st != "cancelled" {
                                    j.status = "completed".into();
                                    j.progress = 1.0;
                                    j.error.clear();
                                    completed_now = true;
                                    changed = true;
                                }
                            }
                            Err(e) => {
                                if st != "paused" && st != "cancelled" {
                                    j.status = "failed".into();
                                    j.error = localize_backend_error(&e);
                                    failed_now = Some(j.error.clone());
                                    changed = true;
                                }
                            }
                        }
                    }
                    let _ = failed_now;
                    if completed_now {
                        let fp = self.download_raw.get(&id).and_then(|r| r.get("file_path")).and_then(|v| v.as_str()).map(PathBuf::from);
                        if let Some(fp) = fp {
                            let size = std::fs::metadata(&fp).map(|m| m.len()).unwrap_or(0);
                            if let Some(obj) = self.download_raw.get_mut(&id).and_then(|v| v.as_object_mut()) {
                                obj.insert("total_bytes".into(), serde_json::json!(size));
                                obj.insert("done_bytes".into(), serde_json::json!(size));
                            }
                        }
                    }
                    if changed { self.save_downloads_file(); }
                }
                BackendMsg::DownloadSongs { generation, songs } => {
                    if generation == self.connect_generation {
                        for s in songs { self.download_song(&s); }
                    }
                }
                BackendMsg::UpdateChecked => {}
                BackendMsg::UpdateCheckDone { seq, result } => {
                    if seq != self.update_check_seq {
                        continue;
                    }
                    self.ui.about_update_checking = false;
                    match result {
                        Ok(Some(rel)) => {
                            self.update_release = Some(rel);
                            self.ui.update_modal_open = true;
                            self.update_downloading = false;
                            self.update_progress = 0;
                            self.update_error.clear();
                            self.ui.about_update_status.clear();
                            self.ui.about_update_status_error = false;
                        }
                        Ok(None) => {
                            if !self.update_downloading {
                                self.update_release = None;
                            }
                            self.ui.about_update_status =
                                i18n::t("Latest version is already installed.").into();
                            self.ui.about_update_status_error = false;
                        }
                        Err(e) => {
                            self.ui.about_update_status =
                                i18n::tf("Update check failed: {}", &[&e]);
                            self.ui.about_update_status_error = true;
                        }
                    }
                }
                BackendMsg::UpdateAvailable(rel) => {
                    if self.update_release.is_none() {
                        self.update_release = Some(rel);
                        self.ui.update_modal_open = true;
                        self.update_downloading = false;
                        self.update_progress = 0;
                        self.update_error.clear();
                    }
                }
                BackendMsg::UpdateProgress { percent } => {
                    if self.update_downloading {
                        self.update_progress = percent;
                    }
                }
                BackendMsg::UpdateInstalled => {
                    self.update_downloading = false;
                    self.ui.update_modal_open = false;
                    self.update_quit_requested = true;
                }
                BackendMsg::UpdateFailed(err) => {
                    self.update_downloading = false;
                    self.update_progress = 0;
                    self.update_error = err;
                }
                BackendMsg::DiscordArtResolved { key, url } => {
                    if self.discord_art_key == key {
                        self.discord_art_url = url;
                    }
                }
                BackendMsg::RadarTracksLoaded { id, result } => {
                    self.radar_track_loading.remove(&id);
                    match result {
                        Ok(tracks) => { self.radar_track_errors.remove(&id); self.radar_track_lists.insert(id, tracks); }
                        Err(e) => { self.radar_track_errors.insert(id, e); }
                    }
                }
                BackendMsg::LastFmPingDone { seq, note } => {
                    if seq == self.lastfm_ping_seq {
                        self.apply_status_note(note);
                    }
                }
                BackendMsg::GeminiPingDone { seq, note } => {
                    if seq == self.gemini_ping_seq {
                        self.apply_status_note(note);
                    }
                }
                BackendMsg::LyricsServerTested { seq, result } => {
                    if seq != self.lyrics_server_test_seq {
                        continue;
                    }
                    self.lyrics_server_testing = false;
                    match result {
                        Ok(()) => { self.lyrics_server_check_ok = true; self.lyrics_server_check_error.clear(); self.set_note_success(i18n::t("Lyrics server connected.")); }
                        Err(e) => { self.lyrics_server_check_ok = false; self.lyrics_server_check_error = e.clone(); self.set_note_error(e); }
                    }
                }
                BackendMsg::RadarRefreshDone { generation, seq, result } => {
                    if generation != self.connect_generation || seq != self.radar_refresh_seq {
                        continue;
                    }
                    self.radar_loading = false;
                    self.radar_refresh_cancel = None;
                    match result {
                        Ok((releases, in_library)) => {
                            self.radar_error.clear();
                            self.radar_loaded = true;
                            self.radar_in_library = in_library;
                            self.radar_releases = releases;
                            if !self.radar_releases.iter().any(|r| r.id == self.ui.radar_release_id) { self.ui.radar_release_id.clear(); }
                            let fetched = now_rfc3339();
                            let rels = self.radar_releases.clone();
                            let inlib = self.radar_in_library.clone();
                            self.radar_save_store(&rels, &inlib, &fetched);
                            self.set_note_info(i18n::tf("Radar: {} releases.", &[&self.radar_releases.len().to_string()]));
                        }
                        Err(e) => { self.radar_error = e; }
                    }
                }
            }
        }
        if had_msgs { ctx.request_repaint(); }
    }

    fn handle_audio_event(&mut self, ev: AudioEvent) {
        match ev {
            AudioEvent::Loaded { duration_ms } => {
                self.track_loaded = true;
                self.playback_fail_streak = 0;
                if duration_ms > 0 { self.duration_ms = duration_ms; } else if let Some(s) = &self.current_song { self.duration_ms = s.duration as i64 * 1000; }
            }
            AudioEvent::Failed(e) => {
                self.playback_fail_streak = 0;
                self.track_loaded = false;
                self.position_ms = 0;
                self.playing = false;
                self.set_note_error(i18n::tf("Playback error: {}", &[&e]));
            }
            AudioEvent::StreamFailed(e) => self.handle_stream_failed(&e),
            AudioEvent::TrackEnded => {
                let qualified = self.listen_recorded_index.is_some();
                self.finalize_listen_session(true);
                if let Some(song) = self.current_song.clone() {
                    if self.cfg.scrobble_enabled && qualified && self.cfg.discord_enabled && !song.id.is_empty() && !self.cfg.offline_mode {
                        if let Some(client) = self.client.clone() {
                            let id = song.id.clone();
                            std::thread::spawn(move || { let _ = client.scrobble(&id, true); });
                        }
                    }
                }
                self.next_track();
            }
        }
    }

    fn handle_stream_failed(&mut self, err: &str) {
        const MAX_STREAM_SKIPS: u32 = 2;
        self.track_loaded = false;
        self.position_ms = 0;
        let next_exists = self.repeat != "one"
            && ((self.queue_pos.max(0) as usize + 1) < self.queue.len()
                || (self.repeat == "all" && self.queue.len() > 1));
        if next_exists && self.playback_fail_streak < MAX_STREAM_SKIPS {
            self.playback_fail_streak += 1;
            let title = self
                .current_song
                .as_ref()
                .map(|s| s.title.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| i18n::t("Unknown title").to_string());
            self.set_note_error(i18n::tf("Couldn't play \"{}\" — skipped", &[&title]));
            self.finalize_listen_session(false);
            if (self.queue_pos.max(0) as usize + 1) < self.queue.len() {
                self.queue_pos += 1;
            } else {
                self.queue_pos = 0;
            }
            self.play_current();
            if !self.playing {
                self.playback_fail_streak = 0;
                self.set_note_error(i18n::t("Playback stopped — server unreachable"));
            }
            return;
        }
        self.playback_fail_streak = 0;
        self.playing = false;
        self.audio.stop();
        self.append_log(format!("Playback stream error: {err}"));
        self.set_note_error(i18n::t("Playback stopped — server unreachable"));
    }

    fn update_misc(&mut self, ctx: &egui::Context, minimized: bool) {
        // Now Playing transition alpha.
        let now = ctx.input(|i| i.time);
        let dt = (now - self.ui.np_last_time).clamp(0.0, 0.2) as f32;
        self.ui.np_last_time = now;
        let target = if self.ui.now_playing_open { 1.0 } else { 0.0 };
        if self.ui.np_alpha < target { self.ui.np_alpha = (self.ui.np_alpha + dt / 0.28).min(1.0); }
        else if self.ui.np_alpha > target { self.ui.np_alpha = (self.ui.np_alpha - dt / 0.28).max(0.0); }
        if !minimized && (self.ui.np_alpha - target).abs() > 0.001 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        self.poll_favorites_refresh(ctx);

        // Discord Rich Presence is controlled by its own setting and is also
        // hidden while Incognito Mode (legacy `discord_enabled = false`) is on.
        let discord_rpc_enabled = self.cfg.discord_rpc_active();
        if discord_rpc_enabled && self.discord.is_none() {
            self.discord = Some(crate::discord::DiscordRpc::start(&self.cfg.discord_client_id));
            self.discord_art_key.clear();
            self.discord_art_url.clear();
        }
        // When presence is disabled (Discord RPC off or Incognito Mode), keep
        // the IPC worker alive and only clear its activity. Dropping it here
        // left Discord unable to restore the presence when re-enabled.
        self.last_discord_enabled = discord_rpc_enabled;
        let discord_activity = if discord_rpc_enabled {
            if let Some(song) = self.current_song.as_ref().filter(|_| self.track_loaded).cloned() {
                let cover_id = song.cover_id();
                if self.discord_art_key != cover_id {
                    self.discord_art_key = cover_id.clone();
                    self.discord_art_url.clear();
                    let key = cover_id.clone();
                    let client = self.client.clone();
                    let art_song = song.clone();
                    let lastfm_key = self
                        .secrets
                        .get("_app")
                        .map(|s| s.lastfm_api_key.trim().to_string())
                        .unwrap_or_default();
                    if !self.cfg.offline_mode
                        && (client.is_some() || !lastfm_key.trim().is_empty())
                    {
                        let tx = self.tx.clone();
                        let _ = std::thread::Builder::new()
                            .name("aurora-discord-art".into())
                            .spawn(move || {
                                let mut url = String::new();
                                if let Some(c) = &client {
                                    if let Ok(u) = c.get_album_info_image(&art_song.album_id) {
                                        url = u;
                                    }
                                }
                                if url.is_empty() && !lastfm_key.is_empty() {
                                    url = fetch_lastfm_album_image(&lastfm_key, &art_song);
                                }
                                let _ = tx.send(BackendMsg::DiscordArtResolved { key, url });
                            });
                    }
                }
                let title = if song.title.trim().is_empty() { i18n::t("Unknown title").to_string() } else { song.title.clone() };
                let artist = if song.artist.trim().is_empty() { i18n::t("Unknown artist").to_string() } else { song.artist.clone() };
                let album = if song.album.trim().is_empty() { title.clone() } else { song.album.clone() };
                let art = if self.discord_art_url.trim().is_empty() { "icon".to_string() } else { self.discord_art_url.clone() };
                let dur = if self.duration_ms > 0 { self.duration_ms } else { song.duration as i64 * 1000 };
                let pos = self.audio_position_ms().max(0);
                let now_ms = chrono::Utc::now().timestamp_millis();
                let (start_ms, end_ms) = if self.playing && dur > 0 {
                    let start = ((now_ms - pos) / 1000) * 1000;
                    (start, start + dur)
                } else { (0, 0) };
                let (small_image, small_text) = if self.playing { ("playing", i18n::t("Playing")) } else { ("paused", i18n::t("Paused")) };
                Some(crate::discord::DiscordActivity {
                    details: title,
                    state: artist,
                    large_image: art,
                    large_image_text: album,
                    small_image: small_image.into(),
                    small_image_text: small_text.into(),
                    start_ms,
                    end_ms,
                    kind: 2,
                    status_display_type: 2,
                })
            } else { None }
        } else { None };
        if let Some(d) = &self.discord {
            d.set_activity(discord_activity);
        }

        // MPRIS media controls (Linux D-Bus).
        let actions = self.mpris.as_ref().map(|m| m.drain_actions()).unwrap_or_default();
        for action in actions {
            use crate::mpris::MprisAction as A;
            match action {
                A::Play => {
                    if !self.playing {
                        if self.track_loaded { self.audio.play(); self.playing = true; }
                        else if self.current_song.is_some() || !self.queue.is_empty() { self.play_current(); }
                    }
                }
                A::Pause => self.pause(),
                A::PlayPause => self.toggle_play(),
                A::Next => self.next_track(),
                A::Previous => self.prev_track(),
                A::Stop => self.pause(),
                A::Seek(off) => { let t = self.audio_position_ms() + off; self.seek_ms(t.max(0)); }
                A::SetPosition(ms) => self.seek_ms(ms.max(0)),
                A::SetVolume(percent) => {
                    let gain = percent.clamp(0.0, 1.0).powi(3) as f32;
                    self.set_volume(gain);
                }
                A::SetShuffle(on) => { self.set_shuffle(on); }
                A::SetLoop(status) => {
                    let rep = match status.as_str() { "Track" => "one", "Playlist" => "all", _ => "off" };
                    if self.repeat != rep {
                        self.repeat = rep.to_string();
                        self.cfg.repeat = self.repeat.clone();
                        self.persist_config();
                    }
                }
                A::OpenUri(uri) => {
                    if uri.starts_with("http://") || uri.starts_with("https://") || uri.starts_with("file://") {
                        crate::platform::open_external(&uri);
                    }
                }
            }
        }
        if self.mpris.is_some() {
            // MPRIS clients read artwork from the on-disk cover cache. Make
            // sure a high-resolution 640px rendition is available instead of
            // exposing only the small player-bar thumbnail.
            if let Some(cover_id) = self.current_song.as_ref().map(|s| s.cover_id()) {
                if !cover_id.is_empty() {
                    let _ = self.images.cover(ctx, &cover_id, 340.0);
                }
            }
        }
        if let Some(m) = &self.mpris {
            let song = self.current_song.clone();
            let cover_id = song.as_ref().map(|s| s.cover_id()).unwrap_or_default();
            let dur = if self.duration_ms > 0 { self.duration_ms } else { song.as_ref().map(|s| s.duration as i64 * 1000).unwrap_or(0) };
            let pos = self.audio_position_ms();
            let stopped = song.is_none() || (!self.playing && !self.track_loaded);
            let mstate = crate::mpris::MprisState {
                playing: self.playing,
                stopped,
                has_song: song.is_some(),
                song_id: song.as_ref().map(|s| s.id.clone()).unwrap_or_default(),
                title: song.as_ref().map(|s| s.title.clone()).unwrap_or_default(),
                artist: song.as_ref().map(|s| s.artist.clone()).unwrap_or_default(),
                album: song.as_ref().map(|s| s.album.clone()).unwrap_or_default(),
                duration_ms: dur,
                position_ms: pos,
                volume_percent: self.cfg.volume.clamp(0.0, 1.0).cbrt(),
                shuffle: self.shuffle,
                loop_status: match self.repeat.as_str() { "one" => "Track", "all" => "Playlist", _ => "None" }.to_string(),
                art_url: crate::mpris::find_art_url(&self.paths.cover_dir, &cover_id),
            };
            m.sync(mstate);
        }

        // Audio events and position.
        let events = self.audio.poll();
        for ev in events { self.handle_audio_event(ev); }
        self.audio.set_output_rate(self.cfg.output_rate());
        self.audio.set_output_buffer(self.cfg.output_buffer());
        self.audio.set_cache_limit(self.cfg.audio_cache_limit());
        self.update_preload();
        self.apply_audio_volume();
        if self.playing {
            self.tick_listen_session();
            let pos = self.audio.position_ms();
            self.position_ms = pos;
            self.update_lyrics_active();
            if self.cfg.crossfade && self.cfg.crossfade_sec > 0 && self.track_loaded && !self.crossfade_next && self.duration_ms > 0 {
                let fade_ms = self.cfg.crossfade_sec as i64 * 1000;
                let remaining = self.duration_ms - pos;
                if remaining > 0 && remaining <= fade_ms && self.duration_ms > fade_ms + 500 {
                    let can_next = if self.repeat == "one" {
                        false
                    } else if (self.queue_pos + 1) < self.queue.len() as i32 {
                        true
                    } else {
                        self.repeat == "all" && !self.queue.is_empty()
                    };
                    if can_next {
                        self.crossfade_next = true;
                        self.next_track();
                    }
                }
            }
            if !minimized {
                ctx.request_repaint_after(Duration::from_millis(if self.ui.now_playing_open || self.ui.lyrics_open { 16 } else { 50 }));
            }
        } else {
            self.listen_last_tick = Some(Instant::now());
        }
        if !minimized {
            if self.lyrics.loading || self.ui.queue_open || self.ui.now_playing_open && self.playing {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            if self.connecting || self.home.loading || self.search.loading || self.playlists_loading || self.detail.loading || self.lyrics.loading || self.mixes_loading || self.prefetch_started && !(self.albums_loaded && self.songs_loaded) {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else {
            // While minimized, avoid 60/144 Hz repaint churn (which also thrashes
            // textures and swapchain resources on Windows), but keep playback
            // events and pending network/startup work ticking.
            let busy = self.playing
                || self.connecting
                || !self.startup_loaded
                || self.home.loading
                || self.search.loading
                || self.detail.loading
                || self.lyrics.loading
                || self.mixes_loading;
            if busy {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        let eq_now = eq_gains_for(&self.cfg.eq_preset, &self.cfg.eq_custom_bands);
        if eq_now != self.last_eq {
            self.audio.set_eq(eq_now);
            self.last_eq = eq_now;
        }
        if self.config_dirty && self.last_save.elapsed() > Duration::from_millis(250) {
            self.flush_config();
        }
        self.poll_connection(ctx);
        // auto-connect once, but wait for the background startup loader so
        // secrets are available before the first ping.
        if !self.initial_connect_done && self.startup_loaded {
            self.initial_connect_done = true;
            if let Some(server) = self.current_server() {
                if !server.url.trim().is_empty() {
                    if self.cfg.current_server != server.id {
                        self.cfg.current_server = server.id.clone();
                        self.persist_config();
                    }
                    self.start_connect(server);
                }
            }
        }
        // Esc closes popups/now playing, or returns to Home when nothing else
        // wants the key. Ignore it for navigation while a text field is being
        // edited, while overlays/modals handle it, or in fullscreen mode.
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if esc {
            if self.ui.menu.is_some() { self.ui.menu = None; }
            else if self.ui.now_playing_open { self.ui.now_playing_open = false; }
            else if crate::settings::popup_open(ctx) {
                // The Settings pop-up closes itself in this frame; don't also
                // treat Escape as "go Home".
            }
            else {
                let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                let suggestions_open = !self.ui.suggestions.is_empty() && !self.ui.suggest_hidden;
                if !fullscreen
                    && !ctx.egui_wants_keyboard_input()
                    && !suggestions_open
                    && !self.ui.tuner_open
                    && !self.ui.update_modal_open
                    && self.route != Route::Home
                {
                    self.select_route(Route::Home);
                }
            }
        }
        let space = ctx.input(|i| i.key_pressed(egui::Key::Space)) && !ctx.egui_wants_keyboard_input();
        if space { self.toggle_play(); }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Comma)) { self.open_settings(); }

        // Mouse back/forward side buttons navigate app history like the
        // sidebar arrows. egui-winit maps winit's Back/Forward buttons to
        // PointerButton::Extra1/Extra2. Use the per-frame press edge so a held
        // button only triggers once, and leave text fields/menus untouched.
        if !ctx.egui_wants_keyboard_input() && self.ui.menu.is_none() && !ctx.any_popup_open() {
            let (back, forward) = ctx.input(|i| {
                (
                    i.pointer.button_pressed(egui::PointerButton::Extra1),
                    i.pointer.button_pressed(egui::PointerButton::Extra2),
                )
            });
            if back && self.can_go_back() {
                self.go_history(-1);
            }
            if forward && self.can_go_forward() {
                self.go_history(1);
            }
        }
    }

    fn detail_cover_id(&self) -> String {
        match &self.route {
            Route::Detail(DetailKind::Album, _) => {
                if let Some(a) = &self.detail.album {
                    if !a.album.cover_art.is_empty() { return a.album.cover_art.clone(); }
                    return a.album.id.clone();
                }
            }
            Route::Detail(DetailKind::Playlist, _) => {
                if let Some(p) = &self.detail.playlist {
                    if !p.playlist.cover_art.is_empty() { return p.playlist.cover_art.clone(); }
                    return p.playlist.id.clone();
                }
            }
            Route::Detail(DetailKind::Artist, _) => {
                if let Some(a) = &self.detail.artist {
                    return a.artist.cover_art.clone();
                }
            }
            _ => {}
        }
        String::new()
    }

    fn current_bg_tint(&mut self, ctx: &egui::Context) -> Option<Color32> {
        if !self.theme().dark { return None; }
        let cover_id = self.detail_cover_id();
        if cover_id.is_empty() { return None; }
        if let Some(v) = self.bg_tint_cache.get(&cover_id) { return Some(*v); }
        // Canonical cover sizes (plus legacy sizes from older caches).
        for size in [1024, 640, 340, 320, 168, 150, 72] {
            let path = self.paths.cover_dir.join(cover_file_name(&cover_id, size));
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    if let Some(rgb) = theme::dominant_tint_rgba(rgba.as_raw(), w as usize, h as usize) {
                        let tint = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        self.bg_tint_cache.insert(cover_id, tint);
                        return Some(tint);
                    }
                }
            }
        }
        // Cover art can still be downloading when a detail page opens. Route
        // it through the shared image cache so retries/cooldowns/pending
        // expiry are bounded and the request cannot stay pending forever; the
        // next frame picks up the landed cover and computes the tint.
        if !self.cfg.offline_mode {
            let _ = self.images.cover(ctx, &cover_id, 340.0);
        }
        None
    }

    fn advance_route_fade(&mut self, ctx: &egui::Context) -> f32 {
        let Some(fade) = self.ui.route_fade.clone() else { return 1.0; };
        let now = Instant::now();
        match fade.phase {
            crate::state::RouteFadePhase::Out => {
                let t = (now.saturating_duration_since(fade.start).as_secs_f32()
                    / ROUTE_FADE_OUT_SECS)
                    .clamp(0.0, 1.0);
                if t >= 1.0 {
                    self.commit_route_change(fade.target.clone(), fade.history_target);
                    if crate::splash::motion_reduced(&self.cfg.motion) {
                        self.ui.route_fade = None;
                        return 1.0;
                    }
                    self.ui.route_fade = Some(crate::state::RouteFade {
                        target: self.route.clone(),
                        phase: crate::state::RouteFadePhase::In,
                        start: now,
                        from_alpha: 0.0,
                        history_target: None,
                    });
                    ctx.request_repaint_after(Duration::from_millis(16));
                    return 0.0;
                }
                ctx.request_repaint_after(Duration::from_millis(16));
                Self::route_fade_alpha_at(&fade, now)
            }
            crate::state::RouteFadePhase::In => {
                let t = (now.saturating_duration_since(fade.start).as_secs_f32()
                    / ROUTE_FADE_IN_SECS)
                    .clamp(0.0, 1.0);
                if t >= 1.0 {
                    self.ui.route_fade = None;
                    return 1.0;
                }
                ctx.request_repaint_after(Duration::from_millis(16));
                Self::route_fade_alpha_at(&fade, now)
            }
        }
    }

    fn ui_update(&mut self, ui: &mut egui::Ui) {
        self.debug_hud_rect = None;
        let theme = self.theme();
        let full_screen = ui.max_rect();
        theme::apply_style(ui.ctx(), &theme);
        let splash_now = Instant::now();
        let splash_reduced = crate::splash::motion_reduced(&self.cfg.motion);
        let has_server = self.current_server().is_some_and(|s| !s.url.trim().is_empty());
        let splash_connecting = self.connecting || (has_server && !self.startup_loaded);
        self.splash.update(splash_now, splash_connecting, self.connected, has_server, splash_reduced);
        let splash_alpha = self.splash.opacity(splash_now, splash_reduced);
        if self.splash.opaque() || (splash_alpha >= 0.999 && !self.splash.is_done()) {
            self.splash.draw(ui, splash_now, splash_reduced, splash_alpha);
            crate::titlebar::draw(self, ui, full_screen);
            ui.ctx().request_repaint_after(Duration::from_millis(16));
            return;
        }
        let page_fade_alpha = self.advance_route_fade(ui.ctx());
        let bg_tint = self.current_bg_tint(ui.ctx());
        theme::draw_background_with_tint(ui, &theme, &self.cfg, bg_tint);
        let topbar_h = crate::titlebar::height(ui.ctx(), self.cfg.mac_titlebar);
        let mut screen = Rect::from_min_max(
            Pos2::new(full_screen.min.x, full_screen.min.y + topbar_h),
            full_screen.max,
        );
        let w = screen.width();
        if self.debug_hud.is_some() {
            // Overlay lives in the top-right corner without shifting layout.
            self.debug_hud_rect = Some(screen);
        }
        let bar_h = theme::player_bar_height(screen.height());
        let content_h = (screen.height() - bar_h).max(1.0);
        let narrow = w < 1000.0;
        if !self.ui.sidebar_initialized { self.ui.sidebar_initialized = true; self.ui.narrow = narrow; self.ui.sidebar_open = !narrow; }
        else if narrow != self.ui.narrow { self.ui.narrow = narrow; self.ui.sidebar_open = !narrow; }

        let content_rect = Rect::from_min_size(screen.min, Vec2::new(w, content_h));
        if !self.connected && !self.offline_browsing {
            self.draw_welcome(ui, screen, &theme);
        } else {
            // When the Now Playing overlay fully covers the shell, skip laying
            // out and painting the page, sidebar and right pane underneath it.
            let np_opaque = self.ui.np_alpha >= 0.999;
            if !np_opaque {
            let sidebar_inline = !self.ui.narrow && self.ui.sidebar_open;
            let sidebar_overlay = self.ui.narrow && self.ui.sidebar_open;
            let sidebar_overlay_rect = if sidebar_overlay {
                Some(Rect::from_min_size(
                    screen.min,
                    Vec2::new(theme::SIDEBAR_W.min(w * 0.75), content_h),
                ))
            } else {
                None
            };
            // The background page is laid out across the full narrow window
            // even while the sidebar drawer covers it. ScrollAreas consume raw
            // wheel input in paint order, so if we let the page see the wheel
            // first the sidebar underneath never gets to scroll. Hold the
            // scroll delta back from the page/pane and hand it only to the
            // overlay sidebar this frame.
            let sidebar_pointer = sidebar_overlay_rect.is_some_and(|r| {
                ui.ctx()
                    .pointer_hover_pos()
                    .is_some_and(|p| r.contains(p))
            });
            let blocked_scroll = if sidebar_overlay {
                Some(ui.ctx().input_mut(|i| {
                    std::mem::take(&mut i.smooth_scroll_delta)
                }))
            } else {
                None
            };
            let mut main_x = 0.0; let mut main_w = w;
            if sidebar_inline { main_x = theme::SIDEBAR_W; main_w -= theme::SIDEBAR_W; }
            let pane_w = 320.0;
            let mut pane_visible = (self.ui.queue_open || self.ui.lyrics_open) && w >= 760.0;
            if pane_visible {
                if main_w - pane_w < 280.0 { pane_visible = false; } else { main_w -= pane_w; }
            }
            let top_h = if self.ui.narrow || !self.ui.sidebar_open { 44.0 } else { 0.0 };
            let page_rect = Rect::from_min_size(Pos2::new(screen.min.x + main_x, screen.min.y + top_h), Vec2::new(main_w.max(10.0), (content_h - top_h).max(10.0)));
            if top_h > 0.0 {
                let top_rect = Rect::from_min_size(Pos2::new(screen.min.x + main_x, screen.min.y), Vec2::new(main_w, top_h));
                widgets::in_rect(ui, top_rect, |ui| chrome::draw_topbar(self, ui, top_rect));
            }
            let mut handled = false;
            widgets::in_rect(ui, page_rect, |ui| {
                if page_fade_alpha < 0.999 {
                    ui.set_opacity(page_fade_alpha);
                }
                handled = pages_library::draw_library_page(self, ui, page_rect) || pages_special::draw_special_page(self, ui, page_rect);
                if !handled {
                    widgets::paint_text(ui, page_rect, i18n::t("This page is not available."), widgets::font(16.0), theme.text_dim, egui::Align2::LEFT_TOP, false);
                }
            });
            if pane_visible {
                let pane_rect = Rect::from_min_size(Pos2::new(screen.max.x - pane_w, screen.min.y), Vec2::new(pane_w, content_h));
                widgets::in_rect(ui, pane_rect, |ui| chrome::draw_right_pane(self, ui, pane_rect));
            }
            if sidebar_inline {
                let sb = Rect::from_min_size(screen.min, Vec2::new(theme::SIDEBAR_W, content_h));
                widgets::in_rect(ui, sb, |ui| chrome::draw_sidebar(self, ui, sb));
            } else if sidebar_overlay {
                let sb = sidebar_overlay_rect.unwrap_or_else(|| {
                    Rect::from_min_size(screen.min, Vec2::new(theme::SIDEBAR_W.min(w * 0.75), content_h))
                });
                ui.painter().rect_filled(content_rect, 0.0, Color32::from_black_alpha(128));
                if let Some(scroll) = blocked_scroll {
                    if sidebar_pointer {
                        ui.ctx().input_mut(|i| {
                            i.smooth_scroll_delta = scroll;
                        });
                    }
                }
                widgets::in_rect(ui, sb, |ui| chrome::draw_sidebar(self, ui, sb));
                if blocked_scroll.is_some() {
                    ui.ctx().input_mut(|i| {
                        i.smooth_scroll_delta = Vec2::ZERO;
                    });
                }
            }
            if !sidebar_overlay && self.route != Route::Settings {
                widgets::in_rect(ui, page_rect, |ui| chrome::draw_top_search(self, ui, page_rect));
            }
            }
            // Fullscreen Now Playing overlay covers the whole shell, including
            // the normal player bar, and brings its own transport controls.
            let np_active = self.ui.np_alpha > 0.001;
            if np_active {
                widgets::in_rect(ui, screen, |ui| overlays::draw_now_playing(self, ui, screen));
            }
            if !np_active {
                // Player bar. Keep it on its own layer above the page content
                // (but below menus/modals) and reserve the whole bar rectangle for
                // interaction so controls underneath it cannot receive hover/clicks.
                let bar_rect = Rect::from_min_size(Pos2::new(screen.min.x, screen.min.y + content_h), Vec2::new(w, bar_h));
                let bar_layer_id = egui::Id::new("aura_player_bar_layer");
                egui::Area::new(bar_layer_id)
                    .order(egui::Order::Middle)
                    .fixed_pos(bar_rect.min)
                    .default_size(bar_rect.size())
                    .constrain(false)
                    .movable(false)
                    .interactable(true)
                    .show(ui.ctx(), |ui| {
                        ui.set_clip_rect(bar_rect);
                        let _backdrop = ui.allocate_rect(bar_rect, egui::Sense::click());
                        chrome::draw_player_bar(self, ui, bar_rect);
                    });
            }
            if self.ui.tuner_open { overlays::draw_tuner_overlay(self, ui, screen); }
            widgets::in_rect(ui, screen, |ui| {
                overlays::draw_menus_and_modals(self, ui, screen);
            });
        }
        if self.ui.update_modal_open {
            widgets::in_rect(ui, screen, |ui| overlays::draw_update_modal(self, ui, screen));
        }
        if !self.splash.is_done() {
            self.splash.draw(ui, splash_now, splash_reduced, splash_alpha);
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        crate::titlebar::draw(self, ui, full_screen);
    }

    fn draw_welcome(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &theme::Theme) {
        let painter = ui.painter().clone();
        let panel_w = (rect.width() * 0.42).min(400.0).max(260.0);
        let panel = Rect::from_min_size(rect.min, Vec2::new(panel_w, rect.height()));
        painter.rect_filled(panel, 0.0, Color32::from_black_alpha(0x50));
        // Full-width accent wash: the panel must end in a crisp edge at its
        // right border, without a faded strip toward the form area.
        painter.rect_filled(panel, 0.0, theme::accent_alpha(theme, 0x40));
        painter.line_segment([Pos2::new(rect.min.x + panel_w - 1.0, rect.min.y), Pos2::new(rect.min.x + panel_w - 1.0, rect.max.y)], egui::Stroke::new(1.0, Color32::from_white_alpha(0x14)));
        let pad = 40.0;
        let title_y = rect.min.y + rect.height() * 0.30;
        widgets::paint_text(ui, Rect::from_min_size(Pos2::new(rect.min.x + pad, title_y), Vec2::new(panel_w - pad * 2.0, 96.0)), crate::model::APP_BRAND, widgets::heading_font(88.0), Color32::from_rgb(0xF2,0xF2,0xF4), egui::Align2::LEFT_TOP, false);
        widgets::paint_text_wrapped(ui, Rect::from_min_size(Pos2::new(rect.min.x + pad, title_y + 104.0), Vec2::new(panel_w - pad * 2.0, 90.0)), i18n::t("Your library. Your server.\nNothing in between."), widgets::font(18.0), Color32::from_rgb(0xA9,0xA9,0xB2), egui::Align2::LEFT_TOP);
        widgets::paint_text_wrapped(ui, Rect::from_min_size(Pos2::new(rect.min.x + pad, rect.max.y - 120.0), Vec2::new(panel_w - pad * 2.0, 70.0)), i18n::t("Aurora plays a Navidrome or Subsonic library you already host."), widgets::font(13.0), Color32::from_rgb(0x7C,0x7C,0x84), egui::Align2::LEFT_TOP);
        let form_x = rect.min.x + panel_w + 58.0;
        let form_w = (rect.max.x - form_x - 58.0).min(900.0).max(300.0);
        let id = |s: &str| egui::Id::new(s);
        let srv = self.current_server();
        let srv_url = srv.as_ref().map(|s| s.url.clone()).unwrap_or_default();
        let srv_user = srv.as_ref().map(|s| s.username.clone()).unwrap_or_default();
        let srv_pass = srv
            .as_ref()
            .map(|s| self.secrets.get(&s.id).map(|x| x.password.clone()).unwrap_or_default())
            .unwrap_or_default();
        let srv_friendly = srv.as_ref().map(|s| s.friendly_name.clone()).unwrap_or_default();
        let source_key = format!(
            "{}\n{}\n{}\n{}\n{}",
            srv.as_ref().map(|s| s.id.as_str()).unwrap_or(""),
            srv_url,
            srv_user,
            srv_pass,
            srv_friendly
        );
        ui.data_mut(|d| {
            let previous = d.get_temp::<String>(id("welcome_source"));
            if previous.as_deref() == Some(source_key.as_str()) {
                return;
            }
            d.insert_temp(id("welcome_source"), source_key);
            d.insert_temp(id("welcome_url"), srv_url);
            d.insert_temp(id("welcome_user"), srv_user);
            d.insert_temp(id("welcome_pass"), srv_pass);
            d.insert_temp(id("welcome_friendly"), srv_friendly);
        });
        let title_h = 80.0;
        let y0 = rect.min.y + (rect.height() - 405.0).max(0.0) * 0.5;
        widgets::paint_text(ui, Rect::from_min_size(Pos2::new(form_x, y0), Vec2::new(form_w, 64.0)), i18n::t("Connect to your server"), widgets::heading_font(47.0), theme.text, egui::Align2::LEFT_TOP, true);
        let fields = [("welcome_url", i18n::t("Server URL"), "https://music.example.com"), ("welcome_user", i18n::t("Username"), ""), ("welcome_pass", i18n::t("Password"), "")];
        let mut fy = y0 + title_h;
        for (key, label, hint) in fields {
            let focus_id = id(&format!("welcome_field_{}", key));
            widgets::paint_text(ui, Rect::from_min_size(Pos2::new(form_x, fy), Vec2::new(200.0, 14.0)), &label.to_uppercase(), widgets::font(10.0), theme.text_dim, egui::Align2::LEFT_TOP, false);
            let field_rect = Rect::from_min_size(Pos2::new(form_x, fy + 18.0), Vec2::new(form_w, 40.0));
            theme::fill_rrect(&painter, field_rect, 7.0, theme::surface_alpha(theme, 0x0F));
            if ui.memory(|m| m.has_focus(focus_id)) {
                theme::stroke_rrect(&painter, field_rect.shrink(0.75), 7.0, 1.5, theme.accent);
            }
            let mut val = ui.data_mut(|d| d.get_temp::<String>(id(key)).unwrap_or_default());
            widgets::in_rect(ui, field_rect.shrink2(Vec2::new(10.0, 6.0)), |ui| {
                let te = egui::TextEdit::singleline(&mut val).id(focus_id).frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 2))).hint_text(hint).password(key == "welcome_pass").text_color(theme.text).font(widgets::font(13.0));
                let _ = ui.add_sized(ui.available_size(), te);
            });
            ui.data_mut(|d| d.insert_temp(id(key), val));
            fy += 78.0;
        }
        let warn = Color32::from_rgb(0xFF, 0x9F, 0x0A);
        if self.connecting {
            widgets::paint_text(ui, Rect::from_min_size(Pos2::new(form_x, fy), Vec2::new(form_w, 24.0)), i18n::t("Connecting..."), widgets::font(14.0), theme.text_dim, egui::Align2::LEFT_TOP, false);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else if !self.note.is_empty() || !self.connect_error.is_empty() {
            let err = if !self.connect_error.is_empty() { self.connect_error.clone() } else { self.note.clone() };
            widgets::paint_text_wrapped(ui, Rect::from_min_size(Pos2::new(form_x, fy), Vec2::new(form_w, 40.0)), &err, widgets::font(13.0), warn, egui::Align2::LEFT_TOP);
            if let Some(due) = self.reconnect_at {
                let secs = due.saturating_duration_since(Instant::now()).as_secs_f64().ceil().max(1.0) as u64;
                let retry_line = i18n::tf(
                    "Retrying in {}s (attempt {} of {})",
                    &[&secs.to_string(), &self.connect_attempt.to_string(), &MAX_AUTO_RECONNECT_ATTEMPTS.to_string()],
                );
                widgets::paint_text(ui, Rect::from_min_size(Pos2::new(form_x, fy + 42.0), Vec2::new(form_w, 20.0)), &retry_line, widgets::font(12.0), theme.text_dim, egui::Align2::LEFT_TOP, false);
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            } else if !self.connect_error.is_empty() && self.connect_attempt >= MAX_AUTO_RECONNECT_ATTEMPTS {
                widgets::paint_text(ui, Rect::from_min_size(Pos2::new(form_x, fy + 42.0), Vec2::new(form_w, 20.0)), i18n::t("Check your connection or server, then try again."), widgets::font(12.0), theme.text_dim, egui::Align2::LEFT_TOP, false);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let has_server = self.current_server().is_some_and(|s| !s.url.trim().is_empty());
        let has_local = !self.downloads.is_empty() || self.cfg.offline_mode;
        let mut bx = form_x;
        let mut by = fy + 64.0;
        let right_edge = form_x + form_w;
        if !self.connecting {
            let connect_btn = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(140.0, 40.0));
            if widgets::accent_pill_button(ui, connect_btn, i18n::t("Connect"), None, &mut self.images, theme).clicked() {
                let (url, user, pass, friendly) = ui.data_mut(|d| (
                    d.get_temp::<String>(id("welcome_url")).unwrap_or_default(),
                    d.get_temp::<String>(id("welcome_user")).unwrap_or_default(),
                    d.get_temp::<String>(id("welcome_pass")).unwrap_or_default(),
                    d.get_temp::<String>(id("welcome_friendly")).unwrap_or_default(),
                ));
                self.save_new_server(url, user, pass, friendly);
            }
            bx += 150.0;
        }
        if has_server && !self.connecting {
            let retry_w = 112.0;
            if bx + retry_w > right_edge { bx = form_x; by += 48.0; }
            let retry_btn = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(retry_w, 40.0));
            if widgets::secondary_button(ui, retry_btn, i18n::t("Retry"), None, &mut self.images, theme).clicked() {
                self.retry_connection_now();
            }
            bx += retry_w + 10.0;
        }
        if has_local {
            let dl_w = 156.0;
            if bx + dl_w > right_edge { bx = form_x; by += 48.0; }
            let dl_btn = Rect::from_min_size(Pos2::new(bx, by), Vec2::new(dl_w, 40.0));
            if widgets::secondary_button(ui, dl_btn, i18n::t("Open Downloads"), None, &mut self.images, theme).clicked() {
                self.open_offline_downloads();
            }
        }
    }

    /// Keep window position, size and mode in sync with config.json. Position
    /// and size are stored in native logical pixels (egui points * zoom) so
    /// restoring them does not depend on the UI zoom factor. Minimized frames
    /// and non-windowed modes never overwrite the last normal window geometry.
    fn sync_window_geometry(&mut self, ctx: &egui::Context, minimized: bool) {
        if minimized {
            return;
        }
        let zoom = ctx.zoom_factor();
        let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        let (inner, outer, max_opt, full_opt, min_opt) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.inner_rect,
                vp.outer_rect,
                vp.maximized,
                vp.fullscreen,
                vp.minimized,
            )
        });
        if min_opt.unwrap_or(false) {
            return;
        }
        if max_opt.is_none() && full_opt.is_none() {
            return;
        }
        let mode = if full_opt.unwrap_or(false) {
            "fullscreen"
        } else if max_opt.unwrap_or(false) {
            "maximized"
        } else {
            "windowed"
        };
        if self.cfg.window_mode != mode {
            self.cfg.window_mode = mode.to_string();
            self.config_dirty = true;
        }
        if mode != "windowed" {
            return;
        }
        let inner_rect = inner.filter(|r| {
            r.width().is_finite()
                && r.height().is_finite()
                && r.width() > 0.0
                && r.height() > 0.0
        });
        let size_rect = inner_rect.or_else(|| {
            // Wayland does not expose window positions in ViewportInfo,
            // but the viewport area is still known from screen_rect.
            let rect = ctx.content_rect();
            (rect.width().is_finite()
                && rect.height().is_finite()
                && rect.width() > 1.0
                && rect.height() > 1.0)
                .then_some(rect)
        });
        if let Some(r) = size_rect {
            let w = (r.width() * zoom).round().max(1.0) as i32;
            let h = (r.height() * zoom).round().max(1.0) as i32;
            if w != self.cfg.window_width || h != self.cfg.window_height {
                self.cfg.window_width = w;
                self.cfg.window_height = h;
                self.config_dirty = true;
            }
        }
        let position_rect = if cfg!(target_os = "macos") {
            inner_rect
        } else {
            outer
                .filter(|r| r.min.x.is_finite() && r.min.y.is_finite())
                .or(inner_rect)
        };
        if let Some(r) = position_rect {
            let x = (r.min.x * zoom).round() as i32;
            let y = (r.min.y * zoom).round() as i32;
            if self.cfg.window_x != Some(x) || self.cfg.window_y != Some(y) {
                self.cfg.window_x = Some(x);
                self.cfg.window_y = Some(y);
                self.config_dirty = true;
            }
        }
    }
}

/// True when nothing would be drawn: minimized, fully covered, or zero-sized.
/// Rendering the full UI then only burns CPU and churns textures.
fn window_hidden(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        let viewport = i.viewport();
        viewport.visible() == Some(false)
            || viewport.minimized == Some(true)
            || viewport
                .inner_rect
                .is_some_and(|r| r.width() <= 0.0 || r.height() <= 0.0)
    })
}

impl eframe::App for App {
    fn on_exit(&mut self) { self.flush_config(); }
    /// Background work: playback, backend messages, media controls. eframe runs
    /// this before every `ui` call, and on its own while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let minimized = window_hidden(ctx);
        if self.debug_hud.is_some() {
            if minimized {
                if let Some(hud) = self.debug_hud.as_mut() {
                    hud.pause_frame_clock();
                }
            } else {
                let adapter = frame.wgpu_render_state().map(|rs| {
                    let info = rs.adapter.get_info();
                    (format!("{:?}", info.backend), info.name)
                });
                if let Some(hud) = self.debug_hud.as_mut() {
                    hud.record_frame(adapter.as_ref().map(|(b, n)| (b.as_str(), n.as_str())));
                }
            }
        }
        // egui's native zoom (Ctrl+Plus / Ctrl+Minus / Ctrl+0 or pinch) changes
        // zoom_factor between passes; persist it so it survives restarts.
        let zoom = ctx.zoom_factor();
        let zoom = if zoom.is_finite() { zoom.clamp(0.2, 5.0) } else { 1.0 };
        if (zoom - self.cfg.zoom_factor).abs() > 0.001 {
            self.cfg.zoom_factor = zoom;
            self.persist_config();
        }
        self.handle_backend(ctx);
        if self.update_quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if !minimized {
            self.images.poll(ctx);
        }
        let app_light = !self.theme().dark;
        if !self.theme_synced || self.is_light != app_light {
            self.is_light = app_light;
            self.theme_synced = true;
            #[cfg(target_os = "windows")]
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if app_light {
                egui::SystemTheme::Light
            } else {
                egui::SystemTheme::Dark
            }));
        }
        self.update_misc(ctx, minimized);
        self.sync_window_geometry(ctx, minimized);
        // Flush geometry/mode captured above before the process exits on close.
        if ctx.input(|i| i.viewport().close_requested()) {
            self.flush_config();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        // eframe skips this while the window is minimized or covered, but not
        // when it is collapsed to zero size.
        if window_hidden(ctx) {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            let is_full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!is_full));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::from_rgb(0x12,0x12,0x12))).show_inside(ui, |ui| {
            self.ui_update(ui);
        });
        if self.ui.route_fade.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if let (Some(hud), Some(rect)) = (&self.debug_hud, self.debug_hud_rect) {
            hud.draw(ctx, rect);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_history_keeps_last_five_unique_queries_in_order() {
        let mut history = Vec::new();
        for q in ["one", "two", "three", "four", "five", "six"] {
            assert!(remember_search(&mut history, q));
        }
        assert_eq!(history, vec!["six", "five", "four", "three", "two"]);
        assert!(remember_search(&mut history, "  FIVE "));
        assert_eq!(history, vec!["FIVE", "six", "four", "three", "two"]);
        assert!(forget_search(&mut history, "four"));
        assert_eq!(history, vec!["FIVE", "six", "three", "two"]);
        assert!(!forget_search(&mut history, "missing"));
        assert!(!remember_search(&mut history, "   "));
    }

    #[test]
    fn shuffle_permutations_are_valid_random_and_respect_keep_first() {
        let len = 16usize;
        let identity: Vec<usize> = (0..len).collect();
        let mut orders = std::collections::HashSet::new();
        for seed in 0..8u64 {
            let order = random_permutation(len, seed, None);
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, identity);
            assert_ne!(order, identity);
            orders.insert(order);
        }
        assert!(orders.len() > 1, "different seeds must shuffle differently");

        for seed in 0..8u64 {
            let keep = 5usize;
            let order = random_permutation(len, seed, Some(keep));
            assert_eq!(order[0], keep);
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, identity);
        }
        assert_ne!(random_permutation(2, 1, None), vec![0, 1]);
        assert_eq!(random_permutation(3, 1, Some(0))[0], 0);
    }

    #[test]
    fn library_cache_key_is_scoped_per_server() {
        let a = Server {
            id: "a".into(),
            url: "https://one.example".into(),
            username: "listener".into(),
            ..Default::default()
        };
        let b = Server {
            id: "b".into(),
            url: "https://two.example".into(),
            username: "listener".into(),
            ..Default::default()
        };
        assert_ne!(library_cache_key(&a), library_cache_key(&b));
        assert_eq!(library_cache_key(&a), library_cache_key(&a.clone()));
        let same_endpoint_other_user = Server {
            username: "other".into(),
            ..a.clone()
        };
        assert_ne!(
            library_cache_key(&a),
            library_cache_key(&same_endpoint_other_user)
        );
    }

    #[test]
    fn classifies_connection_errors_for_actionable_messages() {
        assert_eq!(
            classify_connect_error("subsonic: invalid URL: relative URL without a base"),
            ConnectFailureKind::InvalidUrl
        );
        assert_eq!(
            classify_connect_error("subsonic: error sending request for url (http://x): operation timed out"),
            ConnectFailureKind::Timeout
        );
        assert_eq!(
            classify_connect_error("invalid peer certificate: UnknownIssuer"),
            ConnectFailureKind::Certificate
        );
        assert_eq!(
            classify_connect_error("dns error: failed to lookup address information"),
            ConnectFailureKind::NotFound
        );
        assert_eq!(
            classify_connect_error("Wrong username or password"),
            ConnectFailureKind::Auth
        );
        assert_eq!(
            classify_connect_error("subsonic: error sending request for url (http://127.0.0.1:4533/rest/ping): tcp connect error: Connection refused"),
            ConnectFailureKind::Unreachable
        );
        assert_eq!(
            classify_connect_error("subsonic: decode envelope: expected value"),
            ConnectFailureKind::InvalidResponse
        );
        assert_eq!(
            classify_connect_error("subsonic: invalid response from server: expected value"),
            ConnectFailureKind::InvalidResponse
        );
        assert_eq!(
            classify_connect_error("Network timeout while contacting the server."),
            ConnectFailureKind::Timeout
        );
        assert_eq!(
            classify_connect_error("Could not resolve the server address (DNS lookup failed)."),
            ConnectFailureKind::NotFound
        );
        assert_eq!(
            classify_connect_error("The connection to the server was reset."),
            ConnectFailureKind::Unreachable
        );
        assert_eq!(classify_connect_error("some odd server error"), ConnectFailureKind::Other);

        for raw in [
            "operation timed out",
            "tcp connect error: Connection refused",
            "dns error: failed to lookup address information",
            "invalid peer certificate",
        ] {
            assert!(is_connectivity_failure(raw), "{raw}");
        }
        for raw in ["Wrong username or password", "subsonic: decode envelope: bad", "odd error"] {
            assert!(!is_connectivity_failure(raw), "{raw}");
        }
    }

    #[test]
    fn reconnect_backoff_is_exponential_and_capped() {
        assert_eq!(reconnect_delay(1), Duration::from_secs(2));
        assert_eq!(reconnect_delay(2), Duration::from_secs(4));
        assert_eq!(reconnect_delay(3), Duration::from_secs(8));
        assert_eq!(reconnect_delay(4), Duration::from_secs(16));
        assert_eq!(reconnect_delay(5), Duration::from_secs(30));
        assert_eq!(reconnect_delay(99), Duration::from_secs(30));
        assert!(MAX_AUTO_RECONNECT_ATTEMPTS >= 2);
    }

    #[test]
    fn new_connection_copy_is_localized() {
        for key in [
            "Connection failed: {}",
            "Connection lost — reconnecting…",
            "Open Downloads",
            "Retrying in {}s (attempt {} of {})",
        ] {
            assert!(
                crate::i18n_data::RU
                    .binary_search_by(|(k, _)| k.as_bytes().cmp(key.as_bytes()))
                    .is_ok(),
                "missing Russian translation for {key:?}"
            );
        }
    }

    #[test]
    fn lastfm_ping_rejects_unreadable_or_empty_responses() {
        for body in ["not json", "{}", "null"] {
            let note = parse_lastfm_ping(reqwest::StatusCode::OK, body, "listener");
            assert_eq!(note.level, NoteLevel::Error, "{body}");
            assert_eq!(note.scope, NoteScope::LastFm);
        }
        let note = parse_lastfm_ping(
            reqwest::StatusCode::OK,
            r#"{"user":{"name":"listener","playcount":"42"}}"#,
            "fallback",
        );
        assert_eq!(note.level, NoteLevel::Success);
        assert!(note.text.contains("listener"), "{}", note.text);
        assert!(note.text.contains("42"), "{}", note.text);
        let note = parse_lastfm_ping(
            reqwest::StatusCode::OK,
            r#"{"error":6,"message":"User not found"}"#,
            "listener",
        );
        assert_eq!(note.level, NoteLevel::Error);
        assert!(note.text.contains("User not found"), "{}", note.text);
    }

    #[test]
    fn stale_lyrics_responses_are_rejected() {
        assert!(response_is_current(2, 2, "track-a", "track-a"));
        assert!(!response_is_current(1, 2, "track-a", "track-a"));
        assert!(!response_is_current(2, 2, "track-a", "track-b"));
    }

    #[test]
    fn radar_retry_policy_skips_client_errors_and_caps_backoff() {
        assert!(radar_retry_delay(0, &RadarFetchError::Network).is_some());
        assert!(radar_retry_delay(1, &RadarFetchError::Network).is_none());
        assert!(
            radar_retry_delay(0, &RadarFetchError::Status { code: 500, retry_after: None })
                .is_some()
        );
        assert!(
            radar_retry_delay(0, &RadarFetchError::Status { code: 429, retry_after: None })
                .is_none()
        );
        assert!(
            radar_retry_delay(0, &RadarFetchError::Status { code: 404, retry_after: None })
                .is_none()
        );
        assert!(radar_retry_delay(0, &RadarFetchError::Decode).is_none());
        assert_eq!(parse_retry_after(Some("120")), Some(RADAR_BACKOFF_CAP));
        assert_eq!(parse_retry_after(Some("5")), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after(Some("soon")), None);
    }

    #[test]
    fn radar_breaker_opens_after_consecutive_failures() {
        let breaker = RadarBreaker::new(3);
        breaker.record_failure();
        breaker.record_failure();
        assert!(!breaker.is_open());
        breaker.record_success();
        breaker.record_failure();
        breaker.record_failure();
        assert!(!breaker.is_open());
        breaker.record_failure();
        assert!(breaker.is_open());
    }

    #[test]
    fn upcoming_tracks_follow_the_repeat_mode() {
        assert_eq!(upcoming_tracks(0, 10, "off", 3), [1, 2, 3]);
        assert_eq!(upcoming_tracks(8, 10, "off", 3), [9]);
        assert_eq!(upcoming_tracks(8, 10, "all", 3), [9, 0, 1]);
        assert_eq!(upcoming_tracks(1, 3, "all", 5), [2, 0]);
        assert!(upcoming_tracks(0, 1, "all", 3).is_empty());
        assert!(upcoming_tracks(0, 10, "one", 3).is_empty());
        assert!(upcoming_tracks(0, 0, "all", 3).is_empty());
    }
}
