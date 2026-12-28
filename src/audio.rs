use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use rodio::{Decoder, MixerDeviceSink, Player, Source};
use rodio::source::SeekError;

use crate::model::PitchAlgorithm;

#[derive(Clone, Debug)]
pub enum AudioEvent {
    Loaded { duration_ms: i64 },
    Failed(String),
    StreamFailed(String),
    TrackEnded,
}

enum Cmd {
    PlayUrl {
        generation: u64,
        url: String,
        headers: Vec<(String, String)>,
        local_path: Option<PathBuf>,
        duration_hint_ms: i64,
        fade_in_ms: u32,
        keep_old: bool,
    },
    StreamReady {
        generation: u64,
        decoder: Result<Decoder<ProgressiveReader>, String>,
        duration_hint_ms: i64,
        fade_in_ms: u32,
        keep_old: bool,
        progress: Arc<StreamProgress>,
    },
    Toggle,
    Play,
    Pause,
    Stop {
        generation: u64,
    },
    SetVolume(f32),
    Seek(i64),
    SetEq([f64; 5]),
    SetOutputRate(u32),
    SetOutputBuffer(u32),
    SetPitch {
        algorithm: PitchAlgorithm,
        semitones: i32,
    },
}

pub struct AudioEngine {
    tx: Sender<Cmd>,
    events: Receiver<AudioEvent>,
    pos: Arc<AtomicI64>,
    seek_pending: Arc<AtomicI64>,
    playing: Arc<AtomicBool>,
    desired_generation: Arc<AtomicU64>,
    eq: Arc<Mutex<[f64; 5]>>,
    preloader: Arc<Preloader>,
    output_rate: u32,
    output_buffer_ms: u32,
    next_generation: u64,
}

impl AudioEngine {
    pub fn new() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (event_tx, event_rx) = mpsc::channel::<AudioEvent>();
        let pos = Arc::new(AtomicI64::new(0));
        let seek_pending = Arc::new(AtomicI64::new(-1));
        let playing = Arc::new(AtomicBool::new(false));
        let desired_generation = Arc::new(AtomicU64::new(0));
        let eq = Arc::new(Mutex::new([0.0f64; 5]));
        let preloader = Arc::new(Preloader::default());

        let thread_state = ThreadState {
            player: None,
            player_pos: None,
            player_rate: None,
            player_params: None,
            stream_progress: None,
            output_sample_rate: 48_000,
            output_channels: 2,
            pitch_algorithm: PitchAlgorithm::Repitch,
            pitch_semitones: 0,
            volume: 1.0,
            playing: false,
            ended: true,
            current_generation: 0,
            pos: pos.clone(),
            seek_pending: seek_pending.clone(),
            playing_flag: playing.clone(),
            desired_generation: desired_generation.clone(),
            event_tx,
            cmd_tx: tx.clone(),
            eq: eq.clone(),
            fade_out: None,
            fade_in_remaining: 0.0,
            fade_in_total: 0.0,
            pending_switch: false,
            cross_base_volume: 1.0,
            last_tick: std::time::Instant::now(),
            preloader: preloader.clone(),
            tail_until: None,
            output_tail: output_tail(DEFAULT_BUFFER_MS),
            fixed_rate: 0,
            buffer_ms: DEFAULT_BUFFER_MS,
            sink_buffer_ms: DEFAULT_BUFFER_MS,
            rejected_rates: Vec::new(),
        };

        let _ = std::thread::Builder::new()
            .name("aura-audio".to_string())
            .spawn(move || audio_thread_main(cmd_rx, thread_state));
        let worker = preloader.clone();
        let _ = std::thread::Builder::new()
            .name("aura-audio-preload".to_string())
            .spawn(move || worker.run());

        Self {
            tx,
            events: event_rx,
            pos,
            seek_pending,
            playing,
            desired_generation,
            eq,
            preloader,
            output_rate: 0,
            output_buffer_ms: DEFAULT_BUFFER_MS,
            next_generation: 0,
        }
    }

    fn bump_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        let generation = self.next_generation;
        self.desired_generation.store(generation, Ordering::SeqCst);
        generation
    }

    pub fn play_url(
        &mut self,
        url: String,
        headers: Vec<(String, String)>,
        local_path: Option<PathBuf>,
        duration_hint_ms: i64,
    ) {
        self.play_url_with_fade(url, headers, local_path, duration_hint_ms, 0, false);
    }

    pub fn play_url_with_fade(
        &mut self,
        url: String,
        headers: Vec<(String, String)>,
        local_path: Option<PathBuf>,
        duration_hint_ms: i64,
        fade_in_ms: u32,
        keep_old: bool,
    ) {
        let generation = self.bump_generation();
        // Reset shared position immediately so the UI does not show stale progress
        // while a request is pending.
        self.pos.store(0, Ordering::Relaxed);
        self.seek_pending.store(-1, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::PlayUrl {
            generation,
            url,
            headers,
            local_path,
            duration_hint_ms,
            fade_in_ms,
            keep_old,
        });
    }

    /// Download these tracks into the stream cache, in this order, once the
    /// current one is complete. Replaces the previous list.
    pub fn preload(&mut self, tracks: Vec<PreloadTrack>) {
        self.preloader.set(tracks);
    }

    /// How many bytes of streamed audio to keep. Past that, the tracks that
    /// have not been played for the longest time are removed.
    pub fn set_cache_limit(&mut self, bytes: u64) {
        self.preloader.set_limit(bytes);
    }

    /// Remove all streamed audio except for the current track and the next ones.
    pub fn clear_cache(&mut self) {
        self.preloader.prune(0);
    }

    pub fn toggle(&mut self) {
        let _ = self.tx.send(Cmd::Toggle);
    }

    pub fn play(&mut self) {
        let _ = self.tx.send(Cmd::Play);
    }

    pub fn pause(&mut self) {
        let _ = self.tx.send(Cmd::Pause);
    }

    pub fn stop(&mut self) {
        let generation = self.bump_generation();
        self.pos.store(0, Ordering::Relaxed);
        self.seek_pending.store(-1, Ordering::Relaxed);
        self.playing.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Stop { generation });
    }

    pub fn set_volume(&mut self, v: f32) {
        let _ = self.tx.send(Cmd::SetVolume(v.clamp(0.0, 1.0)));
    }

    pub fn seek_ms(&mut self, ms: i64) {
        let ms = ms.max(0);
        // Show the requested target immediately instead of flashing the old
        // playback position for a frame or two while the audio thread seeks.
        self.seek_pending.store(ms, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Seek(ms));
    }

    pub fn position_ms(&self) -> i64 {
        let pending = self.seek_pending.load(Ordering::Relaxed);
        if pending >= 0 {
            pending
        } else {
            self.pos.load(Ordering::Relaxed)
        }
    }

    pub fn set_eq(&mut self, gains: [f64; 5]) {
        if let Ok(mut g) = self.eq.lock() { *g = gains; }
        let _ = self.tx.send(Cmd::SetEq(gains));
    }

    /// Play everything at this sample rate, from the next track on. 0 is the
    /// rate of each track.
    pub fn set_output_rate(&mut self, rate: u32) {
        if self.output_rate != rate {
            self.output_rate = rate;
            let _ = self.tx.send(Cmd::SetOutputRate(rate));
        }
    }

    /// How long the output buffer should be, from the next track on.
    pub fn set_output_buffer(&mut self, ms: u32) {
        if self.output_buffer_ms != ms {
            self.output_buffer_ms = ms;
            let _ = self.tx.send(Cmd::SetOutputBuffer(ms));
        }
    }

    pub fn set_pitch(&mut self, algorithm: PitchAlgorithm, semitones: i32) {
        let _ = self.tx.send(Cmd::SetPitch {
            algorithm,
            semitones: semitones.clamp(-6, 6),
        });
    }

    pub fn poll(&mut self) -> Vec<AudioEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            out.push(ev);
        }
        out
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn smoothstep01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct ThreadState {
    player: Option<Player>,
    player_pos: Option<Arc<AtomicI64>>,
    player_rate: Option<Arc<AtomicU32>>,
    player_params: Option<Arc<PitchParams>>,
    stream_progress: Option<Arc<StreamProgress>>,
    output_sample_rate: u32,
    output_channels: u16,
    pitch_algorithm: PitchAlgorithm,
    pitch_semitones: i32,
    volume: f32,
    playing: bool,
    ended: bool,
    current_generation: u64,
    pos: Arc<AtomicI64>,
    seek_pending: Arc<AtomicI64>,
    playing_flag: Arc<AtomicBool>,
    desired_generation: Arc<AtomicU64>,
    event_tx: Sender<AudioEvent>,
    cmd_tx: Sender<Cmd>,
    eq: Arc<Mutex<[f64; 5]>>,
    fade_out: Option<(Player, f32, f32, f32)>, // player, base_volume, elapsed, total
    fade_in_remaining: f32,
    fade_in_total: f32,
    pending_switch: bool,
    cross_base_volume: f32,
    last_tick: std::time::Instant,
    preloader: Arc<Preloader>,
    /// When the device has played the end of the track that ended last.
    tail_until: Option<Instant>,
    /// How long the output takes to play what it has buffered.
    output_tail: Duration,
    /// The sample rate to play everything at, or 0 for that of each track.
    fixed_rate: u32,
    /// The length of the output buffer from the settings, and the one that the
    /// sink was opened with.
    buffer_ms: u32,
    sink_buffer_ms: u32,
    /// Sample rates that the device does not accept.
    rejected_rates: Vec<u32>,
}

/// The length that rodio aims for by default.
pub const DEFAULT_BUFFER_MS: u32 = 50;

/// A track has ended for us when its last samples are in the output buffer.
/// There are two of those, up to a third longer than asked for because of the
/// rounding, and the system adds some of its own.
fn output_tail(buffer_ms: u32) -> Duration {
    Duration::from_millis(buffer_ms as u64 * 8 / 3 + 50)
}

/// The size of the output buffer in frames: the power of two closest to
/// `buffer_ms`. It has to grow with the sample rate to last equally long.
fn buffer_frames(sample_rate: u32, buffer_ms: u32) -> u32 {
    let frames = (sample_rate as u64 * buffer_ms as u64 / 1000).clamp(MIN_BUFFER_FRAMES as u64, 1 << 20) as u32;
    let above = frames.next_power_of_two();
    let below = (above / 2).max(MIN_BUFFER_FRAMES);
    if frames - below.min(frames) <= above - frames { below } else { above }
}

const MIN_BUFFER_FRAMES: u32 = 512;
/// DACs are mute for a moment when their sample rate changes.
const RATE_CHANGE_SILENCE: Duration = Duration::from_millis(300);

impl ThreadState {
    fn emit(&self, ev: AudioEvent) {
        let _ = self.event_tx.send(ev);
    }

    fn set_playing(&mut self, value: bool) {
        self.playing = value;
        self.playing_flag.store(value, Ordering::Relaxed);
    }

    fn sync_player_pos(&mut self) {
        if let Some(tp) = &self.player_pos {
            self.pos.store(tp.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }

    fn stop_current(&mut self) {
        // Dropping the Player signals its source to stop; the DeviceSink stays alive.
        self.player = None;
        self.player_pos = None;
        self.player_rate = None;
        self.player_params = None;
        self.stream_progress = None;
        self.fade_out = None;
        self.fade_in_remaining = 0.0;
        self.fade_in_total = 0.0;
        self.pending_switch = false;
        self.pos.store(0, Ordering::Relaxed);
        self.seek_pending.store(-1, Ordering::Relaxed);
        self.set_playing(false);
        self.ended = true;
    }

    fn load_path(
        &mut self,
        path: &Path,
        duration_hint_ms: i64,
        sink: &mut Option<MixerDeviceSink>,
        sink_error: Option<&str>,
        fade_in_ms: u32,
        keep_old: bool,
    ) {
        if sink.is_none() {
            let msg = match sink_error {
                Some(e) => format!("No audio output device: {e}"),
                None => "No audio output device".to_string(),
            };
            self.stop_current();
            self.pos.store(0, Ordering::Relaxed);
            self.emit(AudioEvent::Failed(msg));
            return;
        }

        let decoder = match open_decoder(path) {
            Ok(d) => d,
            Err(e) => {
                self.stop_current();
                self.pos.store(0, Ordering::Relaxed);
                self.emit(AudioEvent::Failed(e));
                return;
            }
        };
        self.load_decoder(decoder, duration_hint_ms, sink, sink_error, fade_in_ms, keep_old);
    }

    /// Move the output to another sample rate or buffer size without losing the end of the
    /// last track or the start of the next one.
    fn reopen_sink(&mut self, sink: &mut Option<MixerDeviceSink>, old_rate: u32, new_rate: u32) {
        if let Some(until) = self.tail_until.take() {
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
        }
        // Close the old stream first. The system can only change the rate of
        // the device once nothing uses it any more.
        *sink = None;
        *sink = open_sink(new_rate, self.buffer_ms);
        if sink.is_some() {
            // An empty sink plays silence.
            std::thread::sleep(RATE_CHANGE_SILENCE);
        } else {
            self.rejected_rates.push(new_rate);
            *sink = open_sink(old_rate, self.buffer_ms)
                .or_else(|| rodio::DeviceSinkBuilder::open_default_sink().ok());
        }
        self.sink_buffer_ms = self.buffer_ms;
        self.output_tail = output_tail(self.buffer_ms);
    }

    fn load_decoder<S>(
        &mut self,
        decoder: S,
        duration_hint_ms: i64,
        sink: &mut Option<MixerDeviceSink>,
        sink_error: Option<&str>,
        fade_in_ms: u32,
        keep_old: bool,
    )
    where
        S: Source + Send + 'static,
    {
        if sink.is_none() {
            let msg = match sink_error {
                Some(e) => format!("No audio output device: {e}"),
                None => "No audio output device".to_string(),
            };
            self.stop_current();
            self.pos.store(0, Ordering::Relaxed);
            self.emit(AudioEvent::Failed(msg));
            return;
        }
        let duration_ms = decoder
            .total_duration()
            .map(|d| d.as_millis() as i64)
            .unwrap_or(duration_hint_ms.max(0));
        let source_rate = decoder.sample_rate().get();

        let old_base = if self.pending_switch {
            self.cross_base_volume
        } else {
            self.volume
        };
        let old = if keep_old && self.playing {
            self.player.take()
        } else {
            self.player = None;
            self.fade_out = None;
            None
        };
        // Reconfigure the output sink to the track's native sample rate, or to
        // the one from the settings, when possible. During a crossfade the
        // outgoing player still needs the old sink, so in that case (and if the
        // device rejects the rate) ResampleSource handles the conversion.
        if old.is_none() && self.fade_out.is_none() {
            let current_rate = sink
                .as_ref()
                .map(|s| s.config().sample_rate().get())
                .unwrap_or(0);
            let wanted_rate = if self.fixed_rate > 0 { self.fixed_rate } else { source_rate };
            let new_rate = if self.rejected_rates.contains(&wanted_rate) { current_rate } else { wanted_rate };
            let new_buffer = sink.is_some() && self.sink_buffer_ms != self.buffer_ms;
            if new_rate != current_rate || new_buffer {
                self.reopen_sink(sink, current_rate, new_rate);
            }
        }
        if sink.is_none() {
            self.stop_current();
            self.emit(AudioEvent::Failed("No audio output device".to_string()));
            return;
        }
        if let Some(s) = sink.as_ref() {
            self.output_sample_rate = s.config().sample_rate().get();
            self.output_channels = s.config().channel_count().get();
        }
        let mixer = sink.as_ref().expect("sink checked above").mixer();
        let player = Player::connect_new(mixer);
        self.pending_switch = false;
        if let Some(old_player) = old {
            let total = (fade_in_ms as f32 / 1000.0).max(0.05);
            old_player.set_volume(old_base);
            self.fade_out = Some((old_player, old_base, 0.0, total));
        }
        if fade_in_ms > 0 {
            self.fade_in_total = (fade_in_ms as f32 / 1000.0).max(0.01);
            self.fade_in_remaining = self.fade_in_total;
            player.set_volume(0.0);
        } else {
            self.fade_in_total = 0.0;
            self.fade_in_remaining = 0.0;
            player.set_volume(self.volume);
        }
        let eq_src = EqSource::new(decoder, self.eq.clone());
        let ratio = semitone_ratio(self.pitch_semitones);
        let complex_active = self.pitch_algorithm == PitchAlgorithm::Complex
            && self.pitch_semitones != 0;
        let params = PitchParams::new(complex_active, ratio);
        let pitched = PitchShiftSource::new(eq_src, params.clone());
        let tracker = Arc::new(AtomicI64::new(0));
        let positioned = PositionSource::new(pitched, tracker.clone());
        let effective_rate = if self.pitch_algorithm == PitchAlgorithm::Complex {
            1.0
        } else {
            ratio
        };
        let rate = Arc::new(AtomicU32::new(effective_rate.to_bits()));
        let resampled = ResampleSource::new(
            positioned,
            self.output_sample_rate,
            self.output_channels,
            rate.clone(),
        );
        player.append(resampled);
        player.play();

        self.player = Some(player);
        self.player_pos = Some(tracker);
        self.player_rate = Some(rate);
        self.player_params = Some(params);
        self.ended = false;
        self.pos.store(0, Ordering::Relaxed);
        self.seek_pending.store(-1, Ordering::Relaxed);
        self.set_playing(true);
        self.emit(AudioEvent::Loaded { duration_ms });
    }

    fn handle(&mut self, cmd: Cmd, sink: &mut Option<MixerDeviceSink>, sink_error: Option<&str>) {
        match cmd {
            Cmd::PlayUrl {
                generation,
                url,
                headers,
                local_path,
                duration_hint_ms,
                fade_in_ms,
                keep_old,
            } => {
                if generation != self.desired_generation.load(Ordering::SeqCst) {
                    return;
                }
                self.current_generation = generation;
                if sink.is_none() {
                    // The device may be back.
                    *sink = rodio::DeviceSinkBuilder::open_default_sink().ok();
                }
                // Any previous stream watcher belongs to the outgoing player.
                self.stream_progress = None;
                // Every new track starts at its normal pitch. During a
                // crossfade the outgoing player keeps its own pitch state.
                self.pitch_semitones = 0;
                if !keep_old {
                    self.stop_current();
                    self.pos.store(0, Ordering::Relaxed);
                } else {
                    self.pending_switch = true;
                    self.cross_base_volume = self.volume;
                    self.pos.store(0, Ordering::Relaxed);
                }

                if let Some(path) = local_path.as_ref() {
                    if path.is_file() {
                        self.preloader.start_track(None);
                        self.load_path(path, duration_hint_ms, sink, sink_error, fade_in_ms, keep_old);
                        return;
                    }
                }

                if sink.is_none() {
                    let msg = match sink_error {
                        Some(e) => format!("No audio output device: {e}"),
                        None => "No audio output device".to_string(),
                    };
                    self.stop_current();
                    self.emit(AudioEvent::Failed(msg));
                    return;
                }

                let dest = stream_cache_path(&url);
                let preload = self.preloader.start_track(Some(&dest));
                if preload.is_none() && is_cached(&dest) {
                    set_last_played(&dest, SystemTime::now());
                    self.load_path(&dest, duration_hint_ms, sink, sink_error, fade_in_ms, keep_old);
                    return;
                }
                // A track that is still being preloaded plays from that download.
                let preloading = preload.is_some();
                let (progress, part_path) = preload.unwrap_or_else(|| {
                    let progress = Arc::new(StreamProgress::new());
                    self.preloader.wait_for(progress.clone());
                    (progress, part_path_for(&dest, generation))
                });
                let tx = self.cmd_tx.clone();
                let desired = self.desired_generation.clone();
                let generation_for_worker = generation;
                let spawned = std::thread::Builder::new()
                    .name("aura-audio-stream".to_string())
                    .spawn(move || {
                        let progress_dl = progress.clone();
                        let desired_dl = desired.clone();
                        let dest_dl = dest.clone();
                        let part_dl = part_path.clone();
                        let download = move || {
                            let outcome = catch_unwind(AssertUnwindSafe(|| {
                                stream_download_to_cache(
                                    &url,
                                    &headers,
                                    &dest_dl,
                                    &part_dl,
                                    &progress_dl,
                                    &desired_dl,
                                    generation_for_worker,
                                );
                            }));
                            if outcome.is_err() {
                                progress_dl.set_error("Audio stream failed unexpectedly".into());
                            }
                        };
                        let download_failed = !preloading
                            && std::thread::Builder::new()
                                .name("aura-audio-download".to_string())
                                .spawn(download)
                                .is_err();
                        if download_failed {
                            progress.set_error("Failed to start download".into());
                        } else if let Err(err) = wait_for_stream_ready(
                            &progress,
                            &desired,
                            generation_for_worker,
                            STREAM_START_TIMEOUT,
                        ) {
                            if desired.load(Ordering::SeqCst) == generation_for_worker
                                && progress.error().is_none()
                            {
                                progress.set_error(err);
                            }
                        }
                        let decoder = if desired.load(Ordering::SeqCst) != generation_for_worker {
                            Err("cancelled".into())
                        } else if let Some(err) = progress.error() {
                            Err(err)
                        } else {
                            let file = File::open(&part_path).or_else(|_| File::open(&dest));
                            match file {
                                Ok(file) => {
                                    let reader = ProgressiveReader::new(progress.clone(), file);
                                    open_decoder_progressive(reader)
                                }
                                Err(e) => Err(format!("Failed to open audio stream: {e}")),
                            }
                        };
                        let _ = tx.send(Cmd::StreamReady {
                            generation: generation_for_worker,
                            decoder,
                            duration_hint_ms,
                            fade_in_ms,
                            keep_old,
                            progress: progress.clone(),
                        });
                    });
                if let Err(e) = spawned {
                    self.emit(AudioEvent::Failed(format!("Failed to start stream: {e}")));
                }
            }
            Cmd::StreamReady {
                generation,
                decoder,
                duration_hint_ms,
                fade_in_ms,
                keep_old,
                progress,
            } => {
                if generation != self.current_generation
                    || generation != self.desired_generation.load(Ordering::SeqCst)
                {
                    return;
                }
                match decoder {
                    Ok(dec) => {
                        self.load_decoder(dec, duration_hint_ms, sink, sink_error, fade_in_ms, keep_old);
                        if self.player.is_some() {
                            self.stream_progress = Some(progress);
                        }
                    }
                    Err(e) => {
                        self.stop_current();
                        self.pos.store(0, Ordering::Relaxed);
                        self.emit(AudioEvent::StreamFailed(e));
                    }
                }
            }
            Cmd::Toggle => {
                if let Some(player) = &self.player {
                    if self.playing && !player.is_paused() {
                        player.pause();
                        self.sync_player_pos();
                        self.set_playing(false);
                    } else {
                        player.play();
                        self.set_playing(true);
                    }
                }
            }
            Cmd::Play => {
                if let Some(player) = &self.player {
                    if !self.playing {
                        player.play();
                        self.set_playing(true);
                    }
                }
            }
            Cmd::Pause => {
                if let Some(player) = &self.player {
                    if self.playing {
                        player.pause();
                        self.sync_player_pos();
                        self.set_playing(false);
                    }
                }
            }
            Cmd::Stop { generation } => {
                self.current_generation = generation;
                self.preloader.start_track(None);
                self.stop_current();
                self.pos.store(0, Ordering::Relaxed);
            }
            Cmd::SetVolume(v) => {
                let v = v.clamp(0.0, 1.0);
                let old_volume = self.volume;
                self.volume = v;
                if let Some(player) = &self.player {
                    if self.fade_in_remaining > 0.0 && self.fade_in_total > 0.0 {
                        let pos = (self.fade_in_total - self.fade_in_remaining) / self.fade_in_total;
                        player.set_volume(v * smoothstep01(pos));
                    } else {
                        player.set_volume(v);
                    }
                }
                if let Some((old, base, elapsed, total)) = self.fade_out.take() {
                    let new_base = if old_volume > 1.0e-6 {
                        base * (v / old_volume)
                    } else {
                        v
                    };
                    let e = if total > 0.0 {
                        smoothstep01((elapsed / total).clamp(0.0, 1.0))
                    } else {
                        1.0
                    };
                    old.set_volume(new_base * (1.0 - e));
                    self.fade_out = Some((old, new_base, elapsed, total));
                }
            }
            Cmd::Seek(ms) => {
                let ms = ms.max(0);
                let raw = Duration::from_secs_f64((ms as f64 / 1000.0).max(0.0));
                if let Some(player) = &self.player {
                    if player.try_seek(raw).is_ok() {
                        if let Some(tp) = &self.player_pos {
                            tp.store(ms, Ordering::Relaxed);
                        }
                        self.pos.store(ms, Ordering::Relaxed);
                    }
                }
                // Only clear the pending target if no newer seek replaced it.
                let _ = self.seek_pending.compare_exchange(
                    ms,
                    -1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
            Cmd::SetEq(gains) => {
                if let Ok(mut g) = self.eq.lock() { *g = gains; }
            }
            Cmd::SetOutputRate(rate) => self.fixed_rate = rate,
            Cmd::SetOutputBuffer(ms) => self.buffer_ms = ms,
            Cmd::SetPitch { algorithm, semitones } => {
                let semitones = semitones.clamp(-6, 6);
                self.pitch_algorithm = algorithm;
                self.pitch_semitones = semitones;
                // While a crossfade is still loading, the current player is
                // the outgoing track and must keep its pitch. The incoming
                // player picks up the new state when it is created.
                if !self.pending_switch {
                    let ratio = semitone_ratio(semitones);
                    let complex_active =
                        algorithm == PitchAlgorithm::Complex && semitones != 0;
                    if let Some(params) = &self.player_params {
                        params.set(complex_active, ratio);
                    }
                    if let Some(player_rate) = &self.player_rate {
                        let effective_rate = if algorithm == PitchAlgorithm::Complex {
                            1.0
                        } else {
                            ratio
                        };
                        player_rate.store(effective_rate.to_bits(), Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Called periodically from the audio thread to keep the shared position in
    /// sync and detect natural end-of-track.
    fn tick(&mut self) {
        let now = std::time::Instant::now();
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32().clamp(0.0, 0.25);
        self.last_tick = now;
        if self.pending_switch {
            // The UI already shows the incoming track at 0:00; do not let the
            // outgoing player update the shared progress while it is loading.
            self.pos.store(0, Ordering::Relaxed);
            return;
        }
        if dt > 0.0 {
            if self.fade_in_remaining > 0.0 {
                if self.playing {
                    self.fade_in_remaining = (self.fade_in_remaining - dt).max(0.0);
                }
                let frac = if self.fade_in_total > 0.0 {
                    1.0 - self.fade_in_remaining / self.fade_in_total
                } else {
                    1.0
                };
                let e = smoothstep01(frac);
                if let Some(p) = &self.player {
                    p.set_volume(self.volume * e);
                }
            }
            if let Some((old, base, elapsed, total)) = self.fade_out.take() {
                let elapsed = elapsed + dt;
                if elapsed >= total {
                    drop(old);
                } else {
                    let e = smoothstep01((elapsed / total).clamp(0.0, 1.0));
                    old.set_volume(base * (1.0 - e));
                    self.fade_out = Some((old, base, elapsed, total));
                }
            }
        }
        if self.player.is_none() {
            return;
        }
        let stream_error = self.stream_progress.as_ref().and_then(|p| p.error());
        if let Some(err) = stream_error {
            self.stream_progress = None;
            self.stop_current();
            self.pos.store(0, Ordering::Relaxed);
            self.emit(AudioEvent::StreamFailed(err));
            return;
        }
        self.sync_player_pos();
        let ended_now = self
            .player
            .as_ref()
            .is_some_and(|player| self.playing && !player.is_paused() && player.empty());
        if ended_now {
            if !self.ended {
                self.ended = true;
                self.tail_until = Some(Instant::now() + self.output_tail);
                self.set_playing(false);
                self.emit(AudioEvent::TrackEnded);
            }
            return;
        }
    }
}

/// Open the default output at a specific native track sample rate if the
/// device accepts that configuration. Returns None when unsupported so the
/// caller can keep the current sink and let ResampleSource convert.
fn open_sink(sample_rate: u32, buffer_ms: u32) -> Option<MixerDeviceSink> {
    let rate = std::num::NonZeroU32::new(sample_rate)?;
    let builder = || Some(rodio::DeviceSinkBuilder::from_default_device().ok()?.with_sample_rate(rate));
    // The device may not have room for a buffer this large.
    let mut frames = buffer_frames(sample_rate, buffer_ms);
    while frames >= MIN_BUFFER_FRAMES {
        let sink = builder()?.with_buffer_size(rodio::cpal::BufferSize::Fixed(frames)).open_stream();
        if let Ok(sink) = sink {
            return Some(sink);
        }
        frames /= 2;
    }
    builder()?.open_stream().ok()
}

fn audio_thread_main(cmd_rx: Receiver<Cmd>, mut state: ThreadState) {
    // Owned by the audio thread and kept alive for its entire lifetime;
    // dropping it would stop playback. Constructed inside the thread because
    // the underlying device stream is not `Send`.
    let (mut sink, sink_error) = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(sink) => (Some(sink), None),
        Err(e) => {
            let msg = format!("{e}");
            eprintln!("[audio] failed to open default audio device: {msg}");
            (None, Some(msg))
        }
    };
    if let Some(sink) = sink.as_ref() {
        state.output_sample_rate = sink.config().sample_rate().get();
        state.output_channels = sink.config().channel_count().get();
    }

    loop {
        match cmd_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(cmd) => {
                state.handle(cmd, &mut sink, sink_error.as_deref());
                // Drain any other queued commands promptly.
                while let Ok(cmd) = cmd_rx.try_recv() {
                    state.handle(cmd, &mut sink, sink_error.as_deref());
                }
                state.tick();
            }
            Err(RecvTimeoutError::Timeout) => {
                state.tick();
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Opens an audio file and builds a rodio decoder. Symphonia 0.5 rejects some
/// MP3s with an empty ID3v2.4 header ("out of bounds"), so strip valid ID3v2
/// tags explicitly and pass a format hint from the file extension.
fn open_decoder(path: &Path) -> Result<Decoder<File>, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open audio file: {e}"))?;
    let total_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut header = [0u8; 10];
    let mut skip: u64 = 0;
    if file.read_exact(&mut header).is_ok() && &header[0..3] == b"ID3" {
        let size = ((header[6] & 0x7f) as u64) << 21
            | ((header[7] & 0x7f) as u64) << 14
            | ((header[8] & 0x7f) as u64) << 7
            | ((header[9] & 0x7f) as u64);
        let mut tag_len = 10 + size;
        if header[5] & 0x10 != 0 { tag_len += 10; } // footer present
        skip = tag_len.min(total_len);
    }
    file.seek(SeekFrom::Start(skip))
        .map_err(|e| format!("Failed to decode audio: {e}"))?;
    let mut magic = [0u8; 12];
    let magic_len = file.read(&mut magic).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(skip));
    let magic_hint = if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        Some("flac")
    } else if magic_len >= 4 && &magic[0..4] == b"RIFF" {
        Some("wav")
    } else if magic_len >= 4 && &magic[0..4] == b"OggS" {
        Some("ogg")
    } else if magic_len >= 8 && &magic[4..8] == b"ftyp" {
        Some("mp4")
    } else if magic_len >= 2 && magic[0] == 0xFF && (magic[1] & 0xE0) == 0xE0 {
        Some("mp3")
    } else { None };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let ext_hint = match ext.as_str() {
        "mp3" | "mp2" | "mp1" => Some("mp3"),
        "flac" => Some("flac"),
        "wav" | "wave" => Some("wav"),
        "ogg" | "oga" => Some("ogg"),
        "m4a" | "mp4" => Some("mp4"),
        _ => None,
    };
    let hint = magic_hint.or(ext_hint);
    let mut builder = Decoder::builder()
        .with_data(file)
        .with_byte_len(total_len.saturating_sub(skip))
        .with_seekable(true);
    if let Some(h) = hint {
        builder = builder.with_hint(h);
    }
    builder.build().map_err(|e| format!("Failed to decode audio: {e}"))
}

fn stream_cache_path(url: &str) -> PathBuf {
    // The Subsonic stream URL carries a fresh random auth salt/token on every
    // request. Strip those from the cache key so repeated plays (and restarts)
    // reuse the cached audio instead of downloading it again.
    let mut key = url.to_string();
    let mut ext = "bin".to_string();
    if let Ok(parsed) = reqwest::Url::parse(url) {
        let mut params: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| !matches!(k.as_ref(), "u" | "t" | "s" | "apiKey"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        params.sort();
        let mut normalized = format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or(""),
            parsed.path()
        );
        if let Some(port) = parsed.port() {
            normalized.push_str(&format!(":{port}"));
        }
        if !params.is_empty() {
            let qs: Vec<String> = params
                .into_iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect();
            normalized.push('?');
            normalized.push_str(&qs.join("&"));
        }
        key = normalized;
    }
    let hash = format!("{:x}", md5::compute(key.as_bytes()));

    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    if let Some(segment) = without_query.rsplit('/').next() {
        if let Some((_, candidate)) = segment.rsplit_once('.') {
            let valid = !candidate.is_empty()
                && candidate.len() <= 5
                && candidate.chars().all(|c| c.is_ascii_alphanumeric());
            if valid {
                ext = candidate.to_ascii_lowercase();
            }
        }
    }

    std::env::temp_dir().join(format!("{STREAM_CACHE_PREFIX}{hash}.{ext}"))
}

fn part_path_for(dest: &Path, generation: u64) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("aurora-egui-stream"));
    name.push(format!(".{generation}.part"));
    dest.with_file_name(name)
}

const STREAM_CACHE_PREFIX: &str = "aurora-egui-stream-";
/// Unfinished downloads that are this old were left behind by a crash.
const STALE_PART_AGE: Duration = Duration::from_secs(24 * 60 * 60);

struct CachedStream {
    path: PathBuf,
    size: u64,
    /// The modification time. Tracks that were only preloaded have the epoch.
    last_played: SystemTime,
}

fn set_last_played(path: &Path, time: SystemTime) {
    // Windows needs write access for this.
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(time);
    }
}

/// The tracks in the stream cache and the unfinished downloads next to them.
fn cached_streams(dir: &Path) -> (Vec<CachedStream>, Vec<CachedStream>) {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(STREAM_CACHE_PREFIX))
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let last_played = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            Some(CachedStream { path: e.path(), size: meta.len(), last_played })
        })
        .partition(|s| s.path.extension().is_none_or(|e| e != "part"))
}

/// Size of the streamed audio that is kept on disk.
pub fn stream_cache_size() -> u64 {
    cached_streams(&std::env::temp_dir()).0.iter().map(|s| s.size).sum()
}

/// What to remove to get below `limit`, longest unplayed first.
fn streams_over_limit(mut streams: Vec<CachedStream>, limit: u64) -> impl Iterator<Item = CachedStream> {
    streams.sort_by_key(|s| s.last_played);
    let mut total: u64 = streams.iter().map(|s| s.size).sum();
    streams.into_iter().take_while(move |s| {
        let over = total > limit;
        total = total.saturating_sub(s.size);
        over
    })
}

fn is_cached(dest: &Path) -> bool {
    std::fs::metadata(dest).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// A track that is likely to be played soon.
#[derive(Clone, Debug)]
pub struct PreloadTrack {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Fills the stream cache with the tracks that come next, one at a time.
#[derive(Default)]
struct Preloader {
    state: Mutex<PreloadState>,
    cv: Condvar,
}

#[derive(Default)]
struct PreloadState {
    wanted: VecDeque<PreloadTrack>,
    active: Option<ActivePreload>,
    /// The stream being played. It gets the whole connection until complete.
    playing: Option<Arc<StreamProgress>>,
    count: u32,
    /// Cache paths of the current track and of the ones to preload. They stay
    /// in the cache whatever its limit is.
    current: Option<PathBuf>,
    upcoming: Vec<PathBuf>,
    limit: Option<u64>,
    prune: bool,
}

enum CacheJob {
    Prune(u64),
    Preload(PreloadTrack, ActivePreload),
}

#[derive(Clone)]
struct ActivePreload {
    dest: PathBuf,
    part_path: PathBuf,
    progress: Arc<StreamProgress>,
    /// `PRELOAD_LIVE` until the download is cancelled.
    live: Arc<AtomicU64>,
}

const PRELOAD_LIVE: u64 = 1;
const PRELOAD_POLL: Duration = Duration::from_millis(250);

impl Preloader {
    fn lock(&self) -> std::sync::MutexGuard<'_, PreloadState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, tracks: Vec<PreloadTrack>) {
        let upcoming: Vec<PathBuf> = tracks.iter().map(|t| stream_cache_path(&t.url)).collect();
        let mut st = self.lock();
        if let Some(active) = &st.active {
            if !st.is_playing(active) && !upcoming.contains(&active.dest) {
                active.live.store(0, Ordering::SeqCst);
            }
        }
        st.upcoming = upcoming;
        st.wanted = tracks.into();
        drop(st);
        self.cv.notify_all();
    }

    /// Call when playback moves to another track, with its cache path if it is
    /// streamed. Returns the download to play from if that track is being
    /// preloaded. Any other preload is dropped until the next `set`.
    fn start_track(&self, dest: Option<&Path>) -> Option<(Arc<StreamProgress>, PathBuf)> {
        let mut st = self.lock();
        st.wanted.clear();
        st.upcoming.clear();
        st.current = dest.map(Path::to_path_buf);
        st.playing = None;
        let active = st.active.clone()?;
        let usable = dest == Some(active.dest.as_path())
            && active.live.load(Ordering::SeqCst) == PRELOAD_LIVE
            && !active.progress.has_error();
        if !usable {
            active.live.store(0, Ordering::SeqCst);
            return None;
        }
        st.playing = Some(active.progress.clone());
        Some((active.progress, active.part_path))
    }

    fn wait_for(&self, playing: Arc<StreamProgress>) {
        self.lock().playing = Some(playing);
        self.cv.notify_all();
    }

    fn set_limit(&self, bytes: u64) {
        let mut st = self.lock();
        if st.limit == Some(bytes) {
            return;
        }
        st.limit = Some(bytes);
        st.prune = true;
        drop(st);
        self.cv.notify_all();
    }

    fn prune(&self, limit: u64) {
        self.prune_dir(&std::env::temp_dir(), limit);
    }

    fn prune_dir(&self, dir: &Path, limit: u64) {
        let (streams, parts) = cached_streams(dir);
        for part in parts {
            if part.last_played.elapsed().is_ok_and(|age| age > STALE_PART_AGE) {
                let _ = std::fs::remove_file(part.path);
            }
        }
        // Locked, so that playback can't move to a track while it is removed.
        let st = self.lock();
        let kept = |s: &CachedStream| st.current.as_ref() == Some(&s.path) || st.upcoming.contains(&s.path);
        let (kept, removable): (Vec<_>, Vec<_>) = streams.into_iter().partition(kept);
        let kept: u64 = kept.iter().map(|s| s.size).sum();
        for stream in streams_over_limit(removable, limit.saturating_sub(kept)) {
            let _ = std::fs::remove_file(stream.path);
        }
    }

    fn next(&self) -> CacheJob {
        let mut st = self.lock();
        loop {
            if st.playing.as_ref().is_some_and(|p| p.is_complete()) {
                st.playing = None;
                st.prune = true;
            }
            if std::mem::take(&mut st.prune) {
                if let Some(limit) = st.limit {
                    return CacheJob::Prune(limit);
                }
            }
            if st.playing.is_none() {
                while let Some(track) = st.wanted.pop_front() {
                    let dest = stream_cache_path(&track.url);
                    if is_cached(&dest) {
                        continue;
                    }
                    st.count = st.count.wrapping_add(1);
                    let unique = (std::process::id() as u64) << 32 | st.count as u64;
                    let active = ActivePreload {
                        part_path: part_path_for(&dest, unique),
                        dest,
                        progress: Arc::new(StreamProgress::new()),
                        live: Arc::new(AtomicU64::new(PRELOAD_LIVE)),
                    };
                    st.active = Some(active.clone());
                    return CacheJob::Preload(track, active);
                }
            }
            st = if st.wanted.is_empty() && st.playing.is_none() {
                self.cv.wait(st).unwrap_or_else(|e| e.into_inner())
            } else {
                self.cv.wait_timeout(st, PRELOAD_POLL).unwrap_or_else(|e| e.into_inner()).0
            };
        }
    }

    fn run(&self) {
        loop {
            let (track, active) = match self.next() {
                CacheJob::Preload(track, active) => (track, active),
                CacheJob::Prune(limit) => {
                    self.prune(limit);
                    continue;
                }
            };
            // A track that fails here is streamed as usual when its turn comes.
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                stream_download_to_cache(
                    &track.url,
                    &track.headers,
                    &active.dest,
                    &active.part_path,
                    &active.progress,
                    &active.live,
                    PRELOAD_LIVE,
                );
            }));
            if outcome.is_err() {
                active.progress.set_error("Audio stream failed unexpectedly".into());
            }
            let mut st = self.lock();
            if !st.is_playing(&active) {
                set_last_played(&active.dest, SystemTime::UNIX_EPOCH);
            }
            st.active = None;
            st.prune = true;
        }
    }
}

impl PreloadState {
    fn is_playing(&self, active: &ActivePreload) -> bool {
        self.playing.as_ref().is_some_and(|p| Arc::ptr_eq(p, &active.progress))
    }
}

const START_BUFFER_BYTES: u64 = 256 * 1024;
/// Streaming HTTP is bounded per operation so a dead connection cannot stall
/// playback for minutes. Transient failures retry with backoff and resume
/// from the partially written cache file using HTTP Range when possible.
const STREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(12);
const STREAM_START_TIMEOUT: Duration = Duration::from_secs(35);
const STREAM_STALL_TIMEOUT: Duration = Duration::from_secs(20);
const STREAM_ATTEMPTS: u32 = 3;
const STREAM_RETRY_BASE: Duration = Duration::from_millis(400);
const STREAM_RETRY_MAX: Duration = Duration::from_secs(3);

fn is_retryable_stream_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429) || (500..=599).contains(&status)
}

fn stream_retry_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let ms = (STREAM_RETRY_BASE.as_millis() as u64).saturating_mul(1u64 << shift);
    Duration::from_millis(ms.min(STREAM_RETRY_MAX.as_millis() as u64))
}

fn sleep_unless_cancelled(desired: &AtomicU64, generation: u64, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if desired.load(Ordering::SeqCst) != generation {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

struct StreamState {
    downloaded: u64,
    total: Option<u64>,
    ready: bool,
    complete: bool,
    error: Option<String>,
}

struct StreamProgress {
    state: Mutex<StreamState>,
    cv: Condvar,
}

impl StreamProgress {
    fn new() -> Self {
        Self {
            state: Mutex::new(StreamState {
                downloaded: 0,
                total: None,
                ready: false,
                complete: false,
                error: None,
            }),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StreamState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn error(&self) -> Option<String> {
        self.lock().error.clone()
    }

    fn has_error(&self) -> bool {
        self.lock().error.is_some()
    }

    fn is_complete(&self) -> bool {
        self.lock().complete
    }

    fn set_error(&self, err: String) {
        {
            let mut st = self.lock();
            if st.error.is_none() {
                st.error = Some(err);
            }
            st.complete = true;
            st.ready = true;
        }
        self.cv.notify_all();
    }
}

fn wait_for_stream_ready(
    progress: &Arc<StreamProgress>,
    desired: &Arc<AtomicU64>,
    generation: u64,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut st = progress.lock();
    while !st.ready && !st.complete && st.error.is_none() {
        if desired.load(Ordering::SeqCst) != generation {
            return Err("cancelled".into());
        }
        let now = Instant::now();
        if now >= deadline {
            drop(st);
            let msg = "Audio stream timed out".to_string();
            progress.set_error(msg.clone());
            return Err(msg);
        }
        let wait = (deadline - now).min(Duration::from_millis(50));
        let (guard, _) = progress
            .cv
            .wait_timeout(st, wait)
            .unwrap_or_else(|e| e.into_inner());
        st = guard;
    }
    match &st.error {
        Some(err) => Err(err.clone()),
        None => Ok(()),
    }
}

/// A seekable view over a growing cache file. Reads block until the requested
/// bytes have been downloaded; once complete it behaves like a normal file.
struct ProgressiveReader {
    progress: Arc<StreamProgress>,
    file: File,
    pos: u64,
    file_pos: u64,
}

impl ProgressiveReader {
    fn new(progress: Arc<StreamProgress>, file: File) -> Self {
        Self {
            progress,
            file,
            pos: 0,
            file_pos: 0,
        }
    }

    fn total_len(&self) -> Option<u64> {
        self.progress.lock().total
    }
}

impl Read for ProgressiveReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let deadline = Instant::now() + STREAM_STALL_TIMEOUT;
        let mut st = self.progress.lock();
        loop {
            if let Some(err) = &st.error {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, err.clone()));
            }
            if self.pos < st.downloaded {
                let want = (st.downloaded - self.pos).min(buf.len() as u64) as usize;
                drop(st);
                if self.file_pos != self.pos {
                    self.file.seek(SeekFrom::Start(self.pos))?;
                    self.file_pos = self.pos;
                }
                let n = self.file.read(&mut buf[..want])?;
                if n == 0 {
                    return Ok(0);
                }
                self.pos += n as u64;
                self.file_pos += n as u64;
                return Ok(n);
            }
            if st.complete {
                return Ok(0);
            }
            let now = Instant::now();
            if now >= deadline {
                drop(st);
                let msg = "Audio stream stalled".to_string();
                self.progress.set_error(msg.clone());
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, msg));
            }
            let wait = (deadline - now).min(Duration::from_millis(100));
            let (guard, _) = self
                .progress
                .cv
                .wait_timeout(st, wait)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
}

impl Seek for ProgressiveReader {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let st = self.progress.lock();
        let len = st.total.unwrap_or(st.downloaded) as i128;
        let target = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => len + delta as i128,
        };
        if target < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        let target = target as u64;
        drop(st);
        self.pos = target;
        Ok(target)
    }
}

enum StreamDownloadError {
    Cancelled,
    Failed(String),
}

fn build_stream_request(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: &[(String, String)],
    range_from: Option<u64>,
) -> reqwest::blocking::RequestBuilder {
    let mut request = client.get(url);
    for (key, value) in headers {
        let name = reqwest::header::HeaderName::from_bytes(key.to_ascii_lowercase().as_bytes());
        let val = reqwest::header::HeaderValue::from_str(value);
        if let (Ok(name), Ok(val)) = (name, val) {
            request = request.header(name, val);
        }
    }
    if let Some(from) = range_from {
        request = request.header(reqwest::header::RANGE, format!("bytes={}-", from));
    }
    request
}

fn stream_download_to_cache(
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    part_path: &Path,
    progress: &Arc<StreamProgress>,
    desired: &Arc<AtomicU64>,
    generation: u64,
) {
    let result = stream_download_inner(
        url, headers, dest, part_path, progress, desired, generation,
    );
    match result {
        Ok(()) => {
            let mut st = progress.lock();
            st.complete = true;
            st.ready = true;
            drop(st);
            progress.cv.notify_all();
        }
        Err(StreamDownloadError::Cancelled) => {
            let _ = std::fs::remove_file(part_path);
            if progress.error().is_none() {
                progress.set_error("cancelled".into());
            }
        }
        Err(StreamDownloadError::Failed(e)) => {
            let _ = std::fs::remove_file(part_path);
            if progress.error().is_none() {
                progress.set_error(e);
            } else {
                progress.cv.notify_all();
            }
        }
    }
}

fn stream_download_inner(
    url: &str,
    headers: &[(String, String)],
    dest: &Path,
    part_path: &Path,
    progress: &Arc<StreamProgress>,
    desired: &Arc<AtomicU64>,
    generation: u64,
) -> Result<(), StreamDownloadError> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| StreamDownloadError::Failed(format!("Failed to create cache directory: {e}")))?;
    }
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(STREAM_CONNECT_TIMEOUT)
        .timeout(STREAM_IO_TIMEOUT)
        .build()
        .map_err(|e| StreamDownloadError::Failed(format!("Failed to build HTTP client: {e}")))?;
    let mut file = File::create(part_path)
        .map_err(|e| StreamDownloadError::Failed(format!("Failed to create cache file: {e}")))?;
    let mut downloaded: u64 = 0;
    let mut attempts_used: u32 = 0;
    let mut buf = [0u8; 64 * 1024];

    loop {
        if desired.load(Ordering::SeqCst) != generation {
            return Err(StreamDownloadError::Cancelled);
        }
        if progress.has_error() {
            return Err(StreamDownloadError::Cancelled);
        }
        let request = build_stream_request(
            &client,
            url,
            headers,
            (downloaded > 0).then_some(downloaded),
        );
        let mut response = match request.send() {
            Ok(resp) => resp,
            Err(e) => {
                if attempts_used + 1 < STREAM_ATTEMPTS {
                    let delay = stream_retry_delay(attempts_used);
                    attempts_used += 1;
                    if !sleep_unless_cancelled(desired, generation, delay) {
                        return Err(StreamDownloadError::Cancelled);
                    }
                    continue;
                }
                return Err(StreamDownloadError::Failed(format!("Download request failed: {e}")));
            }
        };
        let status = response.status();
        if status.as_u16() == 416 && downloaded > 0 {
            // The partial file already covers the whole remote object.
            let _ = file.flush();
            drop(file);
            if desired.load(Ordering::SeqCst) != generation {
                return Err(StreamDownloadError::Cancelled);
            }
            let _ = std::fs::rename(part_path, dest);
            return Ok(());
        }
        if !status.is_success() {
            if is_retryable_stream_status(status.as_u16())
                && attempts_used + 1 < STREAM_ATTEMPTS
            {
                let delay = stream_retry_delay(attempts_used);
                attempts_used += 1;
                if !sleep_unless_cancelled(desired, generation, delay) {
                    return Err(StreamDownloadError::Cancelled);
                }
                continue;
            }
            return Err(StreamDownloadError::Failed(format!(
                "Download failed with HTTP {}",
                status
            )));
        }
        // Subsonic servers report errors with HTTP 200. Don't cache one as audio.
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ["json", "xml", "html"].iter().any(|t| content_type.contains(t)) {
            return Err(StreamDownloadError::Failed(format!(
                "Server sent {content_type} instead of audio"
            )));
        }
        let resumed = downloaded > 0 && status.as_u16() == 206;
        if downloaded > 0 && !resumed {
            // The server ignored our Range request. Restarting from zero is
            // only safe before the decoder starts reading the shared file.
            let playing = progress.lock().ready;
            if playing {
                return Err(StreamDownloadError::Failed(
                    "Stream server ignored resume range".into(),
                ));
            }
            file = File::create(part_path).map_err(|e| {
                StreamDownloadError::Failed(format!("Failed to write audio data: {e}"))
            })?;
            downloaded = 0;
        }
        let total = response.content_length().map(|n| {
            if resumed {
                downloaded + n
            } else {
                n
            }
        });
        let expected_total = total;
        let start_buffer = total
            .map(|t| t.min(START_BUFFER_BYTES))
            .unwrap_or(START_BUFFER_BYTES);
        {
            let mut st = progress.lock();
            if st.error.is_some() {
                return Err(StreamDownloadError::Cancelled);
            }
            st.total = total;
            st.downloaded = downloaded;
            if !st.ready && downloaded >= start_buffer {
                st.ready = true;
            }
        }
        progress.cv.notify_all();

        let mut read_failed = None;
        loop {
            if desired.load(Ordering::SeqCst) != generation {
                return Err(StreamDownloadError::Cancelled);
            }
            if progress.has_error() {
                return Err(StreamDownloadError::Cancelled);
            }
            let n = match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    read_failed = Some(e);
                    break;
                }
            };
            if progress.has_error() {
                return Err(StreamDownloadError::Cancelled);
            }
            file.write_all(&buf[..n])
                .map_err(|e| StreamDownloadError::Failed(format!("Failed to write audio data: {e}")))?;
            downloaded += n as u64;
            {
                let mut st = progress.lock();
                if st.error.is_some() {
                    return Err(StreamDownloadError::Cancelled);
                }
                st.downloaded = downloaded;
                if !st.ready && st.downloaded >= start_buffer {
                    st.ready = true;
                }
            }
            progress.cv.notify_all();
        }
        if read_failed.is_none() {
            if let Some(expected) = expected_total {
                if downloaded < expected {
                    read_failed = Some(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("stream ended early ({downloaded}/{expected} bytes)"),
                    ));
                }
            }
        }
        if let Some(e) = read_failed {
            if attempts_used + 1 < STREAM_ATTEMPTS {
                let delay = stream_retry_delay(attempts_used);
                attempts_used += 1;
                if !sleep_unless_cancelled(desired, generation, delay) {
                    return Err(StreamDownloadError::Cancelled);
                }
                continue;
            }
            return Err(StreamDownloadError::Failed(format!(
                "Stream interrupted: {e}"
            )));
        }
        let _ = file.flush();
        drop(file);
        if desired.load(Ordering::SeqCst) != generation {
            return Err(StreamDownloadError::Cancelled);
        }
        if std::fs::rename(part_path, dest).is_err() {
            // Playback can still continue from the part file; caching just
            // misses for this track.
        }
        return Ok(());
    }
}

fn open_decoder_progressive(mut reader: ProgressiveReader) -> Result<Decoder<ProgressiveReader>, String> {
    let mut header = [0u8; 10];
    let mut skip: u64 = 0;
    match reader.read_exact(&mut header) {
        Ok(()) => {
            if &header[0..3] == b"ID3" {
                let size = ((header[6] & 0x7f) as u64) << 21
                    | ((header[7] & 0x7f) as u64) << 14
                    | ((header[8] & 0x7f) as u64) << 7
                    | ((header[9] & 0x7f) as u64);
                let mut tag_len = 10 + size;
                if header[5] & 0x10 != 0 {
                    tag_len += 10;
                }
                skip = tag_len;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
        Err(e) => return Err(format!("Failed to decode audio: {e}")),
    }
    reader
        .seek(SeekFrom::Start(skip))
        .map_err(|e| format!("Failed to decode audio: {e}"))?;
    let mut magic = [0u8; 12];
    let magic_len = reader.read(&mut magic).unwrap_or(0);
    let _ = reader.seek(SeekFrom::Start(skip));
    let hint = if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        Some("flac")
    } else if magic_len >= 4 && &magic[0..4] == b"RIFF" {
        Some("wav")
    } else if magic_len >= 4 && &magic[0..4] == b"OggS" {
        Some("ogg")
    } else if magic_len >= 8 && &magic[4..8] == b"ftyp" {
        Some("mp4")
    } else if magic_len >= 2 && magic[0] == 0xFF && (magic[1] & 0xE0) == 0xE0 {
        Some("mp3")
    } else {
        None
    };
    let total = reader.total_len();
    let mut builder = Decoder::builder()
        .with_data(reader)
        .with_seekable(true);
    if let Some(t) = total {
        builder = builder.with_byte_len(t.saturating_sub(skip));
    }
    if let Some(h) = hint {
        builder = builder.with_hint(h);
    }
    builder.build().map_err(|e| format!("Failed to decode audio: {e}"))
}

// ---------------------------------------------------------------------------
// Five-band peaking equalizer (ported from Go internal/audio/equalizer.go)
// ---------------------------------------------------------------------------

const EQ_FREQS: [f64; 5] = [60.0, 230.0, 910.0, 3600.0, 14000.0];

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64, b1: f64, b2: f64, a1: f64, a2: f64,
    z1: [f64; 2], z2: [f64; 2],
}

impl Biquad {
    fn set_peaking(&mut self, freq: f64, gain_db: f64, q: f64, sample_rate: f64) {
        if gain_db == 0.0 || sample_rate <= 0.0 {
            self.b0 = 1.0; self.b1 = 0.0; self.b2 = 0.0; self.a1 = 0.0; self.a2 = 0.0;
            return;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha / a;
        self.b0 = (1.0 + alpha * a) / a0;
        self.b1 = (-2.0 * cos_w0) / a0;
        self.b2 = (1.0 - alpha * a) / a0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha / a) / a0;
    }
    fn reset(&mut self) { self.z1 = [0.0; 2]; self.z2 = [0.0; 2]; }
    fn process(&mut self, ch: usize, x: f64) -> f64 {
        let y = self.b0 * x + self.z1[ch];
        self.z1[ch] = self.b1 * x - self.a1 * y + self.z2[ch];
        self.z2[ch] = self.b2 * x - self.a2 * y;
        y
    }
}

/// Counts source samples consumed by the decoder, giving the track position in
/// original content time regardless of the player's varispeed rate.
struct PositionSource<I: Source> {
    input: I,
    pos: Arc<AtomicI64>,
    channels: usize,
    sample_rate: f64,
    chan_idx: usize,
    frames: u64,
    base_ms: f64,
}

impl<I: Source> PositionSource<I> {
    fn new(input: I, pos: Arc<AtomicI64>) -> Self {
        let channels = (input.channels().get() as usize).max(1);
        let sample_rate = (input.sample_rate().get() as f64).max(1.0);
        Self { input, pos, channels, sample_rate, chan_idx: 0, frames: 0, base_ms: 0.0 }
    }

    fn store_position(&self) {
        let ms = (self.base_ms + self.frames as f64 * 1000.0 / self.sample_rate).round() as i64;
        self.pos.store(ms, Ordering::Relaxed);
    }
}

impl<I: Source> Iterator for PositionSource<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        let v = self.input.next()?;
        self.chan_idx += 1;
        if self.chan_idx >= self.channels {
            self.chan_idx = 0;
            self.frames += 1;
            if self.frames % 64 == 0 {
                self.store_position();
            }
        }
        Some(v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.input.size_hint()
    }
}

impl<I: Source> Source for PositionSource<I> {
    fn current_span_len(&self) -> Option<usize> { self.input.current_span_len() }
    fn channels(&self) -> rodio::ChannelCount { self.input.channels() }
    fn sample_rate(&self) -> rodio::SampleRate { self.input.sample_rate() }
    fn total_duration(&self) -> Option<Duration> { self.input.total_duration() }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let r = self.input.try_seek(pos);
        if r.is_ok() {
            self.base_ms = pos.as_secs_f64() * 1000.0;
            self.chan_idx = 0;
            self.frames = 0;
            self.store_position();
        }
        r
    }
}

fn read_input_frame<I: Source>(input: &mut I, channels: usize, dst: &mut [f32]) -> bool {
    for ch in 0..channels {
        match input.next() {
            Some(sample) => dst[ch] = sample,
            None => return false,
        }
    }
    true
}

/// The sinc filter of the resampler, for one side. It passes 20 kHz at 44.1 kHz
/// and is down by 100 dB at half the sample rate.
const SINC_ZEROS: usize = 72;
const SINC_STEPS: usize = 512;
const SINC_CUTOFF: f64 = 0.955;
const SINC_KAISER_BETA: f64 = 10.0;

/// Samples of the filter, `SINC_STEPS` per input sample.
fn sinc_table() -> &'static [f32] {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let bessel = |x: f64| {
            let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
            while term > sum * 1.0e-12 {
                term *= (x / (2.0 * k)).powi(2);
                sum += term;
                k += 1.0;
            }
            sum
        };
        let len = SINC_ZEROS * SINC_STEPS;
        let mut table: Vec<f32> = (0..=len)
            .map(|i| {
                let x = std::f64::consts::PI * SINC_CUTOFF * i as f64 / SINC_STEPS as f64;
                let sinc = if i == 0 { 1.0 } else { x.sin() / x };
                let window = bessel(SINC_KAISER_BETA * (1.0 - (i as f64 / len as f64).powi(2)).sqrt())
                    / bessel(SINC_KAISER_BETA);
                (SINC_CUTOFF * sinc * window) as f32
            })
            .collect();
        table.push(0.0);
        table
    })
}

/// The filter for one conversion, for `SINC_STEPS` positions between two input
/// samples. Positions between those are interpolated.
struct SincFilter {
    /// How many input samples it takes on either side.
    half: usize,
    rows: Vec<f32>,
}

impl SincFilter {
    /// `step` is how many input samples there are for one of the output.
    fn new(step: f64, max_half: usize) -> Self {
        // When there are fewer output than input samples, the filter also has
        // to remove what the output can't hold.
        let scale = (1.0 / step).min(1.0);
        let half = ((SINC_ZEROS as f64 / scale).ceil() as usize).min(max_half);
        let table = sinc_table();
        let mut rows = Vec::with_capacity((SINC_STEPS + 1) * 2 * half);
        for row in 0..=SINC_STEPS {
            let pos = row as f64 / SINC_STEPS as f64;
            rows.extend((0..2 * half).map(|i| {
                let distance = (i as f64 - (half - 1) as f64 - pos).abs();
                let at = distance * scale * SINC_STEPS as f64;
                let index = at as usize;
                if index + 1 >= table.len() {
                    return 0.0;
                }
                let (a, b) = (table[index], table[index + 1]);
                (a + (b - a) * (at - index as f64) as f32) * scale as f32
            }));
        }
        Self { half, rows }
    }

    /// The value at `pos` past the middle of `input`, from 0 to 1.
    fn apply(&self, input: &[f32], pos: f64) -> f32 {
        const LANES: usize = 8;
        let taps = 2 * self.half;
        let at = pos * SINC_STEPS as f64;
        let row = (at as usize).min(SINC_STEPS - 1);
        let mix = (at - row as f64) as f32;
        let (a, b) = self.rows[row * taps..(row + 2) * taps].split_at(taps);
        let input = &input[..taps];
        // Separate sums, so that the compiler can use vector instructions.
        let mut sums = [0.0f32; LANES];
        let chunks = input.chunks_exact(LANES).zip(a.chunks_exact(LANES)).zip(b.chunks_exact(LANES));
        for ((x, a), b) in chunks {
            for i in 0..LANES {
                sums[i] += x[i] * (a[i] + (b[i] - a[i]) * mix);
            }
        }
        let rest = taps - taps % LANES;
        let rest: f32 = (rest..taps).map(|i| input[i] * (a[i] + (b[i] - a[i]) * mix)).sum();
        sums.iter().sum::<f32>() + rest
    }
}

/// Converts decoded audio to the output device sample rate/channels and
/// applies playback-rate (pitch) changes. Samples pass through unchanged if
/// there is nothing to convert.
///
/// Doing this inside the playback source rather than leaving it to rodio's
/// mixer is important: the mixer restarts its sample-rate converter at every
/// reported source span (decoder packet) boundary, which introduces an audible
/// discontinuity/click on every boundary whenever the file rate differs from
/// the output device rate (e.g. 44.1 kHz files on a 48 kHz device).
struct ResampleSource<I: Source> {
    input: I,
    in_channels: usize,
    out_channels: usize,
    in_rate: f64,
    out_rate: f64,
    rate: Arc<AtomicU32>,
    /// The input around the current frame, for each channel.
    input_channels: Vec<Vec<f32>>,
    /// How many frames that is, without the silence added at the end.
    frames: usize,
    read_frame: Vec<f32>,
    /// The input frame at or before the current position, and how far it is
    /// past that one.
    center: usize,
    pos: f64,
    /// How many frames to keep before the center.
    history: usize,
    filter: SincFilter,
    out_frame: Vec<f32>,
    out_ch: usize,
    step: f64,
    input_ended: bool,
}

impl<I: Source> ResampleSource<I> {
    fn new(input: I, out_sample_rate: u32, out_channels: u16, rate: Arc<AtomicU32>) -> Self {
        let in_channels = (input.channels().get() as usize).max(1);
        let out_channels = (out_channels as usize).max(1);
        let in_rate = (input.sample_rate().get() as f64).max(1.0);
        let out_rate = (out_sample_rate.max(1)) as f64;
        let step = in_rate / out_rate;
        // The filter gets longer with the step. 6 semitones up is 1.42 times.
        let history = (SINC_ZEROS as f64 * (step * 1.42).max(1.0)).ceil() as usize + 1;
        let mut source = Self {
            input,
            in_channels,
            out_channels,
            in_rate,
            out_rate,
            rate,
            input_channels: vec![Vec::new(); in_channels],
            frames: 0,
            read_frame: vec![0.0; in_channels],
            center: 0,
            pos: 0.0,
            history,
            filter: SincFilter::new(step, history),
            out_frame: vec![0.0; out_channels],
            out_ch: 0,
            step,
            input_ended: false,
        };
        source.reset_state();
        source
    }

    fn reset_state(&mut self) {
        for channel in &mut self.input_channels {
            channel.clear();
            channel.resize(self.history, 0.0);
        }
        self.frames = self.history;
        self.center = self.history;
        self.pos = 0.0;
        self.out_frame.fill(0.0);
        self.out_ch = 0;
        self.input_ended = false;
    }

    /// Read input until there are `count` frames, or silence for them.
    fn read_until(&mut self, count: usize) {
        while self.frames < count && !self.input_ended {
            if read_input_frame(&mut self.input, self.in_channels, &mut self.read_frame) {
                for (channel, sample) in self.input_channels.iter_mut().zip(&self.read_frame) {
                    channel.push(*sample);
                }
                self.frames += 1;
            } else {
                self.input_ended = true;
            }
        }
        if self.input_ended {
            for channel in &mut self.input_channels {
                if channel.len() < count {
                    channel.resize(count, 0.0);
                }
            }
        }
    }

    fn prepare_frame(&mut self) -> bool {
        let whole = self.pos.floor();
        self.center += whole as usize;
        self.pos -= whole;
        // Drop old frames now and then, not for every frame.
        if self.center > self.history + 4096 && self.center <= self.frames {
            let drop = self.center - self.history;
            for channel in &mut self.input_channels {
                channel.drain(..drop);
            }
            self.center -= drop;
            self.frames -= drop;
        }
        let speed = f32::from_bits(self.rate.load(Ordering::Relaxed)).clamp(0.25, 4.0) as f64;
        let step = self.in_rate * speed / self.out_rate;
        if step != self.step {
            self.step = step;
            self.filter = SincFilter::new(step, self.history);
        }
        let half = self.filter.half;
        self.read_until(self.center + half + 1);
        if self.center >= self.frames {
            return false;
        }
        let unchanged = self.step == 1.0 && self.pos == 0.0;
        let first = self.center + 1 - half;
        for ch in 0..self.out_channels {
            self.out_frame[ch] = if self.in_channels == 1 && ch > 0 {
                self.out_frame[0]
            } else if let Some(channel) = self.input_channels.get(ch) {
                if unchanged {
                    channel[self.center]
                } else {
                    self.filter.apply(&channel[first..first + 2 * half], self.pos)
                }
            } else {
                0.0
            };
        }
        true
    }
}

impl<I: Source> Iterator for ResampleSource<I> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.out_ch == 0 && !self.prepare_frame() {
            return None;
        }
        let sample = self.out_frame[self.out_ch];
        self.out_ch += 1;
        if self.out_ch >= self.out_channels {
            self.out_ch = 0;
            self.pos += self.step;
        }
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, None)
    }
}

impl<I: Source> Source for ResampleSource<I> {
    fn current_span_len(&self) -> Option<usize> { None }
    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZeroU16::new(self.out_channels as u16).expect("valid channel count")
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZeroU32::new(self.out_rate as u32).expect("valid sample rate")
    }
    fn total_duration(&self) -> Option<Duration> {
        let speed = f32::from_bits(self.rate.load(Ordering::Relaxed))
            .clamp(0.25, 4.0)
            .max(0.01);
        self.input.total_duration().map(|d| d.div_f32(speed))
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let result = self.input.try_seek(pos);
        if result.is_ok() {
            self.reset_state();
        }
        result
    }
}

struct EqSource<I: Source> {
    input: I,
    gains: Arc<Mutex<[f64; 5]>>,
    current: [f64; 5],
    bands: [Biquad; 5],
    flat: bool,
    channels: usize,
    chan: usize,
    sample_rate: f64,
    counter: u32,
}

impl<I: Source> EqSource<I> {
    fn new(input: I, gains: Arc<Mutex<[f64; 5]>>) -> Self {
        let channels = input.channels().get() as usize;
        let sr = input.sample_rate().get() as f64;
        let cur = gains.lock().map(|g| *g).unwrap_or([0.0; 5]);
        let mut s = Self { input, gains, current: [0.0; 5], bands: [Biquad::default(); 5], flat: true, channels, chan: 0, sample_rate: sr.max(1.0), counter: 0 };
        s.configure(cur);
        s
    }
    fn configure(&mut self, mut gains: [f64; 5]) {
        for g in gains.iter_mut() { *g = g.clamp(-12.0, 12.0); }
        if gains == self.current { return; }
        let was_flat = self.flat;
        self.current = gains;
        self.flat = gains.iter().all(|g| *g == 0.0);
        for i in 0..5 {
            self.bands[i].set_peaking(EQ_FREQS[i], gains[i], 1.0, self.sample_rate);
        }
        if was_flat {
            for b in self.bands.iter_mut() { b.reset(); }
        }
    }
}

impl<I: Source> Iterator for EqSource<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<Self::Item> {
        let v = self.input.next()?;
        self.counter = self.counter.wrapping_add(1);
        if self.counter & 0x3ff == 0 {
            // Never block the audio callback on the UI thread's EQ lock; if
            // it is busy, pick up the change on the next check a few ms later.
            let next = match self.gains.try_lock() {
                Ok(g) => Some(*g),
                Err(_) => None,
            };
            if let Some(g) = next {
                self.configure(g);
            }
        }
        if self.flat { return Some(v); }
        let ch = self.chan % self.channels;
        self.chan = self.chan.wrapping_add(1);
        let mut x = v as f64;
        if ch < 2 {
            for b in self.bands.iter_mut() { x = b.process(ch, x); }
        }
        Some(x as f32)
    }
    fn size_hint(&self) -> (usize, Option<usize>) { self.input.size_hint() }
}

impl<I: Source> Source for EqSource<I> {
    fn current_span_len(&self) -> Option<usize> { self.input.current_span_len() }
    fn channels(&self) -> rodio::ChannelCount { self.input.channels() }
    fn sample_rate(&self) -> rodio::SampleRate { self.input.sample_rate() }
    fn total_duration(&self) -> Option<Duration> { self.input.total_duration() }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let r = self.input.try_seek(pos);
        if r.is_ok() { for b in self.bands.iter_mut() { b.reset(); } }
        r
    }
}


fn semitone_ratio(semitones: i32) -> f32 {
    2.0_f32.powf(semitones.clamp(-6, 6) as f32 / 12.0)
}

// ---------------------------------------------------------------------------
// Complex pitch shifting
//
// A multi-resolution streaming STFT phase vocoder (time-stretch) followed by
// a cubic resampler (pitch shift). Low frequencies use a long window for bass
// detail and polyphony; highs use a short window to keep transients crisp.
// Both bands share stereo phase rotations, use identity phase locking and
// transient resets, and keep the track duration unchanged.
// ---------------------------------------------------------------------------

struct PitchParams {
    active: AtomicBool,
    ratio_bits: AtomicU32,
}

impl PitchParams {
    fn new(active: bool, ratio: f32) -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(active),
            ratio_bits: AtomicU32::new(ratio.to_bits()),
        })
    }
    fn set(&self, active: bool, ratio: f32) {
        self.ratio_bits.store(ratio.to_bits(), Ordering::Relaxed);
        self.active.store(active, Ordering::Release);
    }
    fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
    fn ratio(&self) -> f32 {
        f32::from_bits(self.ratio_bits.load(Ordering::Relaxed))
    }
}

struct FftPlan {
    n: usize,
    rev: Vec<usize>,
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl FftPlan {
    fn new(n: usize) -> Self {
        let bits = n.trailing_zeros();
        let mut rev = vec![0usize; n];
        for i in 1..n {
            rev[i] = (rev[i >> 1] >> 1) | ((i & 1) << (bits - 1));
        }
        let half = n / 2;
        let mut cos = Vec::with_capacity(half);
        let mut sin = Vec::with_capacity(half);
        for k in 0..half {
            let angle = std::f64::consts::TAU * k as f64 / n as f64;
            cos.push(angle.cos());
            sin.push(-angle.sin());
        }
        Self { n, rev, cos, sin }
    }

    fn run(&self, re: &mut [f64], im: &mut [f64], inverse: bool) {
        let n = self.n;
        for i in 0..n {
            let j = self.rev[i];
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2usize;
        while len <= n {
            let half = len / 2;
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let idx = k * step;
                    let wr = self.cos[idx];
                    let wi = if inverse { -self.sin[idx] } else { self.sin[idx] };
                    let i0 = start + k;
                    let i1 = i0 + half;
                    let tr = re[i1] * wr - im[i1] * wi;
                    let ti = re[i1] * wi + im[i1] * wr;
                    re[i1] = re[i0] - tr;
                    im[i1] = im[i0] - ti;
                    re[i0] += tr;
                    im[i0] += ti;
                }
            }
            len <<= 1;
        }
        if inverse {
            let scale = 1.0 / n as f64;
            for i in 0..n {
                re[i] *= scale;
                im[i] *= scale;
            }
        }
    }
}

fn wrap_phase(x: f64) -> f64 {
    let tau = std::f64::consts::TAU;
    let mut y = (x + std::f64::consts::PI) % tau;
    if y < 0.0 {
        y += tau;
    }
    y - std::f64::consts::PI
}

struct RingHistory {
    data: Vec<f32>,
    cap_frames: usize,
    channels: usize,
}

impl RingHistory {
    fn new(channels: usize, cap_frames: usize) -> Self {
        Self {
            data: vec![0.0; channels * cap_frames.max(1)],
            cap_frames: cap_frames.max(1),
            channels,
        }
    }
    fn write(&mut self, frame: u64, samples: &[f32]) {
        let base = (frame as usize % self.cap_frames) * self.channels;
        for ch in 0..self.channels {
            self.data[base + ch] = samples[ch];
        }
    }
    fn read(&self, frame: u64, out: &mut [f32]) {
        let base = (frame as usize % self.cap_frames) * self.channels;
        for ch in 0..self.channels {
            out[ch] = self.data[base + ch];
        }
    }
}

const PITCH_MIN_RATIO: f64 = 0.5;
const PITCH_MAX_RATIO: f64 = 2.0;

struct RawStore {
    ring: RingHistory,
    written: u64,
    eof: bool,
    total_input: u64,
}

impl RawStore {
    fn new(channels: usize, cap_frames: usize) -> Self {
        Self {
            ring: RingHistory::new(channels, cap_frames),
            written: 0,
            eof: false,
            total_input: 0,
        }
    }

    fn ensure<I: Source>(
        &mut self,
        needed: u64,
        input: &mut I,
        channels: usize,
        scratch: &mut [f32],
    ) {
        while self.written < needed && !self.eof {
            if read_input_frame(input, channels, scratch) {
                let idx = self.written;
                self.ring.write(idx, scratch);
                self.written += 1;
            } else {
                self.eof = true;
                self.total_input = self.written;
            }
        }
    }

    fn sample(&self, frame: i64, ch: usize) -> f64 {
        if frame < 0 {
            return 0.0;
        }
        let idx = frame as u64;
        if idx >= self.written || self.written - idx > self.ring.cap_frames as u64 {
            return 0.0;
        }
        let base = (idx as usize % self.ring.cap_frames) * self.ring.channels;
        self.ring.data[base + ch] as f64
    }
}

#[derive(Clone, Copy)]
enum BandKind {
    Low,
    High,
}

const CROSSOVER_LOW_HZ: f64 = 240.0;
const CROSSOVER_HIGH_HZ: f64 = 420.0;

struct BandProcessor {
    n: usize,
    hop: usize,
    half: i64,
    channels: usize,
    window: Vec<f64>,
    fft: FftPlan,
    gain: Vec<f64>,
    re: Vec<f64>,
    im: Vec<f64>,
    ref_re: Vec<f64>,
    ref_im: Vec<f64>,
    mag: Vec<Vec<f64>>,
    phase: Vec<Vec<f64>>,
    mag_sum: Vec<f64>,
    prev_mag_sum: Vec<f64>,
    peaks: Vec<usize>,
    peak_for_bin: Vec<usize>,
    ref_phase: Vec<f64>,
    prev_ref_phase: Vec<f64>,
    master_synth: Vec<f64>,
    rot: Vec<f64>,
    flux_avg: f64,
    phases_init: bool,
    transient_cooldown: u32,
    out_acc: Vec<Vec<f64>>,
    win_acc: Vec<f64>,
    syn_accum: f64,
    prev_syn_center: i64,
    last_syn_center: u64,
    has_frame: bool,
    finalized_upto: u64,
    fifo: VecDeque<f32>,
    fifo_start: u64,
    stretched_eof: bool,
    frames_processed: u64,
}

impl BandProcessor {
    fn new(channels: usize, sample_rate: f64, n: usize, kind: BandKind) -> Self {
        let n = n.max(256);
        let hop = n / 4;
        let half = (n / 2) as i64;
        let bins = n / 2 + 1;
        let window: Vec<f64> = (0..n)
            .map(|i| {
                let offset = i as f64 - (n / 2) as f64;
                0.5 + 0.5 * (std::f64::consts::TAU * offset / n as f64).cos()
            })
            .collect();
        let gain: Vec<f64> = (0..bins)
            .map(|k| {
                let freq = k as f64 * sample_rate / n as f64;
                let t = ((freq - CROSSOVER_LOW_HZ)
                    / (CROSSOVER_HIGH_HZ - CROSSOVER_LOW_HZ))
                    .clamp(0.0, 1.0);
                let low = 0.5 * (1.0 + (std::f64::consts::PI * t).cos());
                match kind {
                    BandKind::Low => low,
                    BandKind::High => 1.0 - low,
                }
            })
            .collect();
        Self {
            n,
            hop,
            half,
            channels,
            window,
            fft: FftPlan::new(n),
            gain,
            re: vec![0.0; n],
            im: vec![0.0; n],
            ref_re: vec![0.0; bins],
            ref_im: vec![0.0; bins],
            mag: vec![vec![0.0; bins]; channels],
            phase: vec![vec![0.0; bins]; channels],
            mag_sum: vec![0.0; bins],
            prev_mag_sum: vec![0.0; bins],
            peaks: Vec::with_capacity(128),
            peak_for_bin: vec![usize::MAX; bins],
            ref_phase: vec![0.0; bins],
            prev_ref_phase: vec![0.0; bins],
            master_synth: vec![0.0; bins],
            rot: vec![0.0; bins],
            flux_avg: 0.0,
            phases_init: false,
            transient_cooldown: 0,
            out_acc: vec![vec![0.0; n]; channels],
            win_acc: vec![0.0; n],
            syn_accum: 0.0,
            prev_syn_center: 0,
            last_syn_center: 0,
            has_frame: false,
            finalized_upto: 0,
            fifo: VecDeque::new(),
            fifo_start: 0,
            stretched_eof: false,
            frames_processed: 0,
        }
    }

    fn process_frame(&mut self, raw: &RawStore, cur_ratio: f64) -> bool {
        let n = self.n;
        let hop = self.hop;
        let half = self.half;
        let bins = n / 2 + 1;
        let center = self.frames_processed.saturating_mul(hop as u64) as i64;
        if raw.eof
            && (raw.total_input == 0
                || center - half >= raw.total_input as i64)
        {
            return false;
        }
        let syn_center = self.syn_accum.round() as i64;
        let hop_synth = (syn_center - self.prev_syn_center).max(0) as f64;

        self.ref_re.fill(0.0);
        self.ref_im.fill(0.0);
        for c in 0..self.channels {
            for i in 0..n {
                let global = center - half + i as i64;
                self.re[i] = raw.sample(global, c) * self.window[i];
                self.im[i] = 0.0;
            }
            self.fft.run(&mut self.re, &mut self.im, false);
            for k in 0..bins {
                let r = self.re[k];
                let im = self.im[k];
                self.mag[c][k] = r.hypot(im);
                self.phase[c][k] = im.atan2(r);
                self.ref_re[k] += r;
                self.ref_im[k] += im;
            }
        }

        for k in 0..bins {
            let mut sum = 0.0;
            for c in 0..self.channels {
                let m = self.mag[c][k];
                sum += m * m;
            }
            self.mag_sum[k] = sum.sqrt();
        }
        let mut energy = 0.0;
        let mut flux = 0.0;
        for k in 0..bins {
            let m = self.mag_sum[k];
            energy += m;
            flux += (m - self.prev_mag_sum[k]).max(0.0);
        }
        let transient = self.phases_init
            && self.transient_cooldown == 0
            && flux > self.flux_avg * 2.5
            && flux > energy * 0.12;
        if transient {
            self.transient_cooldown = 3;
        } else if self.transient_cooldown > 0 {
            self.transient_cooldown -= 1;
        }
        if !self.phases_init {
            self.flux_avg = flux;
        } else {
            self.flux_avg = self.flux_avg * 0.9 + flux * 0.1;
        }

        self.peaks.clear();
        let mut max_mag = 0.0_f64;
        for &m in &self.mag_sum {
            if m > max_mag {
                max_mag = m;
            }
        }
        if max_mag > 1.0e-9 {
            let threshold = max_mag * 1.0e-3;
            for k in 1..bins.saturating_sub(1) {
                let m = self.mag_sum[k];
                if m > threshold && m > self.mag_sum[k - 1] && m >= self.mag_sum[k + 1] {
                    self.peaks.push(k);
                }
            }
        }
        if self.peaks.is_empty() {
            self.peak_for_bin.fill(usize::MAX);
        } else {
            let mut pi = 0usize;
            let plen = self.peaks.len();
            for k in 0..bins {
                while pi + 1 < plen && k > (self.peaks[pi] + self.peaks[pi + 1]) / 2 {
                    pi += 1;
                }
                self.peak_for_bin[k] = self.peaks[pi];
            }
        }

        // One shared reference phase per bin keeps the phase relationship
        // between channels intact: every channel gets the same phase rotation,
        // so stereo content (especially centred bass) does not drift sideways.
        for k in 0..bins {
            let rm = self.ref_re[k].hypot(self.ref_im[k]);
            let mut sum_mags = 0.0;
            let mut max_c = 0usize;
            let mut max_mag = -1.0_f64;
            for c in 0..self.channels {
                let m = self.mag[c][k];
                sum_mags += m;
                if m > max_mag {
                    max_mag = m;
                    max_c = c;
                }
            }
            self.ref_phase[k] = if rm > sum_mags * 0.05 {
                self.ref_im[k].atan2(self.ref_re[k])
            } else {
                self.phase[max_c][k]
            };
        }

        self.rot.fill(0.0);
        if transient || !self.phases_init || self.peaks.is_empty() {
            self.master_synth.copy_from_slice(&self.ref_phase);
        } else {
            for pi in 0..self.peaks.len() {
                let p = self.peaks[pi];
                let expected_freq = std::f64::consts::TAU * p as f64 / n as f64;
                let expected = expected_freq * hop as f64;
                let delta = wrap_phase(
                    self.ref_phase[p] - self.prev_ref_phase[p] - expected,
                );
                let inst = expected_freq + delta / hop as f64;
                self.master_synth[p] =
                    wrap_phase(self.master_synth[p] + inst * hop_synth);
            }
            for k in 0..bins {
                let p = self.peak_for_bin[k];
                if p != usize::MAX {
                    self.rot[k] =
                        wrap_phase(self.master_synth[p] - self.ref_phase[p]);
                }
            }
            for k in 0..bins {
                self.master_synth[k] = wrap_phase(self.ref_phase[k] + self.rot[k]);
            }
        }

        for c in 0..self.channels {
            for k in 0..bins {
                let m = self.mag[c][k] * self.gain[k];
                let ph = self.phase[c][k] + self.rot[k];
                self.re[k] = m * ph.cos();
                self.im[k] = m * ph.sin();
            }
            self.im[0] = 0.0;
            self.im[n / 2] = 0.0;
            for k in 1..(n / 2) {
                let dst = n - k;
                self.re[dst] = self.re[k];
                self.im[dst] = -self.im[k];
            }
            self.fft.run(&mut self.re, &mut self.im, true);
            for i in 0..n {
                let pos = syn_center - half + i as i64;
                if pos < 0 {
                    continue;
                }
                let idx = ((pos as u64) as usize) & (n - 1);
                self.out_acc[c][idx] += self.re[i] * self.window[i];
            }
        }
        for i in 0..n {
            let pos = syn_center - half + i as i64;
            if pos < 0 {
                continue;
            }
            let idx = ((pos as u64) as usize) & (n - 1);
            let w = self.window[i];
            self.win_acc[idx] += w * w;
        }

        self.prev_mag_sum.copy_from_slice(&self.mag_sum);
        self.prev_ref_phase.copy_from_slice(&self.ref_phase);
        self.phases_init = true;

        let next_accum = self.syn_accum + cur_ratio * hop as f64;
        let next_center = next_accum.round() as i64;
        let boundary = next_center - half;
        if boundary > 0 {
            self.finalize_until(boundary as u64);
        }
        self.prev_syn_center = syn_center;
        self.last_syn_center = syn_center.max(0) as u64;
        self.has_frame = true;
        self.syn_accum = next_accum;
        self.frames_processed += 1;
        true
    }

    fn finalize_until(&mut self, pos: u64) {
        let n = self.n;
        while self.finalized_upto < pos {
            let idx = (self.finalized_upto as usize) & (n - 1);
            let denom = self.win_acc[idx];
            for c in 0..self.channels {
                let v = if denom > 1.0e-9 {
                    (self.out_acc[c][idx] / denom) as f32
                } else {
                    0.0
                };
                self.fifo.push_back(v);
                self.out_acc[c][idx] = 0.0;
            }
            self.win_acc[idx] = 0.0;
            self.finalized_upto += 1;
        }
    }

    fn finish_stretch(&mut self) {
        if self.stretched_eof {
            return;
        }
        if self.has_frame {
            let end = self.last_syn_center + (self.n / 2) as u64;
            self.finalize_until(end);
        }
        self.stretched_eof = true;
    }

    fn discard_before(&mut self, keep_from: u64) {
        while self.fifo_start < keep_from && self.fifo_start < self.finalized_upto {
            for _ in 0..self.channels {
                self.fifo.pop_front();
            }
            self.fifo_start += 1;
        }
    }

    fn sample(&self, idx: i64, ch: usize) -> f64 {
        if idx < 0 {
            return 0.0;
        }
        let idx = idx as u64;
        if idx < self.fifo_start || idx >= self.finalized_upto {
            return 0.0;
        }
        let rel = (idx - self.fifo_start) as usize;
        self.fifo
            .get(rel * self.channels + ch)
            .copied()
            .unwrap_or(0.0) as f64
    }
}

struct ComplexEngine {
    channels: usize,
    raw: RawStore,
    scratch: Vec<f32>,
    low: BandProcessor,
    high: BandProcessor,
    rpos: f64,
    cur_ratio: f64,
    ratio_alpha: f64,
    emitted_frames: u64,
    finished: bool,
}

impl ComplexEngine {
    fn new(channels: usize, sample_rate: f64, ratio: f64) -> Self {
        let sample_rate = sample_rate.max(1.0);
        let ratio = ratio.clamp(PITCH_MIN_RATIO, PITCH_MAX_RATIO);
        // Low band: long window for frequency resolution around bass notes and
        // chords. High band: short window to keep drums/transients crisp.
        let low_exp = (sample_rate * 0.17).log2().round().clamp(11.0, 14.0) as u32;
        let high_exp = (sample_rate * 0.04).log2().round().clamp(10.0, 12.0) as u32;
        let low_n = 1usize << low_exp;
        let high_n = (1usize << high_exp).min(low_n / 2);
        Self {
            channels,
            raw: RawStore::new(channels, low_n * 4),
            scratch: vec![0.0; channels],
            low: BandProcessor::new(channels, sample_rate, low_n, BandKind::Low),
            high: BandProcessor::new(channels, sample_rate, high_n, BandKind::High),
            rpos: 0.0,
            cur_ratio: ratio,
            ratio_alpha: 1.0 - (-1.0 / (sample_rate * 0.015)).exp(),
            emitted_frames: 0,
            finished: false,
        }
    }

    fn process_band_frame<I: Source>(&mut self, low_band: bool, input: &mut I) -> bool {
        let (n, hop, frames) = if low_band {
            (self.low.n, self.low.hop, self.low.frames_processed)
        } else {
            (self.high.n, self.high.hop, self.high.frames_processed)
        };
        let half = (n / 2) as i64;
        let center = frames.saturating_mul(hop as u64) as i64;
        let needed = (center + half).max(0) as u64;
        self.raw
            .ensure(needed, input, self.channels, &mut self.scratch);
        if self.raw.eof
            && (self.raw.total_input == 0
                || center - half >= self.raw.total_input as i64)
        {
            return false;
        }
        if low_band {
            self.low.process_frame(&self.raw, self.cur_ratio)
        } else {
            self.high.process_frame(&self.raw, self.cur_ratio)
        }
    }

    fn ensure_stretched<I: Source>(&mut self, low_band: bool, needed: u64, input: &mut I) {
        loop {
            let (finalized, eof) = if low_band {
                (self.low.finalized_upto, self.low.stretched_eof)
            } else {
                (self.high.finalized_upto, self.high.stretched_eof)
            };
            if finalized > needed || eof {
                break;
            }
            if !self.process_band_frame(low_band, input) {
                if low_band {
                    self.low.finish_stretch();
                } else {
                    self.high.finish_stretch();
                }
            }
        }
    }

    fn next_frame<I: Source>(
        &mut self,
        input: &mut I,
        params: &PitchParams,
        out: &mut [f32],
    ) -> bool {
        if self.finished {
            return false;
        }
        let target = (params.ratio() as f64).clamp(PITCH_MIN_RATIO, PITCH_MAX_RATIO);
        if target.is_finite() {
            self.cur_ratio += (target - self.cur_ratio) * self.ratio_alpha;
            if (target - self.cur_ratio).abs() < 1.0e-6 {
                self.cur_ratio = target;
            }
        }
        if !self.cur_ratio.is_finite() || self.cur_ratio <= 0.0 {
            self.cur_ratio = 1.0;
        }
        let p = self.rpos.floor() as i64;
        let frac = self.rpos - p as f64;
        let need = if p < 0 { 0 } else { (p + 2) as u64 };
        self.ensure_stretched(true, need, input);
        self.ensure_stretched(false, need, input);
        if self.raw.eof && self.emitted_frames >= self.raw.total_input {
            self.finished = true;
            return false;
        }
        if p >= 1 {
            let keep_from = (p - 1) as u64;
            self.low.discard_before(keep_from);
            self.high.discard_before(keep_from);
        }
        for c in 0..self.channels {
            let y1 = self.low.sample(p, c) + self.high.sample(p, c);
            let y0 = if p <= 0 {
                y1
            } else {
                self.low.sample(p - 1, c) + self.high.sample(p - 1, c)
            };
            let y2 = self.low.sample(p + 1, c) + self.high.sample(p + 1, c);
            let y3 = self.low.sample(p + 2, c) + self.high.sample(p + 2, c);
            let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
            let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
            let a2 = -0.5 * y0 + 0.5 * y2;
            let a3 = y1;
            out[c] = (((a0 * frac + a1) * frac + a2) * frac + a3) as f32;
        }
        self.rpos += self.cur_ratio;
        self.emitted_frames += 1;
        true
    }

    fn into_drain(self) -> (RingHistory, u64, u64) {
        let written = self.raw.written;
        let oldest_needed = written.saturating_sub(self.raw.ring.cap_frames as u64);
        debug_assert!(
            self.emitted_frames >= oldest_needed,
            "pitch history overrun: emitted {} raw {}",
            self.emitted_frames,
            written
        );
        (
            self.raw.ring,
            self.emitted_frames.max(oldest_needed),
            written,
        )
    }
}

enum PitchState {
    Bypass,
    Active(ComplexEngine),
    Draining {
        history: RingHistory,
        next_frame: u64,
        end_frame: u64,
    },
}

struct PitchShiftSource<I: Source> {
    input: I,
    channels: usize,
    sample_rate: u32,
    params: Arc<PitchParams>,
    state: PitchState,
    out_frame: Vec<f32>,
    out_ch: usize,
    ended: bool,
}

impl<I: Source> PitchShiftSource<I> {
    fn new(input: I, params: Arc<PitchParams>) -> Self {
        let channels = (input.channels().get() as usize).max(1);
        let sample_rate = input.sample_rate().get().max(1);
        Self {
            input,
            channels,
            sample_rate,
            params,
            state: PitchState::Bypass,
            out_frame: vec![0.0; channels],
            out_ch: 0,
            ended: false,
        }
    }

    fn fill_frame(&mut self) -> bool {
        if self.ended {
            return false;
        }
        loop {
            match std::mem::replace(&mut self.state, PitchState::Bypass) {
                PitchState::Active(mut engine) => {
                    if !self.params.active() {
                        let (history, next_frame, end_frame) = engine.into_drain();
                        if next_frame < end_frame {
                            self.state = PitchState::Draining {
                                history,
                                next_frame,
                                end_frame,
                            };
                        }
                        continue;
                    }
                    if engine.next_frame(&mut self.input, &self.params, &mut self.out_frame) {
                        self.state = PitchState::Active(engine);
                        return true;
                    }
                    self.ended = true;
                    return false;
                }
                PitchState::Draining {
                    history,
                    next_frame,
                    end_frame,
                } => {
                    if next_frame >= end_frame {
                        continue;
                    }
                    history.read(next_frame, &mut self.out_frame);
                    self.state = PitchState::Draining {
                        history,
                        next_frame: next_frame + 1,
                        end_frame,
                    };
                    return true;
                }
                PitchState::Bypass => {
                    if self.params.active() {
                        let engine = ComplexEngine::new(
                            self.channels,
                            self.sample_rate as f64,
                            self.params.ratio() as f64,
                        );
                        self.state = PitchState::Active(engine);
                        continue;
                    }
                    if read_input_frame(&mut self.input, self.channels, &mut self.out_frame) {
                        return true;
                    }
                    self.ended = true;
                    return false;
                }
            }
        }
    }
}

impl<I: Source> Iterator for PitchShiftSource<I> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.out_ch == 0 && !self.fill_frame() {
            return None;
        }
        let sample = self.out_frame[self.out_ch];
        self.out_ch += 1;
        if self.out_ch >= self.channels {
            self.out_ch = 0;
        }
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, None)
    }
}

impl<I: Source> Source for PitchShiftSource<I> {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZeroU16::new(self.channels as u16).expect("valid channel count")
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZeroU32::new(self.sample_rate).expect("valid sample rate")
    }
    fn total_duration(&self) -> Option<Duration> {
        self.input.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let result = self.input.try_seek(pos);
        if result.is_ok() {
            self.state = PitchState::Bypass;
            self.out_frame.fill(0.0);
            self.out_ch = 0;
            self.ended = false;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::source::UniformSourceIterator;
    use std::num::{NonZeroU16, NonZeroU32};

    struct SpanSine {
        rate: u32,
        frame: u64,
        total_frames: u64,
        span_samples: usize,
        ch: u8,
    }

    impl Iterator for SpanSine {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            if self.frame >= self.total_frames {
                return None;
            }
            let t = self.frame as f64 / self.rate as f64;
            let v = (t * 440.0 * std::f64::consts::TAU).sin() as f32 * 0.25;
            self.ch ^= 1;
            if self.ch == 0 {
                self.frame += 1;
            }
            Some(v)
        }
    }

    impl Source for SpanSine {
        fn current_span_len(&self) -> Option<usize> { Some(self.span_samples) }
        fn channels(&self) -> rodio::ChannelCount { NonZeroU16::new(2).unwrap() }
        fn sample_rate(&self) -> rodio::SampleRate { NonZeroU32::new(self.rate).unwrap() }
        fn total_duration(&self) -> Option<Duration> { None }
    }

    struct VecSource {
        data: Vec<f32>,
        index: usize,
        rate: u32,
    }

    impl Iterator for VecSource {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            let x = self.data.get(self.index).copied();
            if x.is_some() {
                self.index += 1;
            }
            x
        }
    }

    impl Source for VecSource {
        fn current_span_len(&self) -> Option<usize> { None }
        fn channels(&self) -> rodio::ChannelCount { NonZeroU16::new(2).unwrap() }
        fn sample_rate(&self) -> rodio::SampleRate { NonZeroU32::new(self.rate).unwrap() }
        fn total_duration(&self) -> Option<Duration> { None }
    }

    fn tone_amplitude(
        samples: &[f32],
        channels: usize,
        rate: u32,
        freq: f64,
        skip_s: f64,
        len_s: f64,
    ) -> f64 {
        let frames = samples.len() / channels;
        let skip = ((skip_s * rate as f64) as usize).min(frames);
        let count = ((len_s * rate as f64) as usize).min(frames - skip);
        let w = TAU_F64 * freq / rate as f64;
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        let mut window_sum = 0.0_f64;
        for i in 0..count {
            let win = 0.5 - 0.5 * (TAU_F64 * i as f64 / count as f64).cos();
            let x = samples[(skip + i) * channels] as f64 * win;
            re += x * (w * i as f64).cos();
            im += x * (w * i as f64).sin();
            window_sum += win;
        }
        re.hypot(im) * 2.0 / window_sum
    }

    #[test]
    fn resampling_is_continuous_across_decoder_spans() {
        let rate = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let source = SpanSine {
            rate: 44_100,
            frame: 0,
            total_frames: 44_100,
            span_samples: 2304, // 1152 stereo frames, like a typical MP3/AAC packet
            ch: 0,
        };
        let resampled = ResampleSource::new(source, 48_000, 2, rate);
        let mut output = UniformSourceIterator::new(
            resampled,
            NonZeroU16::new(2).unwrap(),
            NonZeroU32::new(48_000).unwrap(),
        );
        let samples: Vec<f32> = output.by_ref().collect();
        assert!(samples.len() >= 95_000, "resampled output too short: {}", samples.len());
        let mut max_d2 = 0.0f32;
        for frame in 1..(samples.len() / 2 - 1) {
            let d2 = (samples[2 * (frame + 1)] - 2.0 * samples[2 * frame] + samples[2 * (frame - 1)]).abs();
            max_d2 = max_d2.max(d2);
        }
        let natural = 0.25 * (TAU_F64 * 440.0 / 48_000.0).powi(2) as f32;
        assert!(
            max_d2 < natural * 3.0,
            "resampler introduced discontinuity: max second difference {max_d2:.5}, natural {natural:.5}"
        );
    }

    fn zero_cross_freq(samples: &[f32], channels: usize, rate: u32, skip_s: f64, len_s: f64) -> f64 {
        let frames = samples.len() / channels;
        let skip = ((skip_s * rate as f64) as usize).min(frames);
        let count = ((len_s * rate as f64) as usize).min(frames - skip);
        let mut crossings = 0usize;
        let mut prev = 0.0_f32;
        for i in skip..skip + count {
            let s = samples[i * channels];
            if prev <= 0.0 && s > 0.0 {
                crossings += 1;
            }
            prev = s;
        }
        crossings as f64 / (count as f64 / rate as f64)
    }

    #[test]
    fn complex_pitch_shift_preserves_duration_and_shifts_pitch() {
        let frames = 22_050u64; // 0.5 s
        for semitones in [6.0_f64, -6.0] {
            let input = SpanSine {
                rate: 44_100,
                frame: 0,
                total_frames: frames,
                span_samples: 2304,
                ch: 0,
            };
            let params = PitchParams::new(true, 2.0_f32.powf(semitones as f32 / 12.0));
            let output: Vec<f32> = PitchShiftSource::new(input, params).collect();
            assert_eq!(
                output.len() as u64,
                frames * 2,
                "complex mode must not change duration"
            );
            assert!(output.iter().all(|s| s.is_finite()));
            let peak = output.iter().fold(0.0_f32, |a, &s| a.max(s.abs()));
            assert!(peak > 0.08 && peak < 1.2, "unexpected output level: {peak}");
            let freq = zero_cross_freq(&output, 2, 44_100, 0.10, 0.30);
            let expected = 440.0 * 2.0_f64.powf(semitones / 12.0);
            assert!(
                (freq - expected).abs() / expected < 0.02,
                "expected ~{expected:.1} Hz, got {freq:.1} Hz"
            );
        }
    }

    #[test]
    fn pitch_source_bypass_is_transparent_and_mode_switch_keeps_duration() {
        let input = SpanSine {
            rate: 44_100,
            frame: 0,
            total_frames: 22_050,
            span_samples: 2304,
            ch: 0,
        };
        let params = PitchParams::new(false, 1.0);
        let bypass = PitchShiftSource::new(input, params);
        let samples: Vec<f32> = bypass.collect();
        assert_eq!(samples.len(), 22_050 * 2);

        let frames = 22_050u64;
        let params = PitchParams::new(true, 2.0_f32.powf(6.0 / 12.0));
        let mut source = PitchShiftSource::new(
            SpanSine {
                rate: 44_100,
                frame: 0,
                total_frames: frames,
                span_samples: 2304,
                ch: 0,
            },
            params.clone(),
        );
        let mut switched = Vec::new();
        for _ in 0..8_820 {
            switched.push(source.next().expect("complex output"));
        }
        params.set(false, 1.0);
        switched.extend(source.by_ref());
        assert_eq!(switched.len() as u64, frames * 2, "switching algorithms dropped audio");
        assert!(switched.iter().all(|s| s.is_finite()));
    }

    fn render_tones(tones: &[(f64, f64)], rate: u32, frames: u64) -> Vec<f32> {
        let mut input = Vec::with_capacity((frames * 2) as usize);
        for i in 0..frames {
            let t = i as f64 / rate as f64;
            let s: f64 = tones
                .iter()
                .map(|(freq, amp)| amp * (t * freq * TAU_F64).sin())
                .sum();
            input.push(s as f32);
            input.push(s as f32);
        }
        input
    }

    #[test]
    fn complex_pitch_shift_keeps_bass() {
        let rate = 44_100u32;
        let frames = 22_050u64; // 0.5 s
        for (freq, semitones) in [(41.2_f64, 3.0_f64), (41.2, -6.0), (55.0, -3.0), (55.0, 6.0)] {
            let input = render_tones(&[(freq, 0.25), (freq * 2.0, 0.125)], rate, frames);
            let params = PitchParams::new(true, 2.0_f32.powf(semitones as f32 / 12.0));
            let output: Vec<f32> = PitchShiftSource::new(
                VecSource { data: input.clone(), index: 0, rate },
                params,
            )
            .collect();
            assert_eq!(output.len(), input.len(), "bass shift changed duration");
            let expected = freq * 2.0_f64.powf(semitones / 12.0);
            let before = tone_amplitude(&input, 2, rate, freq, 0.10, 0.30);
            let after = tone_amplitude(&output, 2, rate, expected, 0.10, 0.30);
            let ratio = after / before;
            assert!(
                (0.85..=1.15).contains(&ratio),
                "bass fundamental {freq} Hz at {semitones:+.0} st dropped to {ratio:.2}x (expected {expected:.1} Hz)"
            );
        }

        // Overlapping low notes (bass + kick / low chord) must not cancel out.
        let chord = [41.2_f64, 55.0, 82.4, 440.0];
        for semitones in [3.0_f64, -6.0] {
            let tones: Vec<(f64, f64)> = chord.iter().map(|&f| (f, 0.12)).collect();
            let input = render_tones(&tones, rate, frames);
            let params = PitchParams::new(true, 2.0_f32.powf(semitones as f32 / 12.0));
            let output: Vec<f32> = PitchShiftSource::new(
                VecSource { data: input.clone(), index: 0, rate },
                params,
            )
            .collect();
            for freq in chord {
                let expected = freq * 2.0_f64.powf(semitones / 12.0);
                let before = tone_amplitude(&input, 2, rate, freq, 0.10, 0.30);
                let after = tone_amplitude(&output, 2, rate, expected, 0.10, 0.30);
                let ratio = after / before;
                assert!(
                    ratio >= 0.65,
                    "chord tone {freq} Hz at {semitones:+.0} st dropped to {ratio:.2}x"
                );
            }
        }
    }

    fn tone_phasor(samples: &[f32], channels: usize, rate: u32, freq: f64, ch: usize, skip_s: f64, len_s: f64) -> (f64, f64) {
        let frames = samples.len() / channels;
        let skip = ((skip_s * rate as f64) as usize).min(frames);
        let count = ((len_s * rate as f64) as usize).min(frames - skip);
        let w = TAU_F64 * freq / rate as f64;
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        let mut window_sum = 0.0_f64;
        for i in 0..count {
            let win = 0.5 - 0.5 * (TAU_F64 * i as f64 / count as f64).cos();
            let x = samples[(skip + i) * channels + ch] as f64 * win;
            re += x * (w * i as f64).cos();
            im += x * (w * i as f64).sin();
            window_sum += win;
        }
        (re.hypot(im) * 2.0 / window_sum, im.atan2(re))
    }

    #[test]
    fn complex_pitch_shift_preserves_stereo_image() {
        let rate = 44_100u32;
        let frames = 22_050u64;

        // Mono content must stay bit-for-bit centred instead of leaking to side.
        let mono = render_tones(&[(55.0, 0.25), (300.0, 0.12), (440.0, 0.12)], rate, frames);
        let params = PitchParams::new(true, 2.0_f32.powf(-3.0 / 12.0));
        let output: Vec<f32> = PitchShiftSource::new(
            VecSource { data: mono, index: 0, rate },
            params,
        )
        .collect();
        let max_diff = (0..frames as usize)
            .map(|i| (output[i * 2] - output[i * 2 + 1]).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_diff < 1.0e-5, "mono content leaked into the side channel: {max_diff}");

        // Stereo level and phase relationships survive the crossover bands.
        for freq in [55.0_f64, 300.0, 440.0] {
            let mut input = Vec::with_capacity((frames * 2) as usize);
            for i in 0..frames {
                let t = i as f64 / rate as f64;
                let l = 0.25 * (t * freq * TAU_F64).sin();
                let r = 0.20 * (t * freq * TAU_F64 + 0.7).sin();
                input.push(l as f32);
                input.push(r as f32);
            }
            let params = PitchParams::new(true, 2.0_f32.powf(6.0 / 12.0));
            let output: Vec<f32> = PitchShiftSource::new(
                VecSource { data: input.clone(), index: 0, rate },
                params,
            )
            .collect();
            let expected = freq * 2.0_f64.powf(6.0 / 12.0);
            let (in_l, in_pl) = tone_phasor(&input, 2, rate, freq, 0, 0.10, 0.30);
            let (in_r, in_pr) = tone_phasor(&input, 2, rate, freq, 1, 0.10, 0.30);
            let (out_l, out_pl) = tone_phasor(&output, 2, rate, expected, 0, 0.10, 0.30);
            let (out_r, out_pr) = tone_phasor(&output, 2, rate, expected, 1, 0.10, 0.30);
            let l_ratio = out_l / in_l;
            let r_ratio = out_r / in_r;
            assert!(
                (0.85..=1.15).contains(&l_ratio) && (0.85..=1.15).contains(&r_ratio),
                "tone {freq} Hz level changed: L {l_ratio:.2}x R {r_ratio:.2}x"
            );
            let dphi_in = in_pr - in_pl;
            let dphi_out = out_pr - out_pl;
            let diff = (dphi_out - dphi_in + std::f64::consts::PI)
                .rem_euclid(TAU_F64)
                - std::f64::consts::PI;
            assert!(
                diff.abs() < 0.08,
                "tone {freq} Hz stereo phase drifted by {diff:.3} rad"
            );
        }
    }

    const TAU_F64: f64 = std::f64::consts::TAU;

    #[test]
    fn stream_retry_backoff_is_exponential_and_bounded() {
        assert_eq!(stream_retry_delay(0), Duration::from_millis(400));
        assert_eq!(stream_retry_delay(1), Duration::from_millis(800));
        assert_eq!(stream_retry_delay(2), Duration::from_millis(1600));
        assert_eq!(stream_retry_delay(3), Duration::from_secs(3));
        for attempt in 0..32 {
            assert!(stream_retry_delay(attempt) <= STREAM_RETRY_MAX);
        }
    }

    #[test]
    fn stream_status_classification_retries_transient_only() {
        for status in [408, 425, 429, 500, 502, 503, 504] {
            assert!(is_retryable_stream_status(status), "status {status}");
        }
        for status in [400, 401, 403, 404, 416, 422] {
            assert!(!is_retryable_stream_status(status), "status {status}");
        }
    }

    #[test]
    fn cancelled_retry_sleep_wakes_promptly() {
        let desired = Arc::new(AtomicU64::new(2));
        let started = Instant::now();
        assert!(!sleep_unless_cancelled(&desired, 1, Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn stream_progress_error_and_cancellation_clear_waits() {
        let progress = Arc::new(StreamProgress::new());
        let desired = Arc::new(AtomicU64::new(7));
        // A stale generation does not block waiting for initial buffering.
        assert_eq!(
            wait_for_stream_ready(&progress, &desired, 6, Duration::from_secs(5)),
            Err("cancelled".into())
        );
        progress.set_error("boom".into());
        {
            let st = progress.lock();
            assert!(st.ready && st.complete);
            assert_eq!(st.error.as_deref(), Some("boom"));
        }
        // Errors wake blocked readers instead of hanging playback forever.
        let tmp = std::env::temp_dir().join(format!("aurora-stream-test-{}.bin", std::process::id()));
        let file = File::create(&tmp).unwrap();
        let mut reader = ProgressiveReader::new(progress.clone(), file);
        let mut buf = [0u8; 16];
        let err = reader.read(&mut buf).unwrap_err();
        assert!(err.to_string().contains("boom"));
        let _ = std::fs::remove_file(&tmp);
    }

    /// Serves 300 kB per request. Paths with "slow" stop after 280 kB until
    /// the returned flag is set, and "error" gets a Subsonic style error.
    fn stream_server() -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(AtomicBool::new(false));
        let (log, gate) = (requests.clone(), release.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let (log, gate) = (log.clone(), gate.clone());
                std::thread::spawn(move || {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    log.lock().unwrap().push(path.clone());
                    if path.contains("error") {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
                        return;
                    }
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 300000\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(&[7u8; 280_000]);
                    while path.contains("slow") && !gate.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let _ = stream.write_all(&[7u8; 20_000]);
                });
            }
        });
        (base, requests, release)
    }

    fn eventually(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn start_preloader() -> Arc<Preloader> {
        let preloader = Arc::new(Preloader::default());
        let worker = preloader.clone();
        std::thread::spawn(move || worker.run());
        preloader
    }

    fn track(base: &str, name: &str) -> PreloadTrack {
        PreloadTrack { url: format!("{base}/{name}"), headers: Vec::new() }
    }

    fn cached(track: &PreloadTrack) -> bool {
        std::fs::metadata(stream_cache_path(&track.url)).is_ok_and(|m| m.len() == 300_000)
    }

    #[test]
    fn preloads_in_order_after_the_playing_track() {
        let (base, requests, _) = stream_server();
        let tracks = [track(&base, "a"), track(&base, "error"), track(&base, "b")];
        let preloader = start_preloader();
        let playing = Arc::new(StreamProgress::new());
        preloader.start_track(Some(Path::new("elsewhere")));
        preloader.wait_for(playing.clone());
        preloader.set(tracks.to_vec());
        std::thread::sleep(PRELOAD_POLL * 2);
        assert!(requests.lock().unwrap().is_empty(), "competed with the playing track");
        playing.lock().complete = true;
        eventually("both tracks cached", || cached(&tracks[0]) && cached(&tracks[2]));
        assert_eq!(*requests.lock().unwrap(), ["/a", "/error", "/b"]);
        assert!(!is_cached(&stream_cache_path(&tracks[1].url)), "cached an error as audio");
        // Tracks that are already cached are not downloaded again.
        preloader.set(vec![tracks[0].clone(), track(&base, "c")]);
        eventually("third track cached", || cached(&track(&base, "c")));
        assert_eq!(requests.lock().unwrap().len(), 4);
        for name in ["a", "b", "c"] {
            let _ = std::fs::remove_file(stream_cache_path(&track(&base, name).url));
        }
    }

    #[test]
    fn plays_from_an_unfinished_preload() {
        let (base, requests, release) = stream_server();
        let slow = track(&base, "slow");
        let dest = stream_cache_path(&slow.url);
        let preloader = start_preloader();
        preloader.set(vec![slow.clone()]);
        eventually("preload started", || {
            preloader.lock().active.as_ref().is_some_and(|a| a.progress.lock().ready)
        });
        let (progress, part_path) = preloader.start_track(Some(&dest)).expect("preload to play from");
        // The list for the new track no longer has it. It must go on anyway.
        preloader.set(Vec::new());
        let mut reader = ProgressiveReader::new(progress, File::open(part_path).unwrap());
        let gate = release.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            gate.store(true, Ordering::SeqCst);
        });
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();
        assert_eq!(data.len(), 300_000);
        eventually("track cached", || cached(&slow));
        assert_eq!(*requests.lock().unwrap(), ["/slow"], "downloaded twice");
        let _ = std::fs::remove_file(dest);
    }

    #[test]
    fn drops_a_preload_that_is_no_longer_next() {
        let (base, _, release) = stream_server();
        let slow = track(&base, "slow");
        let preloader = start_preloader();
        preloader.set(vec![slow.clone()]);
        eventually("preload started", || {
            preloader.lock().active.as_ref().is_some_and(|a| a.progress.lock().ready)
        });
        let part_path = preloader.lock().active.as_ref().unwrap().part_path.clone();
        assert!(preloader.start_track(Some(Path::new("elsewhere"))).is_none());
        // Not usable any more, even if playback comes back to it.
        assert!(preloader.start_track(Some(&stream_cache_path(&slow.url))).is_none());
        release.store(true, Ordering::SeqCst);
        eventually("preload dropped", || preloader.lock().active.is_none());
        assert!(!part_path.exists());
        assert!(!is_cached(&stream_cache_path(&slow.url)));
    }

    #[test]
    fn removes_the_longest_unplayed_tracks_over_the_limit() {
        let dir = std::env::temp_dir().join(format!("aurora-prune-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let now = SystemTime::now();
        let file = |name: &str, last_played: SystemTime| {
            let path = dir.join(name);
            std::fs::write(&path, [0u8; 100]).unwrap();
            set_last_played(&path, last_played);
            path
        };
        let name = |n: &str| format!("{STREAM_CACHE_PREFIX}{n}.bin");
        // Created newest first, so the creation order can't be what counts.
        let yesterday = file(&name("yesterday"), now - day);
        let last_week = file(&name("last-week"), now - 7 * day);
        let last_month = file(&name("last-month"), now - 30 * day);
        let never = file(&name("never"), SystemTime::UNIX_EPOCH);
        let next = file(&name("next"), SystemTime::UNIX_EPOCH);
        let current = file(&name("current"), now - 60 * day);
        let old_part = file(&format!("{}.1.part", name("x")), now - 2 * day);
        let new_part = file(&format!("{}.2.part", name("x")), now);
        let unrelated = file("notes.txt", now - 90 * day);

        let preloader = Preloader::default();
        preloader.start_track(Some(&current));
        preloader.lock().upcoming = vec![next.clone()];
        let left = |files: &[&PathBuf]| files.iter().map(|f| f.exists()).collect::<Vec<_>>();
        let tracks = [&current, &next, &yesterday, &last_week, &last_month, &never];

        preloader.prune_dir(&dir, 600);
        assert_eq!(left(&tracks), [true; 6]);
        assert_eq!(left(&[&old_part, &new_part, &unrelated]), [false, true, true]);
        preloader.prune_dir(&dir, 599);
        assert_eq!(left(&tracks), [true, true, true, true, true, false]);
        // Playing a track again makes it the last to go.
        set_last_played(&last_month, now);
        preloader.prune_dir(&dir, 450);
        assert_eq!(left(&tracks), [true, true, true, false, true, false]);
        preloader.prune_dir(&dir, 0);
        assert_eq!(left(&tracks), [true, true, false, false, false, false]);
        assert!(unrelated.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preloaded_tracks_count_as_unplayed() {
        let (base, _, release) = stream_server();
        let (plain, slow) = (track(&base, "plain"), track(&base, "slow"));
        let preloader = start_preloader();
        preloader.set(vec![plain.clone(), slow.clone()]);
        eventually("second preload started", || {
            preloader.lock().active.as_ref().is_some_and(|a| {
                a.dest == stream_cache_path(&slow.url) && a.progress.lock().ready
            })
        });
        let last_played = |t: &PreloadTrack| {
            std::fs::metadata(stream_cache_path(&t.url)).unwrap().modified().unwrap()
        };
        assert_eq!(last_played(&plain), SystemTime::UNIX_EPOCH);
        // Playback gets to this one before it is complete.
        assert!(preloader.start_track(Some(&stream_cache_path(&slow.url))).is_some());
        release.store(true, Ordering::SeqCst);
        eventually("preload finished", || preloader.lock().active.is_none());
        assert!(last_played(&slow).elapsed().unwrap() < Duration::from_secs(60));
        for t in [plain, slow] {
            let _ = std::fs::remove_file(stream_cache_path(&t.url));
        }
    }

    /// Converts a sine and returns what comes out for it, and everything that
    /// is not the sine, both relative to the input in dB.
    fn resample_sine(freq: f64, from: u32, to: u32, speed: f32) -> (f64, f64) {
        let data: Vec<f32> = (0..from as usize / 5)
            .flat_map(|i| [(TAU_F64 * freq * i as f64 / from as f64).sin() as f32 * 0.5; 2])
            .collect();
        let rate = Arc::new(AtomicU32::new(speed.to_bits()));
        let out: Vec<f32> = ResampleSource::new(VecSource { data, index: 0, rate: from }, to, 2, rate).collect();
        let left: Vec<f64> = out.iter().step_by(2).map(|s| *s as f64).collect();
        let middle = &left[left.len() / 4..left.len() * 3 / 4];
        let w = TAU_F64 * freq * speed as f64 / to as f64;
        // Least squares fit of the sine, so that nothing leaks into the rest.
        let (mut ss, mut sc, mut cc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, x) in middle.iter().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            ss += s * s; sc += s * c; cc += c * c; xs += x * s; xc += x * c;
        }
        let det = ss * cc - sc * sc;
        let (a, b) = ((xs * cc - xc * sc) / det, (xc * ss - xs * sc) / det);
        let rest: f64 = middle.iter().enumerate().map(|(i, x)| {
            let (s, c) = (w * i as f64).sin_cos();
            (x - a * s - b * c).powi(2)
        }).sum::<f64>() / middle.len() as f64;
        let db = |power: f64| 10.0 * (power / 0.125).max(1e-20).log10();
        (db((a * a + b * b) / 2.0), db(rest))
    }

    #[test]
    fn resampling_is_transparent() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (96_000, 44_100), (44_100, 192_000), (192_000, 48_000)] {
            for freq in [1_000.0, 19_000.0] {
                let (level, rest) = resample_sine(freq, from, to, 1.0);
                assert!(level.abs() < 0.05, "{from} to {to}: {freq} Hz changed by {level:.3} dB");
                assert!(rest < -90.0, "{from} to {to}: {freq} Hz has distortion at {rest:.1} dB");
            }
        }
        // 30 kHz does not fit into 44.1 kHz. It must not come back as 14.1 kHz.
        let data: Vec<f32> = (0..20_000)
            .flat_map(|i| [(TAU_F64 * 30_000.0 * i as f64 / 96_000.0).sin() as f32 * 0.5; 2])
            .collect();
        let rate = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let out: Vec<f32> = ResampleSource::new(VecSource { data, index: 0, rate: 96_000 }, 44_100, 2, rate).collect();
        let peak = out[out.len() / 4..out.len() * 3 / 4].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak < 0.5e-4, "aliasing at {peak}");
    }

    #[test]
    fn resampling_keeps_samples_and_length() {
        let data: Vec<f32> = (0..20_000).map(|i| ((i * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
        let convert = |to: u32| -> Vec<f32> {
            let rate = Arc::new(AtomicU32::new(1.0f32.to_bits()));
            ResampleSource::new(VecSource { data: data.clone(), index: 0, rate: 48_000 }, to, 2, rate).collect()
        };
        assert_eq!(convert(48_000), data, "changed samples that need no conversion");
        assert_eq!(convert(96_000).len(), 40_000);
        assert_eq!(convert(24_000).len(), 10_000);
    }

    #[test]
    fn output_buffer_lasts_equally_long_at_every_rate() {
        // What rodio picks for the usual rates.
        assert_eq!(buffer_frames(44_100, DEFAULT_BUFFER_MS), 2048);
        assert_eq!(buffer_frames(48_000, DEFAULT_BUFFER_MS), 2048);
        for ms in crate::model::OUTPUT_BUFFERS_MS {
            for rate in [8_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000] {
                let frames = buffer_frames(rate, ms);
                let length = frames as f64 * 1000.0 / rate as f64;
                assert!(length > ms as f64 * 0.7, "{frames} frames at {rate} Hz are only {length:.0} ms");
                let both = Duration::from_secs_f64(2.0 * length / 1000.0);
                assert!(output_tail(ms) > both, "{frames} frames at {rate} Hz outlast the tail");
            }
        }
    }
}
