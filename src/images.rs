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
/// Bounded texture cache for covers and remote images: at most this many
/// renditions, and at most this much texture memory.
const COVER_CACHE_LIMIT: usize = 512;
const COVER_CACHE_BYTES: usize = 256 * 1024 * 1024;
/// Sizes covers are requested from the server and stored on disk in.
const COVER_DISK_SIZES: [i32; 4] = [72, 168, 640, 1024];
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
    // Leave the resampler about 1.5x the drawn size to work with.
    let wanted = display_px.saturating_mul(3) / 2;
    COVER_DISK_SIZES.into_iter().find(|&size| size >= wanted).unwrap_or(1024)
}

/// A cover that is already on disk in at least `wanted` pixels, smallest first.
fn cover_on_disk(dir: &Path, cover_id: &str, wanted: i32) -> Option<PathBuf> {
    COVER_DISK_SIZES
        .into_iter()
        .filter(|&size| size >= wanted)
        .map(|size| dir.join(cover_file_name(cover_id, size)))
        .find(|path| is_non_empty_file(path))
}

/// The largest smaller cover on disk, for when the wanted one is unavailable.
fn smaller_cover_on_disk(dir: &Path, cover_id: &str, wanted: i32) -> Option<(PathBuf, i32)> {
    COVER_DISK_SIZES
        .into_iter()
        .rev()
        .filter(|&size| size < wanted)
        .map(|size| (dir.join(cover_file_name(cover_id, size)), size))
        .find(|(path, _)| is_non_empty_file(path))
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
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

/// Small access-ordered map, bounded by entry count and by total cost (bytes).
/// Used to keep decoded cover and remote textures from growing without bound
/// over long sessions.
struct LruMap<K: Eq + std::hash::Hash + Clone, V> {
    map: HashMap<K, LruEntry<V>>,
    tick: u64,
    cap: usize,
    cost: usize,
    max_cost: usize,
}

struct LruEntry<V> {
    value: V,
    last_used: u64,
    cost: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new(cap: usize, max_cost: usize) -> Self {
        Self { map: HashMap::new(), tick: 0, cap: cap.max(1), cost: 0, max_cost }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        self.tick = self.tick.wrapping_add(1);
        let entry = self.map.get_mut(key)?;
        entry.last_used = self.tick;
        Some(&entry.value)
    }

    fn insert(&mut self, key: K, value: V, cost: usize) {
        self.tick = self.tick.wrapping_add(1);
        let entry = LruEntry { value, last_used: self.tick, cost };
        self.cost += cost;
        if let Some(old) = self.map.insert(key, entry) {
            self.cost -= old.cost;
        }
        // The newest entry always stays, even if it is over budget by itself.
        while self.map.len() > 1 && (self.map.len() > self.cap || self.cost > self.max_cost) {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let Some(old) = oldest.and_then(|key| self.map.remove(&key)) else { break };
            self.cost -= old.cost;
        }
    }

    fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    fn clear(&mut self) {
        self.map.clear();
        self.cost = 0;
    }

    fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let mut removed_cost = 0usize;
        self.map.retain(|key, entry| {
            let keep_entry = keep(key);
            if !keep_entry {
                removed_cost += entry.cost;
            }
            keep_entry
        });
        self.cost = self.cost.saturating_sub(removed_cost);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

/// Of the cached sizes, the one that looks best drawn at `wanted` pixels: the
/// next larger one, or else the largest.
fn nearest_size(sizes: impl Iterator<Item = i32>, wanted: i32) -> Option<i32> {
    sizes.min_by_key(|&px| if px >= wanted { (0, px) } else { (1, -px) })
}

enum ImgMsg {
    Loaded { epoch: u64, key: CoverKey, px: i32, image: ColorImage },
    /// A quick, smaller rendition shown while the full size is still loading.
    /// It does not finish the pending request, so the larger size can replace it.
    Interim { epoch: u64, key: CoverKey, px: i32, image: ColorImage },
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
        dir: PathBuf,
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

fn decode_interim_message(
    path: &Path,
    display_px: i32,
    key: CoverKey,
) -> Option<(CoverKey, i32, ColorImage)> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let rgba = prepare_cover_texture(img, display_px);
    let (w, h) = rgba.dimensions();
    Some((
        key,
        display_px,
        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw()),
    ))
}

fn download_cover(
    dir: &Path,
    cover_id: &str,
    size: i32,
    client: Option<&SubsonicClient>,
    http: Option<&reqwest::blocking::Client>,
) -> Option<PathBuf> {
    let (client, http) = (client?, http?);
    let url = client.cover_url(cover_id, size).ok()?;
    let headers: Vec<(String, String)> = if is_remote_url(cover_id) {
        Vec::new()
    } else {
        client.server.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let path = dir.join(cover_file_name(cover_id, size));
    let bytes = fetch_bytes_with_retry(http, &url, &headers, true).ok()?;
    write_file_atomic(&path, &bytes).ok()?;
    Some(path)
}

fn process_job(
    job: ImgJob,
    http: &Option<Arc<reqwest::blocking::Client>>,
    tx: &Sender<ImgMsg>,
) -> ImgMsg {
    match job {
        ImgJob::Cover { epoch, key, cover_id, disk_size, display_px, dir, client, ctx } => {
            // A file at least as large as the drawn size already gives a 1:1
            // or better texture. Use it directly instead of downloading a
            // higher-resolution rendition for every cover just to resample it
            // down to the same display size.
            let exact_local = dir.join(cover_file_name(&cover_id, display_px));
            if let Some(path) = cover_on_disk(&dir, &cover_id, display_px)
                .or_else(|| is_non_empty_file(&exact_local).then_some(exact_local))
            {
                return decode_file_message(&path, display_px, key, epoch);
            }
            // Nothing large enough locally. If a smaller rendition exists,
            // show it immediately as a stand-in while the full one is fetched.
            if let Some((path, size)) = smaller_cover_on_disk(&dir, &cover_id, disk_size) {
                let px = display_px.min(size);
                if let Some((key, px, image)) = decode_interim_message(&path, px, key.clone()) {
                    let _ = tx.send(ImgMsg::Interim { epoch, key, px, image });
                    ctx.request_repaint();
                }
            }
            let source = download_cover(&dir, &cover_id, disk_size, client.as_deref(), http.as_deref());
            if let Some(path) = source {
                return decode_file_message(&path, display_px, key, epoch);
            }
            // The interim (if any) remains cached as a stand-in while the
            // failed state backs off before trying the download again.
            ImgMsg::Failed { epoch, key }
        }
        ImgJob::Remote { epoch, key, url, display_px, path, dir, http: job_http, .. } => {
            if !is_non_empty_file(&path) {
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
        let msg = match catch_unwind(AssertUnwindSafe(|| process_job(job, &http, &tx))) {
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
    /// One texture per cover/URL and physical pixel size it is drawn at.
    /// egui has no mipmaps, so shrinking a larger one on the GPU aliases.
    covers: LruMap<(CoverKey, i32), TextureHandle>,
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
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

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
            covers: LruMap::new(COVER_CACHE_LIMIT, COVER_CACHE_BYTES),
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

    /// Drop one cover's cached textures and disk renditions without touching
    /// the rest of the cover cache (used after replacing a playlist cover).
    pub fn evict_cover(&mut self, cover_id: &str) {
        if cover_id.is_empty() {
            return;
        }
        let key = format!("cover:{}", cover_id);
        self.covers.retain(|(k, _)| k != &key);
        self.pending.remove(&key);
        self.failed.remove(&key);
        // Ignore any in-flight old rendition that could repopulate this key;
        // other cover textures already in memory stay intact.
        self.epoch = self.epoch.wrapping_add(1);
        self.pending.clear();
        for size in COVER_DISK_SIZES {
            let _ = std::fs::remove_file(self.paths.cover_dir.join(cover_file_name(cover_id, size)));
        }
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
                    // Never replace a texture that is already loaded for this
                    // exact size: swapping its handle while it is on screen can
                    // flash or flicker.
                    if self.covers.contains_key(&(key.clone(), px)) {
                        continue;
                    }
                    let name = format!("{}:{}", key, px);
                    let bytes = image.pixels.len() * std::mem::size_of::<Color32>();
                    let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
                    self.covers.insert((key, px), handle, bytes);
                }
                ImgMsg::Interim { epoch, key, px, image } => {
                    if epoch != self.epoch {
                        continue;
                    }
                    if self.covers.contains_key(&(key.clone(), px)) {
                        continue;
                    }
                    let name = format!("{}:{}", key, px);
                    let bytes = image.pixels.len() * std::mem::size_of::<Color32>();
                    let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
                    self.covers.insert((key, px), handle, bytes);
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
        self.rendition(key, display_px, FAILED_BASE_COOLDOWN, |cache, key| ImgJob::Cover {
            epoch: cache.epoch,
            key,
            cover_id: cover_id.to_string(),
            disk_size: canonical_cover_size(display_px),
            display_px,
            dir: cache.paths.cover_dir.clone(),
            client: cache.client.clone(),
            ctx: ctx.clone(),
        })
    }

    /// Load a remote image URL (e.g. Deezer Radar covers) with a small disk cache.
    pub fn remote(&mut self, ctx: &egui::Context, url: &str, size: f32) -> Option<TextureId> {
        let url = url.trim();
        if url.is_empty() { return None; }
        let ppp = ctx.pixels_per_point().max(1.0);
        let display_px = ((size * ppp).round() as i32).clamp(24, 1024);
        let key = format!("url:{}", url);
        self.rendition(key, display_px, REMOTE_FAILED_BASE_COOLDOWN, |cache, key| {
            let dir = cache.paths.cache_dir.join("remote");
            ImgJob::Remote {
                epoch: cache.epoch,
                key,
                url: url.to_string(),
                display_px,
                path: dir.join(format!("{:x}.img", md5::compute(url.as_bytes()))),
                dir,
                http: cache.http.clone(),
                ctx: ctx.clone(),
            }
        })
    }

    /// The texture for `key` at exactly `px` pixels. While that is being made
    /// the closest cached size stands in, so covers never flicker back to a
    /// placeholder. One job per image runs at a time, whatever sizes it is
    /// wanted in, which also keeps a window resize from flooding the queue.
    fn rendition(
        &mut self,
        key: CoverKey,
        px: i32,
        cooldown: Duration,
        job: impl FnOnce(&Self, CoverKey) -> ImgJob,
    ) -> Option<TextureId> {
        let exact = (key, px);
        if let Some(texture) = self.covers.get(&exact) {
            return Some(texture.id());
        }
        let key = exact.0;
        let sizes = self.covers.keys().filter(|(k, _)| *k == key).map(|(_, px)| *px);
        let nearest = nearest_size(sizes, px);
        let stand_in = nearest.and_then(|px| self.covers.get(&(key.clone(), px)).map(|t| t.id()));
        let now = Instant::now();
        if !self.pending.contains_key(&key) && !is_failed_recently(&self.failed, &key, cooldown, now) {
            let job = job(self, key.clone());
            if self.queue.push(job) {
                self.pending.insert(key, (px, now));
            }
        }
        stand_in
    }

    /// White icon at the physical pixel size it is drawn at (`size` points),
    /// to be tinted when painting. It is moved right and down by `shift` half
    /// pixels, each of which makes the texture one pixel wider or taller.
    pub fn icon(&mut self, ctx: &egui::Context, name: &str, size: f32, shift: [u32; 2]) -> Option<TextureId> {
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
        self.resampled(ctx, &format!("icons/{canonical}.png"), size, shift)
            .or_else(|| self.resampled(ctx, "icons/disc.png", size, shift))
    }
    /// Embedded PNG, resampled to the physical pixel size it is drawn at.
    /// Textures have no mipmaps, so shrinking a large one on the GPU aliases.
    pub fn embedded(&mut self, ctx: &egui::Context, name: &str, size: f32) -> Option<TextureId> {
        self.resampled(ctx, name, size, [0, 0])
    }
    fn resampled(&mut self, ctx: &egui::Context, name: &str, size: f32, shift: [u32; 2]) -> Option<TextureId> {
        let px = ((size * ctx.pixels_per_point()).round() as u32).max(1);
        let key = format!("embedded:{}:{}:{:?}", name, px, shift);
        if let Some(t) = self.icons.get(&key) { return Some(t.id()); }
        let bytes = crate::assets::asset_bytes(name)?;
        let scaled = resample(image::load_from_memory(bytes).ok()?.to_rgba8(), px, shift);
        let (w, h) = scaled.dimensions();
        let image = ColorImage::from_rgba_premultiplied([w as usize, h as usize], scaled.as_raw());
        let handle = ctx.load_texture(key.clone(), image, TextureOptions::LINEAR);
        let id = handle.id();
        self.icons.insert(key, handle);
        Some(id)
    }
}

/// Scale an image to `px` square, moved right and down by `shift` half pixels.
/// The result has premultiplied alpha.
pub(crate) fn resample(mut rgba: image::RgbaImage, px: u32, shift: [u32; 2]) -> image::RgbaImage {
    // Resample with premultiplied alpha so transparent pixels don't bleed
    // their colour into the edges.
    for p in rgba.pixels_mut() {
        let a = p[3] as u16;
        for c in 0..3 { p[c] = ((p[c] as u16 * a + 127) / 255) as u8; }
    }
    if shift != [0, 0] {
        // Half a target pixel of padding on both sides.
        let pad = |side: u32, shift: u32| ((side * shift) as f32 / (2 * px) as f32).round() as u32;
        let (x, y) = (pad(rgba.width(), shift[0]), pad(rgba.height(), shift[1]));
        let mut padded = image::RgbaImage::new(rgba.width() + 2 * x, rgba.height() + 2 * y);
        image::imageops::replace(&mut padded, &rgba, x as i64, y as i64);
        rgba = padded;
    }
    let mut scaled = image::imageops::resize(&rgba, px + shift[0], px + shift[1], FilterType::Lanczos3);
    // Lanczos can overshoot; colour must not exceed alpha.
    for p in scaled.pixels_mut() {
        for c in 0..3 { p[c] = p[c].min(p[3]); }
    }
    scaled
}

#[derive(Clone, Copy, Debug)]
pub enum IconColor {
    Light,
    Muted,
    Dark,
    Custom(Color32),
}

impl IconColor {
    pub fn tint(self) -> Color32 {
        match self {
            IconColor::Light => Color32::from_rgb(0xF3, 0xF0, 0xF1),
            IconColor::Muted => Color32::from_rgb(0xD6, 0xD1, 0xD3),
            IconColor::Dark => Color32::from_rgb(0x1B, 0x16, 0x12),
            IconColor::Custom(color) => color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_least_recently_used_and_refreshes_hits() {
        let mut map = LruMap::new(2, 100);
        map.insert("a", 1, 1);
        map.insert("b", 2, 1);
        // Refresh "a" so "b" becomes the least recently used.
        assert_eq!(map.get(&"a"), Some(&1));
        map.insert("c", 3, 1);
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&"b"), None);
        assert_eq!(map.get(&"a"), Some(&1));
        assert_eq!(map.get(&"c"), Some(&3));
    }

    #[test]
    fn lru_stays_within_its_cost_budget() {
        let mut map = LruMap::new(10, 100);
        map.insert("a", 1, 40);
        map.insert("b", 2, 40);
        // Replacing an entry must not count it twice.
        map.insert("b", 3, 50);
        assert_eq!(map.len(), 2);
        map.insert("c", 4, 50);
        assert_eq!(map.get(&"a"), None);
        assert_eq!(map.get(&"b"), Some(&3));
        // Larger than the whole budget: kept, but alone.
        map.insert("d", 5, 500);
        assert_eq!((map.len(), map.get(&"d")), (1, Some(&5)));
    }

    #[test]
    fn stand_in_prefers_the_next_larger_size() {
        assert_eq!(nearest_size([48, 170, 340].into_iter(), 60), Some(170));
        assert_eq!(nearest_size([27, 48].into_iter(), 60), Some(48));
        assert_eq!(nearest_size(std::iter::empty(), 60), None);
    }

    #[test]
    fn cover_sources_leave_room_for_downsampling() {
        assert_eq!(canonical_cover_size(48), 72);
        assert_eq!(canonical_cover_size(60), 168);
        assert_eq!(canonical_cover_size(170), 640);
        assert_eq!(canonical_cover_size(340), 640);
        assert_eq!(canonical_cover_size(1024), 1024);
    }

    #[test]
    fn icons_are_made_for_the_size_and_zoom_they_are_drawn_at() {
        let mut cache = cover_cache("icons", &[]);
        for (zoom, px) in [(1.0, 16), (1.5, 24), (5.0, 80)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(zoom);
            let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
            cache.icons.clear();
            for name in ["heart", "heart-filled", "refresh", "open-menu-symbolic", "no such icon"] {
                assert!(cache.icon(&ctx, name, 16.0, [0, 0]).is_some(), "{name}");
            }
            assert!(cache.icons.values().all(|t| t.size() == [px, px]), "zoom {zoom}");
        }
        let _ = std::fs::remove_dir_all(&cache.paths.cover_dir);
    }

    #[test]
    fn half_pixel_shifts_move_an_icon_by_half_a_pixel() {
        // A centered square, so its middle is easy to find.
        let master = image::RgbaImage::from_fn(256, 256, |x, y| {
            let inside = (64..192).contains(&x) && (64..192).contains(&y);
            image::Rgba([255, 255, 255, if inside { 255 } else { 0 }])
        });
        for px in [13u32, 16, 21, 24, 80] {
            for shift in [[0, 0], [1, 0], [0, 1], [1, 1]] {
                let img = resample(master.clone(), px, shift);
                assert_eq!(img.dimensions(), (px + shift[0], px + shift[1]));
                let (mut sum, mut x, mut y) = (0.0, 0.0, 0.0);
                for (i, j, p) in img.enumerate_pixels() {
                    let a = p[3] as f64;
                    sum += a;
                    x += a * (i as f64 + 0.5);
                    y += a * (j as f64 + 0.5);
                }
                let middle = |shift: u32| (px + shift) as f64 / 2.0;
                assert!((x / sum - middle(shift[0])).abs() < 0.02, "{px} {shift:?}");
                assert!((y / sum - middle(shift[1])).abs() < 0.02, "{px} {shift:?}");
            }
        }
    }

    fn cover_cache(name: &str, sizes: &[i32]) -> ImageCache {
        let dir = std::env::temp_dir().join(format!("aurora-covers-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for &size in sizes {
            let img = image::RgbImage::from_pixel(size as u32, size as u32, image::Rgb([200, 40, 40]));
            let path = dir.join(cover_file_name("c", size));
            img.save_with_format(path, image::ImageFormat::Png).unwrap();
        }
        let mut paths = Paths::default_paths();
        paths.cover_dir = dir;
        ImageCache::new(paths)
    }

    /// Ask for a cover until its job has finished, and return the texture width.
    fn settle(cache: &mut ImageCache, ctx: &egui::Context, size: f32) -> Option<usize> {
        let _ = cache.cover(ctx, "c", size);
        for _ in 0..1000 {
            if cache.pending.is_empty() { break; }
            std::thread::sleep(Duration::from_millis(5));
            cache.poll(ctx);
        }
        let id = cache.cover(ctx, "c", size)?;
        cache.covers.map.values().find(|e| e.value.id() == id).map(|e| e.value.size()[0])
    }

    #[test]
    fn each_drawn_size_gets_its_own_texture() {
        let ctx = egui::Context::default();
        let mut cache = cover_cache("sizes", &[640]);
        assert_eq!(settle(&mut cache, &ctx, 340.0), Some(340));
        // The big texture stands in at first, but must not be kept for this.
        assert!(cache.cover(&ctx, "c", 48.0).is_some());
        assert_eq!(settle(&mut cache, &ctx, 48.0), Some(48));
        assert_eq!(settle(&mut cache, &ctx, 340.0), Some(340));
        assert!(cache.pending.is_empty());
        let _ = std::fs::remove_dir_all(&cache.paths.cover_dir);
    }

    #[test]
    fn adequate_local_cover_is_used_without_downloading_a_larger_one() {
        let ctx = egui::Context::default();
        let mut cache = cover_cache("adequate", &[168]);
        assert_eq!(settle(&mut cache, &ctx, 148.0), Some(148));
        // The local 168px file is enough for a 148px cover; no network retry
        // or larger download should be needed.
        assert!(cache.pending.is_empty() && cache.failed.is_empty());
        let _ = std::fs::remove_dir_all(&cache.paths.cover_dir);

        let mut exact = cover_cache("exact-local", &[148]);
        assert_eq!(settle(&mut exact, &ctx, 148.0), Some(148));
        assert!(exact.pending.is_empty() && exact.failed.is_empty());
        let _ = std::fs::remove_dir_all(&exact.paths.cover_dir);
    }

    #[test]
    fn offline_covers_fall_back_to_a_smaller_file() {
        let ctx = egui::Context::default();
        let mut cache = cover_cache("offline", &[72]);
        assert_eq!(settle(&mut cache, &ctx, 340.0), Some(72));
        // The smaller file is a stand-in, not a fake exact-size texture; the
        // real size is still retried after backing off.
        assert!(cache.covers.contains_key(&("cover:c".to_string(), 72)));
        assert!(!cache.covers.contains_key(&("cover:c".to_string(), 340)));
        assert!(cache.pending.is_empty() && cache.failed.contains_key("cover:c"));
        let _ = std::fs::remove_dir_all(&cache.paths.cover_dir);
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
