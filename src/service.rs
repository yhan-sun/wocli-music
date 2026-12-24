use crate::{
    ipc::Stream,
    lyrics,
    model::{Error, Result, Settings, Track, MODES, QUALITIES},
    order::Shuffle,
    player::{AudioInput, Player, PreparedAudio},
    provider::Provider,
    store::{now, Paths, Store},
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_PENDING_DOWNLOADS: usize = 10;
const DOWNLOAD_HISTORY_LIMIT: usize = 100;

#[cfg(windows)]
use std::io::Read;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub track: Track,
    pub phase: String,
    pub quality: String,
    pub requested_quality: String,
    pub received: u64,
    pub total: u64,
    pub error: String,
    pub warning: String,
    pub path: String,
    pub directory: String,
    pub lyrics: bool,
    pub overwrite: bool,
    pub direct: bool,
}
impl Job {
    fn is_pending(&self) -> bool {
        ["queued", "resolving", "downloading", "lyrics", "cancelling"]
            .contains(&self.phase.as_str())
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub track: Option<Track>,
    pub queue: Vec<Track>,
    pub index: usize,
    pub phase: String,
    pub position: f64,
    pub duration: f64,
    pub quality: String,
    pub requested_quality: String,
    pub default_quality: String,
    pub volume: u8,
    pub mode: String,
    pub liked: bool,
    pub error: String,
    pub error_code: String,
    pub error_details: Vec<String>,
    pub retry_attempt: u8,
    pub source: String,
    pub source_failures: Vec<String>,
    pub lyrics: String,
    pub lyrics_status: String,
    pub lyrics_error: String,
    pub lyric_offset: i64,
    pub received: u64,
    pub total: u64,
    pub downloads: Vec<Job>,
    pub lyrics_bar: bool,
    pub lyrics_bar_position: String,
    pub tray: bool,
    pub boss: bool,
    pub buffering: bool,
    pub spectrum: [f32; 8],
    pub buffered_seconds: f64,
    pub buffer_underruns: u64,
    pub audio_device: String,
    pub theme: String,
    pub gapless: bool,
    pub session: String,
    pub queue_revision: u64,
    pub lyrics_revision: u64,
    pub downloads_revision: u64,
}
/// Poll-sized state independent of queue, download history and lyric length.
/// TUI/托盘/MCP 可只取这部分，再按 revision 拉取变化的大对象。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LightStatus {
    pub track: Option<Track>,
    pub index: usize,
    pub phase: String,
    pub position: f64,
    pub duration: f64,
    pub quality: String,
    pub requested_quality: String,
    pub default_quality: String,
    pub volume: u8,
    pub mode: String,
    pub liked: bool,
    pub error: String,
    pub error_code: String,
    pub error_details: Vec<String>,
    pub retry_attempt: u8,
    pub source: String,
    pub source_failures: Vec<String>,
    pub lyrics_status: String,
    pub lyrics_error: String,
    pub lyric_offset: i64,
    pub received: u64,
    pub total: u64,
    pub lyrics_bar: bool,
    pub lyrics_bar_position: String,
    pub tray: bool,
    pub boss: bool,
    pub buffering: bool,
    pub spectrum: [f32; 8],
    pub buffered_seconds: f64,
    pub buffer_underruns: u64,
    pub audio_device: String,
    pub theme: String,
    pub gapless: bool,
    pub session: String,
    pub queue_revision: u64,
    pub queue_length: usize,
    pub lyrics_revision: u64,
    pub downloads_revision: u64,
    pub downloads_count: usize,
    pub downloads_pending: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics: Option<String>,
}
impl LightStatus {
    /// Apply poll-sized fields while preserving the cached heavy objects.
    pub fn apply_to(self, state: &mut Status) {
        state.track = self.track;
        state.index = self.index;
        state.phase = self.phase;
        state.position = self.position;
        state.duration = self.duration;
        state.quality = self.quality;
        state.requested_quality = self.requested_quality;
        state.default_quality = self.default_quality;
        state.volume = self.volume;
        state.mode = self.mode;
        state.liked = self.liked;
        state.error = self.error;
        state.error_code = self.error_code;
        state.error_details = self.error_details;
        state.retry_attempt = self.retry_attempt;
        state.source = self.source;
        state.source_failures = self.source_failures;
        state.lyrics_status = self.lyrics_status;
        state.lyrics_error = self.lyrics_error;
        state.lyric_offset = self.lyric_offset;
        state.received = self.received;
        state.total = self.total;
        state.lyrics_bar = self.lyrics_bar;
        state.lyrics_bar_position = self.lyrics_bar_position;
        state.tray = self.tray;
        state.boss = self.boss;
        state.buffering = self.buffering;
        state.spectrum = self.spectrum;
        state.buffered_seconds = self.buffered_seconds;
        state.buffer_underruns = self.buffer_underruns;
        state.audio_device = self.audio_device;
        state.theme = self.theme;
        state.gapless = self.gapless;
        state.session = self.session;
        state.queue_revision = self.queue_revision;
        state.lyrics_revision = self.lyrics_revision;
        state.downloads_revision = self.downloads_revision;
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueSnapshot {
    pub session: String,
    pub revision: u64,
    pub tracks: Vec<Track>,
    pub index: usize,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsSnapshot {
    pub session: String,
    pub revision: u64,
    pub text: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadsSnapshot {
    pub session: String,
    pub revision: u64,
    pub jobs: Vec<Job>,
}
pub struct PreloadedTrack {
    pub index: usize,
    pub quality: String,
    pub source: String,
    pub audio_input: AudioInput,
    pub prepared: PreparedAudio,
    pub cache: Option<PathBuf>,
    pub lyrics: Option<String>,
}
struct PreloadState {
    serial: u64,
    index: usize,
    cancelled: Arc<AtomicBool>,
}
struct QueuedNext {
    index: usize,
    quality: String,
    source: String,
    audio_input: AudioInput,
    prepared_cancel: Arc<AtomicBool>,
    cache: Option<PathBuf>,
    lyrics: Option<String>,
}
struct Call {
    value: Value,
    reply: Sender<Result<Value>>,
}
enum Event {
    Call(Call),
    Ready(u64, Result<(PathBuf, String)>),
    StreamReady(u64, Result<(String, String, crate::stream::StreamHandle)>),
    StreamFinished(u64, Result<u64>),
    Loaded(u64, Result<PreparedAudio>),
    Reattached(u64, u64, bool, Result<PreparedAudio>),
    SeekReady(u64, u64, Result<PreparedAudio>),
    Lyrics(u64, u64, Result<String>),
    Buffer(u64, u64, u64),
    Attempt(u64, u8),
    Source(u64, String, HashSet<String>),
    SourceFailure(u64, String, String),
    JobProgress(String, u64, u64, u64),
    JobPhase(String, u64, String, String),
    JobDone(String, u64, Result<(String, String)>),
    PreloadReady(u64, usize, Result<PreloadedTrack>),
    PreloadLyrics(u64, usize, Result<String>),
}
struct JobControl {
    cancelled: Arc<AtomicBool>,
    serial: u64,
}
/// Owns a preloaded audio file until it is safely attached to a PreparedTrack.
/// Every early return (decode error, cancellation, malformed audio) removes it.
struct PreloadCache(Option<PathBuf>);
impl PreloadCache {
    fn new(path: Option<PathBuf>) -> Self {
        Self(path)
    }
    fn take(mut self) -> Option<PathBuf> {
        self.0.take()
    }
}
impl Drop for PreloadCache {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}
struct Service {
    paths: Paths,
    store: Store,
    settings: Settings,
    player: Player,
    queue: Vec<Track>,
    index: usize,
    phase: String,
    pause_after_load: bool,
    quality: String,
    requested_quality: String,
    error: Option<Error>,
    received: u64,
    total: u64,
    retry_attempt: u8,
    current_source: String,
    rejected_sources: HashSet<String>,
    source_failures: Vec<String>,
    lyric_text: String,
    lyric_lines: Vec<lyrics::Line>,
    lyric_status: String,
    lyric_error: String,
    lyric_serial: u64,
    lyric_session: u128,
    queue_revision: u64,
    lyrics_revision: u64,
    downloads_revision: u64,
    widget_config_path: Option<PathBuf>,
    lyric_cancelled: Arc<AtomicBool>,
    generation: u64,
    direct_override: bool,
    cancelled: Arc<AtomicBool>,
    tx: Sender<Event>,
    shuffle: Shuffle,
    cache: Option<PathBuf>,
    audio_input: Option<AudioInput>,
    prepare_cancelled: Arc<AtomicBool>,
    reattach_serial: u64,
    reattach_pending: bool,
    seek_cancelled: Arc<AtomicBool>,
    seek_serial: u64,
    pending_seek: Option<(Instant, Sender<Result<Value>>, bool)>,
    stream_retries: u8,
    failed_indices: HashSet<usize>,
    jobs: Vec<Job>,
    job_controls: HashMap<String, JobControl>,
    job_queue: VecDeque<String>,
    job_active: Option<(String, u64)>,
    job_sequence: u64,
    pool: crate::pool::WorkerPool,
    quit: Arc<AtomicBool>,
    boss: bool,
    boss_previous_phase: Option<String>,
    buffering_since: Option<Instant>,
    last_device_check: Instant,
    visualizer_seen: Option<Instant>,
    play_token: Option<String>,
    preload_serial: u64,
    preload_blocked: bool,
    preload: Option<PreloadState>,
    preloaded: Option<PreloadedTrack>,
    queued_next: Option<QueuedNext>,
    pending_restart: Option<bool>,
    prefetched_lyrics: Option<(String, String)>,
    prefetch_lyric_serial: u64,
}
impl Service {
    fn new(paths: Paths, tx: Sender<Event>, quit: Arc<AtomicBool>) -> Result<Self> {
        let store = Store::open(&paths)?;
        let settings = paths.settings()?;
        let (saved_tracks, saved_index) = store.load_queue()?;
        let index = (saved_index.max(0) as usize).min(saved_tracks.len().saturating_sub(1));
        let mut shuffle = Shuffle::default();
        shuffle.reset(saved_tracks.len(), index);
        let cache_dir = paths.home.join("cache-rust");
        fs::create_dir_all(&cache_dir)?;
        for file in fs::read_dir(&cache_dir)?.flatten() {
            if file.file_type().is_ok_and(|t| t.is_file()) {
                let _ = fs::remove_file(file.path());
            }
        }
        Ok(Self {
            paths,
            store,
            requested_quality: settings.quality.clone(),
            settings,
            player: Player::default(),
            queue: saved_tracks,
            index,
            phase: "stopped".into(),
            pause_after_load: false,
            quality: String::new(),
            error: None,
            received: 0,
            total: 0,
            retry_attempt: 1,
            current_source: String::new(),
            rejected_sources: HashSet::new(),
            source_failures: vec![],
            lyric_text: String::new(),
            lyric_lines: vec![],
            lyric_status: "idle".into(),
            lyric_error: String::new(),
            lyric_serial: 0,
            lyric_session: rand::random(),
            queue_revision: 1,
            lyrics_revision: 1,
            downloads_revision: 1,
            widget_config_path: crate::widgets::config_path().ok(),
            lyric_cancelled: Arc::new(AtomicBool::new(false)),
            generation: 0,
            direct_override: false,
            cancelled: Arc::new(AtomicBool::new(false)),
            tx,
            shuffle,
            cache: None,
            audio_input: None,
            prepare_cancelled: Arc::new(AtomicBool::new(false)),
            reattach_serial: 0,
            reattach_pending: false,
            seek_cancelled: Arc::new(AtomicBool::new(false)),
            seek_serial: 0,
            pending_seek: None,
            stream_retries: 0,
            failed_indices: HashSet::new(),
            jobs: vec![],
            job_controls: HashMap::new(),
            job_queue: VecDeque::new(),
            job_active: None,
            job_sequence: 0,
            pool: crate::pool::WorkerPool::new(4),
            quit,
            boss: false,
            boss_previous_phase: None,
            buffering_since: None,
            last_device_check: Instant::now(),
            visualizer_seen: None,
            play_token: None,
            preload_serial: 0,
            preload_blocked: false,
            preload: None,
            preloaded: None,
            queued_next: None,
            pending_restart: None,
            prefetched_lyrics: None,
            prefetch_lyric_serial: 0,
        })
    }
    fn current(&self) -> Option<&Track> {
        self.queue.get(self.index)
    }
    fn session_id(&self) -> String {
        format!("{:032x}", self.lyric_session)
    }
    fn bump_queue(&mut self) {
        self.queue_revision = self.queue_revision.wrapping_add(1);
    }
    fn bump_lyrics(&mut self) {
        self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
    }
    fn bump_downloads(&mut self) {
        self.downloads_revision = self.downloads_revision.wrapping_add(1);
    }
    fn replace_lyrics(&mut self, text: String) {
        self.lyric_text = text;
        self.bump_lyrics();
    }
    fn light_status(&self, include_lyrics: bool) -> LightStatus {
        let track = self.current().cloned();
        let duration = if self.player.duration() > 0. {
            self.player.duration()
        } else {
            track.as_ref().map(|v| v.duration).unwrap_or(0.)
        };
        LightStatus {
            liked: track
                .as_ref()
                .is_some_and(|v| self.store.is_favorite(&v.id)),
            track,
            index: self.index,
            phase: self.phase.clone(),
            position: self.player.position(),
            duration,
            quality: self.quality.clone(),
            requested_quality: self.requested_quality.clone(),
            default_quality: self.settings.quality.clone(),
            volume: self.settings.volume,
            mode: self.settings.mode.clone(),
            lyrics_bar: self.settings.lyrics_bar,
            lyrics_bar_position: self.settings.lyrics_bar_position.clone(),
            tray: self.settings.tray,
            boss: self.boss,
            buffering: self.phase == "playing" && self.player.buffering(),
            spectrum: if self.phase == "playing" && !self.boss {
                self.player
                    .spectrum()
                    .map(|v| v * self.settings.volume as f32 / 100.)
            } else {
                [0.; 8]
            },
            buffered_seconds: self.player.buffered_seconds(),
            buffer_underruns: self.player.underruns(),
            audio_device: self
                .player
                .stream_device_name()
                .unwrap_or_default()
                .to_string(),
            theme: self.settings.theme.clone(),
            gapless: self.settings.gapless,
            error: self
                .error
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            error_code: self
                .error
                .as_ref()
                .map(|e| e.code.clone())
                .unwrap_or_default(),
            error_details: self
                .error
                .as_ref()
                .map(|e| e.details.clone())
                .unwrap_or_default(),
            lyrics_status: self.lyric_status.clone(),
            lyrics_error: self.lyric_error.clone(),
            lyric_offset: self.settings.lyric_offset,
            received: self.received,
            total: self.total,
            retry_attempt: self.retry_attempt,
            source: self.current_source.clone(),
            source_failures: self.source_failures.clone(),
            session: self.session_id(),
            queue_revision: self.queue_revision,
            queue_length: self.queue.len(),
            lyrics_revision: self.lyrics_revision,
            downloads_revision: self.downloads_revision,
            downloads_count: self.jobs.len(),
            downloads_pending: self.jobs.iter().filter(|job| job.is_pending()).count(),
            lyrics: include_lyrics.then(|| self.lyric_text.clone()),
        }
    }
    fn status(&self) -> Status {
        let track = self.current().cloned();
        let duration = if self.player.duration() > 0. {
            self.player.duration()
        } else {
            track.as_ref().map(|v| v.duration).unwrap_or(0.)
        };
        Status {
            liked: track
                .as_ref()
                .is_some_and(|v| self.store.is_favorite(&v.id)),
            track,
            queue: self.queue.clone(),
            index: self.index,
            phase: self.phase.clone(),
            position: self.player.position(),
            duration,
            quality: self.quality.clone(),
            requested_quality: self.requested_quality.clone(),
            default_quality: self.settings.quality.clone(),
            volume: self.settings.volume,
            mode: self.settings.mode.clone(),
            lyrics_bar: self.settings.lyrics_bar,
            lyrics_bar_position: self.settings.lyrics_bar_position.clone(),
            tray: self.settings.tray,
            boss: self.boss,
            buffering: self.phase == "playing" && self.player.buffering(),
            spectrum: if self.phase == "playing" && !self.boss {
                self.player
                    .spectrum()
                    .map(|v| v * self.settings.volume as f32 / 100.)
            } else {
                [0.; 8]
            },
            buffered_seconds: self.player.buffered_seconds(),
            buffer_underruns: self.player.underruns(),
            audio_device: self
                .player
                .stream_device_name()
                .unwrap_or_default()
                .to_string(),
            theme: self.settings.theme.clone(),
            gapless: self.settings.gapless,
            error: self
                .error
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            error_code: self
                .error
                .as_ref()
                .map(|e| e.code.clone())
                .unwrap_or_default(),
            error_details: self
                .error
                .as_ref()
                .map(|e| e.details.clone())
                .unwrap_or_default(),
            lyrics: self.lyric_text.clone(),
            lyrics_status: self.lyric_status.clone(),
            lyrics_error: self.lyric_error.clone(),
            lyric_offset: self.settings.lyric_offset,
            received: self.received,
            total: self.total,
            retry_attempt: self.retry_attempt,
            source: self.current_source.clone(),
            source_failures: self.source_failures.clone(),
            downloads: self.jobs.clone(),
            session: self.session_id(),
            queue_revision: self.queue_revision,
            lyrics_revision: self.lyrics_revision,
            downloads_revision: self.downloads_revision,
        }
    }
    /// Keep the full status response as the compatibility default for CLI and
    /// older clients. Polling/control surfaces opt into the compact form.
    fn reply_for(&self, request: &Value) -> Result<Value> {
        if request["reply"].as_str() == Some("light") {
            Ok(serde_json::to_value(
                self.light_status(request["lyrics"].as_bool() == Some(true)),
            )?)
        } else {
            Ok(serde_json::to_value(self.status())?)
        }
    }
    // The system component needs one current line, not the queue, download
    // history or full LRC on every poll. Keep concealed/stopped metadata out of
    // this response, even if a provider has a stale display request in flight.
    fn lyrics_snapshot(&self) -> Value {
        let visible = self.settings.lyrics_bar
            && !self.boss
            && matches!(self.phase.as_str(), "playing" | "paused");
        let track = self.current().filter(|_| visible);
        let clip = |text: &str| text.chars().take(240).collect::<String>();
        let line = if track.is_some() {
            lyrics::current(
                &self.lyric_lines,
                self.player.position(),
                self.settings.lyric_offset,
            )
            .and_then(|index| self.lyric_lines.get(index))
            .map(|line| clip(line.text.trim()))
            .unwrap_or_default()
        } else {
            String::new()
        };
        json!({
            "enabled": self.settings.lyrics_bar,
            "boss": self.boss,
            "state": self.phase,
            "track_id": track.map(|track| format!("{:032x}:{}:{}", self.lyric_session, self.generation, track.id.chars().take(256).collect::<String>())).unwrap_or_default(),
            "title": track.map(|track| clip(&track.title)).unwrap_or_default(),
            "artist": track.map(|track| clip(&track.artist)).unwrap_or_default(),
            "line": line,
        })
    }
    fn persist(&self) -> Result<()> {
        // Content changes are rare: save both halves atomically and drop the
        // legacy monolithic row so upgrades cannot resurrect stale tracks.
        self.store.save_queue(&self.queue, self.index)
    }
    fn persist_index(&self) -> Result<()> {
        // Starting/retrying/advancing only changes the cursor. Avoid cloning
        // and rewriting a multi-megabyte queue on every track boundary.
        self.store.save_queue_index(self.index)
    }
    fn cancel_preload(&mut self) {
        self.preload_blocked = false;
        if let Some(state) = self.preload.take() {
            state.cancelled.store(true, Ordering::Relaxed);
        }
        if let Some(preloaded) = self.preloaded.take() {
            if let Some(path) = preloaded.cache {
                let _ = fs::remove_file(path);
            }
        }
        if let Some(next) = self.queued_next.take() {
            // Sink queue entries cannot be removed individually. Stop the
            // output immediately (gain fade remains bounded at 16 ms) and let
            // the next tick restart the current track only if transport edits
            // invalidated a source that was already committed to the mixer.
            next.prepared_cancel.store(true, Ordering::Relaxed);
            if let Some(coord) = next.audio_input.stream {
                coord.mark_cancelled();
            }
            if let Some(path) = next.cache {
                let _ = fs::remove_file(path);
            }
            let paused = self.phase == "paused";
            if (paused || self.phase == "playing") && !self.player.null {
                self.player.stop();
                self.pending_restart = Some(paused || self.boss);
            }
        }
    }
    fn stop(&mut self) {
        self.cancel_preload();
        self.pending_restart = None;
        self.cancelled.store(true, Ordering::Relaxed);
        self.lyric_cancelled.store(true, Ordering::Relaxed);
        self.prepare_cancelled.store(true, Ordering::Relaxed);
        self.cancel_reattach();
        self.cancel_seek("播放已变化，已取消跳转");
        if let Some(coord) = self
            .audio_input
            .as_ref()
            .and_then(|input| input.stream.as_ref())
        {
            coord.mark_cancelled();
        }
        self.audio_input = None;
        self.buffering_since = None;
        self.generation += 1;
        self.player.stop();
        self.phase = "stopped".into();
        self.pause_after_load = false;
        self.error = None;
        if self.lyric_status == "loading" {
            self.lyric_status = if self.lyric_text.is_empty() {
                "idle"
            } else {
                "ready"
            }
            .into();
            self.lyric_error.clear();
        }
        if let Some(path) = self.cache.take() {
            let _ = fs::remove_file(path);
        }
    }
    fn start_lyrics(&mut self) {
        let Some(track) = self.current().cloned() else {
            return;
        };
        self.lyric_serial += 1;
        let serial = self.lyric_serial;
        let generation = self.generation;
        self.lyric_status = "loading".into();
        self.lyric_error.clear();
        self.lyric_cancelled.store(true, Ordering::Relaxed);
        self.lyric_cancelled = Arc::new(AtomicBool::new(false));
        let provider = Provider::new(self.settings.direct || self.direct_override);
        let tx = self.tx.clone();
        let cancelled = self.lyric_cancelled.clone();
        if !self.pool.execute(move || {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let result = provider.lyrics(&track);
            let _ = tx.send(Event::Lyrics(generation, serial, result));
        }) {
            self.lyric_status = "error".into();
            self.lyric_error = worker_busy().message;
        }
    }
    fn begin(&mut self, index: usize, quality: String) -> Result<()> {
        self.begin_paused(index, quality, false)
    }
    fn begin_paused(&mut self, index: usize, quality: String, paused: bool) -> Result<()> {
        self.source_failures.clear();
        self.begin_attempt(index, quality, HashSet::new(), paused)
    }
    fn begin_attempt(
        &mut self,
        index: usize,
        quality: String,
        rejected: HashSet<String>,
        paused: bool,
    ) -> Result<()> {
        if index >= self.queue.len() {
            return Err(Error::new("队列序号无效"));
        }
        if !QUALITIES.contains(&quality.as_str()) {
            return Err(Error::new("音质无效"));
        }
        self.stop();
        self.stream_retries = 0;
        self.current_source.clear();
        self.rejected_sources = rejected.clone();
        self.index = index;
        self.requested_quality = quality.clone();
        self.phase = "loading".into();
        self.pause_after_load = paused;
        self.quality.clear();
        self.received = 0;
        self.total = 0;
        self.retry_attempt = 1;
        self.cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.cancelled.clone();
        let generation = self.generation;
        let tx = self.tx.clone();
        let track = self.current().unwrap().clone();
        let provider = Provider::with_sources(
            self.settings.direct || self.direct_override,
            self.paths.home.clone(),
        );
        let saved_lyrics = self.store.lyric(&track.id)?;
        self.lyric_lines = lyrics::parse(&saved_lyrics);
        if self.lyric_lines.is_empty() {
            self.replace_lyrics(String::new());
            self.start_lyrics();
        } else {
            self.replace_lyrics(saved_lyrics);
            self.lyric_status = "ready".into();
            self.lyric_error.clear();
        }
        let target = self
            .paths
            .home
            .join("cache-rust")
            .join(format!("play-{}-{generation}", std::process::id()));
        self.persist_index()?;
        if !self.pool.execute(move || {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let result = (|| {
                if !track.path.is_empty() {
                    return Ok(Some((PathBuf::from(&track.path), "local".into())));
                }
                let mut last_error = Error::new("音源不可用");
                let mut rejected = rejected;
                for attempt in 1..=32 {
                    let _ = tx.send(Event::Attempt(generation, attempt));
                    let resolved = provider.resolve(&track, &quality, cancelled.clone(), &rejected);
                    match resolved {
                        Ok((source, stream)) => {
                            let _ = tx.send(Event::Source(
                                generation,
                                source.clone(),
                                rejected.clone(),
                            ));
                            rejected.insert(source.clone());
                            if stream.url.starts_with("http://")
                                || stream.url.starts_with("https://")
                            {
                                let stream_tx = tx.clone();
                                let on_buffer = move |received, total| {
                                    let _ =
                                        stream_tx.send(Event::Buffer(generation, received, total));
                                };
                                let complete_tx = tx.clone();
                                // Publish readiness before completion. Failed prebuffer attempts
                                // must not race a later source with a stale completion event.
                                let completion = Arc::new(std::sync::Mutex::new((false, None)));
                                let complete_state = completion.clone();
                                let on_complete = move |result| {
                                    let mut state = complete_state.lock().unwrap();
                                    if state.0 {
                                        let _ = complete_tx
                                            .send(Event::StreamFinished(generation, result));
                                    } else {
                                        state.1 = Some(result);
                                    }
                                };
                                match crate::stream::start_stream_buffered(
                                    provider.stream_agent(),
                                    &stream.url,
                                    stream.size,
                                    track.duration,
                                    target.clone(),
                                    cancelled.clone(),
                                    (on_buffer, on_complete),
                                ) {
                                    Ok(stream_handle) => {
                                        let _ = tx.send(Event::StreamReady(
                                            generation,
                                            Ok((
                                                stream.quality.clone(),
                                                stream.extension.clone(),
                                                stream_handle,
                                            )),
                                        ));
                                        let mut state = completion.lock().unwrap();
                                        state.0 = true;
                                        if let Some(result) = state.1.take() {
                                            let _ =
                                                tx.send(Event::StreamFinished(generation, result));
                                        }
                                        return Ok(None);
                                    }
                                    Err(_) => {
                                        // Streaming failed, fallback below
                                    }
                                }
                            }
                            let result = provider.download(
                                &stream,
                                &target,
                                false,
                                &cancelled,
                                |received, total| {
                                    let _ = tx.send(Event::Buffer(generation, received, total));
                                },
                            );
                            match result {
                                Ok(_) => return Ok(Some((target.clone(), stream.quality))),
                                Err(error) => {
                                    let _ = tx.send(Event::SourceFailure(
                                        generation,
                                        source,
                                        error.message.clone(),
                                    ));
                                    last_error = error;
                                }
                            }
                        }
                        Err(error) => {
                            last_error = error;
                            break;
                        }
                    }
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                }
                Err(last_error)
            })();
            if cancelled.load(Ordering::Relaxed) {
                let _ = fs::remove_file(&target);
                return;
            }
            let result = match result {
                Ok(Some(value)) => Ok(value),
                Ok(None) => return,
                Err(error) => Err(error),
            };
            if tx.send(Event::Ready(generation, result)).is_err() {
                let _ = fs::remove_file(&target);
            }
        }) {
            let error = worker_busy();
            self.loading_rejected(error.clone());
            return Err(error);
        }
        Ok(())
    }
    fn loading_rejected(&mut self, error: Error) {
        self.stop();
        self.phase = "error".into();
        self.error = Some(error);
    }
    fn advance(&mut self, previous: bool, automatic: bool) -> Result<()> {
        if self.queue.is_empty() {
            let favs = self.store.favorites().unwrap_or_default();
            if !favs.is_empty() {
                self.queue = favs;
                self.bump_queue();
                self.index = 0;
                self.shuffle.reset(self.queue.len(), self.index);
                return self.begin(0, self.settings.quality.clone());
            }
            return Ok(());
        }
        if automatic {
            self.failed_indices.clear();
        }
        let index = if self.settings.mode == "shuffle" {
            if previous {
                if let Some(index) = self.shuffle.previous() {
                    index
                } else {
                    let index = (self.index + self.queue.len() - 1) % self.queue.len();
                    self.shuffle.reset(self.queue.len(), index);
                    index
                }
            } else {
                self.shuffle.next(self.queue.len(), self.index)
            }
        } else if automatic && self.settings.mode == "single" {
            self.index
        } else if previous {
            (self.index + self.queue.len() - 1) % self.queue.len()
        } else if automatic && self.settings.mode == "list" && self.index + 1 == self.queue.len() {
            self.stop();
            return Ok(());
        } else {
            (self.index + 1) % self.queue.len()
        };
        if !previous {
            if let Some(preloaded) = self.preloaded.take() {
                if preloaded.index == index {
                    return self.apply_preloaded(preloaded);
                }
                if let Some(path) = preloaded.cache {
                    let _ = fs::remove_file(path);
                }
            }
        }
        self.begin(index, self.settings.quality.clone())
    }
    /// Missing lyrics are fetched concurrently with the next track's network
    /// read, on the shared worker pool, without delaying audio readiness.
    fn prefetch_lyrics_for(&mut self, index: usize) {
        let Some(track) = self.queue.get(index).cloned() else {
            return;
        };
        if !track.path.is_empty()
            || self
                .store
                .lyric(&track.id)
                .is_ok_and(|text| !text.is_empty())
        {
            return;
        }
        self.prefetch_lyric_serial += 1;
        let serial = self.prefetch_lyric_serial;
        let tx = self.tx.clone();
        let home = self.paths.home.clone();
        let direct = self.settings.direct || self.direct_override;
        if self.pool.execute(move || {
            let provider = Provider::with_sources(direct, home);
            let result = provider.lyrics(&track);
            let _ = tx.send(Event::PreloadLyrics(serial, index, result));
        }) {
            self.prefetch_lyric_serial = serial;
        }
    }
    /// Commit a ready successor to the mixer shortly before the current source
    /// runs dry. Earlier edits are still cancellable before this window;
    /// once queued, cancellation rebuilds the current output at the next tick.
    fn queue_gapless_when_ready(&mut self) {
        if self.player.null
            || self.phase != "playing"
            || self.boss
            || self.queued_next.is_some()
            || !self.settings.gapless
        {
            return;
        }
        let remaining = self.player.duration() - self.player.position();
        if remaining > 0.35 {
            return;
        }
        let Some(next) = self.next_track_index() else {
            return;
        };
        let Some(preloaded) = self.preloaded.as_ref() else {
            return;
        };
        if preloaded.index != next {
            return;
        }
        let preloaded = self.preloaded.take().expect("checked above");
        let prepared_cancel = preloaded.prepared.cancellation();
        let finish = QueuedNext {
            index: preloaded.index,
            quality: preloaded.quality,
            source: preloaded.source,
            audio_input: preloaded.audio_input,
            prepared_cancel,
            cache: preloaded.cache,
            lyrics: preloaded.lyrics,
        };
        match self.player.append_gapless(preloaded.prepared) {
            Ok(()) => self.queued_next = Some(finish),
            Err(error) => {
                finish.prepared_cancel.store(true, Ordering::Relaxed);
                if let Some(path) = finish.cache {
                    let _ = fs::remove_file(path);
                }
                self.preload_blocked = true;
                eprintln!("无法排队下一首音频：{error}");
            }
        }
    }
    /// Called when the mixer reports its first request for the queued source.
    /// Metadata, history, lyrics, shuffle state and the persisted cursor all
    /// switch together without touching the output stream.
    fn finish_queued_transition(&mut self) {
        let Some(next) = self.queued_next.take() else {
            return;
        };
        if let Some(old_cache) = self.cache.take() {
            let _ = fs::remove_file(old_cache);
        }
        if self.settings.mode == "shuffle" && self.queue.len() > 1 {
            let _ = self.shuffle.next(self.queue.len(), self.index);
        }
        self.source_failures.clear();
        self.stream_retries = 0;
        self.current_source = next.source;
        self.rejected_sources.clear();
        self.index = next.index;
        self.requested_quality = self.settings.quality.clone();
        self.quality = next.quality;
        self.received = 0;
        self.total = 0;
        self.retry_attempt = 1;
        self.generation += 1;
        self.cancelled = next.prepared_cancel;
        self.audio_input = Some(next.audio_input);
        self.cache = next.cache;
        self.prepare_cancelled = Arc::new(AtomicBool::new(false));
        self.error = None;
        self.phase = "playing".into();
        self.pause_after_load = false;
        let track = self.current().cloned();
        if let Some(track) = &track {
            let _ = self.store.played(track);
        }
        let provided = next.lyrics.or_else(|| {
            self.prefetched_lyrics
                .as_ref()
                .filter(|(id, _)| track.as_ref().is_some_and(|t| &t.id == id))
                .map(|(_, text)| text.clone())
        });
        if let Some(text) = provided {
            if let Some(track) = &track {
                let _ = self.store.save_lyric(&track.id, &text);
            }
            self.lyric_lines = lyrics::parse(&text);
            self.replace_lyrics(text);
            self.lyric_status = "ready".into();
            self.lyric_error.clear();
        } else {
            let saved = track
                .as_ref()
                .and_then(|track| self.store.lyric(&track.id).ok())
                .unwrap_or_default();
            self.lyric_lines = lyrics::parse(&saved);
            if self.lyric_lines.is_empty() {
                self.replace_lyrics(String::new());
                self.start_lyrics();
            } else {
                self.replace_lyrics(saved);
                self.lyric_status = "ready".into();
                self.lyric_error.clear();
            }
        }
        let _ = self.persist_index();
    }
    fn apply_preloaded(&mut self, preloaded: PreloadedTrack) -> Result<()> {
        if let Some(old_cache) = self.cache.take() {
            let _ = fs::remove_file(old_cache);
        }
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(coord) = self
            .audio_input
            .as_ref()
            .and_then(|input| input.stream.as_ref())
        {
            coord.mark_cancelled();
        }
        self.cancel_reattach();
        self.cancel_seek("播放已变化，已取消跳转");

        self.source_failures.clear();
        self.stream_retries = 0;
        self.current_source = preloaded.source;
        self.rejected_sources.clear();
        self.index = preloaded.index;
        self.requested_quality = self.settings.quality.clone();
        self.quality = preloaded.quality;
        self.received = 0;
        self.total = 0;
        self.retry_attempt = 1;
        self.generation += 1;
        self.cancelled = Arc::new(AtomicBool::new(false));
        self.audio_input = Some(preloaded.audio_input);
        self.cache = preloaded.cache;

        if let Some(text) = preloaded.lyrics {
            if let Some(track) = self.current() {
                let _ = self.store.save_lyric(&track.id, &text);
            }
            self.lyric_lines = lyrics::parse(&text);
            self.replace_lyrics(text);
            self.lyric_status = "ready".into();
            self.lyric_error.clear();
        } else if let Some(track) = self.current() {
            let saved_lyrics = self.store.lyric(&track.id).unwrap_or_default();
            self.lyric_lines = lyrics::parse(&saved_lyrics);
            if self.lyric_lines.is_empty() {
                self.replace_lyrics(String::new());
                self.start_lyrics();
            } else {
                self.replace_lyrics(saved_lyrics);
                self.lyric_status = "ready".into();
                self.lyric_error.clear();
            }
        }

        let paused = self.boss || self.pause_after_load;
        let result = self
            .player
            .load(preloaded.prepared, self.settings.volume, paused);
        self.prepare_cancelled = Arc::new(AtomicBool::new(false));
        match result {
            Ok(()) => {
                if let Some(track) = self.current() {
                    let _ = self.store.played(track);
                }
                self.phase = if paused { "paused" } else { "playing" }.into();
                self.pause_after_load = false;
                self.error = None;
                self.persist_index()?;
            }
            Err(error) => self.playback_failed(error),
        }
        Ok(())
    }
    fn next_track_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if self.settings.mode == "single" {
            Some(self.index)
        } else if self.settings.mode == "list" {
            if self.index + 1 < self.queue.len() {
                Some(self.index + 1)
            } else {
                None
            }
        } else if self.settings.mode == "shuffle" {
            self.shuffle.peek_next(self.queue.len(), self.index)
        } else {
            Some((self.index + 1) % self.queue.len())
        }
    }
    fn check_preload(&mut self) {
        if !self.settings.gapless
            || self.phase != "playing"
            || self.player.buffering()
            || self.preload_blocked
            || self.preload.is_some()
            || self.preloaded.is_some()
        {
            return;
        }
        let pos = self.player.position();
        let dur = self.player.duration();
        let remaining = dur - pos;
        let should_trigger = if dur > 0. {
            remaining <= 6.0 || (dur < 12.0 && pos >= dur * 0.5)
        } else {
            pos >= 15.0
        };
        if !should_trigger {
            return;
        }
        let Some(next_idx) = self.next_track_index() else {
            return;
        };
        if next_idx == self.index && self.queue[next_idx].path.is_empty() {
            return;
        }
        self.start_preload(next_idx);
    }
    fn start_preload(&mut self, index: usize) {
        if index >= self.queue.len() {
            return;
        }
        let track = self.queue[index].clone();
        let quality = self.settings.quality.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.preload_serial += 1;
        let generation = self.preload_serial;
        self.preload = Some(PreloadState {
            serial: generation,
            index,
            cancelled: cancelled.clone(),
        });
        let null = self.player.null;
        let direct = self.settings.direct || self.direct_override;
        let paths_home = self.paths.home.clone();
        let tx = self.tx.clone();
        let target = self.paths.home.join("cache-rust").join(format!(
            "preload-{}-{}-{generation}",
            std::process::id(),
            index
        ));
        let store_lyric = self.store.lyric(&track.id).ok().filter(|l| !l.is_empty());

        if !self.pool.execute(move || {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let result = (|| -> Result<PreloadedTrack> {
                let resolved_lyrics = store_lyric;
                let (input, cache_path, stream_quality, stream_source) = if !track.path.is_empty() {
                    let path = PathBuf::from(&track.path);
                    let hint = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or_default()
                        .to_string();
                    (
                        AudioInput {
                            path,
                            hint,
                            stream: None,
                        },
                        None,
                        "local".to_string(),
                        "local".to_string(),
                    )
                } else {
                    let provider = Provider::with_sources(direct, paths_home);
                    let (source, stream) =
                        provider.resolve(&track, &quality, cancelled.clone(), &HashSet::new())?;
                    if cancelled.load(Ordering::Relaxed) {
                        return Err(Error::coded("cancelled", "已取消"));
                    }
                    // Audio is prepared first. Missing lyrics are fetched by
                    // start_lyrics() after handoff, never before this window.
                    let stream_res = if stream.url.starts_with("http://")
                        || stream.url.starts_with("https://")
                    {
                        crate::stream::start_stream_buffered(
                            provider.stream_agent(),
                            &stream.url,
                            stream.size,
                            track.duration,
                            target.clone(),
                            cancelled.clone(),
                            (|_, _| {}, |_| {}),
                        )
                    } else {
                        Err(Error::new("非 HTTP 流"))
                    };
                    let (input, cache_path) = match stream_res {
                        Ok(stream_handle) => (
                            AudioInput {
                                path: stream_handle.cache_path.clone(),
                                hint: stream.extension.clone(),
                                stream: Some(stream_handle.coord),
                            },
                            Some(stream_handle.cache_path),
                        ),
                        Err(_) => {
                            provider.download(&stream, &target, false, &cancelled, |_, _| {})?;
                            (
                                AudioInput {
                                    path: target.clone(),
                                    hint: stream.extension.clone(),
                                    stream: None,
                                },
                                Some(target.clone()),
                            )
                        }
                    };
                    (input, cache_path, stream.quality, source)
                };
                prepare_preloaded(
                    index,
                    stream_quality,
                    stream_source,
                    input,
                    &track,
                    cache_path,
                    null,
                    cancelled.clone(),
                    resolved_lyrics,
                )
            })();

            match result {
                Ok(preloaded) => {
                    if cancelled.load(Ordering::Relaxed) {
                        if let Some(path) = preloaded.cache {
                            let _ = fs::remove_file(path);
                        }
                    } else {
                        let _ = tx.send(Event::PreloadReady(generation, index, Ok(preloaded)));
                    }
                }
                Err(err) => {
                    let _ = tx.send(Event::PreloadReady(generation, index, Err(err)));
                }
            }
        }) {
            self.preload = None;
            self.preload_blocked = true;
        }
    }
    fn prepare_input(&mut self, input: AudioInput) {
        self.prepare_cancelled.store(true, Ordering::Relaxed);
        self.prepare_cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.prepare_cancelled.clone();
        self.audio_input = Some(input.clone());
        let Some(track) = self.current().cloned() else {
            self.loading_rejected(Error::new("当前播放列表中没有歌曲"));
            return;
        };
        let null = self.player.null;
        let generation = self.generation;
        let tx = self.tx.clone();
        if !self.pool.execute(move || {
            let result = input.prepare(&track, 0., cancelled, null);
            let _ = tx.send(Event::Loaded(generation, result));
        }) {
            self.loading_rejected(worker_busy());
        }
    }
    fn reattach_player(&mut self, target_paused: bool) -> Result<()> {
        let position = self.player.position();
        let input = self
            .audio_input
            .clone()
            .ok_or_else(|| Error::new("当前没有可播放的音频"))?;
        let track = self
            .current()
            .cloned()
            .ok_or_else(|| Error::new("当前没有可播放的音频"))?;
        self.cancel_reattach();
        self.cancel_seek("音频设备已变化，已取消跳转");
        self.prepare_cancelled = Arc::new(AtomicBool::new(false));
        let cancelled = self.prepare_cancelled.clone();
        self.reattach_serial += 1;
        self.reattach_pending = true;
        let serial = self.reattach_serial;
        let generation = self.generation;
        let null = self.player.null;
        let tx = self.tx.clone();
        if !self.pool.execute(move || {
            let result = input.prepare(&track, position, cancelled, null);
            let _ = tx.send(Event::Reattached(generation, serial, target_paused, result));
        }) {
            self.cancel_reattach();
            return Err(worker_busy());
        }
        Ok(())
    }
    fn cancel_reattach(&mut self) {
        if self.reattach_pending {
            self.prepare_cancelled.store(true, Ordering::Relaxed);
            self.reattach_serial += 1;
            self.reattach_pending = false;
        }
    }
    fn cancel_seek(&mut self, message: &str) {
        if let Some((_, reply, _)) = self.pending_seek.take() {
            self.seek_cancelled.store(true, Ordering::Relaxed);
            self.seek_serial += 1;
            let _ = reply.send(Err(Error::coded("cancelled", message)));
        }
    }
    fn seek_request(&mut self, request: Value, reply: Sender<Result<Value>>) {
        self.play_token = None;
        let result = (|| {
            if !["playing", "paused"].contains(&self.phase.as_str()) {
                return Err(Error::new("当前没有可跳转的音频"));
            }
            if request["track_id"]
                .as_str()
                .is_some_and(|id| self.current().map(|t| t.id.as_str()) != Some(id))
            {
                let _ = reply.send(self.reply_for(&request));
                return Ok(());
            }
            let relative = request["op"] == "seek";
            let value = request[if relative { "seconds" } else { "position" }]
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| Error::new("无效的跳转位置"))?;
            let position = value + if relative { self.player.position() } else { 0. };
            if !position.is_finite() {
                return Err(Error::new("无效的跳转位置"));
            }
            let input = self
                .audio_input
                .clone()
                .ok_or_else(|| Error::new("当前没有可跳转的音频"))?;
            let track = self
                .current()
                .cloned()
                .ok_or_else(|| Error::new("当前没有可跳转的歌曲"))?;
            self.cancel_reattach();
            self.cancel_seek("已取消上一次跳转");
            self.seek_cancelled = Arc::new(AtomicBool::new(false));
            let cancelled = self.seek_cancelled.clone();
            self.seek_serial += 1;
            let serial = self.seek_serial;
            let generation = self.generation;
            let tx = self.tx.clone();
            self.pending_seek = Some((
                Instant::now() + Duration::from_secs(10),
                reply.clone(),
                request["reply"].as_str() == Some("light"),
            ));
            let null = self.player.null;
            if !self.pool.execute(move || {
                let result = input.prepare(&track, position, cancelled, null);
                let _ = tx.send(Event::SeekReady(generation, serial, result));
            }) {
                self.pending_seek = None;
                self.seek_cancelled.store(true, Ordering::Relaxed);
                return Err(worker_busy());
            }
            Ok(())
        })();
        if let Err(error) = result {
            let _ = reply.send(Err(error));
        }
    }
    fn playback_failed(&mut self, mut error: Error) {
        let paused = self.phase == "paused" || self.pause_after_load;
        if error.code != "audio_device"
            && error.code != "cancelled"
            && self.current().is_some_and(|t| t.path.is_empty())
            && !self.current_source.is_empty()
            && self.rejected_sources.insert(self.current_source.clone())
        {
            self.source_failures
                .push(format!("{}: {}", self.current_source, error));
            let excluded = self.rejected_sources.clone();
            if self
                .begin_attempt(self.index, self.requested_quality.clone(), excluded, paused)
                .is_ok()
            {
                return;
            }
        }
        error.details.extend(self.source_failures.clone());
        eprintln!(
            "播放失败，{}: {}",
            self.current().map(|t| t.title.as_str()).unwrap_or_default(),
            error
        );
        self.failed_indices.insert(self.index);
        let next = if error.code == "audio_device" || self.failed_indices.len() >= self.queue.len()
        {
            None
        } else if self.settings.mode == "shuffle" {
            (0..self.queue.len() * 2)
                .map(|_| self.shuffle.next(self.queue.len(), self.index))
                .find(|i| !self.failed_indices.contains(i))
                .or_else(|| (0..self.queue.len()).find(|i| !self.failed_indices.contains(i)))
        } else {
            (1..self.queue.len())
                .map(|offset| self.index + offset)
                .take_while(|i| self.settings.mode != "list" || *i < self.queue.len())
                .map(|i| i % self.queue.len())
                .find(|i| !self.failed_indices.contains(i))
        };
        if let Some(index) = next {
            match self.begin_paused(index, self.settings.quality.clone(), paused) {
                Ok(()) => return,
                Err(next_error) => error = next_error,
            }
        }
        self.stop();
        self.phase = "error".into();
        if self.failed_indices.len() > 1 {
            error.details.push(format!(
                "已跳过 {} 首无法播放的歌曲",
                self.failed_indices.len()
            ));
        }
        self.error = Some(error);
    }
    fn tick(&mut self) {
        if self
            .visualizer_seen
            .is_some_and(|seen| seen.elapsed() > Duration::from_secs(2))
        {
            self.player.set_visualizer(false);
            self.visualizer_seen = None;
        }
        if self
            .pending_seek
            .as_ref()
            .is_some_and(|(deadline, _, _)| Instant::now() >= *deadline)
        {
            self.cancel_seek("等待跳转位置缓冲超时，请稍后重试");
        }
        if let Some(paused) = self.pending_restart.take() {
            let quality = self.settings.quality.clone();
            if let Err(error) = self.begin_paused(self.index, quality, paused) {
                self.playback_failed(error);
            }
            return;
        }
        if self.player.take_gapless_boundary() {
            self.finish_queued_transition();
        }
        self.queue_gapless_when_ready();
        if !self.player.null
            && self.phase == "playing"
            && self.last_device_check.elapsed() >= Duration::from_millis(500)
        {
            self.last_device_check = Instant::now();
            let current_dev = crate::player::current_default_device_name();
            let dev_changed = self.player.stream_device_name().is_some()
                && self.player.stream_device_name() != current_dev.as_deref();
            let dev_stalled = self.player.is_device_stalled();
            if dev_changed || dev_stalled {
                eprintln!(
                    "音频输出设备已变动或中断（{} -> {}），自动暂停播放",
                    self.player.stream_device_name().unwrap_or("未知"),
                    current_dev.as_deref().unwrap_or("无可用设备")
                );
                self.player.pause(true);
                self.player.reset_stream();
                self.phase = "paused".into();
                return;
            }
        }
        if self.phase == "playing" && self.player.buffering() {
            let since = self.buffering_since.get_or_insert_with(|| {
                eprintln!(
                    "音频缓冲不足，等待供数（当前歌曲第 {} 次）",
                    self.player.underruns()
                );
                Instant::now()
            });
            if since.elapsed() >= Duration::from_secs(15) {
                self.playback_failed(Error::coded(
                    "playback_stall",
                    "音频供数持续中断超过 15 秒，尝试重试或备用音源",
                ));
                return;
            }
        } else if let Some(since) = self.buffering_since.take() {
            if self.phase == "playing" {
                eprintln!(
                    "音频缓冲恢复（等待 {:.2} 秒）",
                    since.elapsed().as_secs_f64()
                );
            }
        }
        self.check_preload();
        if self.phase != "playing" || !self.player.finished() {
            return;
        }
        if let Some(coord) = self.audio_input.as_ref().and_then(|i| i.stream.as_ref()) {
            // Download failures arrive as events; an unfinished or invalid body
            // must not masquerade as a natural end and reset the skip history.
            if !coord.completed.load(Ordering::Acquire) || coord.failed.load(Ordering::Acquire) {
                return;
            }
        }
        if let Some(error) = self.player.end_error() {
            self.playback_failed(error);
            return;
        }
        if let Err(error) = self.advance(false, true) {
            self.playback_failed(error);
        }
    }
    fn enqueue_job(&mut self, request: &Value) -> Result<()> {
        let track = if request["track"].is_object() {
            serde_json::from_value(request["track"].clone())?
        } else {
            self.current()
                .cloned()
                .ok_or_else(|| Error::new("请先选择歌曲"))?
        };
        if !track.path.is_empty() {
            return Err(Error::new("该歌曲已经在本地"));
        }
        let quality = request["quality"]
            .as_str()
            .unwrap_or(&self.settings.quality)
            .to_string();
        if !QUALITIES.contains(&quality.as_str()) {
            return Err(Error::new("音质无效"));
        }
        let directory = request["directory"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                self.paths
                    .home
                    .parent()
                    .unwrap_or(&self.paths.home)
                    .join("downloads")
                    .to_string_lossy()
                    .into()
            });
        if directory.trim().is_empty() {
            return Err(Error::coded("download_directory", "下载目录不能为空"));
        }
        let directory = crate::cli::expand_path(directory.trim());
        let directory = if directory.is_absolute() {
            directory
        } else {
            std::env::current_dir()?.join(directory)
        };
        let directory = directory.to_string_lossy().into_owned();
        let save_lyrics = request["lyrics"].as_bool().unwrap_or(true);
        let direct = self.settings.direct
            || self.direct_override
            || request["direct"].as_bool().unwrap_or(false);
        if self.jobs.iter().any(|j| {
            j.track.id == track.id
                && j.requested_quality == quality
                && j.directory == directory
                && j.lyrics == save_lyrics
                && j.direct == direct
                && j.is_pending()
        }) {
            return Ok(());
        }
        if self.jobs.iter().filter(|j| j.is_pending()).count() >= MAX_PENDING_DOWNLOADS {
            return Err(Error::new("最多同时保留 10 项未完成下载"));
        }
        self.job_sequence += 1;
        let id = format!("d{}", self.job_sequence);
        self.jobs.push(Job {
            id: id.clone(),
            track,
            phase: "queued".into(),
            requested_quality: quality,
            directory,
            lyrics: save_lyrics,
            direct,
            overwrite: request["force"].as_bool().unwrap_or(false),
            ..Default::default()
        });
        self.bump_downloads();
        self.job_controls.insert(
            id.clone(),
            JobControl {
                cancelled: Arc::new(AtomicBool::new(false)),
                serial: 1,
            },
        );
        self.job_queue.push_back(id);
        self.kick_download();
        Ok(())
    }
    fn prune_download_history(&mut self) {
        let mut excess = self
            .jobs
            .iter()
            .filter(|job| !job.is_pending())
            .count()
            .saturating_sub(DOWNLOAD_HISTORY_LIMIT);
        if excess == 0 {
            return;
        }
        let mut removed = HashSet::new();
        self.jobs.retain(|job| {
            if excess > 0 && !job.is_pending() {
                excess -= 1;
                removed.insert(job.id.clone());
                false
            } else {
                true
            }
        });
        self.job_controls.retain(|id, _| !removed.contains(id));
        self.job_queue.retain(|id| !removed.contains(id));
        self.bump_downloads();
    }
    fn kick_download(&mut self) {
        if self.job_active.is_some() {
            return;
        }
        // Cancellations and expired history must not block later queued jobs,
        // nor recurse through stale entries on the service thread's stack.
        let index = loop {
            let Some(id) = self.job_queue.pop_front() else {
                return;
            };
            if let Some(index) = self
                .jobs
                .iter()
                .position(|job| job.id == id && job.phase == "queued")
            {
                break index;
            }
        };
        let job = &mut self.jobs[index];
        let id = job.id.clone();
        job.phase = "resolving".into();
        let job = job.clone();
        self.bump_downloads();
        let Some(control) = self.job_controls.get(&id) else {
            self.jobs[index].phase = "error".into();
            self.jobs[index].error = "下载任务控制状态丢失".into();
            self.bump_downloads();
            return;
        };
        let serial = control.serial;
        let cancelled = control.cancelled.clone();
        self.job_active = Some((id.clone(), serial));
        let tx = self.tx.clone();
        let provider = Provider::with_sources(job.direct, self.paths.home.clone());
        let rejected_id = id.clone();
        if !self.pool.execute(move || {
            let result = (|| {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(Error::coded("cancelled", "已取消"));
                }
                prepare_download_directory(&job.directory)?;
                let mut excluded = HashSet::new();
                let path = loop {
                    let (source, stream) = provider.resolve(
                        &job.track,
                        &job.requested_quality,
                        cancelled.clone(),
                        &excluded,
                    )?;
                    excluded.insert(source);
                    let basename = format!(
                        "{} - {} [{}-{}]",
                        job.track.artist,
                        job.track.title,
                        job.track.id.replace(':', "-"),
                        stream.quality
                    );
                    let safe: String = basename
                        .chars()
                        .map(|c| {
                            if c.is_control() || "\\/:*?\"<>|".contains(c) {
                                '_'
                            } else {
                                c
                            }
                        })
                        .collect();
                    let path = PathBuf::from(&job.directory).join(format!(
                        "{}{}",
                        safe.trim_matches(['.', ' ']),
                        stream.extension
                    ));
                    if path.exists() && !job.overwrite {
                        return Err(Error::new("文件已存在，覆盖需 --force"));
                    }
                    let staging = tempfile::Builder::new()
                        .prefix(".wocli-download-")
                        .tempdir_in(&job.directory)?;
                    let candidate = staging.path().join(format!("audio{}", stream.extension));
                    let _ = tx.send(Event::JobPhase(
                        id.clone(),
                        serial,
                        "downloading".into(),
                        stream.quality.clone(),
                    ));
                    let downloaded = provider
                        .download(&stream, &candidate, true, &cancelled, |received, total| {
                            let _ =
                                tx.send(Event::JobProgress(id.clone(), serial, received, total));
                        })
                        .and_then(|bytes| {
                            // An endpoint can pass a probe and later return a preview/error body.
                            let validation = AudioInput {
                                path: candidate.clone(),
                                hint: stream.extension.trim_start_matches('.').into(),
                                stream: None,
                            }
                            .prepare(
                                &job.track,
                                0.,
                                cancelled.clone(),
                                true,
                            );
                            match validation {
                                Ok(audio) => {
                                    drop(audio);
                                    if cancelled.load(Ordering::Relaxed) {
                                        return Err(Error::coded("cancelled", "已取消"));
                                    }
                                    crate::download_file::commit(
                                        &candidate,
                                        &path,
                                        job.overwrite,
                                        &cancelled,
                                    )?;
                                    Ok(bytes)
                                }
                                Err(error) => Err(error),
                            }
                        });
                    match downloaded {
                        Ok(_) => break path,
                        Err(error)
                            if ["network", "incomplete_audio", "decode_error"]
                                .contains(&error.code.as_str()) =>
                        {
                            continue
                        }
                        Err(error) => return Err(error),
                    }
                };
                let mut warning = String::new();
                if job.lyrics && !cancelled.load(Ordering::Relaxed) {
                    let _ = tx.send(Event::JobPhase(
                        id.clone(),
                        serial,
                        "lyrics".into(),
                        String::new(),
                    ));
                    match provider.lyrics(&job.track) {
                        Ok(text) if !lyrics::parse(&text).is_empty() => {
                            let write_lyric = (|| -> std::io::Result<()> {
                                let mut options = OpenOptions::new();
                                options.write(true);
                                if job.overwrite {
                                    options.create(true).truncate(true);
                                } else {
                                    options.create_new(true);
                                }
                                options
                                    .open(path.with_extension("lrc"))?
                                    .write_all(text.as_bytes())
                            })();
                            if write_lyric.is_err() {
                                warning = "音频已保存，歌词文件已存在或无法写入".into();
                            }
                        }
                        _ => warning = "音频已保存，未取得歌词".into(),
                    }
                }
                Ok((path.to_string_lossy().into_owned(), warning))
            })();
            let _ = tx.send(Event::JobDone(id, serial, result));
        }) {
            self.event(Event::JobDone(rejected_id, serial, Err(worker_busy())));
        }
    }
    fn dispatch(&mut self, request: Value) -> Result<Value> {
        let from_widget = request["op"] == "widget_action";
        let op = if from_widget {
            let action = request["action"].as_str().unwrap_or_default();
            if !["prev", "next", "pause", "resume"].contains(&action) {
                return Err(Error::coded("invalid_widget_action", "不支持的小组件操作"));
            }
            // Validate and execute in this same service event. A card can remain
            // cached by Windows after the track, playback state or privacy mode
            // changes; its old buttons must not control the new playback.
            let snapshot = self.lyrics_snapshot();
            if !self.widget_config_path.as_ref().is_some_and(|path| {
                crate::widgets::action_allowed_at(path, &self.paths).unwrap_or(false)
            }) || !self.settings.lyrics_bar
                || self.boss
                || !matches!(self.phase.as_str(), "playing" | "paused")
                || snapshot["track_id"].as_str().unwrap_or_default().is_empty()
                || request["track_id"] != snapshot["track_id"]
                || request["state"].as_str() != Some(self.phase.as_str())
                || (action == "pause" && self.phase != "playing")
                || (action == "resume" && self.phase != "paused")
            {
                return Err(Error::coded(
                    "stale_widget_action",
                    "播放或隐私状态已变化，请等待小组件刷新",
                ));
            }
            action
        } else {
            request["op"].as_str().unwrap_or_default()
        };
        if op == "play"
            && request.get("play_token").is_some()
            && (request["play_token"].as_str().is_none()
                || request["play_token"].as_str() != self.play_token.as_deref())
        {
            return Err(Error::coded("cancelled", "播放操作已变化，已取消过期推荐"));
        }
        // Commands from the tray, hardware keys, CLI and MCP all share this
        // boundary. Only an explicit boss action may release concealment.
        if self.boss && matches!(op, "prepare_play" | "play" | "next" | "prev") {
            return Err(Error::coded(
                "boss_active",
                "老板模式已开启，请先执行 wocli boss off 再播放或切歌",
            ));
        }
        if op == "prepare_play" {
            let token = format!("{:032x}", rand::random::<u128>());
            self.play_token = Some(token.clone());
            return Ok(json!({"play_token": token}));
        }
        if [
            "play",
            "pause",
            "resume",
            "toggle",
            "stop",
            "next",
            "prev",
            "retry",
            "queue_add",
            "queue_remove",
            "queue_clear",
            "boss",
            "shutdown",
        ]
        .contains(&op)
        {
            self.play_token = None;
        }
        if [
            "play",
            "retry",
            "next",
            "prev",
            "queue_add",
            "queue_remove",
            "queue_clear",
        ]
        .contains(&op)
        {
            self.failed_indices.clear();
        }
        match op {
            "lyrics_snapshot" => return Ok(self.lyrics_snapshot()),
            "status" | "status_light" => {
                if request["visualizer"].as_bool() == Some(true) {
                    self.player.set_visualizer(true);
                    self.visualizer_seen = Some(Instant::now());
                }
                if op == "status_light" {
                    return Ok(serde_json::to_value(
                        self.light_status(request["lyrics"].as_bool() == Some(true)),
                    )?);
                }
            }
            "queue_snapshot" => {
                return Ok(serde_json::to_value(QueueSnapshot {
                    session: self.session_id(),
                    revision: self.queue_revision,
                    tracks: self.queue.clone(),
                    index: self.index,
                })?);
            }
            "queue_page" => {
                let offset = request["offset"].as_u64().unwrap_or(0);
                let limit = request["limit"].as_u64().unwrap_or(20);
                if offset > 100_000 || !(1..=100).contains(&limit) {
                    return Err(Error::new("offset 应为 0–100000，limit 应为 1–100"));
                }
                let total = self.queue.len();
                let start = (offset as usize).min(total);
                let end = start.saturating_add(limit as usize).min(total);
                let current_index = (total > 0).then(|| self.index.min(total - 1) + 1);
                return Ok(json!({
                    "items": self.queue[start..end],
                    "offset": offset,
                    "limit": limit,
                    "total": total,
                    "next_offset": (end < total).then_some(end),
                    "current_index": current_index,
                }));
            }
            "lyrics_snapshot_full" => {
                return Ok(serde_json::to_value(LyricsSnapshot {
                    session: self.session_id(),
                    revision: self.lyrics_revision,
                    text: self.lyric_text.clone(),
                })?);
            }
            "downloads_snapshot" => {
                return Ok(serde_json::to_value(DownloadsSnapshot {
                    session: self.session_id(),
                    revision: self.downloads_revision,
                    jobs: self.jobs.clone(),
                })?);
            }
            "play" => {
                // Validate the entire replacement before changing the current
                // queue: the old audio and its metadata must stay together.
                let tracks: Option<Vec<Track>> = request
                    .get("tracks")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()?;
                let index = match request.get("index") {
                    Some(value) => value
                        .as_u64()
                        .and_then(|v| usize::try_from(v).ok())
                        .ok_or_else(|| Error::new("队列序号无效"))?,
                    None => {
                        if tracks.is_some() {
                            0
                        } else {
                            self.index
                        }
                    }
                };
                if index >= tracks.as_ref().unwrap_or(&self.queue).len() {
                    return Err(Error::new("队列序号无效"));
                }
                if tracks.is_none() {
                    if let Some(value) = request.get("track_id") {
                        let expected = value.as_str().ok_or_else(|| Error::new("歌曲 ID 无效"))?;
                        if self
                            .queue
                            .get(index)
                            .is_none_or(|track| track.id != expected)
                        {
                            return Err(Error::coded(
                                "queue_changed",
                                "队列已变化，请重新选择歌曲",
                            ));
                        }
                    }
                }
                let quality = match request.get("quality").filter(|value| !value.is_null()) {
                    Some(value) => value.as_str().ok_or_else(|| Error::new("音质无效"))?,
                    None => &self.settings.quality,
                }
                .to_string();
                if !QUALITIES.contains(&quality.as_str()) {
                    return Err(Error::new("音质无效"));
                }
                if let Some(tracks) = tracks {
                    self.store.remember(&tracks)?;
                    self.queue = tracks;
                    self.bump_queue();
                    self.persist()?;
                }
                self.boss_previous_phase = None;
                self.direct_override = request["direct"].as_bool().unwrap_or(false);
                self.shuffle.reset(self.queue.len(), index);
                self.begin(index, quality)?;
            }
            "retry" => {
                if !self.boss && self.phase != "loading" {
                    if let Some(direct) = request["direct"].as_bool() {
                        self.direct_override = direct;
                    }
                    self.begin(
                        self.index,
                        request["quality"]
                            .as_str()
                            .unwrap_or(&self.requested_quality)
                            .to_string(),
                    )?;
                }
            }
            "lyrics_retry" => {
                if self.lyric_status != "loading" {
                    self.start_lyrics();
                }
            }
            "pause" | "resume" | "toggle" => {
                if self.boss {
                    // Media keys must not restart sound while the screen is concealed.
                    // An explicit pause/stop also cancels automatic resume on exit.
                    if op == "pause" {
                        self.boss_previous_phase = None;
                    }
                    return self.reply_for(&request);
                }
                if self.phase == "loading" && op == "resume" {
                    // Resume may arrive while a paused track is being retried
                    // or replaced. Apply it to the pending load as well.
                    self.pause_after_load = false;
                } else if self.phase == "loading" && (op == "toggle" || op == "pause") {
                    self.stop();
                } else if ["playing", "paused"].contains(&self.phase.as_str()) {
                    let paused = op == "pause" || (op == "toggle" && self.phase == "playing");
                    if paused {
                        self.cancel_reattach();
                        self.player.pause(true);
                        self.phase = "paused".into();
                    } else {
                        let need_reattach = if self.player.null {
                            false
                        } else {
                            let current_dev = crate::player::current_default_device_name();
                            let dev_changed = self.player.stream_device_name().is_some()
                                && self.player.stream_device_name() != current_dev.as_deref();
                            self.player.stream_is_none() || dev_changed
                        };
                        if need_reattach && self.audio_input.is_some() && self.current().is_some() {
                            self.reattach_player(false)?;
                        } else {
                            self.player.pause(false);
                            self.phase = "playing".into();
                        }
                    }
                } else if op == "pause" && self.phase == "stopped" {
                    // 已经处于停止状态，无需重复报错
                } else if (op == "toggle" || op == "resume") && self.phase == "stopped" {
                    if !self.queue.is_empty() {
                        let idx = self.index.min(self.queue.len().saturating_sub(1));
                        self.begin(idx, self.settings.quality.clone())?;
                    } else {
                        let favs = self.store.favorites().unwrap_or_default();
                        if !favs.is_empty() {
                            self.queue = favs;
                            self.bump_queue();
                            self.index = 0;
                            self.shuffle.reset(self.queue.len(), self.index);
                            self.begin(0, self.settings.quality.clone())?;
                        } else {
                            return Err(Error::new("当前没有可暂停或继续的音频"));
                        }
                    }
                } else if (op == "toggle" || op == "resume") && self.phase == "error" {
                    if !self.queue.is_empty() {
                        let idx = self.index.min(self.queue.len().saturating_sub(1));
                        self.begin(idx, self.settings.quality.clone())?;
                    } else {
                        return Err(Error::new("当前没有可暂停或继续的音频"));
                    }
                } else {
                    return Err(Error::new("当前没有可暂停或继续的音频"));
                }
            }
            "stop" => {
                self.boss_previous_phase = None;
                self.stop();
            }
            "next" => self.advance(false, false)?,
            "prev" => self.advance(true, false)?,
            "volume" | "mode" | "config" => {
                let key = if op == "config" {
                    request["key"].as_str().unwrap_or_default()
                } else {
                    op
                };
                let mut settings = self.settings.clone();
                match key {
                    "volume" => {
                        settings.volume = request["value"]
                            .as_u64()
                            .filter(|v| *v <= 100)
                            .ok_or_else(|| Error::new("音量应为 0–100"))?
                            as u8;
                    }
                    "quality" => {
                        settings.quality = request["value"]
                            .as_str()
                            .ok_or_else(|| Error::new("音质无效"))?
                            .into()
                    }
                    "mode" => {
                        settings.mode = request["value"]
                            .as_str()
                            .ok_or_else(|| Error::new("播放方式无效"))?
                            .into()
                    }
                    "direct" => {
                        settings.direct = request["value"]
                            .as_bool()
                            .ok_or_else(|| Error::new("direct 应为 true 或 false"))?
                    }
                    "lyric_offset" => {
                        settings.lyric_offset = request["value"]
                            .as_i64()
                            .ok_or_else(|| Error::new("歌词偏移应为毫秒整数"))?
                    }
                    "lyrics_bar" => {
                        settings.lyrics_bar = request["value"]
                            .as_bool()
                            .ok_or_else(|| Error::new("lyrics_bar 应为 true 或 false"))?
                    }
                    "lyrics_bar_position" => {
                        let pos = request["value"]
                            .as_str()
                            .ok_or_else(|| Error::new("lyrics_bar_position 应为字符串"))?;
                        if !["auto", "left", "right"].contains(&pos) {
                            return Err(Error::new("lyrics_bar_position 应为 auto、left 或 right"));
                        }
                        settings.lyrics_bar_position = pos.to_string();
                    }
                    "tray" => {
                        settings.tray = request["value"]
                            .as_bool()
                            .ok_or_else(|| Error::new("tray 应为 true 或 false"))?
                    }
                    "theme" => {
                        let theme = request["value"]
                            .as_str()
                            .ok_or_else(|| Error::new("theme 应为字符串"))?;
                        if !crate::theme::Theme::is_valid(theme) {
                            return Err(Error::new(
                                "未知主题，可选：default, transparent, catppuccin, tokyo-night, nord, gruvbox, dracula",
                            ));
                        }
                        settings.theme = crate::theme::Theme::normalize_id(theme).to_string();
                    }
                    "gapless" => {
                        let value = match &request["value"] {
                            Value::Bool(b) => *b,
                            Value::String(s) => match s.as_str() {
                                "true" | "1" | "on" => true,
                                "false" | "0" | "off" => false,
                                _ => return Err(Error::new("gapless 应为 true 或 false")),
                            },
                            _ => return Err(Error::new("gapless 应为 true 或 false")),
                        };
                        settings.gapless = value;
                        if !value {
                            self.cancel_preload();
                        }
                    }
                    _ => return Err(Error::new("未知配置项")),
                }
                if !MODES.contains(&settings.mode.as_str()) {
                    return Err(Error::new("播放方式无效"));
                }
                self.paths.save_settings(&settings)?;
                if settings.mode != self.settings.mode {
                    self.shuffle.reset(self.queue.len(), self.index);
                }
                if settings.mode != self.settings.mode || settings.quality != self.settings.quality
                {
                    self.cancel_preload();
                }
                self.player.volume(settings.volume);
                self.settings = settings;
            }
            "volume_delta" => {
                let delta = request["delta"]
                    .as_i64()
                    .filter(|delta| (-100..=100).contains(delta))
                    .ok_or_else(|| Error::new("音量增量应为 -100–100 的整数"))?;
                let volume = (i16::from(self.settings.volume) + delta as i16).clamp(0, 100) as u8;
                if volume != self.settings.volume {
                    let mut settings = self.settings.clone();
                    settings.volume = volume;
                    self.paths.save_settings(&settings)?;
                    self.player.volume(volume);
                    self.settings = settings;
                }
            }
            "like" => {
                let track = if request["track"].is_object() {
                    serde_json::from_value(request["track"].clone())?
                } else {
                    self.current()
                        .cloned()
                        .ok_or_else(|| Error::new("请先选择歌曲"))?
                };
                self.store.favorite(&track)?;
            }
            "queue_add" => {
                let tracks: Vec<Track> = serde_json::from_value(request["tracks"].clone())?;
                self.store.remember(&tracks)?;
                if request["next"].as_bool().unwrap_or(false) {
                    let at = (self.index + 1).min(self.queue.len());
                    self.queue.splice(at..at, tracks);
                } else {
                    self.queue.extend(tracks);
                }
                self.bump_queue();
                self.cancel_preload();
                self.shuffle.reset(self.queue.len(), self.index);
                self.persist()?;
            }
            "queue_remove" => {
                self.cancel_preload();
                let index = request["index"]
                    .as_u64()
                    .ok_or_else(|| Error::new("队列序号无效"))?
                    as usize;
                if index >= self.queue.len() {
                    return Err(Error::new("队列序号无效"));
                }
                if request["track_id"]
                    .as_str()
                    .is_some_and(|id| id != self.queue[index].id)
                {
                    return Err(Error::new("队列已变化，请重新选择歌曲"));
                }
                let current = index == self.index;
                if current && self.boss {
                    self.boss_previous_phase = None;
                }
                let active = ["playing", "paused", "loading"].contains(&self.phase.as_str());
                let paused = self.phase == "paused" || self.pause_after_load;
                self.queue.remove(index);
                self.bump_queue();
                if index < self.index {
                    self.index -= 1;
                }
                if self.queue.is_empty() {
                    self.index = 0;
                    self.stop();
                } else if current {
                    self.index = self.index.min(self.queue.len() - 1);
                    if active {
                        self.begin_paused(self.index, self.settings.quality.clone(), paused)?;
                    } else {
                        self.stop();
                    }
                }
                if current && self.phase == "stopped" {
                    self.replace_lyrics(String::new());
                    self.lyric_lines.clear();
                    self.lyric_status = "idle".into();
                    self.lyric_error.clear();
                    self.quality.clear();
                }
                self.shuffle.reset(self.queue.len(), self.index);
                self.persist()?;
            }
            "queue_clear" => {
                self.boss_previous_phase = None;
                self.stop();
                self.queue.clear();
                self.bump_queue();
                self.replace_lyrics(String::new());
                self.lyric_lines.clear();
                self.lyric_status = "idle".into();
                self.lyric_error.clear();
                self.index = 0;
                self.shuffle.reset(0, 0);
                self.persist()?;
            }
            "download" => self.enqueue_job(&request)?,
            "download_cancel" | "download_retry" => {
                let id = request["id"].as_str().unwrap_or_default();
                let index = self
                    .jobs
                    .iter()
                    .position(|j| j.id == id)
                    .ok_or_else(|| Error::new("找不到下载任务"))?;
                if op == "download_retry"
                    && ["error", "cancelled"].contains(&self.jobs[index].phase.as_str())
                    && self.jobs.iter().filter(|job| job.is_pending()).count()
                        >= MAX_PENDING_DOWNLOADS
                {
                    return Err(Error::new("最多同时保留 10 项未完成下载"));
                }
                let job = &mut self.jobs[index];
                let control = self
                    .job_controls
                    .get_mut(id)
                    .ok_or_else(|| Error::new("下载任务状态已过期或丢失"))?;
                if op == "download_cancel" {
                    if job.phase == "queued" {
                        control.cancelled.store(true, Ordering::Relaxed);
                        job.phase = "cancelled".into();
                        self.job_queue.retain(|queued| queued != id);
                    } else if ["resolving", "downloading", "lyrics"].contains(&job.phase.as_str()) {
                        control.cancelled.store(true, Ordering::Relaxed);
                        job.phase = "cancelling".into();
                    }
                } else if ["error", "cancelled"].contains(&job.phase.as_str()) {
                    control.serial += 1;
                    control.cancelled = Arc::new(AtomicBool::new(false));
                    job.phase = "queued".into();
                    job.received = 0;
                    job.total = 0;
                    job.error.clear();
                    job.warning.clear();
                    self.job_queue.retain(|queued| queued != id);
                    self.job_queue.push_back(id.into());
                }
                self.bump_downloads();
                self.prune_download_history();
                self.kick_download();
            }
            "boss" => {
                if request.get("active").is_some_and(|v| !v.is_boolean()) {
                    return Err(Error::new("老板模式 active 应为 true 或 false"));
                }
                let target = if let Some(v) = request["active"].as_bool() {
                    v
                } else {
                    !self.boss
                };
                if target == self.boss {
                    return self.reply_for(&request);
                }
                self.boss = target;
                if self.boss {
                    self.cancel_reattach();
                    if self.phase == "playing" {
                        self.boss_previous_phase = Some("playing".into());
                        self.player.pause(true);
                        self.phase = "paused".into();
                    } else if self.phase == "loading" {
                        // A background retry can be preparing audio that must
                        // stay paused. Preserve that intent across stop().
                        self.boss_previous_phase = Some(
                            if self.pause_after_load {
                                "paused_loading"
                            } else {
                                "loading"
                            }
                            .into(),
                        );
                        self.stop();
                    } else {
                        self.boss_previous_phase = Some(self.phase.clone());
                    }
                } else if let Some(prev) = self.boss_previous_phase.take() {
                    if prev == "playing" {
                        if self.phase == "paused" {
                            let need_reattach = if self.player.null {
                                false
                            } else {
                                let current_dev = crate::player::current_default_device_name();
                                let dev_changed = self.player.stream_device_name().is_some()
                                    && self.player.stream_device_name() != current_dev.as_deref();
                                self.player.stream_is_none() || dev_changed
                            };
                            if need_reattach
                                && self.audio_input.is_some()
                                && self.current().is_some()
                            {
                                self.reattach_player(false)?;
                            } else {
                                self.player.pause(false);
                                self.phase = "playing".into();
                            }
                        }
                    } else if prev == "loading" {
                        if self.phase == "paused" {
                            let need_reattach = if self.player.null {
                                false
                            } else {
                                let current_dev = crate::player::current_default_device_name();
                                let dev_changed = self.player.stream_device_name().is_some()
                                    && self.player.stream_device_name() != current_dev.as_deref();
                                self.player.stream_is_none() || dev_changed
                            };
                            if need_reattach
                                && self.audio_input.is_some()
                                && self.current().is_some()
                            {
                                self.reattach_player(false)?;
                            } else {
                                self.player.pause(false);
                                self.phase = "playing".into();
                            }
                        } else if self.phase == "stopped" && !self.queue.is_empty() {
                            self.begin(self.index, self.requested_quality.clone())?;
                        }
                    } else if prev == "paused_loading"
                        && self.phase == "stopped"
                        && !self.queue.is_empty()
                    {
                        self.begin_paused(self.index, self.requested_quality.clone(), true)?;
                    }
                }
            }
            "shutdown" => {
                self.stop();
                self.quit.store(true, Ordering::Relaxed);
            }
            _ => return Err(Error::new("未知后台操作")),
        }
        if from_widget {
            Ok(self.lyrics_snapshot())
        } else {
            self.reply_for(&request)
        }
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::Call(call) => {
                if matches!(call.value["op"].as_str(), Some("seek" | "seek_to")) {
                    self.seek_request(call.value, call.reply);
                } else {
                    let result = self.dispatch(call.value);
                    let _ = call.reply.send(result);
                }
            }
            Event::StreamReady(generation, result) => {
                if generation != self.generation {
                    if let Ok((_, _, handle)) = result {
                        handle.coord.mark_cancelled();
                        let _ = fs::remove_file(handle.cache_path);
                    }
                    return;
                }
                match result {
                    Ok((quality, hint, handle)) => {
                        self.cache = Some(handle.cache_path.clone());
                        self.quality = quality;
                        self.prepare_input(AudioInput {
                            path: handle.cache_path,
                            hint,
                            stream: Some(handle.coord),
                        });
                    }
                    Err(error) => self.playback_failed(error),
                }
            }
            Event::StreamFinished(generation, result) => {
                if generation != self.generation {
                    return;
                }
                if let Err(error) = result {
                    if error.code == "network" && self.stream_retries == 0 {
                        let quality = self.requested_quality.clone();
                        let paused = self.phase == "paused" || self.pause_after_load;
                        if let Err(error) = self.begin_attempt(
                            self.index,
                            quality,
                            self.rejected_sources.clone(),
                            paused,
                        ) {
                            self.playback_failed(error);
                        } else {
                            self.stream_retries = 1;
                        }
                    } else if error.code != "cancelled" {
                        self.playback_failed(error);
                    }
                }
            }
            Event::Ready(generation, result) => {
                if generation != self.generation {
                    if let Ok((path, _)) = result {
                        if path.starts_with(self.paths.home.join("cache-rust")) {
                            let _ = fs::remove_file(path);
                        }
                    }
                    return;
                }
                match result {
                    Ok((path, quality)) => {
                        if self.current().is_some_and(|t| t.path.is_empty()) {
                            self.cache = Some(path.clone());
                        }
                        self.quality = quality;
                        let hint = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or_default()
                            .to_string();
                        self.prepare_input(AudioInput {
                            path,
                            hint,
                            stream: None,
                        });
                    }
                    Err(error) => self.playback_failed(error),
                }
            }
            Event::Loaded(generation, result) => {
                if generation != self.generation {
                    return;
                }
                let paused = self.boss || self.pause_after_load;
                let result =
                    result.and_then(|audio| self.player.load(audio, self.settings.volume, paused));
                self.prepare_cancelled = Arc::new(AtomicBool::new(false));
                match result {
                    Ok(()) => {
                        if let Some(track) = self.current() {
                            let _ = self.store.played(track);
                        }
                        self.phase = if paused { "paused" } else { "playing" }.into();
                        self.pause_after_load = false;
                        self.error = None;
                    }
                    Err(error) => self.playback_failed(error),
                }
            }
            Event::Reattached(generation, serial, target_paused, result) => {
                if generation != self.generation
                    || serial != self.reattach_serial
                    || !self.reattach_pending
                {
                    return;
                }
                self.reattach_pending = false;
                self.prepare_cancelled = Arc::new(AtomicBool::new(false));
                let paused = target_paused || self.boss;
                let result =
                    result.and_then(|audio| self.player.load(audio, self.settings.volume, paused));
                match result {
                    Ok(()) => {
                        self.phase = if paused { "paused" } else { "playing" }.into();
                        self.error = None;
                    }
                    Err(error) => self.playback_failed(error),
                }
            }
            Event::SeekReady(generation, serial, result) => {
                if generation != self.generation || serial != self.seek_serial {
                    return;
                }
                let Some((_, reply, light)) = self.pending_seek.take() else {
                    return;
                };
                // Once applied, the source owns this token. Future seeks cancel
                // pending preparation, not the currently playing source.
                self.seek_cancelled = Arc::new(AtomicBool::new(false));
                let result = result
                    .and_then(|audio| {
                        if let Err(error) = self.player.load(
                            audio,
                            self.settings.volume,
                            self.phase == "paused" || self.boss,
                        ) {
                            self.playback_failed(error.clone());
                            return Err(error);
                        }
                        Ok(())
                    })
                    .and_then(|()| {
                        if light {
                            Ok(serde_json::to_value(self.light_status(false))?)
                        } else {
                            Ok(serde_json::to_value(self.status())?)
                        }
                    });
                let _ = reply.send(result);
            }
            Event::Lyrics(generation, serial, result) => {
                if generation != self.generation || serial != self.lyric_serial {
                    return;
                }
                match result {
                    Ok(text) if !lyrics::parse(&text).is_empty() => {
                        if let Some(track) = self.current() {
                            let _ = self.store.save_lyric(&track.id, &text);
                        }
                        self.lyric_lines = lyrics::parse(&text);
                        self.replace_lyrics(text);
                        self.lyric_status = "ready".into();
                        self.lyric_error.clear();
                    }
                    other => {
                        self.lyric_error = other
                            .err()
                            .map(|e| e.message)
                            .unwrap_or_else(|| "暂无匹配歌词".into());
                        self.lyric_status = if self.lyric_text.is_empty() {
                            "unavailable"
                        } else {
                            "ready"
                        }
                        .into();
                    }
                }
            }
            Event::Buffer(generation, received, total) => {
                if generation == self.generation {
                    self.received = received;
                    self.total = total;
                }
            }
            Event::Attempt(generation, attempt) => {
                if generation == self.generation {
                    self.retry_attempt = attempt;
                }
            }
            Event::Source(generation, source, rejected) => {
                if generation == self.generation {
                    self.current_source = source;
                    self.rejected_sources = rejected;
                }
            }
            Event::SourceFailure(generation, source, message) => {
                if generation == self.generation {
                    self.rejected_sources.insert(source.clone());
                    self.source_failures.push(format!("{source}: {message}"));
                    self.current_source.clear();
                }
            }
            Event::JobProgress(id, serial, received, total) => {
                let mut updated = false;
                if self
                    .job_controls
                    .get(&id)
                    .is_some_and(|c| c.serial == serial)
                {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                        if job.received != received || job.total != total {
                            job.received = received;
                            job.total = total;
                            updated = true;
                        }
                    }
                }
                if updated {
                    self.bump_downloads();
                }
            }
            Event::JobPhase(id, serial, phase, quality) => {
                let mut updated = false;
                if self
                    .job_controls
                    .get(&id)
                    .is_some_and(|c| c.serial == serial && !c.cancelled.load(Ordering::Relaxed))
                {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                        job.phase = phase;
                        if !quality.is_empty() {
                            job.quality = quality;
                        }
                        updated = true;
                    }
                }
                if updated {
                    self.bump_downloads();
                }
            }
            Event::JobDone(id, serial, result) => {
                if self.job_active == Some((id.clone(), serial)) {
                    self.job_active = None;
                }
                if self
                    .job_controls
                    .get(&id)
                    .is_some_and(|c| c.serial == serial)
                {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                        match result {
                            Ok((path, warning)) => {
                                job.phase = "done".into();
                                job.path = path;
                                job.warning = warning;
                            }
                            Err(error) => {
                                job.phase = if error.code == "cancelled" {
                                    "cancelled"
                                } else {
                                    "error"
                                }
                                .into();
                                job.error = if error.details.is_empty() {
                                    error.message
                                } else {
                                    format!("{}；{}", error.message, error.details.join("；"))
                                };
                            }
                        }
                    }
                }
                self.bump_downloads();
                self.prune_download_history();
                self.kick_download();
            }
            Event::PreloadReady(generation, index, result) => {
                if !self
                    .preload
                    .as_ref()
                    .is_some_and(|p| p.serial == generation && p.index == index)
                {
                    if let Ok(preloaded) = result {
                        if let Some(path) = preloaded.cache {
                            let _ = fs::remove_file(path);
                        }
                    }
                    return;
                }
                self.preload = None;
                self.preload_blocked = result.is_err();
                if let Ok(preloaded) = result {
                    let needs_lyrics = preloaded.lyrics.is_none();
                    let lyric_index = preloaded.index;
                    if let Some(old) = self.preloaded.take() {
                        if let Some(path) = old.cache {
                            let _ = fs::remove_file(path);
                        }
                    }
                    self.preloaded = Some(preloaded);
                    if needs_lyrics {
                        self.prefetch_lyrics_for(lyric_index);
                    }
                }
            }
            Event::PreloadLyrics(serial, index, result) => {
                if serial != self.prefetch_lyric_serial {
                    return;
                }
                let Ok(text) = result else {
                    return;
                };
                if text.trim().is_empty() {
                    return;
                }
                let Some(track) = self.queue.get(index).cloned() else {
                    return;
                };
                if self.index == index && self.current().is_some_and(|t| t.id == track.id) {
                    if self.lyric_status == "loading" || self.lyric_status == "error" {
                        let _ = self.store.save_lyric(&track.id, &text);
                        self.lyric_lines = lyrics::parse(&text);
                        self.replace_lyrics(text);
                        self.lyric_status = "ready".into();
                        self.lyric_error.clear();
                    }
                } else {
                    self.prefetched_lyrics = Some((track.id, text));
                }
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
fn prepare_preloaded(
    index: usize,
    quality: String,
    source: String,
    input: AudioInput,
    track: &Track,
    cache_path: Option<PathBuf>,
    null: bool,
    cancelled: Arc<AtomicBool>,
    lyrics: Option<String>,
) -> Result<PreloadedTrack> {
    let stream = input.stream.clone();
    let cache = PreloadCache::new(cache_path);
    if cancelled.load(Ordering::Relaxed) {
        if let Some(coord) = &stream {
            coord.mark_cancelled();
        }
        return Err(Error::coded("cancelled", "已取消"));
    }
    match input.prepare(track, 0., cancelled, null) {
        Ok(prepared) => Ok(PreloadedTrack {
            index,
            quality,
            source,
            audio_input: input,
            prepared,
            cache: cache.take(),
            lyrics,
        }),
        Err(error) => {
            // Stop a still-running stream download before the guard removes
            // its partial file. The download thread also cleans up on cancel.
            if let Some(coord) = &stream {
                coord.mark_cancelled();
            }
            Err(error)
        }
    }
}
fn worker_busy() -> Error {
    Error::coded("worker_busy", "后台任务过多，请稍后重试")
}
fn prepare_download_directory(directory: &str) -> Result<()> {
    (|| -> std::io::Result<()> {
        fs::create_dir_all(directory)?;
        let _probe = tempfile::NamedTempFile::new_in(directory)?;
        Ok(())
    })()
    .map_err(|error| {
        Error::coded(
            "download_directory",
            format!("下载目录不可写 {directory}: {error}"),
        )
    })
}
fn handle(mut stream: Stream, tx: Sender<Event>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let result = (|| -> Result<Value> {
        let value = crate::ipc::read_message(stream.try_clone()?)?;
        let (reply, rx) = mpsc::channel();
        tx.send(Event::Call(Call { value, reply }))
            .map_err(|_| Error::new("后台服务正在退出"))?;
        rx.recv_timeout(Duration::from_secs(12))
            .map_err(|_| Error::new("后台响应超时"))?
    })();
    let response = match result {
        Ok(data) => json!({"ok":true,"data":data}),
        Err(error) => {
            json!({"ok":false,"error":error.message,"code":error.code,"details":error.details})
        }
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    if let Err(error) = crate::ipc::write_message(&mut stream, &response) {
        if error.code == "ipc_message_too_large" {
            let _ = crate::ipc::write_message(
                &mut stream,
                &json!({"ok":false,"error":error.message,"code":error.code,"details":[]}),
            );
        }
    }
}
pub fn run(paths: Paths) -> Result<()> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.runtime.join("service.lock"))?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(());
    }
    let _ = fs::remove_file(paths.socket());
    let quit = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        signal_hook::flag::register(signal_hook::consts::SIGTERM, quit.clone())?;
        signal_hook::flag::register(signal_hook::consts::SIGINT, quit.clone())?;
    }
    let (tx, rx): (Sender<Event>, Receiver<Event>) = mpsc::channel();
    let mut service = Service::new(paths.clone(), tx.clone(), quit.clone())?;
    let listening = quit.clone();
    let limiter = Arc::new(crate::pool::ConnectionLimiter::new(16));

    #[cfg(windows)]
    let wake_port: u16;
    // A blocking accept wakes as soon as a client connects. The previous
    // 15 ms WouldBlock sleep added that much latency to every local command.
    // shutdown() connects once to this endpoint to wake the acceptor.
    #[cfg(unix)]
    let acceptor = {
        let listener = std::os::unix::net::UnixListener::bind(paths.socket())?;
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(paths.socket(), fs::Permissions::from_mode(0o600));
        let tx = tx.clone();
        let limiter_clone = limiter.clone();
        thread::spawn(move || {
            while !listening.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if listening.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        if let Some(guard) = limiter_clone.acquire() {
                            let tx = tx.clone();
                            thread::spawn(move || {
                                let _guard = guard;
                                handle(Stream::Unix(stream), tx);
                            });
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
    };

    #[cfg(windows)]
    let acceptor = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        wake_port = listener.local_addr()?.port();
        let port = wake_port;
        let token: String = (0..32)
            .map(|_| format!("{:02x}", rand::random::<u8>()))
            .collect();
        fs::write(paths.socket(), format!("{port}\n{token}\n"))?;
        let tx = tx.clone();
        let expected_token = token;
        let limiter_clone = limiter.clone();
        thread::spawn(move || {
            while !listening.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if listening.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        if let Some(guard) = limiter_clone.acquire() {
                            let tx = tx.clone();
                            let token_auth = expected_token.clone();
                            thread::spawn(move || {
                                let _guard = guard;
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                                let mut bytes = Vec::new();
                                let mut b = [0u8; 1];
                                let mut ok = false;
                                while stream.read(&mut b).is_ok_and(|n| n > 0) {
                                    if b[0] == b'\n' {
                                        ok = true;
                                        break;
                                    }
                                    if b[0] != b'\r' {
                                        bytes.push(b[0]);
                                    }
                                    if bytes.len() > 128 {
                                        break;
                                    }
                                }
                                if ok && String::from_utf8_lossy(&bytes) == token_auth {
                                    handle(Stream::Tcp(stream), tx);
                                }
                            });
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
    };
    while !quit.load(Ordering::Relaxed) {
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(30)) {
            service.event(event);
        }
        service.tick();
    }
    service.stop();
    for control in service.job_controls.values() {
        control.cancelled.store(true, Ordering::Relaxed);
    }
    let _ = service.persist();
    // Wake the blocking acceptor through a real client connection. The Unix
    // socket file stays in place until the thread has joined and closed it.
    #[cfg(unix)]
    let _ = std::os::unix::net::UnixStream::connect(paths.socket());
    #[cfg(windows)]
    let _ = std::net::TcpStream::connect(("127.0.0.1", wake_port));
    drop(service);
    let _ = acceptor.join();
    let _ = fs::remove_file(paths.socket());
    eprintln!("{} 后台已退出", now());
    Ok(())
}

#[cfg(test)]
mod playback_tests {
    use super::*;
    use std::time::Instant;
    struct Harness {
        service: Service,
        rx: Receiver<Event>,
        dir: tempfile::TempDir,
    }
    impl Harness {
        fn new(mode: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("data")).unwrap();
            let (tx, rx) = mpsc::channel();
            let mut service = Service::new(
                Paths {
                    home: dir.path().join("data"),
                    runtime: dir.path().join("run"),
                },
                tx,
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
            service.player.null = true;
            service.settings.mode = mode.into();
            let config_path = dir.path().join("widgets.json");
            fs::write(
                &config_path,
                serde_json::to_vec(&json!({
                    "schema": 1, "mode": "system", "enabled": true,
                    "endpoint_path": std::path::absolute(service.paths.socket()).unwrap(),
                }))
                .unwrap(),
            )
            .unwrap();
            service.widget_config_path = Some(config_path);
            Self { service, rx, dir }
        }
        fn track(&self, name: &str, good: bool) -> Track {
            let path = self.dir.path().join(format!("{name}.wav"));
            fs::write(
                &path,
                if good {
                    crate::player::test_wav(30)
                } else {
                    b"not audio".to_vec()
                },
            )
            .unwrap();
            fs::write(path.with_extension("lrc"), "[00:00]test").unwrap();
            Track::local(&path).unwrap()
        }
        fn pump(&mut self, phase: &str) {
            let deadline = Instant::now() + Duration::from_secs(4);
            while self.service.phase != phase {
                assert!(
                    Instant::now() < deadline,
                    "wanted {phase}, got {}",
                    self.service.phase
                );
                if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(20)) {
                    self.service.event(event);
                }
                self.service.tick();
            }
        }
        fn reattach_event(&mut self) -> Event {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                assert!(Instant::now() < deadline, "audio reattach timed out");
                if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(20)) {
                    if matches!(event, Event::Reattached(..)) {
                        return event;
                    }
                    self.service.event(event);
                }
            }
        }
    }
    impl Drop for Harness {
        fn drop(&mut self) {
            self.service.stop();
        }
    }
    struct BusyPool(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);
    impl BusyPool {
        fn fill(pool: &crate::pool::WorkerPool) -> Self {
            let gate = Self(Arc::new((
                std::sync::Mutex::new(false),
                std::sync::Condvar::new(),
            )));
            let (tx, rx) = mpsc::channel();
            for _ in 0..4 {
                let state = gate.0.clone();
                let tx = tx.clone();
                assert!(pool.execute(move || {
                    let _ = tx.send(());
                    let (lock, wake) = &*state;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = wake.wait(released).unwrap();
                    }
                }));
            }
            for _ in 0..4 {
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            let mut queued = 0;
            while pool.execute(|| {}) {
                queued += 1;
                assert!(queued < 1_000, "worker queue must be bounded");
            }
            gate
        }
    }
    impl Drop for BusyPool {
        fn drop(&mut self) {
            let (lock, wake) = &*self.0;
            *lock.lock().unwrap() = true;
            wake.notify_all();
        }
    }

    #[test]
    fn widget_buttons_from_a_previous_daemon_session_are_rejected() {
        let mut first = Harness::new("list");
        let mut restarted = Harness::new("list");
        let mut track = first.track("widget-restart", true);
        track.id = "歌".repeat(256);
        for harness in [&mut first, &mut restarted] {
            harness.service.queue = vec![track.clone()];
            harness.service.phase = "playing".into();
            // Keep the widest counter representation while leaving room for
            // Harness::drop to advance the generation when it stops playback.
            harness.service.generation = u64::MAX - 1;
        }
        let old = first.service.lyrics_snapshot();
        let current = restarted.service.lyrics_snapshot();
        assert_ne!(old["track_id"], current["track_id"]);
        assert!(current["track_id"].as_str().unwrap().chars().count() <= 320);
        let error = restarted.service.dispatch(json!({
            "op":"widget_action", "action":"pause", "track_id":old["track_id"], "state":"playing",
        })).unwrap_err();
        assert_eq!(error.code, "stale_widget_action");
        assert_eq!(restarted.service.phase, "playing");
    }

    #[test]
    fn widget_buttons_apply_once_to_the_displayed_track_and_state() {
        let mut h = Harness::new("list");
        let tracks = [
            h.track("widget-first", true),
            h.track("widget-second", true),
        ];
        h.service
            .dispatch(json!({"op":"play", "tracks":tracks}))
            .unwrap();
        h.pump("playing");
        let action = |snapshot: &Value, action: &str| {
            json!({
                "op":"widget_action", "action":action,
                "track_id":snapshot["track_id"], "state":snapshot["state"],
            })
        };
        let first = h.service.lyrics_snapshot();
        let paused = h.service.dispatch(action(&first, "pause")).unwrap();
        assert_eq!(paused["state"], "paused");
        assert!(paused.get("queue").is_none());
        assert!(paused.get("lyrics").is_none());
        assert_eq!(
            h.service
                .dispatch(action(&first, "pause"))
                .unwrap_err()
                .code,
            "stale_widget_action"
        );
        let resumed = h.service.dispatch(action(&paused, "resume")).unwrap();
        assert_eq!(resumed["state"], "playing");
        h.service.dispatch(action(&resumed, "next")).unwrap();
        h.pump("playing");
        assert_eq!(h.service.index, 1);
        assert_eq!(
            h.service
                .dispatch(action(&resumed, "next"))
                .unwrap_err()
                .code,
            "stale_widget_action"
        );
        assert_eq!(h.service.index, 1);
        let second = h.service.lyrics_snapshot();
        h.service.dispatch(action(&second, "prev")).unwrap();
        h.pump("playing");
        assert_eq!(h.service.index, 0);
        // Returning to the same song does not revalidate an old card.
        assert_eq!(
            h.service
                .dispatch(action(&first, "pause"))
                .unwrap_err()
                .code,
            "stale_widget_action"
        );
    }

    #[test]
    fn widget_buttons_cannot_bypass_privacy_or_execute_arbitrary_operations() {
        let mut h = Harness::new("list");
        let track = h.track("widget-private", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        let snapshot = h.service.lyrics_snapshot();
        for action in ["toggle", "shutdown", "play", "boss", "config", ""] {
            let error = h
                .service
                .dispatch(json!({"op":"widget_action", "action":action,
                "track_id":snapshot["track_id"], "state":snapshot["state"]}))
                .unwrap_err();
            assert_eq!(error.code, "invalid_widget_action");
        }
        assert!(!h.service.quit.load(Ordering::Relaxed));
        assert_eq!(h.service.phase, "playing");
        for change in [
            json!({"op":"boss", "active":true}),
            json!({"op":"config", "key":"lyrics_bar", "value":false}),
            json!({"op":"stop"}),
        ] {
            h.service
                .dispatch(json!({"op":"boss", "active":false}))
                .unwrap();
            h.service
                .dispatch(json!({"op":"config", "key":"lyrics_bar", "value":true}))
                .unwrap();
            h.service.dispatch(change).unwrap();
            let state = h.service.phase.clone();
            let boss = h.service.boss;
            let play_token = if boss {
                assert_eq!(
                    h.service
                        .dispatch(json!({"op":"prepare_play"}))
                        .unwrap_err()
                        .code,
                    "boss_active"
                );
                Value::Null
            } else {
                h.service.dispatch(json!({"op":"prepare_play"})).unwrap()
            };
            for action in ["prev", "next", "pause", "resume"] {
                let error = h
                    .service
                    .dispatch(json!({"op":"widget_action", "action":action,
                    "track_id":snapshot["track_id"], "state":snapshot["state"]}))
                    .unwrap_err();
                assert_eq!(error.code, "stale_widget_action");
            }
            assert_eq!(h.service.phase, state);
            assert_eq!(h.service.boss, boss);
            assert_eq!(
                h.service.play_token.as_deref(),
                play_token["play_token"].as_str()
            );
        }
        assert_eq!(
            h.service
                .dispatch(json!({"op":"widget_action", "action":"next"}))
                .unwrap_err()
                .code,
            "stale_widget_action"
        );
    }

    #[test]
    fn widget_buttons_recheck_configuration_when_the_request_reaches_the_daemon() {
        let mut h = Harness::new("list");
        let track = h.track("widget-config-race", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        let snapshot = h.service.lyrics_snapshot();
        let request = json!({"op":"widget_action", "action":"pause",
            "track_id":snapshot["track_id"], "state":snapshot["state"]});
        let config_path = h.service.widget_config_path.clone().unwrap();
        let enabled = fs::read(&config_path).unwrap();
        // The provider may have validated a button before another process
        // disables Widgets or selects a different library. Check again here.
        for changed in [
            json!({"schema":1, "mode":"system", "enabled":false,
                "endpoint_path":std::path::absolute(h.service.paths.socket()).unwrap()}),
            json!({"schema":1, "mode":"system", "enabled":true,
                "endpoint_path":h.dir.path().join("other-library-endpoint")}),
            json!({"corrupt":true}),
        ] {
            fs::write(&config_path, serde_json::to_vec(&changed).unwrap()).unwrap();
            assert_eq!(
                h.service.dispatch(request.clone()).unwrap_err().code,
                "stale_widget_action"
            );
            assert_eq!(h.service.phase, "playing");
        }
        fs::remove_file(&config_path).unwrap();
        assert_eq!(
            h.service.dispatch(request.clone()).unwrap_err().code,
            "stale_widget_action"
        );
        assert_eq!(h.service.phase, "playing");
        fs::write(&config_path, enabled).unwrap();
        assert_eq!(h.service.dispatch(request).unwrap()["state"], "paused");
    }

    #[test]
    fn system_lyrics_snapshot_tracks_offsets_and_conceals_inactive_metadata() {
        let mut h = Harness::new("list");
        let mut track = h.track("system-widget", true);
        track.title = "歌".repeat(400);
        h.service
            .store
            .save_lyric(&track.id, "[00:00]第一句\n[00:10]第二句")
            .unwrap();
        h.service
            .dispatch(json!({"op":"play", "tracks":[track.clone()]}))
            .unwrap();
        h.pump("playing");
        let first = h.service.dispatch(json!({"op":"lyrics_snapshot"})).unwrap();
        assert_eq!(first["line"], "第一句");
        assert_eq!(first["title"].as_str().unwrap().chars().count(), 240);
        assert!(first.get("queue").is_none());
        assert!(first.get("lyrics").is_none());
        h.service
            .dispatch(json!({"op":"config", "key":"lyric_offset", "value":10000}))
            .unwrap();
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        let paused = h.service.dispatch(json!({"op":"lyrics_snapshot"})).unwrap();
        assert_eq!(paused["line"], "第二句");
        assert_eq!(paused["state"], "paused");
        h.service
            .dispatch(json!({"op":"boss", "active":true}))
            .unwrap();
        let concealed = h.service.dispatch(json!({"op":"lyrics_snapshot"})).unwrap();
        assert_eq!(concealed["boss"], true);
        for field in ["track_id", "title", "artist", "line"] {
            assert_eq!(concealed[field], "");
        }
        h.service
            .dispatch(json!({"op":"boss", "active":false}))
            .unwrap();
        h.service
            .dispatch(json!({"op":"config", "key":"lyrics_bar", "value":false}))
            .unwrap();
        assert_eq!(h.service.lyrics_snapshot()["line"], "");
        h.service
            .dispatch(json!({"op":"config", "key":"lyrics_bar", "value":true}))
            .unwrap();
        h.service.dispatch(json!({"op":"stop"})).unwrap();
        assert_eq!(h.service.lyrics_snapshot()["title"], "");
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        assert_ne!(h.service.lyrics_snapshot()["track_id"], first["track_id"]);
    }

    #[test]
    fn system_lyrics_cache_accepts_current_results_and_rejects_old_tracks() {
        let mut h = Harness::new("list");
        let track = h.track("system-widget-cache", true);
        h.service
            .store
            .save_lyric(&track.id, "[00:00]cached")
            .unwrap();
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        let generation = h.service.generation;
        let serial = h.service.lyric_serial;
        h.service
            .event(Event::Lyrics(generation, serial, Ok("[00:00]fresh".into())));
        assert_eq!(h.service.lyrics_snapshot()["line"], "fresh");
        h.service.event(Event::Lyrics(
            generation.wrapping_sub(1),
            serial,
            Ok("[00:00]stale".into()),
        ));
        assert_eq!(h.service.lyrics_snapshot()["line"], "fresh");
        h.service.dispatch(json!({"op":"queue_clear"})).unwrap();
        assert!(h.service.lyric_lines.is_empty());
        assert_eq!(h.service.lyrics_snapshot()["line"], "");
    }

    #[test]
    fn a_full_worker_queue_reports_errors_instead_of_sticking_in_loading() {
        let mut h = Harness::new("list");
        let track = h.track("busy", true);
        let _busy = BusyPool::fill(&h.service.pool);
        let error = h
            .service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap_err();
        assert_eq!(error.code, "worker_busy");
        assert_eq!(h.service.phase, "error");
        h.service.start_lyrics();
        assert_eq!(h.service.lyric_status, "error");
        h.service
            .enqueue_job(&json!({"track":Track { id:"kuwo:busy".into(), ..Default::default() }}))
            .unwrap();
        assert_eq!(h.service.jobs[0].phase, "error");
        assert!(h.service.jobs[0].error.contains("后台任务过多"));
        assert!(h.service.job_active.is_none());
    }
    #[test]
    fn a_full_worker_queue_rejects_seek_and_reattach_without_stale_pending_flags() {
        let mut h = Harness::new("list");
        let track = h.track("busy-seek", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        let _busy = BusyPool::fill(&h.service.pool);
        let (reply, rx) = mpsc::channel();
        h.service
            .seek_request(json!({"op":"seek_to", "position":10}), reply);
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(100))
                .unwrap()
                .unwrap_err()
                .code,
            "worker_busy"
        );
        assert!(h.service.pending_seek.is_none());
        assert_eq!(h.service.phase, "playing");
        assert_eq!(
            h.service.reattach_player(false).unwrap_err().code,
            "worker_busy"
        );
        assert!(!h.service.reattach_pending);
        let input = h.service.audio_input.clone().unwrap();
        h.service.prepare_input(input);
        assert_eq!(h.service.phase, "error");
        assert_eq!(h.service.error.as_ref().unwrap().code, "worker_busy");
    }
    #[test]
    fn delayed_recommendations_cannot_override_a_newer_playback_action() {
        for op in [
            "play",
            "pause",
            "resume",
            "toggle",
            "stop",
            "next",
            "prev",
            "retry",
            "queue_clear",
            "boss",
        ] {
            let mut h = Harness::new("list");
            let track = h.track("current", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":[track]}))
                .unwrap();
            h.pump("playing");
            let token =
                h.service.dispatch(json!({"op":"prepare_play"})).unwrap()["play_token"].clone();
            let _ = h.service.dispatch(json!({"op":op}));
            let before = serde_json::to_value(h.service.status()).unwrap();
            let error = h
                .service
                .dispatch(json!({"op":"play", "play_token":token}))
                .unwrap_err();
            assert_eq!(error.code, "cancelled", "{op}");
            let after = serde_json::to_value(h.service.status()).unwrap();
            assert_eq!(before["track"], after["track"], "{op}");
            assert_eq!(before["phase"], after["phase"], "{op}");
            assert_eq!(before["queue"], after["queue"], "{op}");
        }
        let mut h = Harness::new("list");
        let track = h.track("recommendation", true);
        let first = h.service.dispatch(json!({"op":"prepare_play"})).unwrap()["play_token"].clone();
        let token = h.service.dispatch(json!({"op":"prepare_play"})).unwrap()["play_token"].clone();
        assert_eq!(
            h.service
                .dispatch(json!({"op":"play", "play_token":first}))
                .unwrap_err()
                .code,
            "cancelled"
        );
        h.service.dispatch(json!({"op":"status"})).unwrap();
        h.service
            .dispatch(json!({"op":"play", "play_token":token, "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        assert_eq!(
            h.service
                .dispatch(json!({"op":"play", "play_token":token}))
                .unwrap_err()
                .code,
            "cancelled"
        );
        let token = h.service.dispatch(json!({"op":"prepare_play"})).unwrap()["play_token"].clone();
        let (reply, _rx) = mpsc::channel();
        h.service
            .seek_request(json!({"op":"seek_to", "position":2}), reply);
        assert_eq!(
            h.service
                .dispatch(json!({"op":"play", "play_token":token}))
                .unwrap_err()
                .code,
            "cancelled"
        );
    }

    #[test]
    fn bad_tracks_are_skipped_in_every_mode_and_all_bad_queues_terminate() {
        for mode in ["list", "repeat", "single", "shuffle"] {
            let mut h = Harness::new(mode);
            let bad = h.track("bad", false);
            let bad2 = h.track("bad2", false);
            let good = h.track("good", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":[bad, bad2, good]}))
                .unwrap();
            h.pump("playing");
            assert_eq!(h.service.current().unwrap().title, "good", "{mode}");
            let bad = h.track("bad", false);
            let bad2 = h.track("bad2", false);
            h.service
                .dispatch(json!({"op":"play", "tracks":[bad, bad2]}))
                .unwrap();
            h.pump("error");
            assert_eq!(h.service.failed_indices.len(), 2, "{mode}");
            assert!(h.service.error.is_some());
        }
    }
    #[test]
    fn a_device_failure_does_not_skip_the_whole_queue() {
        let mut h = Harness::new("repeat");
        h.service.queue = vec![h.track("one", true), h.track("two", true)];
        h.service
            .playback_failed(Error::coded("audio_device", "no device"));
        assert_eq!(h.service.phase, "error");
        assert_eq!(h.service.index, 0);
    }
    #[test]
    fn sustained_buffer_starvation_is_reported_and_does_not_wait_for_a_120_second_http_timeout() {
        let mut h = Harness::new("single");
        let path = h.dir.path().join("starved.wav");
        let bytes = crate::player::test_wav(20);
        fs::write(&path, &bytes[..40000]).unwrap();
        let coord = Arc::new(crate::stream::StreamCoord::new(bytes.len() as u64));
        coord.notify_progress(40000);
        let input = AudioInput {
            path,
            hint: "wav".into(),
            stream: Some(coord.clone()),
        };
        let track = Track {
            duration: 20.0,
            ..Track::default()
        };
        let audio = input
            .prepare(&track, 0.0, Arc::new(AtomicBool::new(false)), false)
            .unwrap();
        let (player, mut output) = Player::test_output(audio);
        h.service.player = player;
        h.service.audio_input = Some(input);
        h.service.queue = vec![track];
        h.service.phase = "playing".into();
        let ready = Instant::now() + Duration::from_secs(2);
        while h.service.player.buffered_seconds() < 2.25 {
            assert!(Instant::now() < ready);
            thread::sleep(Duration::from_millis(2));
        }
        for _ in 0..32000 {
            output.next();
        }
        assert!(h.service.status().buffering);
        assert_eq!(h.service.status().buffer_underruns, 1);
        h.service.buffering_since = Some(Instant::now() - Duration::from_secs(16));
        h.service.tick();
        assert_eq!(h.service.phase, "error");
        assert_eq!(h.service.error.as_ref().unwrap().code, "playback_stall");
        assert!(coord.cancelled.load(Ordering::Relaxed));
        assert!(!h.service.status().buffering);
    }
    #[test]
    fn midstream_network_failure_retries_once_then_skips() {
        let mut h = Harness::new("single");
        let one = h.track("one", true);
        let two = h.track("two", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[one, two]}))
            .unwrap();
        h.pump("playing");
        h.service.event(Event::StreamFinished(
            h.service.generation,
            Err(Error::coded("network", "broken connection")),
        ));
        assert_eq!(h.service.stream_retries, 1);
        h.pump("playing");
        assert_eq!(h.service.index, 0);
        h.service.event(Event::StreamFinished(
            h.service.generation,
            Err(Error::coded("network", "broken again")),
        ));
        h.pump("playing");
        assert_eq!(h.service.index, 1);
    }
    #[test]
    fn stalled_seek_leaves_controls_responsive_and_stop_cancels_it() {
        let mut h = Harness::new("list");
        let track = h.track("stream", true);
        let wav = crate::player::test_wav(30);
        fs::write(&track.path, &wav[..40000]).unwrap();
        let coord = Arc::new(crate::stream::StreamCoord::new(wav.len() as u64));
        coord.notify_progress(40000);
        let input = AudioInput {
            path: PathBuf::from(&track.path),
            hint: "wav".into(),
            stream: Some(coord),
        };
        let audio = input
            .prepare(&track, 0., Arc::new(AtomicBool::new(false)), true)
            .unwrap();
        h.service.player.load(audio, 0, false).unwrap();
        h.service.queue = vec![track];
        h.service.audio_input = Some(input);
        h.service.phase = "playing".into();
        let (reply, seek_rx) = mpsc::channel();
        h.service.event(Event::Call(Call {
            value: json!({"op":"seek_to","position":20}),
            reply,
        }));
        assert!(matches!(
            seek_rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        let (reply, status_rx) = mpsc::channel();
        h.service.event(Event::Call(Call {
            value: json!({"op":"status"}),
            reply,
        }));
        assert_eq!(
            status_rx
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .unwrap()["phase"],
            "playing"
        );
        h.service.dispatch(json!({"op":"stop"})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(result) = seek_rx.try_recv() {
                assert!(result.is_err());
                break;
            }
            assert!(Instant::now() < deadline);
            if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                h.service.event(event);
            }
        }
        assert_eq!(h.service.phase, "stopped");
    }
    #[test]
    fn repeated_midstream_failures_stop_after_every_track_has_failed() {
        let mut h = Harness::new("repeat");
        let one = h.track("one", true);
        let two = h.track("two", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[one, two]}))
            .unwrap();
        h.pump("playing");
        h.service.event(Event::StreamFinished(
            h.service.generation,
            Err(Error::coded("incomplete_audio", "truncated")),
        ));
        h.pump("playing");
        assert_eq!(h.service.index, 1);
        h.service.event(Event::StreamFinished(
            h.service.generation,
            Err(Error::coded("incomplete_audio", "truncated")),
        ));
        assert_eq!(h.service.phase, "error");
        assert_eq!(h.service.failed_indices.len(), 2);
    }
    #[test]
    fn seek_timeout_replies_promptly_and_ignores_a_late_result() {
        let mut h = Harness::new("list");
        let track = h.track("stream", true);
        let wav = crate::player::test_wav(30);
        fs::write(&track.path, &wav[..40000]).unwrap();
        let coord = Arc::new(crate::stream::StreamCoord::new(wav.len() as u64));
        coord.notify_progress(40000);
        let input = AudioInput {
            path: PathBuf::from(&track.path),
            hint: "wav".into(),
            stream: Some(coord),
        };
        h.service
            .player
            .load(
                input
                    .prepare(&track, 0., Arc::new(AtomicBool::new(false)), true)
                    .unwrap(),
                0,
                false,
            )
            .unwrap();
        h.service.queue = vec![track];
        h.service.audio_input = Some(input);
        h.service.phase = "playing".into();
        let (reply, rx) = mpsc::channel();
        h.service
            .seek_request(json!({"op":"seek_to", "position":20}), reply);
        let serial = h.service.seek_serial;
        h.service.pending_seek.as_mut().unwrap().0 = Instant::now();
        h.service.tick();
        assert!(rx
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .unwrap_err()
            .message
            .contains("超时"));
        assert_eq!(h.service.phase, "playing");
        let local = h.track("late", true);
        let audio = AudioInput {
            path: PathBuf::from(&local.path),
            hint: "wav".into(),
            stream: None,
        }
        .prepare(&local, 20., Arc::new(AtomicBool::new(false)), true)
        .unwrap();
        h.service
            .event(Event::SeekReady(h.service.generation, serial, Ok(audio)));
        assert!(h.service.player.position() < 1.);
    }
    #[test]
    fn cancelled_download_history_stays_bounded_and_preserves_pending_jobs() {
        let mut h = Harness::new("list");
        h.service.job_active = Some(("busy".into(), 1));
        for index in 0..1_000 {
            h.service
                .enqueue_job(&json!({"track": Track {
                    id: format!("kuwo:{index}"), ..Default::default()
                }}))
                .unwrap();
            if index != 0 {
                let id = h.service.jobs.last().unwrap().id.clone();
                h.service
                    .dispatch(json!({"op":"download_cancel", "id": id}))
                    .unwrap();
            }
        }
        assert_eq!(h.service.jobs.len(), DOWNLOAD_HISTORY_LIMIT + 1);
        assert_eq!(h.service.job_controls.len(), DOWNLOAD_HISTORY_LIMIT + 1);
        assert_eq!(h.service.job_queue, VecDeque::from(["d1".to_string()]));
        assert_eq!(h.service.jobs[0].phase, "queued");
        assert_eq!(h.service.jobs.last().unwrap().id, "d1000");
    }
    #[test]
    fn download_retry_does_not_accumulate_queue_entries_or_bypass_capacity() {
        let mut h = Harness::new("list");
        h.service.job_active = Some(("busy".into(), 1));
        h.service
            .enqueue_job(&json!({"track": Track { id: "kuwo:1".into(), ..Default::default() }}))
            .unwrap();
        for _ in 0..1_000 {
            h.service
                .dispatch(json!({"op":"download_cancel", "id":"d1"}))
                .unwrap();
            assert!(h.service.job_queue.is_empty());
            h.service
                .dispatch(json!({"op":"download_retry", "id":"d1"}))
                .unwrap();
            assert_eq!(h.service.job_queue.len(), 1);
        }
        h.service
            .dispatch(json!({"op":"download_cancel", "id":"d1"}))
            .unwrap();
        for index in 2..=MAX_PENDING_DOWNLOADS + 1 {
            h.service
                .enqueue_job(&json!({"track": Track {
                    id: format!("kuwo:{index}"), ..Default::default()
                }}))
                .unwrap();
        }
        let before = h.service.job_controls["d1"].serial;
        let error = h
            .service
            .dispatch(json!({"op":"download_retry", "id":"d1"}))
            .unwrap_err();
        assert!(error.message.contains("10"));
        assert_eq!(h.service.jobs[0].phase, "cancelled");
        assert_eq!(h.service.job_controls["d1"].serial, before);
        assert_eq!(h.service.job_queue.len(), MAX_PENDING_DOWNLOADS);
    }
    #[test]
    fn completed_download_history_releases_old_controls() {
        let mut h = Harness::new("list");
        for index in 0..DOWNLOAD_HISTORY_LIMIT + 20 {
            h.service.job_active = Some(("busy".into(), 1));
            h.service
                .enqueue_job(&json!({"track": Track {
                    id: format!("kuwo:{index}"), ..Default::default()
                }}))
                .unwrap();
            let id = h.service.job_queue.pop_front().unwrap();
            h.service.job_active = Some((id.clone(), 1));
            h.service.event(Event::JobDone(
                id,
                1,
                Ok(("audio.mp3".into(), String::new())),
            ));
        }
        assert_eq!(h.service.jobs.len(), DOWNLOAD_HISTORY_LIMIT);
        assert_eq!(h.service.job_controls.len(), DOWNLOAD_HISTORY_LIMIT);
        assert!(h.service.job_queue.is_empty());
        assert!(h.service.job_active.is_none());
        assert!(h.service.jobs.iter().all(|job| job.phase == "done"));
        assert!(!h.service.job_controls.contains_key("d1"));
    }
    #[test]
    fn stale_download_entries_do_not_block_the_next_job() {
        let mut h = Harness::new("list");
        h.service.job_active = Some(("busy".into(), 1));
        let directory = h.dir.path().join("not-a-directory");
        fs::write(&directory, b"file").unwrap();
        h.service
            .job_queue
            .extend((0..10_000).map(|_| "expired".into()));
        h.service
            .enqueue_job(&json!({"track": Track {
                id: "kuwo:1".into(), ..Default::default()
            }, "directory": directory}))
            .unwrap();
        h.service.job_active = None;
        h.service.kick_download();
        assert!(h.service.job_queue.is_empty());
        assert_eq!(h.service.job_active, Some(("d1".into(), 1)));
        let deadline = Instant::now() + Duration::from_secs(4);
        while h.service.job_active.is_some() {
            assert!(Instant::now() < deadline);
            if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                h.service.event(event);
            }
        }
        assert_eq!(h.service.jobs[0].phase, "error");
    }
    #[test]
    fn download_rejects_an_unwritable_directory_before_resolving_sources() {
        let mut h = Harness::new("list");
        let directory = h.dir.path().join("not-a-directory");
        fs::write(&directory, b"file").unwrap();
        h.service.dispatch(json!({"op":"download", "track":Track { id: "kuwo:123".into(), ..Default::default() }, "directory":directory, "direct":true})).unwrap();
        assert!(h.service.jobs[0].direct);
        let deadline = Instant::now() + Duration::from_secs(1);
        while h.service.jobs[0].phase != "error" {
            assert!(Instant::now() < deadline);
            if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                h.service.event(event);
            }
        }
        assert!(h.service.jobs[0].error.contains("下载目录不可写"));
        assert!(h.service.job_active.is_none());
    }
    #[test]
    fn download_paths_and_direct_mode_are_attached_to_the_queued_job() {
        let mut h = Harness::new("list");
        h.service.job_active = Some(("busy".into(), 1));
        let track = Track {
            id: "kuwo:123".into(),
            ..Default::default()
        };
        assert!(h
            .service
            .dispatch(json!({"op":"download", "track":track, "directory":""}))
            .is_err());
        h.service
            .dispatch(
                json!({"op":"download", "track":track, "directory":"downloads", "direct":true}),
            )
            .unwrap();
        assert!(PathBuf::from(&h.service.jobs[0].directory).is_absolute());
        assert!(h.service.jobs[0].direct);
        h.service
            .dispatch(
                json!({"op":"download", "track":track, "directory":"downloads", "direct":true}),
            )
            .unwrap();
        assert_eq!(h.service.jobs.len(), 1);
    }
    #[test]
    fn successive_paused_seeks_keep_pause_and_latest_position() {
        let mut h = Harness::new("list");
        let track = h.track("song", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        for position in [12., 3., 0.] {
            let (reply, rx) = mpsc::channel();
            h.service
                .seek_request(json!({"op":"seek_to", "position": position}), reply);
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Ok(result) = rx.try_recv() {
                    let status = result.unwrap();
                    assert_eq!(status["phase"], "paused");
                    assert!((status["position"].as_f64().unwrap() - position).abs() < 0.01);
                    break;
                }
                assert!(Instant::now() < deadline);
                if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                    h.service.event(event);
                }
            }
        }
    }
    #[test]
    fn stopped_toggle_plays_queue_and_shuffle_prev_falls_back() {
        let mut h = Harness::new("shuffle");
        let t1 = h.track("one", true);
        let t2 = h.track("two", true);
        h.service.queue = vec![t1, t2];
        h.service.phase = "stopped".into();

        // 1. Stopped + pause succeeds cleanly as no-op
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        assert_eq!(h.service.phase, "stopped");

        // 2. Stopped + toggle starts playing current queue track
        h.service.dispatch(json!({"op":"toggle"})).unwrap();
        assert_eq!(h.service.phase, "loading");
        h.pump("playing");
        assert_eq!(h.service.phase, "playing");

        // 3. Shuffle prev without previous history falls back to previous track instead of error
        h.service.shuffle.reset(2, 0);
        h.service.dispatch(json!({"op":"prev"})).unwrap();
        assert_eq!(h.service.phase, "loading");
        assert_eq!(h.service.index, 1);
        h.service.dispatch(json!({"op":"next"})).unwrap();
        assert_eq!(h.service.index, 0);
    }
    #[test]
    fn invalid_play_requests_preserve_the_current_queue_audio_and_boss_state() {
        let mut h = Harness::new("list");
        let first = h.track("first", true);
        let second = h.track("second", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[first, second], "index":1}))
            .unwrap();
        h.pump("playing");
        h.service
            .dispatch(json!({"op":"boss", "active":true}))
            .unwrap();
        let before = serde_json::to_value(h.service.status()).unwrap();
        let generation = h.service.generation;
        let replacement = h.track("replacement", true);
        for request in [
            json!({"op":"play", "tracks":[replacement], "index":5}),
            json!({"op":"play", "tracks":[replacement], "quality":"invalid"}),
            json!({"op":"play", "tracks":[replacement], "quality":100}),
            json!({"op":"play", "tracks":[]}),
            json!({"op":"play", "tracks":{}}),
            json!({"op":"play", "index":-1}),
            json!({"op":"play", "index":"1"}),
        ] {
            assert!(h.service.dispatch(request).is_err());
            assert_eq!(serde_json::to_value(h.service.status()).unwrap(), before);
            assert_eq!(h.service.generation, generation);
        }
    }
    #[test]
    fn play_accepts_missing_or_null_quality_from_cli_and_uses_the_configured_default() {
        for quality in [None, Some(Value::Null)] {
            let mut h = Harness::new("list");
            h.service.settings.quality = "320k".into();
            let track = h.track("song", true);
            let mut request = json!({"op":"play", "tracks":[track]});
            if let Some(quality) = quality {
                request["quality"] = quality;
            }
            h.service.dispatch(request).unwrap();
            assert_eq!(h.service.requested_quality, "320k");
            h.pump("playing");
        }
    }
    #[test]
    fn removing_the_current_track_preserves_paused_or_stopped_playback() {
        for op in ["pause", "stop"] {
            let mut h = Harness::new("list");
            let first = h.track("first", true);
            let second = h.track("second", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":[first, second.clone()]}))
                .unwrap();
            h.pump("playing");
            h.service.dispatch(json!({"op":op})).unwrap();
            h.service
                .dispatch(json!({"op":"queue_remove", "index":0}))
                .unwrap();
            if op == "pause" {
                assert!(h.service.pause_after_load);
                h.pump("paused");
            } else {
                assert_eq!(h.service.phase, "stopped");
                assert!(h.service.lyric_text.is_empty());
                assert_eq!(h.service.lyric_status, "idle");
            }
            assert_eq!(h.service.current(), Some(&second));
            h.service.dispatch(json!({"op":"queue_clear"})).unwrap();
            assert_eq!(h.service.phase, "stopped");
            assert!(h.service.lyric_text.is_empty());
            assert_eq!(h.service.lyric_status, "idle");
        }
    }
    #[test]
    fn background_stream_retry_and_failure_skip_do_not_resume_paused_audio() {
        let mut h = Harness::new("repeat");
        let first = h.track("first", true);
        let second = h.track("second", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[first, second]}))
            .unwrap();
        h.pump("playing");
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        for expected_index in [0, 1] {
            h.service.event(Event::StreamFinished(
                h.service.generation,
                Err(Error::coded("network", "connection closed")),
            ));
            assert!(h.service.pause_after_load);
            h.pump("paused");
            assert_eq!(h.service.index, expected_index);
        }
    }
    #[test]
    fn boss_roundtrip_during_a_paused_reload_preserves_pause_intent() {
        for replace_current in [false, true] {
            let mut h = Harness::new("repeat");
            let first = h.track("first", true);
            let second = h.track("second", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":[first, second]}))
                .unwrap();
            h.pump("playing");
            h.service.dispatch(json!({"op":"pause"})).unwrap();
            if replace_current {
                h.service
                    .dispatch(json!({"op":"queue_remove", "index":0}))
                    .unwrap();
            } else {
                h.service.event(Event::StreamFinished(
                    h.service.generation,
                    Err(Error::coded("network", "connection closed")),
                ));
            }
            assert_eq!(h.service.phase, "loading");
            assert!(h.service.pause_after_load);
            h.service
                .dispatch(json!({"op":"boss", "active":true}))
                .unwrap();
            assert_eq!(h.service.phase, "stopped");
            h.service
                .dispatch(json!({"op":"boss", "active":false}))
                .unwrap();
            assert!(h.service.pause_after_load);
            h.pump("paused");
            assert_eq!(h.service.phase, "paused");
        }
    }
    #[test]
    fn explicit_resume_during_a_paused_reload_starts_when_ready() {
        let mut h = Harness::new("list");
        let first = h.track("first", true);
        let second = h.track("second", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[first, second]}))
            .unwrap();
        h.pump("playing");
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        h.service
            .dispatch(json!({"op":"queue_remove", "index":0}))
            .unwrap();
        assert_eq!(h.service.phase, "loading");
        assert!(h.service.pause_after_load);
        let generation = h.service.generation;
        for _ in 0..2 {
            h.service.dispatch(json!({"op":"resume"})).unwrap();
            assert!(!h.service.pause_after_load);
            assert_eq!(h.service.generation, generation);
        }
        h.pump("playing");
    }
    #[test]
    fn stopping_a_pending_lyric_request_allows_retry_and_ignores_the_old_result() {
        let mut h = Harness::new("list");
        h.service.queue = vec![h.track("song", true)];
        h.service.lyric_status = "loading".into();
        let generation = h.service.generation;
        let serial = h.service.lyric_serial;
        h.service.dispatch(json!({"op":"stop"})).unwrap();
        assert_eq!(h.service.lyric_status, "idle");
        h.service
            .event(Event::Lyrics(generation, serial, Ok("[00:00]stale".into())));
        assert!(h.service.lyric_text.is_empty());
        h.service.dispatch(json!({"op":"lyrics_retry"})).unwrap();
        assert_eq!(h.service.lyric_status, "loading");
        assert!(h.service.lyric_serial > serial);
    }
    #[test]
    fn late_device_reattachment_respects_pause_and_boss_mode() {
        for request in [json!({"op":"pause"}), json!({"op":"boss", "active":true})] {
            let mut h = Harness::new("list");
            let track = h.track("song", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":[track]}))
                .unwrap();
            h.pump("playing");
            h.service.dispatch(json!({"op":"pause"})).unwrap();
            h.service.reattach_player(false).unwrap();
            let completed = h.reattach_event();
            h.service.dispatch(request).unwrap();
            h.service.event(completed);
            assert_eq!(h.service.phase, "paused");
            assert!(!h.service.reattach_pending);
        }
    }
    #[test]
    fn stale_reattach_results_cannot_override_a_newer_seek_or_reattach() {
        let mut h = Harness::new("list");
        let track = h.track("song", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[track]}))
            .unwrap();
        h.pump("playing");
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        h.service.reattach_player(false).unwrap();
        let stale = h.reattach_event();
        h.service.reattach_player(true).unwrap();
        h.service.event(stale);
        assert_eq!(h.service.phase, "paused");
        assert!(h.service.reattach_pending);
        let ready = h.reattach_event();
        h.service.event(ready);
        assert!(!h.service.reattach_pending);

        h.service.reattach_player(false).unwrap();
        let stale = h.reattach_event();
        let (reply, rx) = mpsc::channel();
        h.service
            .seek_request(json!({"op":"seek_to", "position":12}), reply);
        h.service.event(stale);
        assert_eq!(h.service.phase, "paused");
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if let Ok(result) = rx.try_recv() {
                let status = result.unwrap();
                assert_eq!(status["phase"], "paused");
                assert_eq!(status["position"], 12.);
                break;
            }
            assert!(Instant::now() < deadline);
            if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                h.service.event(event);
            }
        }
    }
    #[test]
    fn boss_mode_pauses_and_restores_playback() {
        let mut h = Harness::new("list");
        let t1 = h.track("one", true);
        h.service.queue = vec![t1];
        h.service.dispatch(json!({"op":"toggle"})).unwrap();
        h.pump("playing");
        assert_eq!(h.service.phase, "playing");
        assert!(!h.service.boss);

        // Enter boss mode: pauses and marks boss = true
        let st = h.service.dispatch(json!({"op":"boss"})).unwrap();
        assert_eq!(st["boss"], true);
        assert_eq!(h.service.phase, "paused");

        // Exit boss mode: unpauses and resumes playing
        let st = h.service.dispatch(json!({"op":"boss"})).unwrap();
        assert_eq!(st["boss"], false);
        assert_eq!(h.service.phase, "playing");
    }

    #[test]
    fn boss_rejects_track_changes_at_every_entry_phase() {
        for phase in ["loading", "playing", "paused"] {
            let mut h = Harness::new("list");
            let tracks = vec![h.track("A", true), h.track("B", true)];
            let other = h.track("C", true);
            h.service
                .dispatch(json!({"op":"play", "tracks":tracks}))
                .unwrap();
            if phase != "loading" {
                h.pump("playing");
            }
            if phase == "paused" {
                h.service.dispatch(json!({"op":"pause"})).unwrap();
            }
            h.service
                .dispatch(json!({"op":"boss","active":true}))
                .unwrap();
            let generation = h.service.generation;
            for command in [
                json!({"op":"next"}),
                json!({"op":"prev"}),
                json!({"op":"next"}),
                json!({"op":"prepare_play"}),
                json!({"op":"play", "tracks":[other]}),
            ] {
                assert_eq!(h.service.dispatch(command).unwrap_err().code, "boss_active");
            }
            for op in ["toggle", "retry", "resume"] {
                h.service.dispatch(json!({"op":op})).unwrap();
            }
            assert!(h.service.boss);
            assert_eq!(h.service.generation, generation);
            assert_eq!(h.service.queue, tracks);
            assert_eq!(h.service.index, 0);
            assert_eq!(h.service.lyrics_snapshot()["title"], "");
            assert_ne!(h.service.phase, "playing");
            h.service
                .dispatch(json!({"op":"boss","active":false}))
                .unwrap();
            h.pump(if phase == "paused" {
                "paused"
            } else {
                "playing"
            });
        }
    }
    #[test]
    fn boss_on_is_idempotent_and_media_keys_cannot_restart_audio() {
        let mut h = Harness::new("list");
        h.service.queue = vec![h.track("one", true)];
        h.service.dispatch(json!({"op":"play"})).unwrap();
        h.pump("playing");
        for _ in 0..2 {
            h.service
                .dispatch(json!({"op":"boss","active":true}))
                .unwrap();
        }
        for op in ["resume", "toggle"] {
            let state = h.service.dispatch(json!({"op":op})).unwrap();
            assert_eq!(state["boss"], true);
            assert_eq!(state["phase"], "paused");
        }
        h.service
            .dispatch(json!({"op":"boss","active":false}))
            .unwrap();
        assert_eq!(h.service.phase, "playing");
        h.service.dispatch(json!({"op":"pause"})).unwrap();
        h.service.dispatch(json!({"op":"boss"})).unwrap();
        h.service.dispatch(json!({"op":"boss"})).unwrap();
        assert_eq!(h.service.phase, "paused");
    }
    #[test]
    fn boss_restores_loading_but_respects_explicit_stop_and_pause() {
        let mut h = Harness::new("list");
        h.service.queue = vec![h.track("one", true)];
        h.service.dispatch(json!({"op":"play"})).unwrap();
        assert_eq!(h.service.phase, "loading");
        h.service
            .dispatch(json!({"op":"boss","active":true}))
            .unwrap();
        assert_eq!(h.service.phase, "stopped");
        h.service
            .dispatch(json!({"op":"boss","active":true}))
            .unwrap();
        h.service
            .dispatch(json!({"op":"boss","active":false}))
            .unwrap();
        h.pump("playing");
        for op in ["stop", "pause", "queue_clear"] {
            h.service.dispatch(json!({"op":"play"})).unwrap();
            h.pump("playing");
            h.service
                .dispatch(json!({"op":"boss","active":true}))
                .unwrap();
            h.service.dispatch(json!({"op":op})).unwrap();
            h.service
                .dispatch(json!({"op":"boss","active":false}))
                .unwrap();
            assert_ne!(h.service.phase, "playing", "{op}");
        }
        assert!(h
            .service
            .dispatch(json!({"op":"boss","active":"false"}))
            .is_err());
        assert!(!h.service.boss);
    }
    #[test]
    fn retry_cannot_start_sound_while_boss_is_active() {
        let mut h = Harness::new("list");
        h.service.queue = vec![h.track("one", true)];
        h.service.dispatch(json!({"op":"play"})).unwrap();
        h.pump("playing");
        h.service
            .dispatch(json!({"op":"boss","active":true}))
            .unwrap();
        h.service.dispatch(json!({"op":"retry"})).unwrap();
        h.pump("paused");
        assert!(h.service.boss);
        h.service
            .dispatch(json!({"op":"boss","active":false}))
            .unwrap();
        assert_eq!(h.service.phase, "playing");
    }

    #[test]
    fn audio_device_change_and_reattach_flow() {
        if std::env::var("CI").is_ok()
            || std::env::var("GITHUB_ACTIONS").is_ok()
            || crate::player::current_default_device_name().is_none()
        {
            return;
        }
        let mut h = Harness::new("list");
        h.service.queue = vec![h.track("one", true)];
        h.service.dispatch(json!({"op":"play"})).unwrap();
        h.pump("playing");
        assert_eq!(h.service.phase, "playing");

        h.service.player.null = false;
        h.service
            .player
            .set_stream_device_name_for_test(Some("Mock Bluetooth".into()));
        assert_eq!(
            h.service.player.stream_device_name(),
            Some("Mock Bluetooth")
        );

        h.service.last_device_check = Instant::now() - Duration::from_secs(1);
        h.service.tick();

        assert_eq!(h.service.phase, "paused");
        assert!(h.service.player.stream_is_none());
        assert_eq!(h.service.player.stream_device_name(), None);

        h.service.player.null = true;
        h.service.reattach_player(false).unwrap();
        h.pump("playing");
        assert_eq!(h.service.phase, "playing");
    }

    #[test]
    fn control_replies_are_opt_in_lightweight_and_core_schemas_stay_in_parity() {
        let mut h = Harness::new("list");
        let tracks = vec![
            h.track("light-command-1", true),
            h.track("light-command-2", true),
        ];
        let full = h
            .service
            .dispatch(json!({"op":"play","tracks":tracks,"index":1}))
            .unwrap();
        assert!(full["queue"].is_array());
        assert!(full.get("lyrics").is_some());
        let light = h
            .service
            .dispatch(json!({"op":"volume_delta","delta":-3,"reply":"light"}))
            .unwrap();
        assert_eq!(light["volume"], h.service.settings.volume);
        assert!(light.get("queue").is_none());
        assert!(light.get("downloads").is_none());
        assert!(light.get("lyrics").is_none());
        // Compatibility default: clients that do not opt into `reply=light`
        // continue receiving the complete status object.
        let legacy = h
            .service
            .dispatch(json!({"op":"volume_delta","delta":3}))
            .unwrap();
        assert!(legacy["queue"].is_array());
        h.service.stop();

        let full = serde_json::to_value(Status::default()).unwrap();
        let light = serde_json::to_value(LightStatus::default()).unwrap();
        let heavy = ["queue", "lyrics", "downloads"];
        let light_only = [
            "lyrics",
            "downloads_count",
            "downloads_pending",
            "queue_length",
        ];
        let mut full_keys: Vec<_> = full
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| !heavy.contains(&key.as_str()))
            .collect();
        let mut light_keys: Vec<_> = light
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| !light_only.contains(&key.as_str()))
            .collect();
        full_keys.sort();
        light_keys.sort();
        assert_eq!(full_keys, light_keys);
    }
    #[test]
    fn queue_cursor_updates_do_not_rewrite_track_payload() {
        let mut h = Harness::new("list");
        let tracks = vec![h.track("cursor-1", true), h.track("cursor-2", true)];
        h.service
            .dispatch(json!({"op":"play","tracks":tracks,"index":0}))
            .unwrap();
        h.pump("playing");
        let saved_tracks = h
            .service
            .store
            .load::<Value>("queue.tracks")
            .unwrap()
            .map(|value| value.to_string());
        assert!(saved_tracks.is_some());
        assert!(h.service.store.load::<Value>("queue").unwrap().is_none());
        let original = saved_tracks.unwrap();
        h.service
            .begin_paused(1, h.service.settings.quality.clone(), true)
            .unwrap();
        h.pump("paused");
        let after = h
            .service
            .store
            .load::<Value>("queue.tracks")
            .unwrap()
            .map(|value| value.to_string());
        assert_eq!(after.as_deref(), Some(original.as_str()));
        assert_eq!(h.service.store.load::<i64>("queue.index").unwrap(), Some(1));
        assert_eq!(h.service.store.load_queue().unwrap().1, 1);
    }
    #[test]
    fn light_snapshot_stays_small_and_revisions_track_heavy_sections() {
        let mut h = Harness::new("list");
        let first = Track {
            id: "kuwo:101".into(),
            title: "轻量状态".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        let second = Track {
            id: "kuwo:102".into(),
            title: "第二首".into(),
            artist: "歌手".into(),
            ..Track::default()
        };
        h.service
            .dispatch(json!({"op":"queue_add","tracks":[first, second],"next":false}))
            .unwrap();
        let light = h.service.dispatch(json!({"op":"status_light"})).unwrap();
        assert!(light.get("queue").is_none());
        assert!(light.get("downloads").is_none());
        assert!(light.get("lyrics").is_none());
        assert_eq!(light["queue_length"], 2);
        let session = light["session"].as_str().unwrap().to_string();
        assert_eq!(session.len(), 32);
        let queue_revision = light["queue_revision"].as_u64().unwrap();
        let snapshot = h.service.dispatch(json!({"op":"queue_snapshot"})).unwrap();
        assert_eq!(snapshot["session"], session);
        assert_eq!(snapshot["revision"], queue_revision);
        assert_eq!(snapshot["tracks"].as_array().unwrap().len(), 2);

        let lyrics_revision = light["lyrics_revision"].as_u64().unwrap();
        h.service.replace_lyrics("[00:01]新歌词".into());
        let light = h.service.dispatch(json!({"op":"status_light"})).unwrap();
        assert!(light["lyrics_revision"].as_u64().unwrap() > lyrics_revision);
        assert!(light.get("lyrics").is_none());
        let tray_light = h
            .service
            .dispatch(json!({"op":"status_light", "lyrics":true}))
            .unwrap();
        assert_eq!(tray_light["lyrics"], "[00:01]新歌词");
        let lyrics = h
            .service
            .dispatch(json!({"op":"lyrics_snapshot_full"}))
            .unwrap();
        assert_eq!(lyrics["text"], "[00:01]新歌词");
        assert_eq!(lyrics["revision"], light["lyrics_revision"]);

        let downloads_revision = light["downloads_revision"].as_u64().unwrap();
        h.service.jobs.push(Job {
            id: "d-test".into(),
            phase: "queued".into(),
            ..Job::default()
        });
        h.service.bump_downloads();
        let light = h.service.dispatch(json!({"op":"status_light"})).unwrap();
        assert!(light["downloads_revision"].as_u64().unwrap() > downloads_revision);
        assert_eq!(light["downloads_count"], 1);
        assert_eq!(light["downloads_pending"], 1);
        let downloads = h
            .service
            .dispatch(json!({"op":"downloads_snapshot"}))
            .unwrap();
        assert_eq!(downloads["jobs"].as_array().unwrap().len(), 1);
        assert_eq!(downloads["revision"], light["downloads_revision"]);

        let base_size = serde_json::to_vec(&light).unwrap().len();
        h.service.queue = (0..5000)
            .map(|i| Track {
                id: format!("kuwo:{i}"),
                title: format!("曲目{i}"),
                artist: "歌手".into(),
                ..Track::default()
            })
            .collect();
        h.service.bump_queue();
        let light = h.service.dispatch(json!({"op":"status_light"})).unwrap();
        let full = h.service.dispatch(json!({"op":"status"})).unwrap();
        assert_eq!(full["queue"].as_array().unwrap().len(), 5000);
        assert!(light.get("queue").is_none());
        let light_size = serde_json::to_vec(&light).unwrap().len();
        let full_size = serde_json::to_vec(&full).unwrap().len();
        assert!(
            light_size < base_size + 128,
            "light payload grew with queue: {base_size} -> {light_size}"
        );
        assert!(
            full_size > light_size * 20,
            "expected full status dominated by queue: {full_size} vs {light_size}"
        );
    }

    #[test]
    fn relative_volume_changes_accumulate_and_clamp_in_the_daemon() {
        let mut h = Harness::new("list");
        assert_eq!(h.service.settings.volume, 60);
        for expected in [65, 70] {
            let status = h
                .service
                .dispatch(json!({"op":"volume_delta", "delta":5}))
                .unwrap();
            assert_eq!(status["volume"], expected);
            assert_eq!(h.service.settings.volume, expected);
        }
        let status = h
            .service
            .dispatch(json!({"op":"volume_delta", "delta":-100}))
            .unwrap();
        assert_eq!(status["volume"], 0);
        let status = h
            .service
            .dispatch(json!({"op":"volume_delta", "delta":100}))
            .unwrap();
        assert_eq!(status["volume"], 100);
        assert!(h
            .service
            .dispatch(json!({"op":"volume_delta", "delta":101}))
            .is_err());
        assert!(h
            .service
            .dispatch(json!({"op":"volume_delta", "delta":"5"}))
            .is_err());
        assert_eq!(h.service.settings.volume, 100);
    }

    #[test]
    fn playing_an_existing_queue_item_checks_its_identity_without_resending_tracks() {
        let mut h = Harness::new("list");
        let first = h.track("queue-first", true);
        let second = h.track("queue-second", true);
        h.service
            .dispatch(json!({"op":"play", "tracks":[first.clone(), second.clone()]}))
            .unwrap();
        h.pump("playing");
        let error = h
            .service
            .dispatch(json!({"op":"play", "index":0, "track_id":second.id}))
            .unwrap_err();
        assert_eq!(error.code, "queue_changed");
        assert_eq!(h.service.index, 0);
        assert_eq!(h.service.phase, "playing");
        h.service
            .dispatch(json!({"op":"play", "index":1, "track_id":second.id}))
            .unwrap();
        h.pump("playing");
        assert_eq!(h.service.index, 1);
        assert_eq!(h.service.current().unwrap().id, second.id);
    }

    #[test]
    fn failed_or_cancelled_preload_preparation_removes_the_cache_file() {
        let dir = tempfile::tempdir().unwrap();
        for cancelled in [false, true] {
            let cache = dir.path().join(format!("preload-cache-{cancelled}.wav"));
            fs::write(&cache, b"not decodable audio").unwrap();
            let input = AudioInput {
                path: cache.clone(),
                hint: "wav".into(),
                stream: None,
            };
            let result = prepare_preloaded(
                0,
                "320k".into(),
                "test".into(),
                input,
                &Track::default(),
                Some(cache.clone()),
                true,
                Arc::new(AtomicBool::new(cancelled)),
                None,
            );
            assert!(result.is_err());
            assert!(
                !cache.exists(),
                "preload cache leaked after failed/cancelled preparation"
            );
        }
    }

    #[test]
    fn gapless_config_toggle_and_cancel_preload() {
        let mut h = Harness::new("list");
        assert!(h.service.settings.gapless);
        assert!(h.service.status().gapless);

        let res = h
            .service
            .dispatch(json!({"op":"config", "key":"gapless", "value":false}))
            .unwrap();
        assert_eq!(res["gapless"], false);
        assert!(!h.service.settings.gapless);
        assert!(!h.service.status().gapless);

        let res = h
            .service
            .dispatch(json!({"op":"config", "key":"gapless", "value":true}))
            .unwrap();
        assert_eq!(res["gapless"], true);
        assert!(h.service.settings.gapless);
        assert!(h.service.status().gapless);
    }

    #[test]
    fn preload_rejects_replaced_work_and_bounds_failures() {
        let mut h = Harness::new("list");
        let tracks = vec![h.track("a", true), h.track("b", true)];
        h.service
            .dispatch(json!({"op":"play","tracks":tracks}))
            .unwrap();
        h.pump("playing");
        h.service.player.set_base_for_test(27.0);
        h.service.tick();
        let old = loop {
            let event = h.rx.recv_timeout(Duration::from_secs(3)).unwrap();
            if matches!(event, Event::PreloadReady(_, _, Ok(_))) {
                break event;
            }
            h.service.event(event);
        };
        let x = h.track("missing", false);
        h.service
            .dispatch(json!({"op":"queue_add","next":true,"tracks":[x]}))
            .unwrap();
        h.service.tick();
        h.service.event(old);
        assert!(h.service.preloaded.is_none());
        while !h.service.preload_blocked {
            h.service
                .event(h.rx.recv_timeout(Duration::from_secs(3)).unwrap());
        }
        let serial = h.service.preload_serial;
        for _ in 0..100 {
            h.service.tick();
        }
        assert_eq!(serial, h.service.preload_serial);
        h.service.stop();
    }

    #[test]
    fn gapless_preloads_next_track_and_seamless_handoff() {
        let mut h = Harness::new("list");
        let tracks = vec![h.track("gapless-1", true), h.track("gapless-2", true)];
        h.service
            .dispatch(json!({"op":"play", "tracks":tracks}))
            .unwrap();
        h.pump("playing");
        assert_eq!(h.service.index, 0);
        assert_eq!(h.service.phase, "playing");

        // Advance simulated position to near end (remaining <= 4 seconds)
        h.service.player.set_base_for_test(27.0);
        assert!(h.service.player.duration() - h.service.player.position() <= 6.0);

        h.service.tick();

        // Wait for preload worker to finish and deliver PreloadReady
        let deadline = Instant::now() + Duration::from_secs(4);
        while h.service.preloaded.is_none() {
            assert!(Instant::now() < deadline, "preload timed out");
            if let Ok(event) = h.rx.recv_timeout(Duration::from_millis(20)) {
                h.service.event(event);
            }
            h.service.tick();
        }
        assert_eq!(h.service.preloaded.as_ref().unwrap().index, 1);

        // Advance to end so player.finished() is true
        h.service.player.set_base_for_test(30.0);
        assert!(h.service.player.finished());

        // Tick triggers advance(false, true) which applies preloaded track seamlessly
        h.service.tick();

        assert_eq!(h.service.index, 1);
        assert_eq!(h.service.phase, "playing");
        assert_eq!(h.service.current_source, "local");
        assert!(h.service.preloaded.is_none());
    }

    #[test]
    fn empty_queue_prepare_input_and_seek_do_not_panic() {
        let mut h = Harness::new("list");
        h.service.queue.clear();
        h.service.index = 0;

        let input = AudioInput {
            path: PathBuf::from("dummy.wav"),
            hint: "wav".into(),
            stream: None,
        };
        // Calling prepare_input with empty queue should report error, not panic
        h.service.prepare_input(input);
        assert_eq!(h.service.phase, "error");

        // Seeking with empty queue should return error cleanly, not panic
        let seek_res = h
            .service
            .dispatch(json!({"op":"seek", "value": 5.0, "relative": false}));
        assert!(seek_res.is_err());
    }

    #[test]
    fn download_cancel_with_missing_control_returns_error_without_panic() {
        let mut h = Harness::new("list");
        let res = h
            .service
            .dispatch(json!({"op":"download_cancel", "id":"non-existent-id"}));
        assert!(res.is_err());
    }
}
