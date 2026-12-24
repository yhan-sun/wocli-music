//! Only this worker may decode/read files. The device callback consumes a bounded,
//! wait-free PCM ring and never waits for a network request or condition variable.
use crate::model::{Error, Result};
use rodio::Source;
use rtrb::{Consumer, RingBuffer};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct BufferState {
    pub samples: Arc<AtomicU64>,
    pub produced: AtomicU64,
    pub buffering: AtomicBool,
    pub underruns: AtomicU64,
    pub done: AtomicBool,
    pub format_error: AtomicBool,
    pub spectrum: Arc<super::spectrum::Spectrum>,
    decoder: OnceLock<thread::Thread>,
}
pub(super) struct BufferedSource {
    consumer: Consumer<f32>,
    state: Arc<BufferState>,
    cancelled: Arc<AtomicBool>,
    channels: u16,
    rate: u32,
    duration: Option<Duration>,
    frame_remaining: usize,
    silent_remaining: usize,
    rebuffer_target: usize,
    starved: bool,
    tap: Option<super::spectrum::Tap>,
    wake_after: usize,
    consumed_since_wake: usize,
    pending_progress: u64,
    tap_enabled: bool,
    tap_poll_remaining: u8,
}
impl BufferedSource {
    pub fn prepare(
        mut source: Box<dyn Source<Item = f32> + Send>,
        samples: Arc<AtomicU64>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(Self, Arc<BufferState>)> {
        let channels = source.channels();
        let rate = source.sample_rate();
        let duration = source.total_duration();
        if channels == 0 || rate == 0 {
            return Err(Error::coded("decode_error", "音频采样率或声道数无效"));
        }
        let per_second = rate as usize * channels as usize;
        let capacity = (per_second.saturating_mul(4)).clamp(4096, 2 * 1024 * 1024);
        let capacity = capacity - capacity % channels as usize;
        let target = per_second.min(capacity / 2).max(channels as usize);
        // Wake the decoder once roughly 50 ms of output has been consumed.
        // It then refills the free space and parks again instead of polling
        // every 2 ms for the whole duration of a song.
        let wake_after = (per_second / 20)
            .max(channels as usize * 256)
            .min(capacity / 4);
        let (mut producer, consumer) = RingBuffer::new(capacity);
        let (tap, spectrum) = match super::spectrum::start(rate, channels) {
            Ok((tap, state)) => (Some(tap), state),
            Err(error) => {
                eprintln!("频谱分析不可用：{error}");
                (None, Arc::new(super::spectrum::Spectrum::default()))
            }
        };
        let state = Arc::new(BufferState {
            samples,
            spectrum,
            ..BufferState::default()
        });
        let worker = state.clone();
        let cancel = cancelled.clone();
        thread::Builder::new()
            .name("wocli-pcm-decoder".into())
            .spawn(move || {
                let _ = worker.decoder.set(thread::current());
                'decode: loop {
                    if cancel.load(Ordering::Relaxed) || producer.is_abandoned() {
                        break;
                    }
                    let slots = producer.slots();
                    if slots == 0 {
                        // The consumer unparks us after draining a batch.
                        // A bounded park also lets cancellation/abandonment
                        // retire a paused or dropped source promptly.
                        thread::park_timeout(Duration::from_millis(500));
                        continue;
                    }
                    let mut produced = 0;
                    for _ in 0..slots.min(2048) {
                        if cancel.load(Ordering::Relaxed) {
                            break 'decode;
                        }
                        let Some(sample) = source.next() else {
                            worker.produced.fetch_add(produced, Ordering::Release);
                            break 'decode;
                        };
                        if source.channels() != channels || source.sample_rate() != rate {
                            worker.format_error.store(true, Ordering::Release);
                            worker.produced.fetch_add(produced, Ordering::Release);
                            break 'decode;
                        }
                        // One producer: the consumer can only increase the free space.
                        if producer.push(sample).is_err() {
                            break 'decode;
                        }
                        produced += 1;
                    }
                    worker.produced.fetch_add(produced, Ordering::Release);
                }
                worker.done.store(true, Ordering::Release);
            })
            .map_err(|e| Error::new(format!("无法启动音频解码线程：{e}")))?;
        let deadline = Instant::now() + Duration::from_secs(6);
        while consumer.slots() < target
            && !state.done.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::coded("cancelled", "已取消"));
            }
            thread::sleep(Duration::from_millis(2));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::coded("cancelled", "已取消"));
        }
        Ok((
            Self {
                consumer,
                state: state.clone(),
                cancelled,
                channels,
                rate,
                duration,
                frame_remaining: 0,
                silent_remaining: 0,
                rebuffer_target: target,
                starved: false,
                tap,
                wake_after,
                consumed_since_wake: 0,
                pending_progress: 0,
                tap_enabled: state.spectrum.enabled.load(Ordering::Relaxed),
                tap_poll_remaining: 0,
            },
            state,
        ))
    }
    fn silent_frame(&mut self) -> Option<f32> {
        self.silent_remaining = self.channels as usize - 1;
        Some(0.0)
    }
    /// Publish accumulated played samples in bounded batches. The audio
    /// callback no longer issues one contended atomic RMW per sample.
    fn flush_progress(&mut self) {
        if self.pending_progress > 0 {
            self.state
                .samples
                .fetch_add(self.pending_progress, Ordering::Relaxed);
            self.pending_progress = 0;
        }
    }
}
impl Iterator for BufferedSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.cancelled.load(Ordering::Relaxed) {
            self.flush_progress();
            return None;
        }
        if self.silent_remaining > 0 {
            self.silent_remaining -= 1;
            return Some(0.0);
        }
        if self.frame_remaining == 0 {
            let available = self.consumer.slots();
            let done = self.state.done.load(Ordering::Acquire);
            if self.starved && available < self.rebuffer_target && !done {
                return self.silent_frame();
            }
            if available < self.channels as usize {
                // Completion can be published after the first available-data snapshot.
                if done && self.consumer.slots() < self.channels as usize {
                    self.state.buffering.store(false, Ordering::Release);
                    self.flush_progress();
                    return None;
                }
                if !self.starved {
                    self.starved = true;
                    self.state.buffering.store(true, Ordering::Release);
                    self.state.underruns.fetch_add(1, Ordering::Relaxed);
                }
                return self.silent_frame();
            }
            self.starved = false;
            self.state.buffering.store(false, Ordering::Release);
            self.frame_remaining = self.channels as usize;
        }
        // A complete frame was checked above; the producer never removes samples.
        let sample = match self.consumer.pop() {
            Ok(sample) => sample,
            Err(_) => {
                self.flush_progress();
                return None;
            }
        };
        self.frame_remaining -= 1;
        self.consumed_since_wake += 1;
        if self.consumed_since_wake >= self.wake_after {
            self.consumed_since_wake = 0;
            if let Some(decoder) = self.state.decoder.get() {
                decoder.unpark();
            }
        }
        self.pending_progress += 1;
        if self.pending_progress >= 256 {
            self.flush_progress();
        }
        if self.tap_poll_remaining == 0 {
            self.tap_enabled = self.tap.as_ref().is_some_and(|tap| tap.is_enabled());
            self.tap_poll_remaining = 63;
        } else {
            self.tap_poll_remaining -= 1;
        }
        if self.tap_enabled {
            if let Some(tap) = &mut self.tap {
                tap.sample(sample);
            }
        }
        Some(sample)
    }
}
impl Source for BufferedSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }
}
impl Drop for BufferedSource {
    fn drop(&mut self) {
        self.flush_progress();
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(decoder) = self.state.decoder.get() {
            decoder.unpark();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_samples_reach_frequency_visualizer() {
        let samples: Vec<f32> = (0..48000)
            .map(|n| (std::f32::consts::TAU * 2200. * n as f32 / 48000.).sin() * 0.4)
            .collect();
        let source = rodio::buffer::SamplesBuffer::new(1, 48000, samples);
        let (mut buffered, state) = BufferedSource::prepare(
            Box::new(source),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        state.spectrum.enabled.store(true, Ordering::Relaxed);
        for _ in 0..12000 {
            assert!(buffered.next().is_some());
        }
        wait(|| state.spectrum.levels()[5] > 0.05);
        assert!(state.spectrum.levels()[5] > state.spectrum.levels()[1]);
    }
    struct Gated {
        position: usize,
        limit: usize,
        pause_at: usize,
        gate: Arc<AtomicBool>,
        blocked: Arc<AtomicBool>,
        cancel: Arc<AtomicBool>,
    }
    impl Iterator for Gated {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            assert_eq!(thread::current().name(), Some("wocli-pcm-decoder"));
            if self.position == self.pause_at {
                self.blocked.store(true, Ordering::Release);
                while !self.gate.load(Ordering::Acquire) && !self.cancel.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(2));
                }
            }
            if self.cancel.load(Ordering::Relaxed) || self.position == self.limit {
                return None;
            }
            self.position += 1;
            Some(self.position as f32)
        }
    }
    impl Source for Gated {
        fn current_span_len(&self) -> Option<usize> {
            None
        }
        fn channels(&self) -> u16 {
            2
        }
        fn sample_rate(&self) -> u32 {
            1000
        }
        fn total_duration(&self) -> Option<Duration> {
            Some(Duration::from_secs_f64(self.limit as f64 / 2000.0))
        }
    }
    fn wait(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "PCM worker did not reach expected state"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    #[test]
    fn a_stalled_decoder_never_blocks_output_and_resumes_without_losing_stereo_alignment() {
        let gate = Arc::new(AtomicBool::new(false));
        let blocked = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(AtomicU64::new(0));
        let source = Gated {
            position: 0,
            limit: 20000,
            pause_at: 4001,
            gate: gate.clone(),
            blocked: blocked.clone(),
            cancel: cancel.clone(),
        };
        let (mut source, state) =
            BufferedSource::prepare(Box::new(source), samples.clone(), cancel.clone()).unwrap();
        wait(|| blocked.load(Ordering::Acquire));
        for n in 1..=4000 {
            assert_eq!(source.next(), Some(n as f32));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let callback = thread::spawn(move || {
            for _ in 0..4000 {
                assert_eq!(source.next(), Some(0.0));
            }
            let _ = tx.send(source);
        });
        let result = rx.recv_timeout(Duration::from_millis(300));
        if result.is_err() {
            cancel.store(true, Ordering::Relaxed);
            gate.store(true, Ordering::Release);
        }
        let mut source = result.expect("device callback waited for the stalled decoder");
        callback.join().unwrap();
        source.flush_progress();
        assert_eq!(samples.load(Ordering::Relaxed), 4000);
        assert!(state.buffering.load(Ordering::Acquire));
        assert_eq!(state.underruns.load(Ordering::Relaxed), 1);
        gate.store(true, Ordering::Release);
        wait(|| source.consumer.slots() >= source.rebuffer_target);
        assert_eq!(source.next(), Some(4001.0));
        assert_eq!(source.next(), Some(4002.0));
        assert!(!state.buffering.load(Ordering::Acquire));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(source.next(), None);
        wait(|| state.done.load(Ordering::Acquire));
    }
    #[test]
    fn decode_ahead_is_bounded_and_dropping_output_cancels_a_blocked_worker() {
        let gate = Arc::new(AtomicBool::new(false));
        let blocked = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let source = Gated {
            position: 0,
            limit: 100000,
            pause_at: 4000,
            gate,
            blocked: blocked.clone(),
            cancel: cancel.clone(),
        };
        let (source, state) = BufferedSource::prepare(
            Box::new(source),
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
        )
        .unwrap();
        wait(|| blocked.load(Ordering::Acquire));
        drop(source);
        assert!(cancel.load(Ordering::Relaxed));
        wait(|| state.done.load(Ordering::Acquire));
        let cancel = Arc::new(AtomicBool::new(false));
        let source = Gated {
            position: 0,
            limit: 100000,
            pause_at: usize::MAX,
            gate: Arc::new(AtomicBool::new(true)),
            blocked: Arc::new(AtomicBool::new(false)),
            cancel: cancel.clone(),
        };
        let (source, state) = BufferedSource::prepare(
            Box::new(source),
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
        )
        .unwrap();
        wait(|| source.consumer.slots() == 8000 && state.produced.load(Ordering::Acquire) == 8000);
        assert_eq!(state.produced.load(Ordering::Acquire), 8000);
        thread::sleep(Duration::from_millis(20));
        assert_eq!(state.produced.load(Ordering::Acquire), 8000);
        drop(source);
        wait(|| state.done.load(Ordering::Acquire));
    }
    #[test]
    fn short_files_end_without_padding_or_startup_wait() {
        let cancel = Arc::new(AtomicBool::new(false));
        let source = Gated {
            position: 0,
            limit: 16,
            pause_at: usize::MAX,
            gate: Arc::new(AtomicBool::new(true)),
            blocked: Arc::new(AtomicBool::new(false)),
            cancel: cancel.clone(),
        };
        let start = Instant::now();
        let (mut source, state) =
            BufferedSource::prepare(Box::new(source), Arc::new(AtomicU64::new(0)), cancel).unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            source.by_ref().collect::<Vec<_>>(),
            (1..=16).map(|n| n as f32).collect::<Vec<_>>()
        );
        assert_eq!(state.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn repeated_track_replacement_releases_decoder_spectrum_and_cancel_state() {
        let mut buffers = Vec::new();
        let mut spectra = Vec::new();
        let mut cancellations = Vec::new();
        for _ in 0..100 {
            let cancel = Arc::new(AtomicBool::new(false));
            let source = Gated {
                position: 0,
                limit: 100000,
                pause_at: 4000,
                gate: Arc::new(AtomicBool::new(false)),
                blocked: Arc::new(AtomicBool::new(false)),
                cancel: cancel.clone(),
            };
            let (source, state) = BufferedSource::prepare(
                Box::new(source),
                Arc::new(AtomicU64::new(0)),
                cancel.clone(),
            )
            .unwrap();
            buffers.push(Arc::downgrade(&state));
            spectra.push(Arc::downgrade(&state.spectrum));
            cancellations.push(Arc::downgrade(&cancel));
            drop(source);
            assert!(cancel.load(Ordering::Relaxed));
        }
        wait(|| {
            buffers.iter().all(|state| state.upgrade().is_none())
                && spectra.iter().all(|state| state.upgrade().is_none())
                && cancellations.iter().all(|state| state.upgrade().is_none())
        });
    }
    #[test]
    #[ignore = "manual micro-benchmark for realtime output hot path"]
    fn benchmark_output_consumption() {
        let count = 48_000 * 30;
        let original: Vec<f32> = (0..count).map(|n| (n as f32 * 0.01).sin() * 0.25).collect();
        let mut costs = Vec::new();
        for _ in 0..9 {
            let source = rodio::buffer::SamplesBuffer::new(1, 48_000, original.clone());
            let (mut buffered, state) = BufferedSource::prepare(
                Box::new(source),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
            let start = Instant::now();
            for _ in 0..count {
                assert!(buffered.next().is_some());
            }
            let elapsed = start.elapsed();
            assert_eq!(buffered.next(), None);
            assert_eq!(state.samples.load(Ordering::Relaxed), count as u64);
            costs.push(elapsed.as_nanos() as f64 / count as f64);
        }
        costs.sort_by(f64::total_cmp);
        eprintln!(
            "consume: median {:.2} ns/sample, min {:.2}, max {:.2} ({} rounds, {} samples)",
            costs[4],
            costs[0],
            costs[8],
            costs.len(),
            count
        );
    }
}
