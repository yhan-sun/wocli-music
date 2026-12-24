use crate::{
    model::{Error, Result, Track},
    stream::{ProgressiveReader, StreamCoord},
};
use rodio::{OutputStream, Sink, Source};
mod buffered;
mod spectrum;
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufReader, Read, Seek},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct AudioInput {
    pub path: PathBuf,
    pub hint: String,
    pub stream: Option<Arc<StreamCoord>>,
}
trait AudioReader: Read + Seek + Send + Sync {}
impl<T: Read + Seek + Send + Sync> AudioReader for T {}

/// Decoding and seeking can wait for network data. Prepare them on a worker,
/// before handing the source to the audio output or the service event loop.
pub struct PreparedAudio {
    source: Box<dyn Source<Item = f32> + Send>,
    duration: f64,
    position: f64,
    cancelled: Arc<AtomicBool>,
    samples: Arc<AtomicU64>,
    samples_per_second: f64,
    buffer: Option<Arc<buffered::BufferState>>,
}
impl PreparedAudio {
    pub fn cancellation(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
}
struct PrimedSource {
    source: Box<dyn Source<Item = f32> + Send>,
    first: Option<f32>,
}
impl Iterator for PrimedSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        self.first.take().or_else(|| self.source.next())
    }
}
impl Source for PrimedSource {
    fn current_span_len(&self) -> Option<usize> {
        self.source.current_span_len()
    }
    fn channels(&self) -> u16 {
        self.source.channels()
    }
    fn sample_rate(&self) -> u32 {
        self.source.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }
}
impl AudioInput {
    pub fn prepare(
        &self,
        track: &Track,
        position: f64,
        cancelled: Arc<AtomicBool>,
        null: bool,
    ) -> Result<PreparedAudio> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::coded("cancelled", "已取消"));
        }
        if !position.is_finite() {
            return Err(Error::new("无效的跳转位置"));
        }
        let file = File::open(&self.path)?;
        let complete = self
            .stream
            .as_ref()
            .is_none_or(|c| c.completed.load(Ordering::Acquire));
        let byte_len = if complete {
            Some(file.metadata()?.len())
        } else {
            None
        };
        let reader: Box<dyn AudioReader> = if let Some(coord) = &self.stream {
            Box::new(ProgressiveReader::with_cancel(
                file,
                coord.clone(),
                cancelled.clone(),
            ))
        } else {
            Box::new(file)
        };
        let mut builder = rodio::decoder::DecoderBuilder::new()
            .with_data(BufReader::new(reader))
            .with_hint(self.hint.trim_start_matches('.'));
        if let Some(len) = byte_len {
            builder = builder.with_byte_len(len);
        } else if position > 0. {
            // A seek may need data not yet downloaded; only this worker waits.
            builder = builder.with_seekable(true);
            if let Some(len) = self
                .stream
                .as_ref()
                .map(|c| c.total.load(Ordering::Acquire))
                .filter(|n| *n > 0)
            {
                builder = builder.with_byte_len(len);
            }
        }
        let mut decoder = builder
            .build()
            .map_err(|_| Error::coded("decode_error", "无法解码此音频格式"))?;
        let decoded_duration = decoder
            .total_duration()
            .map(|v| v.as_secs_f64())
            .unwrap_or(0.);
        if track.path.is_empty()
            && track.duration > 0.
            && decoded_duration > 0.
            && decoded_duration < track.duration * 0.8
        {
            return Err(Error::coded(
                "incomplete_audio",
                "音频时长明显不足，可能只有试听片段",
            ));
        }
        let mut duration = if decoded_duration > 0. {
            decoded_duration
        } else {
            track.duration.max(0.)
        };
        let position = if duration > 0. {
            position.clamp(0., duration)
        } else {
            position.max(0.)
        };
        if position > 0. {
            let target =
                Duration::try_from_secs_f64(position).map_err(|_| Error::new("无效的跳转位置"))?;
            decoder
                .try_seek(target)
                .map_err(|_| Error::new("此音频暂不支持跳转"))?;
        }
        let first = decoder.next();
        if first.is_none() && (duration <= 0. || position < duration) {
            return Err(Error::coded("decode_error", "音频中没有可解码的采样"));
        }
        let samples_per_second = decoder.sample_rate() as f64 * decoder.channels() as f64;
        // Validate complete files in silent test mode, but never drain a live
        // network stream before reporting it ready.
        if null && complete && position == 0. {
            let count = decoder
                .by_ref()
                .try_fold(usize::from(first.is_some()), |count, _| {
                    if count.is_multiple_of(4096) && cancelled.load(Ordering::Relaxed) {
                        return Err(Error::coded("cancelled", "已取消"));
                    }
                    Ok(count + 1)
                })?;
            if count == 0 {
                return Err(Error::coded("decode_error", "音频中没有可解码的采样"));
            }
            let actual_duration = count as f64 / samples_per_second;
            if duration > 0. && actual_duration + 0.25 < duration * 0.8 {
                return Err(Error::coded("decode_error", "音频解码提前中断"));
            }
            duration = actual_duration;
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::coded("cancelled", "已取消"));
        }
        let samples = Arc::new(AtomicU64::new(0));
        let primed: Box<dyn Source<Item = f32> + Send> = Box::new(PrimedSource {
            source: Box::new(decoder),
            first,
        });
        let (source, buffer): (Box<dyn Source<Item = f32> + Send>, _) = if null {
            (primed, None)
        } else {
            let (source, state) =
                buffered::BufferedSource::prepare(primed, samples.clone(), cancelled.clone())?;
            (Box::new(source), Some(state))
        };
        Ok(PreparedAudio {
            source,
            duration,
            position,
            cancelled,
            samples,
            samples_per_second,
            buffer,
        })
    }
}

pub fn current_default_device_name() -> Option<String> {
    #[cfg(windows)]
    let initialized = unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        CoInitializeEx(None, COINIT_MULTITHREADED).is_ok()
    };
    let device = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        use rodio::cpal::traits::{DeviceTrait, HostTrait};
        rodio::cpal::default_host()
            .default_output_device()
            .and_then(|d| d.name().ok())
    }))
    .ok()
    .flatten();
    #[cfg(windows)]
    if initialized {
        // S_FALSE also increments COM's per-thread initialization count.
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    device
}

enum GainFinish {
    Hold,
    Pause(f32),
    Stop(Option<Arc<AtomicBool>>),
}
struct GainCommand {
    sink: Arc<Sink>,
    generation: Arc<AtomicU64>,
    epoch: u64,
    from: f32,
    to: f32,
    steps: u64,
    finish: GainFinish,
}
/// A single idle-on-recv gain worker applies short anti-pop ramps outside the
/// service event loop. Stale commands are discarded by comparing `epoch`.
fn gain_worker() -> mpsc::Sender<GainCommand> {
    let (tx, rx) = mpsc::channel::<GainCommand>();
    thread::Builder::new()
        .name("wocli-gain".into())
        .spawn(move || {
            while let Ok(command) = rx.recv() {
                let mut current = command.epoch;
                let mut stale = false;
                for step in 1..=command.steps {
                    if step > 0 {
                        thread::sleep(Duration::from_millis(4));
                    }
                    current = command.generation.load(Ordering::Acquire);
                    if current != command.epoch {
                        stale = true;
                        break;
                    }
                    let f = step as f32 / command.steps as f32;
                    let value = command.from + (command.to - command.from) * f;
                    command.sink.set_volume(value);
                }
                if stale {
                    continue;
                }
                match command.finish {
                    GainFinish::Hold => {}
                    GainFinish::Pause(target) => {
                        if command.generation.load(Ordering::Acquire) == current {
                            command.sink.pause();
                            command.sink.set_volume(target);
                        }
                    }
                    GainFinish::Stop(cancelled) => {
                        if let Some(token) = cancelled {
                            token.store(true, Ordering::Relaxed);
                        }
                        command.sink.stop();
                    }
                }
            }
        })
        .expect("failed to start gain worker");
    tx
}

/// The output callback updates the active slot before yielding a queued
/// source's first sample. This lets the service switch metadata at the exact
/// audio boundary without polling buffer emptiness or rebuilding the Sink.
struct QueuedSource {
    source: Box<dyn Source<Item = f32> + Send>,
    slot: u64,
    clock: Arc<AtomicU64>,
}
impl Iterator for QueuedSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        self.clock.store(self.slot, Ordering::Release);
        self.source.next()
    }
}
impl Source for QueuedSource {
    fn current_span_len(&self) -> Option<usize> {
        self.source.current_span_len()
    }
    fn channels(&self) -> u16 {
        self.source.channels()
    }
    fn sample_rate(&self) -> u32 {
        self.source.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.source.total_duration()
    }
}
struct QueuedAudio {
    slot: u64,
    duration: f64,
    position: f64,
    cancelled: Arc<AtomicBool>,
    samples: Arc<AtomicU64>,
    samples_per_second: f64,
    buffer: Option<Arc<buffered::BufferState>>,
}

pub struct Player {
    stream: Option<OutputStream>,
    stream_device_name: Option<String>,
    sink: Option<Arc<Sink>>,
    gain_tx: mpsc::Sender<GainCommand>,
    gain_generation: Arc<AtomicU64>,
    audio_clock: Arc<AtomicU64>,
    next_slot: u64,
    current_slot: u64,
    queued: VecDeque<QueuedAudio>,
    pub null: bool,
    duration: f64,
    base: f64,
    started: Instant,
    paused: bool,
    loaded: bool,
    cancelled: Option<Arc<AtomicBool>>,
    progress: Option<(Arc<AtomicU64>, f64)>,
    buffer: Option<Arc<buffered::BufferState>>,
    last_samples_count: u64,
    last_samples_time: Instant,
    volume: u8,
}
impl Default for Player {
    fn default() -> Self {
        Self {
            stream: None,
            stream_device_name: None,
            sink: None,
            gain_tx: gain_worker(),
            gain_generation: Arc::new(AtomicU64::new(0)),
            audio_clock: Arc::new(AtomicU64::new(0)),
            next_slot: 0,
            current_slot: 0,
            queued: VecDeque::new(),
            null: std::env::var("WOCLI_AUDIO_OUTPUT").is_ok_and(|v| v == "null"),
            duration: 0.,
            base: 0.,
            started: Instant::now(),
            paused: false,
            loaded: false,
            cancelled: None,
            progress: None,
            buffer: None,
            last_samples_count: 0,
            last_samples_time: Instant::now(),
            volume: 100,
        }
    }
}
impl Player {
    #[cfg(test)]
    pub(crate) fn test_output(audio: PreparedAudio) -> (Self, impl Source<Item = f32>) {
        let (sink, output) = Sink::new();
        let clock = Arc::new(AtomicU64::new(1));
        sink.append(QueuedSource {
            source: audio.source,
            slot: 1,
            clock: clock.clone(),
        });
        (
            Self {
                sink: Some(Arc::new(sink)),
                gain_tx: gain_worker(),
                gain_generation: Arc::new(AtomicU64::new(0)),
                audio_clock: clock,
                next_slot: 1,
                current_slot: 1,
                queued: VecDeque::new(),
                null: false,
                duration: audio.duration,
                base: audio.position,
                started: Instant::now(),
                paused: false,
                loaded: true,
                cancelled: Some(audio.cancelled),
                progress: Some((audio.samples, audio.samples_per_second)),
                buffer: audio.buffer,
                stream: None,
                stream_device_name: None,
                last_samples_count: 0,
                last_samples_time: Instant::now(),
                volume: 100,
            },
            output,
        )
    }
    #[cfg(test)]
    pub(crate) fn set_stream_device_name_for_test(&mut self, name: Option<String>) {
        self.stream_device_name = name;
    }
    #[cfg(test)]
    pub(crate) fn set_base_for_test(&mut self, base: f64) {
        self.base = base;
    }
    pub fn load(&mut self, audio: PreparedAudio, volume: u8, paused: bool) -> Result<()> {
        self.stop();
        if !self.null {
            let current_dev = current_default_device_name();
            // Drop and reopen output stream if not yet opened or default audio device changed
            if self.stream.is_none() || self.stream_device_name != current_dev {
                self.stream = None;
                self.stream_device_name = None;
                let stream = rodio::OutputStreamBuilder::open_default_stream()
                    .map_err(|_| Error::coded("audio_device", "无法打开系统音频输出设备"))?;
                self.stream = Some(stream);
                self.stream_device_name = current_dev;
            }
        }
        self.duration = audio.duration;
        self.base = audio.position;
        self.cancelled = Some(audio.cancelled);
        self.progress = Some((audio.samples, audio.samples_per_second));
        self.buffer = audio.buffer;
        if !self.null {
            let sink = Arc::new(Sink::connect_new(self.stream.as_ref().unwrap().mixer()));
            sink.set_volume(volume as f32 / 100.);
            if paused {
                sink.pause();
            }
            self.audio_clock = Arc::new(AtomicU64::new(1));
            self.next_slot = 1;
            self.current_slot = 1;
            self.queued.clear();
            sink.append(QueuedSource {
                source: audio.source,
                slot: 1,
                clock: self.audio_clock.clone(),
            });
            self.sink = Some(sink);
        }
        self.started = Instant::now();
        self.paused = paused;
        self.loaded = true;
        self.volume = volume;
        self.last_samples_count = 0;
        self.last_samples_time = Instant::now();
        Ok(())
    }
    /// Append the prepared next track to the existing output queue so the
    /// mixer moves to it at the exact sample boundary without recreating a Sink.
    pub fn append_gapless(&mut self, audio: PreparedAudio) -> Result<()> {
        if self.null || !self.loaded || self.paused || !self.queued.is_empty() {
            return Err(Error::new("当前输出不可预排队"));
        }
        let Some(sink) = self.sink.clone() else {
            return Err(Error::new("当前输出不可预排队"));
        };
        self.next_slot += 1;
        let slot = self.next_slot;
        sink.append(QueuedSource {
            source: audio.source,
            slot,
            clock: self.audio_clock.clone(),
        });
        self.queued.push_back(QueuedAudio {
            slot,
            duration: audio.duration,
            position: audio.position,
            cancelled: audio.cancelled,
            samples: audio.samples,
            samples_per_second: audio.samples_per_second,
            buffer: audio.buffer,
        });
        Ok(())
    }
    /// True once the output has consumed the final sample of the old source
    /// and requested the first sample of the queued one.
    pub fn take_gapless_boundary(&mut self) -> bool {
        if self.null || self.sink.is_none() || self.queued.is_empty() {
            return false;
        }
        let active = self.audio_clock.load(Ordering::Acquire);
        if self.queued.front().is_none_or(|audio| audio.slot != active) {
            return false;
        }
        let next = self.queued.pop_front().expect("front checked above");
        // Dropping the old token does not stop a naturally finished source;
        // its queued successor now owns the current cancellation/progress state.
        self.current_slot = next.slot;
        self.duration = next.duration;
        self.base = next.position;
        self.cancelled = Some(next.cancelled);
        self.progress = Some((next.samples, next.samples_per_second));
        self.buffer = next.buffer;
        self.last_samples_count = 0;
        self.last_samples_time = Instant::now();
        true
    }
    pub fn position(&self) -> f64 {
        if !self.loaded {
            return 0.;
        }
        let value = if let Some((samples, rate)) =
            &self.progress.as_ref().filter(|_| self.sink.is_some())
        {
            self.base + samples.load(Ordering::Relaxed) as f64 / rate
        } else {
            self.base
                + if self.paused {
                    0.
                } else {
                    self.started.elapsed().as_secs_f64()
                }
        };
        if self.duration > 0. {
            value.min(self.duration)
        } else {
            value
        }
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }
    pub fn pause(&mut self, paused: bool) {
        let position = self.position();
        self.gain_generation.fetch_add(1, Ordering::AcqRel);
        let epoch = self.gain_generation.load(Ordering::Acquire);
        if let Some(sink) = self.sink.clone() {
            if paused {
                if self.stream.is_some() && self.volume > 0 && !sink.empty() {
                    let target_vol = self.volume as f32 / 100.;
                    let _ = self.gain_tx.send(GainCommand {
                        sink,
                        generation: self.gain_generation.clone(),
                        epoch,
                        from: target_vol,
                        to: 0.,
                        steps: 4,
                        finish: GainFinish::Pause(target_vol),
                    });
                } else {
                    sink.pause();
                }
            } else if self.stream.is_some() && self.volume > 0 {
                let target_vol = self.volume as f32 / 100.;
                sink.set_volume(0.0);
                sink.play();
                let _ = self.gain_tx.send(GainCommand {
                    sink,
                    generation: self.gain_generation.clone(),
                    epoch,
                    from: 0.,
                    to: target_vol,
                    steps: 4,
                    finish: GainFinish::Hold,
                });
            } else {
                sink.play();
            }
        } else {
            self.base = position;
        }
        self.started = Instant::now();
        self.paused = paused;
        self.last_samples_time = Instant::now();
    }
    pub fn volume(&mut self, volume: u8) {
        self.volume = volume;
        if let Some(sink) = &self.sink {
            sink.set_volume(volume as f32 / 100.);
        }
    }
    pub fn finished(&self) -> bool {
        self.loaded
            && !self.paused
            && self
                .sink
                .as_ref()
                .map(|v| v.empty())
                .unwrap_or_else(|| self.duration > 0. && self.position() >= self.duration)
    }
    pub fn buffering(&self) -> bool {
        self.loaded
            && !self.paused
            && self
                .buffer
                .as_ref()
                .is_some_and(|b| b.buffering.load(Ordering::Acquire))
    }
    pub fn set_visualizer(&self, enabled: bool) {
        if let Some(buffer) = &self.buffer {
            buffer.spectrum.set_enabled(enabled);
        }
    }
    pub fn spectrum(&self) -> [f32; spectrum::BANDS] {
        if !self.loaded || self.paused || self.buffering() {
            return [0.; spectrum::BANDS];
        }
        self.buffer
            .as_ref()
            .map_or([0.; spectrum::BANDS], |b| b.spectrum.levels())
    }
    pub fn underruns(&self) -> u64 {
        self.buffer
            .as_ref()
            .map_or(0, |b| b.underruns.load(Ordering::Relaxed))
    }
    pub fn buffered_seconds(&self) -> f64 {
        match (&self.buffer, &self.progress) {
            (Some(b), Some((samples, rate))) => {
                b.produced
                    .load(Ordering::Acquire)
                    .saturating_sub(samples.load(Ordering::Relaxed)) as f64
                    / rate
            }
            _ => 0.0,
        }
    }
    pub fn end_error(&self) -> Option<Error> {
        if self
            .buffer
            .as_ref()
            .is_some_and(|b| b.format_error.load(Ordering::Acquire))
            && self.finished()
        {
            return Some(Error::coded(
                "decode_error",
                "音频流在播放中改变了采样率或声道数",
            ));
        }
        if !self.null && self.finished() && self.duration > 0. {
            if let Some((samples, rate)) = &self.progress {
                let decoded = self.base + samples.load(Ordering::Relaxed) as f64 / rate;
                if decoded + 0.25 < self.duration * 0.8 {
                    return Some(Error::coded("decode_error", "音频解码提前中断"));
                }
            }
        }
        None
    }
    pub fn reset_stream(&mut self) {
        let pos = self.position();
        // A disconnected output device may never call the sink again. Cancel
        // the producer directly instead of waiting for Sink::stop to be polled.
        if let Some(cancelled) = self.cancelled.take() {
            cancelled.store(true, Ordering::Relaxed);
        }
        if let Some(sink) = self.sink.take() {
            sink.stop();
        }
        self.stream = None;
        self.stream_device_name = None;
        self.base = pos;
        self.progress = None;
        self.buffer = None;
        self.paused = true;
        self.last_samples_count = 0;
        self.last_samples_time = Instant::now();
    }
    pub fn stream_is_none(&self) -> bool {
        self.stream.is_none()
    }
    pub fn stream_device_name(&self) -> Option<&str> {
        self.stream_device_name.as_deref()
    }
    pub fn is_device_stalled(&mut self) -> bool {
        if self.null || self.paused || !self.loaded || self.sink.is_none() {
            return false;
        }
        if self.buffering() || self.finished() {
            self.last_samples_time = Instant::now();
            return false;
        }
        if let Some((samples, _)) = &self.progress {
            let count = samples.load(Ordering::Relaxed);
            if count != self.last_samples_count {
                self.last_samples_count = count;
                self.last_samples_time = Instant::now();
                return false;
            }
            if self.last_samples_time.elapsed() >= Duration::from_millis(2500) {
                return true;
            }
        }
        false
    }
    pub fn stop(&mut self) {
        let cancelled = self.cancelled.take();
        for queued in self.queued.drain(..) {
            queued.cancelled.store(true, Ordering::Relaxed);
        }
        self.gain_generation.fetch_add(1, Ordering::AcqRel);
        let epoch = self.gain_generation.load(Ordering::Acquire);
        if let Some(sink) = self.sink.take() {
            if self.stream.is_some() && !self.paused && self.volume > 0 && !sink.empty() {
                let target_vol = self.volume as f32 / 100.;
                let _ = self.gain_tx.send(GainCommand {
                    sink,
                    generation: self.gain_generation.clone(),
                    epoch,
                    from: target_vol,
                    to: 0.,
                    steps: 4,
                    finish: GainFinish::Stop(cancelled),
                });
            } else {
                if let Some(token) = cancelled {
                    token.store(true, Ordering::Relaxed);
                }
                sink.stop();
            }
        } else if let Some(token) = cancelled {
            token.store(true, Ordering::Relaxed);
        }
        self.loaded = false;
        self.progress = None;
        self.buffer = None;
        self.duration = 0.;
        self.base = 0.;
        self.paused = false;
        self.last_samples_count = 0;
        self.last_samples_time = Instant::now();
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
pub(crate) fn test_wav(seconds: u32) -> Vec<u8> {
    let samples = 8000 * seconds;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + samples * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(8000u32.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((samples * 2).to_le_bytes());
    wav.resize(44 + samples as usize * 2, 0);
    wav
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample_audio(value: f32, count: usize) -> PreparedAudio {
        let samples = Arc::new(AtomicU64::new(0));
        PreparedAudio {
            source: Box::new(rodio::buffer::SamplesBuffer::new(
                1,
                8000,
                vec![value; count],
            )),
            duration: count as f64 / 8000.,
            position: 0.,
            cancelled: Arc::new(AtomicBool::new(false)),
            samples,
            samples_per_second: 8000.,
            buffer: None,
        }
    }
    #[test]
    fn queued_audio_hands_off_without_replacing_the_sink_or_inserting_samples() {
        let (mut player, mut output) = Player::test_output(sample_audio(0.25, 16));
        player.append_gapless(sample_audio(0.5, 16)).unwrap();
        let old_sink = player.sink.clone().unwrap();
        for _ in 0..16 {
            assert_eq!(output.next(), Some(0.25));
        }
        assert!(!player.take_gapless_boundary());
        assert_eq!(output.next(), Some(0.5));
        assert!(player.take_gapless_boundary());
        assert!(Arc::ptr_eq(&old_sink, player.sink.as_ref().unwrap()));
        assert_eq!(player.duration(), 16. / 8000.);
        assert_eq!(player.position(), 0.);
        let rest: Vec<_> = output.by_ref().take(15).collect();
        assert_eq!(rest, vec![0.5; 15]);
        // Sink::new keeps its internal queue alive with zeros after exhaustion.
        assert_eq!(output.next(), Some(0.0));
    }
    #[test]
    fn prepared_decoder_seeks_backwards_and_decodes_remaining_samples() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seek.wav");
        std::fs::write(&path, test_wav(10)).unwrap();
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: None,
        };
        let track = Track::local(&path).unwrap();
        let first = input
            .prepare(&track, 5., Arc::new(AtomicBool::new(false)), false)
            .unwrap();
        let consumed = first.samples.clone();
        assert!(first.source.count() >= 40000);
        assert_eq!(consumed.load(Ordering::Relaxed), 40000);
        let back = input
            .prepare(&track, 1., Arc::new(AtomicBool::new(false)), false)
            .unwrap();
        let consumed = back.samples.clone();
        assert!(back.source.count() >= 72000);
        assert_eq!(consumed.load(Ordering::Relaxed), 72000);
    }
    #[test]
    fn decoding_an_incomplete_body_is_a_failure_even_with_a_valid_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("truncated.wav");
        let wav = test_wav(10);
        std::fs::write(&path, &wav[..32044]).unwrap();
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: None,
        };
        let audio = input
            .prepare(
                &Track::local(&path).unwrap(),
                0.,
                Arc::new(AtomicBool::new(false)),
                false,
            )
            .unwrap();
        let (sink, output) = Sink::new();
        sink.append(audio.source);
        let player = Player {
            sink: Some(Arc::new(sink)),
            gain_tx: gain_worker(),
            gain_generation: Arc::new(AtomicU64::new(0)),
            audio_clock: Arc::new(AtomicU64::new(0)),
            next_slot: 0,
            current_slot: 0,
            queued: VecDeque::new(),
            null: false,
            duration: audio.duration,
            loaded: true,
            progress: Some((audio.samples, audio.samples_per_second)),
            buffer: audio.buffer,
            stream: None,
            stream_device_name: None,
            base: 0.,
            started: Instant::now(),
            paused: false,
            cancelled: Some(audio.cancelled),
            last_samples_count: 0,
            last_samples_time: Instant::now(),
            volume: 100,
        };
        // Consume a hardware-free Sink through the same rodio adapters as real output.
        output.take(80000).for_each(drop);
        assert!(player.finished());
        assert_eq!(player.end_error().unwrap().code, "decode_error");
    }
    #[test]
    fn full_file_validation_rejects_truncated_audio_before_saving_a_download() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("truncated.wav");
        let wav = test_wav(10);
        std::fs::write(&path, &wav[..32044]).unwrap();
        let input = AudioInput {
            path,
            hint: "wav".into(),
            stream: None,
        };
        let error = input
            .prepare(
                &Track {
                    duration: 10.,
                    ..Track::default()
                },
                0.,
                Arc::new(AtomicBool::new(false)),
                true,
            )
            .err()
            .unwrap();
        assert_eq!(error.code, "decode_error");
    }
    #[test]
    fn nonfinite_seek_positions_are_rejected_before_decoding() {
        let input = AudioInput {
            path: PathBuf::from("not-needed.wav"),
            hint: "wav".into(),
            stream: None,
        };
        for position in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = input
                .prepare(
                    &Track::default(),
                    position,
                    Arc::new(AtomicBool::new(false)),
                    false,
                )
                .err()
                .unwrap();
            assert_eq!(error.message, "无效的跳转位置");
        }
    }
    #[test]
    fn streaming_duration_rejects_a_preview_and_null_output_does_not_drain_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.wav");
        let wav = test_wav(10);
        std::fs::write(&path, &wav[..40000]).unwrap();
        let coord = Arc::new(StreamCoord::new(wav.len() as u64));
        coord.notify_progress(40000);
        let input = AudioInput {
            path,
            hint: "wav".into(),
            stream: Some(coord),
        };
        let track = Track {
            duration: 30.,
            ..Track::default()
        };
        assert_eq!(
            input
                .prepare(&track, 0., Arc::new(AtomicBool::new(false)), false)
                .err()
                .unwrap()
                .code,
            "incomplete_audio"
        );
        let audio = input
            .prepare(
                &Track::default(),
                0.,
                Arc::new(AtomicBool::new(false)),
                true,
            )
            .unwrap();
        assert_eq!(audio.duration, 10.);
    }
}

#[cfg(test)]
mod buffering_regressions {
    use super::*;
    use std::{io::Write, thread};
    #[test]
    fn live_download_pause_keeps_callback_and_controls_responsive_and_freezes_only_audio_position()
    {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("network.wav");
        let bytes = test_wav(20);
        std::fs::write(&path, &bytes[..40000]).unwrap();
        let coord = Arc::new(StreamCoord::new(bytes.len() as u64));
        coord.notify_progress(40000);
        let cancel = Arc::new(AtomicBool::new(false));
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: Some(coord.clone()),
        };
        let audio = input
            .prepare(
                &Track {
                    duration: 20.0,
                    ..Track::default()
                },
                0.0,
                cancel.clone(),
                false,
            )
            .unwrap();
        let (mut player, mut output) = Player::test_output(audio);
        let ready = Instant::now() + Duration::from_secs(2);
        while player.buffered_seconds() < 2.25 {
            assert!(Instant::now() < ready);
            thread::sleep(Duration::from_millis(2));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let callback = thread::spawn(move || {
            for _ in 0..32000 {
                assert!(output.next().is_some());
            }
            let _ = tx.send(output);
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        if result.is_err() {
            cancel.store(true, Ordering::Relaxed);
            coord.mark_cancelled();
        }
        let mut output = result.expect("audio callback blocked on the network");
        callback.join().unwrap();
        assert!(player.buffering());
        assert_eq!(player.underruns(), 1);
        let position = player.position();
        assert!((2.0..3.0).contains(&position));
        for _ in 0..8000 {
            output.next();
        }
        assert_eq!(player.position(), position);
        let control = Instant::now();
        player.pause(true);
        player.pause(false);
        assert!(control.elapsed() < Duration::from_millis(100));
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writer.write_all(&bytes[40000..]).unwrap();
        writer.flush().unwrap();
        coord.mark_completed(bytes.len() as u64);
        let deadline = Instant::now() + Duration::from_secs(2);
        while player.buffered_seconds() < 1.0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        for _ in 0..1024 {
            output.next();
        }
        assert!(!player.buffering());
        assert!(player.position() > position);
        let control = Instant::now();
        player.stop();
        assert!(control.elapsed() < Duration::from_millis(100));
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn test_player_reset_stream_preserves_position() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.wav");
        std::fs::write(&path, test_wav(10)).unwrap();
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: None,
        };
        let audio = input
            .prepare(
                &Track::local(&path).unwrap(),
                0.,
                Arc::new(AtomicBool::new(false)),
                false,
            )
            .unwrap();
        let (mut player, mut output) = Player::test_output(audio);
        let cancelled = player.cancelled.as_ref().unwrap().clone();
        let buffer = player.buffer.as_ref().unwrap().clone();
        player.set_stream_device_name_for_test(Some("Mock Headphones".into()));
        assert_eq!(player.stream_device_name(), Some("Mock Headphones"));
        assert!(player.stream_is_none());

        for _ in 0..16000 {
            output.next();
        }
        let pos = player.position();
        assert!(pos > 0.5);

        player.reset_stream();
        assert!(cancelled.load(Ordering::Relaxed));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !buffer.done.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "old decoder survived device reset"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(player.stream_device_name(), None);
        assert!(player.stream_is_none());
        assert!((player.position() - pos).abs() < 0.001);
    }

    #[test]
    fn test_player_is_device_stalled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stall.wav");
        std::fs::write(&path, test_wav(5)).unwrap();
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: None,
        };
        let audio = input
            .prepare(
                &Track::local(&path).unwrap(),
                0.,
                Arc::new(AtomicBool::new(false)),
                false,
            )
            .unwrap();
        let (mut player, mut output) = Player::test_output(audio);
        assert!(!player.is_device_stalled());

        for _ in 0..8000 {
            output.next();
        }
        assert!(!player.is_device_stalled());

        player.last_samples_time = Instant::now() - Duration::from_millis(2600);
        assert!(player.is_device_stalled());

        player.pause(true);
        assert!(!player.is_device_stalled());
    }

    #[test]
    fn test_player_volume_and_pause_resume() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vol.wav");
        std::fs::write(&path, test_wav(5)).unwrap();
        let input = AudioInput {
            path: path.clone(),
            hint: "wav".into(),
            stream: None,
        };
        let audio = input
            .prepare(
                &Track::local(&path).unwrap(),
                0.,
                Arc::new(AtomicBool::new(false)),
                false,
            )
            .unwrap();
        let (mut player, _output) = Player::test_output(audio);
        assert_eq!(player.volume, 100);
        player.volume(75);
        assert_eq!(player.volume, 75);
        player.pause(true);
        assert!(player.paused);
        player.pause(false);
        assert!(!player.paused);
        player.stop();
        assert!(!player.loaded);
    }
}
