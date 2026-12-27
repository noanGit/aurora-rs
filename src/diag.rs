//! Debug performance HUD: per-process CPU/RAM/GPU/VRAM plus frame rate.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Order, Pos2, Rect, Stroke, StrokeKind};

#[derive(Clone, Default, Debug)]
struct ProcessStats {
    cpu_pct: Option<f32>,
    ram_bytes: Option<u64>,
    gpu_pct: Option<f32>,
    vram_bytes: Option<u64>,
}

const HUD_WIDTH: f32 = 420.0;
const HUD_MARGIN: f32 = 12.0;
const HUD_TOP: f32 = 6.0;

pub struct DebugHud {
    shared: Arc<Mutex<ProcessStats>>,
    last_frame: Option<Instant>,
    frames: u32,
    frames_time: f64,
    fps: f32,
    frame_ms: f32,
    backend: Option<String>,
    adapter: Option<String>,
}

impl DebugHud {
    pub fn new() -> Self {
        let shared = Arc::new(Mutex::new(ProcessStats::default()));
        let monitor = Arc::downgrade(&shared);
        let _ = std::thread::Builder::new()
            .name("aurora-debug-monitor".into())
            .spawn(move || {
                let mut sampler = Sampler::new();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let Some(shared) = monitor.upgrade() else { break };
                    let stats = sampler.sample();
                    if let Ok(mut guard) = shared.lock() {
                        *guard = stats;
                    }
                }
            });
        Self {
            shared,
            last_frame: None,
            frames: 0,
            frames_time: 0.0,
            fps: 0.0,
            frame_ms: 0.0,
            backend: None,
            adapter: None,
        }
    }

    pub fn pause_frame_clock(&mut self) {
        self.last_frame = None;
        self.frames = 0;
        self.frames_time = 0.0;
    }

    pub fn record_frame(&mut self, adapter: Option<(&str, &str)>) {
        let now = Instant::now();
        if let Some(last) = self.last_frame {
            let dt = now.duration_since(last).as_secs_f64();
            if dt > 0.0 {
                self.frames += 1;
                self.frames_time += dt;
                if self.frames_time >= 0.25 {
                    self.fps = self.frames as f32 / self.frames_time as f32;
                    self.frame_ms = self.frames_time as f32 * 1000.0 / self.frames as f32;
                    self.frames = 0;
                    self.frames_time = 0.0;
                }
            }
        }
        self.last_frame = Some(now);
        if self.backend.is_none() {
            if let Some((backend, name)) = adapter {
                self.backend = Some(backend.to_string());
                self.adapter = Some(name.to_string());
            }
        }
    }

    pub fn draw(&self, ctx: &egui::Context, area: Rect) {
        let stats = self
            .shared
            .try_lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let box_w = HUD_WIDTH.min((area.width() - HUD_MARGIN * 2.0).max(0.0));
        if box_w < 80.0 {
            return;
        }
        let pos = Pos2::new(
            (area.right() - HUD_MARGIN - box_w).max(area.left() + HUD_MARGIN),
            area.top() + HUD_TOP,
        );
        let text = Color32::from_rgb(0xF2, 0xF2, 0xF4);
        let dim = Color32::from_rgb(0xA9, 0xA9, 0xB2);
        let regular = crate::widgets::font(12.0);
        let bold = crate::widgets::bold_font(12.0);
        let title = crate::widgets::font(11.0);
        let painter = ctx
            .layer_painter(egui::LayerId::new(
                Order::Foreground,
                egui::Id::new("aura_debug_hud"),
            ))
            .with_clip_rect(area);

        // Paint-only layer with no egui widgets: pointer input is hit-tested
        // against the shell underneath and passes straight through the HUD.
        let mut rows = Vec::new();
        let mut rows_h = 0.0_f32;
        let mut add_row = |text: String, font: egui::FontId, color: Color32| {
            let galley = painter.layout_no_wrap(text, font, color);
            rows_h += galley.size().y;
            rows.push(galley);
        };
        if let (Some(backend), Some(adapter)) = (&self.backend, &self.adapter) {
            add_row(format!("{} · {}", backend, adapter), title, dim);
        }
        add_row(
            format!("FPS {:.1} · {:.2} ms", self.fps, self.frame_ms),
            bold,
            text,
        );
        add_row(
            format!(
                "CPU {}   RAM {}",
                fmt_pct(stats.cpu_pct),
                fmt_bytes(stats.ram_bytes)
            ),
            regular.clone(),
            text,
        );
        add_row(
            format!(
                "GPU {}   VRAM {}",
                fmt_pct(stats.gpu_pct),
                fmt_bytes(stats.vram_bytes)
            ),
            regular,
            text,
        );
        drop(add_row);

        const PAD: f32 = 10.0;
        const LINE_GAP: f32 = 2.0;
        let box_h = PAD * 2.0 + rows_h + LINE_GAP * rows.len().saturating_sub(1) as f32;
        let pos = Pos2::new(
            (area.right() - HUD_MARGIN - box_w).max(area.left() + HUD_MARGIN),
            area.top() + HUD_TOP,
        );
        let box_rect = Rect::from_min_size(pos, egui::Vec2::new(box_w, box_h));
        painter.rect_filled(
            box_rect,
            egui::CornerRadius::same(8),
            Color32::from_rgba_unmultiplied(0x10, 0x10, 0x14, 0xE8),
        );
        painter.rect_stroke(
            box_rect,
            egui::CornerRadius::same(8),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 0x26)),
            StrokeKind::Inside,
        );
        let mut y = box_rect.top() + PAD;
        for galley in rows {
            let h = galley.size().y;
            painter.galley(Pos2::new(box_rect.left() + PAD, y), galley, text);
            y += h + LINE_GAP;
        }
        // Keep the HUD live while it is open, even on light/reduced-motion pages,
        // but do not add repaints inside a native window move loop.
        let active_move = crate::platform::window_move_in_progress();
        let changing = crate::theme::window_geometry_changing(ctx);
        if active_move {
            // The OS move loop itself drives the window; repaint once when it
            // exits and the final geometry event arrives.
        } else if changing {
            ctx.request_repaint_after(Duration::from_millis(80));
        } else {
            ctx.request_repaint();
        }
    }
}

fn fmt_pct(value: Option<f32>) -> String {
    match value {
        Some(v) => format!("{:.1}%", v.max(0.0)),
        None => "n/a".into(),
    }
}

fn fmt_bytes(value: Option<u64>) -> String {
    match value {
        Some(v) => crate::model::format_bytes(v as i64),
        None => "n/a".into(),
    }
}

fn cpu_percent(prev_cpu: f64, cpu: f64, elapsed: f64, cores: f64) -> f32 {
    if elapsed <= 0.0 || cores <= 0.0 {
        return 0.0;
    }
    (((cpu - prev_cpu).max(0.0)) / elapsed / cores * 100.0).clamp(0.0, 100.0) as f32
}

struct Sampler {
    cores: f64,
    prev_cpu: Option<f64>,
    prev_time: Instant,
    gpu: GpuSampler,
}

impl Sampler {
    fn new() -> Self {
        Self {
            cores: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1) as f64,
            prev_cpu: process_cpu_seconds(),
            prev_time: Instant::now(),
            gpu: GpuSampler::new(),
        }
    }

    fn sample(&mut self) -> ProcessStats {
        let now = Instant::now();
        let elapsed = now.duration_since(self.prev_time).as_secs_f64();
        let cpu = process_cpu_seconds();
        let cpu_pct = match (self.prev_cpu, cpu) {
            (Some(prev), Some(cur)) => Some(cpu_percent(prev, cur, elapsed, self.cores)),
            _ => None,
        };
        if let Some(c) = cpu {
            self.prev_cpu = Some(c);
        }
        self.prev_time = now;
        let (gpu_pct, vram_bytes) = self.gpu.sample();
        ProcessStats {
            cpu_pct,
            ram_bytes: process_ram_bytes(),
            gpu_pct,
            vram_bytes,
        }
    }
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn sysconf(name: i32) -> i64;
}

#[cfg(target_os = "linux")]
fn process_cpu_seconds() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let close = stat.rfind(')')?;
    let mut fields = stat[close + 1..].split_whitespace();
    // Fields after comm: state (3), ..., utime (14), stime (15).
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let ticks = unsafe {
        let v = sysconf(2); // _SC_CLK_TCK
        if v > 0 { v as f64 } else { 100.0 }
    };
    Some((utime + stime) as f64 / ticks)
}

#[cfg(target_os = "linux")]
fn process_ram_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn process_cpu_seconds() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    unsafe {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return None;
        }
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        Some((ft(kernel) + ft(user)) as f64 / 10_000_000.0)
    }
}

#[cfg(target_os = "windows")]
fn process_ram_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe {
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) == 0 {
            None
        } else {
            Some(counters.WorkingSetSize as u64)
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn process_cpu_seconds() -> Option<f64> {
    None
}
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn process_ram_bytes() -> Option<u64> {
    None
}

struct GpuSampler {
    #[cfg(target_os = "windows")]
    win: WinGpu,
    #[cfg(target_os = "linux")]
    linux: LinuxGpu,
}

impl GpuSampler {
    fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            win: WinGpu::new(),
            #[cfg(target_os = "linux")]
            linux: LinuxGpu::new(),
        }
    }

    fn sample(&mut self) -> (Option<f32>, Option<u64>) {
        #[cfg(target_os = "windows")]
        {
            return self.win.sample();
        }
        #[cfg(target_os = "linux")]
        {
            return self.linux.sample(std::process::id());
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            (None, None)
        }
    }
}

// ---------------------------------------------------------------------------
// Windows: per-process GPU counters through PDH (GPU Engine / GPU Process Memory)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
struct WinGpu {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    util: Option<windows_sys::Win32::System::Performance::PDH_HCOUNTER>,
    vram_dedicated: Option<windows_sys::Win32::System::Performance::PDH_HCOUNTER>,
    vram_shared: Option<windows_sys::Win32::System::Performance::PDH_HCOUNTER>,
}

#[cfg(target_os = "windows")]
impl WinGpu {
    fn new() -> Self {
        use windows_sys::Win32::System::Performance::{PdhOpenQueryW, PdhCloseQuery, PdhCollectQueryData};
        unsafe {
            let mut query = std::ptr::null_mut();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return Self { query: std::ptr::null_mut(), util: None, vram_dedicated: None, vram_shared: None };
            }
            let util = add_counter(query, r"\GPU Engine(*)\Utilization Percentage");
            let vram_dedicated = add_counter(query, r"\GPU Process Memory(*)\Dedicated Usage");
            let vram_shared = add_counter(query, r"\GPU Process Memory(*)\Shared Usage");
            if util.is_none() && vram_dedicated.is_none() && vram_shared.is_none() {
                PdhCloseQuery(query);
                return Self { query: std::ptr::null_mut(), util: None, vram_dedicated: None, vram_shared: None };
            }
            let _ = PdhCollectQueryData(query);
            Self { query, util, vram_dedicated, vram_shared }
        }
    }

    fn sample(&mut self) -> (Option<f32>, Option<u64>) {
        use windows_sys::Win32::System::Performance::PdhCollectQueryData;
        if self.query.is_null() {
            return (None, None);
        }
        let pid = std::process::id();
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (None, None);
            }
        }
        let util = self
            .util
            .and_then(|c| pdh_array_sum_for_pid(c, pid))
            .map(|v| v.clamp(0.0, 100.0) as f32);
        let mut vram = 0u64;
        let mut has_vram = false;
        for counter in [self.vram_dedicated, self.vram_shared].into_iter().flatten() {
            if let Some(v) = pdh_array_sum_for_pid(counter, pid) {
                has_vram = true;
                if v > 0.0 {
                    vram = vram.saturating_add(v.round() as u64);
                }
            }
        }
        (util, has_vram.then_some(vram))
    }
}

#[cfg(target_os = "windows")]
impl Drop for WinGpu {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                windows_sys::Win32::System::Performance::PdhCloseQuery(self.query);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn add_counter(
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    path: &str,
) -> Option<windows_sys::Win32::System::Performance::PDH_HCOUNTER> {
    use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PDH_HCOUNTER};
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
    if unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut counter) } == 0 {
        Some(counter)
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn pdh_array_sum_for_pid(
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    pid: u32,
) -> Option<f64> {
    use windows_sys::Win32::System::Performance::{
        PdhGetFormattedCounterArrayW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
    };
    const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
    let fmt = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
    unsafe {
        let mut size = 0u32;
        let mut count = 0u32;
        let status = PdhGetFormattedCounterArrayW(
            counter,
            fmt,
            &mut size,
            &mut count,
            std::ptr::null_mut(),
        );
        if status == 0 && count == 0 {
            return Some(0.0);
        }
        if status != PDH_MORE_DATA {
            return None;
        }
        if count == 0 {
            return Some(0.0);
        }
        let mut buffer = vec![0u64; ((size as usize + 7) / 8).max(1)];
        let status = PdhGetFormattedCounterArrayW(
            counter,
            fmt,
            &mut size,
            &mut count,
            buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
        );
        if status != 0 {
            return None;
        }
        let items = std::slice::from_raw_parts(
            buffer.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
            count as usize,
        );
        let mut sum = 0.0;
        for item in items {
            let status = item.FmtValue.CStatus;
            if status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            let name = wide_ptr_to_string(item.szName);
            if !instance_matches_pid(&name, pid) {
                continue;
            }
            let value = item.FmtValue.Anonymous.doubleValue;
            if value.is_finite() {
                sum += value;
            }
        }
        Some(sum)
    }
}

#[cfg(target_os = "windows")]
fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while len < 4096 && *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(target_os = "windows")]
fn instance_matches_pid(name: &str, pid: u32) -> bool {
    // GPU Engine / GPU Process Memory instances: pid_<pid>_luid_...
    let Some(rest) = name.strip_prefix("pid_") else {
        return false;
    };
    let digits = rest.split('_').next().unwrap_or("");
    digits.parse::<u32>().ok() == Some(pid)
}

// ---------------------------------------------------------------------------
// Linux: NVIDIA per-process counters via nvidia-smi (best effort)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
struct LinuxGpu {
    checked: bool,
    enabled: bool,
}

#[cfg(target_os = "linux")]
impl LinuxGpu {
    fn new() -> Self {
        Self { checked: false, enabled: false }
    }

    fn sample(&mut self, pid: u32) -> (Option<f32>, Option<u64>) {
        if !self.checked {
            self.checked = true;
            self.enabled = std::process::Command::new("nvidia-smi")
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        }
        if !self.enabled {
            return (None, None);
        }
        let util = std::process::Command::new("nvidia-smi")
            .args(["pmon", "-c", "1"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_nvidia_pmon(&String::from_utf8_lossy(&o.stdout), pid));
        let vram = std::process::Command::new("nvidia-smi")
            .args([
                "--query-compute-apps=pid,used_memory",
                "--format=csv,noheader,nounits",
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_nvidia_mem(&String::from_utf8_lossy(&o.stdout), pid));
        (util, vram)
    }
}

#[cfg(target_os = "linux")]
fn parse_nvidia_pmon(text: &str, pid: u32) -> Option<f32> {
    let mut total = 0.0_f32;
    let mut found = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[1].parse::<u32>().ok() != Some(pid) {
            continue;
        }
        if let Ok(v) = cols[3].parse::<f32>() {
            if v.is_finite() {
                total += v;
                found = true;
            }
        }
    }
    found.then(|| total.clamp(0.0, 100.0))
}

#[cfg(target_os = "linux")]
fn parse_nvidia_mem(text: &str, pid: u32) -> Option<u64> {
    let mut total = 0u64;
    let mut found = false;
    for line in text.lines() {
        let mut cols = line.split(',');
        let Some(row_pid) = cols.next() else { continue };
        let Some(mem_mb) = cols.next() else { continue };
        if row_pid.trim().parse::<u32>().ok() != Some(pid) {
            continue;
        }
        if let Ok(mb) = mem_mb.trim().parse::<u64>() {
            total = total.saturating_add(mb.saturating_mul(1024 * 1024));
            found = true;
        }
    }
    found.then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_is_process_share_of_total_capacity() {
        assert_eq!(cpu_percent(10.0, 11.0, 1.0, 8.0), 12.5);
        assert_eq!(cpu_percent(10.0, 18.0, 1.0, 8.0), 100.0);
        assert_eq!(cpu_percent(10.0, 10.0, 0.0, 8.0), 0.0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_nvidia_per_process_stats() {
        let pmon = "# gpu pid type sm mem enc dec jpg ofa command\n0 4242 C+G 6 2 - - - - aurora\n0 99 G 80 0 - - - - other\n";
        assert_eq!(parse_nvidia_pmon(pmon, 4242), Some(6.0));
        assert_eq!(parse_nvidia_pmon(pmon, 99), Some(80.0));
        assert_eq!(parse_nvidia_pmon(pmon, 7), None);
        let mem = "4242, 39\n99, 200\n";
        assert_eq!(parse_nvidia_mem(mem, 4242), Some(39 * 1024 * 1024));
        assert_eq!(parse_nvidia_mem(mem, 7), None);
    }

    #[test]
    fn formats_missing_and_present_stats() {
        assert_eq!(fmt_pct(None), "n/a");
        assert_eq!(fmt_pct(Some(1.25)), "1.2%");
        assert_eq!(fmt_bytes(None), "n/a");
        assert!(fmt_bytes(Some(64 * 1024 * 1024)).contains("MB"));
    }
}
