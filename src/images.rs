use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureId, TextureOptions};
use image::imageops::FilterType;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::api::SubsonicClient;
use crate::model::{cover_file_name, Paths};

/// Number of image decode/download workers. Keeping this small bounds heavy
/// decode/HTTP work without spawning a thread per visible cover cell.
const IMAGE_WORKERS: usize = 3;
/// Maximum queued jobs; callers retry on a later frame when the queue is full.
const MAX_IMAGE_JOBS: usize = 96;
/// Bounded texture cache for covers and remote images.
const COVER_CACHE_LIMIT: usize = 128;
/// Stale failed keys are pruned and the map itself is capped.
const FAILED_CACHE_LIMIT: usize = 512;
const FAILED_TTL: Duration = Duration::from_secs(120);
const FAILED_BASE_COOLDOWN: Duration = Duration::from_secs(5);
const REMOTE_FAILED_BASE_COOLDOWN: Duration = Duration::from_secs(8);
const FAILED_MAX_COOLDOWN: Duration = Duration::from_secs(60);
/// A pending key whose worker vanished should not block loading forever.
const PENDING_TIMEOUT: Duration = Duration::from_secs(60);
/// Image HTTP requests are bounded per attempt and retried with a short
/// exponential backoff for transient network/HTTP failures.
const IMAGE_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IMAGE_HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const IMAGE_HTTP_ATTEMPTS: u32 = 3;
const IMAGE_RETRY_BASE: Duration = Duration::from_millis(350);
const IMAGE_RETRY_MAX: Duration = Duration::from_secs(2);

/// Keep the on-disk cache in a few canonical sizes, while uploading textures
/// resampled to their exact physical display size. Large covers fetch a
/// higher-resolution source (e.g. 640px for a 332px detail cover, 1024px for
/// full-size Now Playing artwork) and downsample locally: requesting the exact
/// display size from the server yields a hard, visibly compressed JPEG near
/// 1:1, while area-averaging a larger source removes those artifacts.
fn canonical_cover_size(display_px: i32) -> i32 {
    let disk = display_px.clamp(48, 1024);
    match disk {
        0..=90 => 72,
        91..=180 => 168,
        181..=400 => 640,
        _ => 1024,
    }
}

/// High-quality CPU downscale before uploading the texture. Letting the GPU
/// sample a 48px cover directly into a 27px thumbnail produces aliasing and a
/// harsh, brittle look; resampling to the exact physical pixel size first
/// gives small covers smooth, area-averaged edges.
fn prepare_cover_texture(img: image::DynamicImage, target_px: i32) -> image::RgbaImage {
    let rgba = img.to_rgba8();
    let target = target_px.clamp(16, 2048) as u32;
    let (w, h) = rgba.dimensions();
    if w == target && h == target {
        return rgba;
    }
    let resized = image::imageops::resize(
        &rgba,
        target,
        target,
        if w > target || h > target { FilterType::CatmullRom } else { FilterType::Triangle },
    );
    // A whisper of softening on tiny list thumbnails keeps their detail from
    // reading as harsh pixel noise while leaving larger covers untouched.
    if target <= 52 && (w > target || h > target) {
        image::imageops::blur(&resized, 0.28)
    } else {
        resized
    }
}

type CoverKey = String;

/// One texture per cover/URL identity. Smaller requests reuse a larger
/// texture via GPU sampling; a later larger request upgrades it in place.
struct CachedCover {
    handle: TextureHandle,
    px: i32,
}

/// Small insertion/access-ordered bounded map. Used to keep decoded cover and
/// remote textures from growing without bound over long sessions.
struct LruMap<K: Eq + std::hash::Hash + Clone, V> {
    map: HashMap<K, (V, u64)>,
    tick: u64,
    cap: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new(cap: usize) -> Self {
        Self { map: HashMap::new(), tick: 0, cap: cap.max(1) }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let (value, last) = self.map.get_mut(key)?;
        *last = tick;
        Some(value)
    }

    fn insert(&mut self, key: K, value: V) {
        self.tick = self.tick.wrapping_add(1);
        self.map.insert(key, (value, self.tick));
        while self.map.len() > self.cap {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, (_, tick))| *tick)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => { self.map.remove(&key); }
                None => break,
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

enum ImgMsg {
    Loaded { epoch: u64, key: CoverKey, px: i32, image: ColorImage },
    Failed { epoch: u64, key: CoverKey },
}

#[derive(Clone, Copy)]
struct FailedEntry {
    at: Instant,
    attempts: u32,
}

enum ImgJob {
    Cover {
        epoch: u64,
        key: CoverKey,
        cover_id: String,
        disk_size: i32,
        display_px: i32,
        path: PathBuf,
        client: Option<Arc<SubsonicClient>>,
        ctx: egui::Context,
    },
    Remote {
        epoch: u64,
        key: CoverKey,
        url: String,
        display_px: i32,
        path: PathBuf,
        dir: PathBuf,
        http: Option<Arc<reqwest::blocking::Client>>,
        ctx: egui::Context,
    },
}

struct JobQueue {
    jobs: Mutex<VecDeque<ImgJob>>,
    cv: Condvar,
    closed: AtomicBool,
}

impl JobQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self { jobs: Mutex::new(VecDeque::new()), cv: Condvar::new(), closed: AtomicBool::new(false) })
    }

    fn push(&self, job: ImgJob) -> bool {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Relaxed) || jobs.len() >= MAX_IMAGE_JOBS {
            return false;
        }
        jobs.push_back(job);
        self.cv.notify_one();
        true
    }

    fn pop(&self) -> Option<ImgJob> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(job) = jobs.pop_front() {
                return Some(job);
            }
            jobs = self.cv.wait(jobs).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        self.cv.notify_all();
    }
}

fn temp_download_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image");
    path.with_file_name(format!("{}.{}.{}.tmp", name, std::process::id(), n))
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create image cache dir: {e}"))?;
    }
    let tmp = temp_download_path(path);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write image cache: {e}"));
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, bytes).map_err(|e| format!("write image cache: {e}"))?;
    }
    Ok(())
}

fn is_remote_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Retry only failures that are likely to clear up on their own: timeouts,
/// connection resets, rate limits and transient server errors. Other 4xx
/// responses (bad auth, missing cover, bad content type) are permanent.
fn is_retryable_http_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429) || (500..=599).contains(&status)
}

fn retry_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let ms = (IMAGE_RETRY_BASE.as_millis() as u64).saturating_mul(1u64 << shift);
    Duration::from_millis(ms.min(IMAGE_RETRY_MAX.as_millis() as u64))
}

struct FetchFailure {
    retryable: bool,
    message: String,
}

fn fetch_bytes_once(
    http: &reqwest::blocking::Client,
    url: &str,
    headers: &[(String, String)],
    require_image_content_type: bool,
) -> Result<Vec<u8>, FetchFailure> {
    let mut req = http.get(url);
    for (k, v) in headers {
        let name = reqwest::header::HeaderName::from_bytes(k.to_ascii_lowercase().as_bytes());
        let val = reqwest::header::HeaderValue::from_str(v);
        if let (Ok(name), Ok(val)) = (name, val) {
            req = req.header(name, val);
        }
    }
    let resp = req.send().map_err(|e| FetchFailure {
        retryable: true,
        message: format!("network error: {e}"),
    })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(FetchFailure {
            retryable: is_retryable_http_status(status.as_u16()),
            message: format!("HTTP {}", status.as_u16()),
        });
    }
    if require_image_content_type {
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !content_type.is_empty() && !content_type.starts_with("image/") {
            return Err(FetchFailure {
                retryable: false,
                message: format!("unexpected cover content type {content_type}"),
            });
        }
    }
    let bytes = resp.bytes().map_err(|e| FetchFailure {
        retryable: true,
        message: format!("image body read failed: {e}"),
    })?;
    if bytes.is_empty() {
        return Err(FetchFailure {
            retryable: true,
            message: "empty image response".into(),
        });
    }
    Ok(bytes.to_vec())
}

fn fetch_bytes_with_retry(
    http: &reqwest::blocking::Client,
    url: &str,
    headers: &[(String, String)],
    require_image_content_type: bool,
) -> Result<Vec<u8>, String> {
    let mut attempt = 0u32;
    loop {
        match fetch_bytes_once(http, url, headers, require_image_content_type) {
            Ok(bytes) => return Ok(bytes),
            Err(failure) => {
                if !failure.retryable || attempt + 1 >= IMAGE_HTTP_ATTEMPTS {
                    return Err(failure.message);
                }
                std::thread::sleep(retry_delay(attempt));
                attempt += 1;
            }
        }
    }
}

fn decode_file_message(
    path: &Path,
    display_px: i32,
    key: CoverKey,
    epoch: u64,
) -> ImgMsg {
    match std::fs::read(path).ok().and_then(|b| image::load_from_memory(&b).ok()) {
        Some(img) => {
            let rgba = prepare_cover_texture(img, display_px);
            let (w, h) = rgba.dimensions();
            let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
            ImgMsg::Loaded { epoch, key, px: display_px, image }
        }
        None => ImgMsg::Failed { epoch, key },
    }
}

fn process_job(job: ImgJob, http: &Option<Arc<reqwest::blocking::Client>>) -> ImgMsg {
    match job {
        ImgJob::Cover { epoch, key, cover_id, disk_size, display_px, path, client, .. } => {
            let exists = std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
            if !exists {
                let Some(client) = client else {
                    return ImgMsg::Failed { epoch, key };
                };
                let Ok(url) = client.cover_url(&cover_id, disk_size) else {
                    return ImgMsg::Failed { epoch, key };
                };
                let headers: Vec<(String, String)> = if is_remote_url(&cover_id) {
                    Vec::new()
                } else {
                    client.server.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                };
                let Some(http) = http.as_ref() else {
                    return ImgMsg::Failed { epoch, key };
                };
                match fetch_bytes_with_retry(http, &url, &headers, true)
                    .and_then(|bytes| write_file_atomic(&path, &bytes))
                {
                    Ok(()) => {}
                    Err(_) => return ImgMsg::Failed { epoch, key },
                }
            }
            decode_file_message(&path, display_px, key, epoch)
        }
        ImgJob::Remote { epoch, key, url, display_px, path, dir, http: job_http, .. } => {
            let exists = std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
            if !exists {
                let client = job_http.or_else(|| http.clone());
                let Some(client) = client else {
                    return ImgMsg::Failed { epoch, key };
                };
                let _ = std::fs::create_dir_all(&dir);
                match fetch_bytes_with_retry(&client, &url, &[], false)
                    .and_then(|bytes| write_file_atomic(&path, &bytes))
                {
                    Ok(()) => {}
                    Err(_) => return ImgMsg::Failed { epoch, key },
                }
            }
            decode_file_message(&path, display_px, key, epoch)
        }
    }
}

fn worker_loop(queue: Arc<JobQueue>, tx: Sender<ImgMsg>, http: Option<Arc<reqwest::blocking::Client>>) {
    while let Some(job) = queue.pop() {
        let (epoch, key, ctx) = match &job {
            ImgJob::Cover { epoch, key, ctx, .. } | ImgJob::Remote { epoch, key, ctx, .. } => {
                (*epoch, key.clone(), ctx.clone())
            }
        };
        // A malformed image or unexpected panic in one job must not kill a
        // worker and permanently wedge the shared queue.
        let msg = match catch_unwind(AssertUnwindSafe(|| process_job(job, &http))) {
            Ok(msg) => msg,
            Err(_) => ImgMsg::Failed { epoch, key },
        };
        let _ = tx.send(msg);
        ctx.request_repaint();
    }
}

fn failed_cooldown(attempts: u32, base: Duration) -> Duration {
    let shift = attempts.saturating_sub(1).min(5);
    base.saturating_mul(1u32 << shift).min(FAILED_MAX_COOLDOWN)
}

fn is_failed_recently(
    failed: &HashMap<CoverKey, FailedEntry>,
    key: &str,
    base: Duration,
    now: Instant,
) -> bool {
    failed.get(key).is_some_and(|entry| {
        now.saturating_duration_since(entry.at) < failed_cooldown(entry.attempts, base)
    })
}

fn record_failed(
    failed: &mut HashMap<CoverKey, FailedEntry>,
    pending: &mut HashMap<CoverKey, (i32, Instant)>,
    key: CoverKey,
    now: Instant,
) {
    pending.remove(&key);
    let attempts = failed.get(&key).map(|e| e.attempts.saturating_add(1)).unwrap_or(1);
    failed.insert(key, FailedEntry { at: now, attempts });
    if failed.len() > FAILED_CACHE_LIMIT {
        prune_failed_map(failed, now);
    }
}

fn prune_failed_map(map: &mut HashMap<CoverKey, FailedEntry>, now: Instant) {
    map.retain(|_, e| now.saturating_duration_since(e.at) < FAILED_TTL);
    while map.len() > FAILED_CACHE_LIMIT {
        let oldest = map.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone());
        match oldest {
            Some(key) => { map.remove(&key); }
            None => break,
        }
    }
}

pub struct ImageCache {
    covers: LruMap<CoverKey, CachedCover>,
    icons: HashMap<String, TextureHandle>,
    pending: HashMap<CoverKey, (i32, Instant)>,
    failed: HashMap<CoverKey, FailedEntry>,
    last_prune: Instant,
    epoch: u64,
    queue: Arc<JobQueue>,
    rx: Receiver<ImgMsg>,
    client: Option<Arc<SubsonicClient>>,
    http: Option<Arc<reqwest::blocking::Client>>,
    paths: Paths,
}

impl Drop for ImageCache {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl ImageCache {
    pub fn new(paths: Paths) -> Self {
        let (tx, rx) = mpsc::channel();
        let queue = JobQueue::new();
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(IMAGE_HTTP_CONNECT_TIMEOUT)
            .timeout(IMAGE_HTTP_TIMEOUT)
            .build()
            .ok()
            .map(Arc::new);
        for i in 0..IMAGE_WORKERS {
            let q = queue.clone();
            let worker_tx = tx.clone();
            let worker_http = http.clone();
            let _ = std::thread::Builder::new()
                .name(format!("aura-image-{}", i))
                .spawn(move || worker_loop(q, worker_tx, worker_http));
        }
        Self {
            covers: LruMap::new(COVER_CACHE_LIMIT),
            icons: HashMap::new(),
            pending: HashMap::new(),
            failed: HashMap::new(),
            last_prune: Instant::now(),
            epoch: 0,
            queue,
            rx,
            client: None,
            http,
            paths,
        }
    }
    pub fn configure(&mut self, paths: Paths, client: Option<Arc<SubsonicClient>>) {
        self.paths = paths;
        self.client = client;
    }
    pub fn clear_cover_memory(&mut self) {
        self.covers.clear();
        self.pending.clear();
        self.failed.clear();
        // Jobs already running/queued belong to the old cache epoch; ignore
        // their completions so they cannot repopulate a freshly cleared cache.
        self.epoch = self.epoch.wrapping_add(1);
    }
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                ImgMsg::Loaded { epoch, key, px, image } => {
                    if epoch != self.epoch {
                        continue;
                    }
                    self.pending.remove(&key);
                    self.failed.remove(&key);
                    let name = format!("{}:{}", key, px);
                    let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
                    self.covers.insert(key, CachedCover { handle, px });
                }
                ImgMsg::Failed { epoch, key } => {
                    if epoch != self.epoch {
                        continue;
                    }
                    record_failed(&mut self.failed, &mut self.pending, key, Instant::now());
                }
            }
        }
        if self.last_prune.elapsed() >= Duration::from_secs(1) {
            let now = Instant::now();
            self.last_prune = now;
            prune_failed_map(&mut self.failed, now);
            self.expire_pending(now);
        }
    }
    fn expire_pending(&mut self, now: Instant) -> usize {
        let expired: Vec<CoverKey> = self
            .pending
            .iter()
            .filter(|(_, (_, t))| now.saturating_duration_since(*t) >= PENDING_TIMEOUT)
            .map(|(k, _)| k.clone())
            .collect();
        for key in &expired {
            record_failed(&mut self.failed, &mut self.pending, key.clone(), now);
        }
        expired.len()
    }
    pub fn cover_path(&self, cover_id: &str, size: i32) -> PathBuf {
        self.paths.cover_dir.join(cover_file_name(cover_id, size))
    }
    pub fn cover(&mut self, ctx: &egui::Context, cover_id: &str, size: f32) -> Option<TextureId> {
        if cover_id.is_empty() { return None; }
        let ppp = ctx.pixels_per_point().max(1.0);
        let display_px = ((size * ppp).round() as i32).clamp(16, 1024);
        let key = format!("cover:{}", cover_id);
        let cached = self.covers.get(&key).map(|c| (c.handle.id(), c.px));
        if let Some((id, cached_px)) = cached {
            if cached_px >= display_px {
                return Some(id);
            }
            // A larger rendition is needed (e.g. a list thumbnail was cached
            // before the album grid). Keep showing the old texture while the
            // upgrade runs so the cover never flickers back to a placeholder.
            if self.pending.contains_key(&key)
                || is_failed_recently(&self.failed, &key, FAILED_BASE_COOLDOWN, Instant::now())
            {
                return Some(id);
            }
            let disk_size = canonical_cover_size(display_px);
            let path = self.cover_path(cover_id, disk_size);
            let job = ImgJob::Cover {
                epoch: self.epoch,
                key: key.clone(),
                cover_id: cover_id.to_string(),
                disk_size,
                display_px,
                path,
                client: self.client.clone(),
                ctx: ctx.clone(),
            };
            if self.queue.push(job) {
                self.pending.insert(key, (display_px, Instant::now()));
            }
            return Some(id);
        }
        if is_failed_recently(&self.failed, &key, FAILED_BASE_COOLDOWN, Instant::now()) {
            return None;
        }
        if self.pending.contains_key(&key) { return None; }
        let disk_size = canonical_cover_size(display_px);
        let path = self.cover_path(cover_id, disk_size);
        let job = ImgJob::Cover {
            epoch: self.epoch,
            key: key.clone(),
            cover_id: cover_id.to_string(),
            disk_size,
            display_px,
            path,
            client: self.client.clone(),
            ctx: ctx.clone(),
        };
        if !self.queue.push(job) {
            return None;
        }
        self.pending.insert(key, (display_px, Instant::now()));
        None
    }

    /// Load a remote image URL (e.g. Deezer Radar covers) with a small disk cache.
    pub fn remote(&mut self, ctx: &egui::Context, url: &str, size: f32) -> Option<TextureId> {
        let url = url.trim();
        if url.is_empty() { return None; }
        let ppp = ctx.pixels_per_point().max(1.0);
        let display_px = ((size * ppp).round() as i32).clamp(24, 1024);
        let key = format!("url:{}", url);
        let cached = self.covers.get(&key).map(|c| (c.handle.id(), c.px));
        if let Some((id, cached_px)) = cached {
            if cached_px >= display_px {
                return Some(id);
            }
            if self.pending.contains_key(&key)
                || is_failed_recently(&self.failed, &key, REMOTE_FAILED_BASE_COOLDOWN, Instant::now())
            {
                return Some(id);
            }
            let hash = format!("{:x}", md5::compute(url.as_bytes()));
            let dir = self.paths.cache_dir.join("remote");
            let path = dir.join(format!("{}.img", hash));
            let job = ImgJob::Remote {
                epoch: self.epoch,
                key: key.clone(),
                url: url.to_string(),
                display_px,
                path,
                dir,
                http: self.http.clone(),
                ctx: ctx.clone(),
            };
            if self.queue.push(job) {
                self.pending.insert(key, (display_px, Instant::now()));
            }
            return Some(id);
        }
        if is_failed_recently(&self.failed, &key, REMOTE_FAILED_BASE_COOLDOWN, Instant::now()) {
            return None;
        }
        if self.pending.contains_key(&key) { return None; }
        let hash = format!("{:x}", md5::compute(url.as_bytes()));
        let dir = self.paths.cache_dir.join("remote");
        let path = dir.join(format!("{}.img", hash));
        let job = ImgJob::Remote {
            epoch: self.epoch,
            key: key.clone(),
            url: url.to_string(),
            display_px,
            path,
            dir,
            http: self.http.clone(),
            ctx: ctx.clone(),
        };
        if !self.queue.push(job) {
            return None;
        }
        self.pending.insert(key, (display_px, Instant::now()));
        None
    }

    fn icon_texture_key(name: &str, size: i32, color: &IconColor) -> String {
        match color {
            IconColor::Light => format!("{}_{}_{}", name, size, "light"),
            IconColor::Muted => format!("{}_{}_{}", name, size, "muted"),
            IconColor::Dark => format!("{}_{}_{}", name, size, "dark"),
            IconColor::Custom(c) => format!("{}_{}_{:02x}{:02x}{:02x}", name, size, c.r(), c.g(), c.b()),
        }
    }
    pub fn icon(&mut self, ctx: &egui::Context, name: &str, size_px: f32, color: IconColor) -> Option<TextureId> {
        let canonical = match name {
            "go-home-symbolic" => "home", "starred-symbolic" => "sparkle", "network-wireless-symbolic" => "radar",
            "view-grid-symbolic" => "grid", "folder-music-symbolic" => "note", "view-list-symbolic" => "playlist",
            "queue-symbolic" => "queue", "lyrics-symbolic" => "lyrics", "view-refresh-symbolic" => "repeat",
            "media-optical-symbolic" => "disc", "system-users-symbolic" => "person", "emblem-favorite-symbolic" => "heart",
            "folder-download-symbolic" => "download", "view-dual-symbolic" => "sidebar", "network-server-symbolic" => "server",
            "go-next-symbolic" => "chevron-right", "go-previous-symbolic" => "chevron-left", "emblem-system-symbolic" => "gear",
            "open-menu-symbolic" => "menu", "media-playback-start-symbolic" => "play", "media-playback-pause-symbolic" => "pause",
            "media-skip-backward-symbolic" => "prev", "media-skip-forward-symbolic" => "next", "media-playlist-shuffle-symbolic" => "shuffle",
            "media-playlist-repeat-symbolic" => "repeat", "media-playlist-repeat-one-symbolic" => "repeat-one",
            "audio-volume-high-symbolic" => "volume", "view-fullscreen-symbolic" => "fullscreen", "window-close-symbolic" => "close",
            "system-search-symbolic" => "search", other => other,
        };
        let sizes = [14, 15, 16, 18, 22];
        let mut size = sizes[0];
        let mut best = (size as f32 - size_px).abs();
        for s in sizes.iter().skip(1) {
            let d = (*s as f32 - size_px).abs();
            if d < best { best = d; size = *s; }
        }
        let key = Self::icon_texture_key(canonical, size, &color);
        if let Some(t) = self.icons.get(&key) { return Some(t.id()); }
        let variant = match color { IconColor::Muted => "muted", IconColor::Dark => "dark", _ => "light" };
        let path = format!("icons/{}_{}_{}.png", canonical, size, variant);
        let bytes = crate::assets::asset_bytes(&path).or_else(|| crate::assets::asset_bytes(&format!("icons/disc_{}_{}.png", size, variant)))?;
        let img = image::load_from_memory(bytes).ok()?;
        let mut rgba = img.to_rgba8();
        if let IconColor::Custom(c) = color {
            for px in rgba.pixels_mut() {
                let a = px[3];
                px[0] = c.r(); px[1] = c.g(); px[2] = c.b(); px[3] = ((c.a() as u16 * a as u16) / 255) as u8;
            }
        }
        let (w, h) = rgba.dimensions();
        let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
        let handle = ctx.load_texture(key.clone(), image, TextureOptions::LINEAR);
        let id = handle.id();
        self.icons.insert(key, handle);
        Some(id)
    }
    /// Embedded PNG, resampled to the physical pixel size it is drawn at.
    /// Textures have no mipmaps, so shrinking a large one on the GPU aliases.
    pub fn embedded(&mut self, ctx: &egui::Context, name: &str, size: f32) -> Option<TextureId> {
        let px = ((size * ctx.pixels_per_point()).round() as u32).max(1);
        let key = format!("embedded:{}:{}", name, px);
        if let Some(t) = self.icons.get(&key) { return Some(t.id()); }
        let bytes = crate::assets::asset_bytes(name)?;
        let mut rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
        // Resample with premultiplied alpha so transparent pixels don't bleed
        // their colour into the edges.
        for p in rgba.pixels_mut() {
            let a = p[3] as u16;
            for c in 0..3 { p[c] = ((p[c] as u16 * a + 127) / 255) as u8; }
        }
        let mut scaled = image::imageops::resize(&rgba, px, px, image::imageops::FilterType::Lanczos3);
        // Lanczos can overshoot; colour must not exceed alpha.
        for p in scaled.pixels_mut() {
            for c in 0..3 { p[c] = p[c].min(p[3]); }
        }
        let image = ColorImage::from_rgba_premultiplied([px as usize; 2], scaled.as_raw());
        let handle = ctx.load_texture(key.clone(), image, TextureOptions::LINEAR);
        let id = handle.id();
        self.icons.insert(key, handle);
        Some(id)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum IconColor {
    Light,
    Muted,
    Dark,
    Custom(Color32),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_least_recently_used_and_refreshes_hits() {
        let mut map = LruMap::new(2);
        map.insert("a", 1);
        map.insert("b", 2);
        // Refresh "a" so "b" becomes the least recently used.
        assert_eq!(map.get(&"a"), Some(&1));
        map.insert("c", 3);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&"b"), None);
        assert_eq!(map.get(&"a"), Some(&1));
        assert_eq!(map.get(&"c"), Some(&3));
    }

    #[test]
    fn retry_backoff_is_exponential_and_bounded() {
        assert_eq!(retry_delay(0), Duration::from_millis(350));
        assert_eq!(retry_delay(1), Duration::from_millis(700));
        assert_eq!(retry_delay(2), Duration::from_millis(1400));
        assert_eq!(retry_delay(3), Duration::from_secs(2));
        for attempt in 0..32 {
            assert!(retry_delay(attempt) <= IMAGE_RETRY_MAX);
        }
    }

    #[test]
    fn transient_http_statuses_are_classified_for_retry() {
        for status in [408, 425, 429, 500, 502, 503, 504] {
            assert!(is_retryable_http_status(status), "status {status}");
        }
        for status in [400, 401, 403, 404, 410, 422] {
            assert!(!is_retryable_http_status(status), "status {status}");
        }
    }

    #[test]
    fn failed_and_pending_state_cleanup_backs_off() {
        let now = Instant::now();
        let mut failed: HashMap<CoverKey, FailedEntry> = HashMap::new();
        let mut pending: HashMap<CoverKey, (i32, Instant)> = HashMap::new();
        pending.insert("k".into(), (48, now));

        record_failed(&mut failed, &mut pending, "k".into(), now);
        assert!(!pending.contains_key("k"));
        let entry = failed.get("k").copied().unwrap();
        assert_eq!(entry.attempts, 1);
        assert!(is_failed_recently(&failed, "k", FAILED_BASE_COOLDOWN, now));
        assert!(!is_failed_recently(
            &failed,
            "k",
            FAILED_BASE_COOLDOWN,
            now + FAILED_BASE_COOLDOWN
        ));

        record_failed(&mut failed, &mut pending, "k".into(), now + Duration::from_secs(6));
        assert_eq!(failed.get("k").unwrap().attempts, 2);
        assert_eq!(
            failed_cooldown(2, FAILED_BASE_COOLDOWN),
            FAILED_BASE_COOLDOWN * 2
        );
        for _ in 0..10 {
            record_failed(&mut failed, &mut pending, "k".into(), now);
        }
        assert_eq!(failed_cooldown(failed.get("k").unwrap().attempts, FAILED_BASE_COOLDOWN), FAILED_MAX_COOLDOWN);
    }

    #[test]
    fn failed_pruning_removes_stale_and_bounds_size() {
        let now = Instant::now();
        let mut map: HashMap<CoverKey, FailedEntry> = HashMap::new();
        map.insert("stale".into(), FailedEntry { at: now - FAILED_TTL - Duration::from_secs(1), attempts: 1 });
        map.insert("fresh".into(), FailedEntry { at: now, attempts: 1 });
        prune_failed_map(&mut map, now);
        assert!(!map.contains_key("stale"));
        assert!(map.contains_key("fresh"));

        let mut capped: HashMap<CoverKey, FailedEntry> = HashMap::new();
        for i in 0..(FAILED_CACHE_LIMIT + 16) {
            capped.insert(format!("k{}", i), FailedEntry { at: now, attempts: 1 });
        }
        prune_failed_map(&mut capped, now);
        assert_eq!(capped.len(), FAILED_CACHE_LIMIT);
    }
}
