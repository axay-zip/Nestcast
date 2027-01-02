use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: usize = 2;
pub const FRAMES_PER_PACKET: usize = 352;
const QUEUE_MS: u32 = 240;
const MAX_SAMPLES: usize = (SAMPLE_RATE as usize) * CHANNELS * (QUEUE_MS as usize) / 1000;
const PREBUFFER_TARGET_MS: u32 = 75;
const PREBUFFER_SAMPLES: usize =
    (SAMPLE_RATE as usize) * CHANNELS * (PREBUFFER_TARGET_MS as usize) / 1000;

#[derive(Debug, Clone, Copy)]
pub struct QueueStats {
    pub len: usize,
    pub underruns: u64,
    pub overruns: u64,
}

#[derive(Clone)]
pub struct PcmQueue {
    inner: Arc<Mutex<VecDeque<i16>>>,
    underruns: Arc<AtomicU64>,
    overruns: Arc<AtomicU64>,
    level_bits: Arc<AtomicU32>,
}

impl PcmQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_SAMPLES))),
            underruns: Arc::new(AtomicU64::new(0)),
            overruns: Arc::new(AtomicU64::new(0)),
            level_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
        }
    }

    pub fn push_samples(&self, samples: &[i16]) {
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let mut dropped = 0u64;
        // Push and drop in stereo frame pairs so L/R channels can never swap.
        for frame in samples.chunks_exact(CHANNELS) {
            if queue.len() + CHANNELS > MAX_SAMPLES {
                let _ = queue.pop_front();
                let _ = queue.pop_front();
                dropped += CHANNELS as u64;
            }
            queue.push_back(frame[0]);
            queue.push_back(frame[1]);
        }
        if dropped > 0 {
            self.overruns.fetch_add(dropped, Ordering::Relaxed);
        }
    }

    pub fn pull_packet(&self) -> Vec<i32> {
        let needed = FRAMES_PER_PACKET * CHANNELS;
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let mut packet = Vec::with_capacity(needed);
        let mut missing = 0u64;
        let mut sum_sq = 0.0f64;
        for _ in 0..needed {
            match queue.pop_front() {
                Some(sample) => {
                    let norm = f64::from(sample) / 32768.0;
                    sum_sq += norm * norm;
                    packet.push(i32::from(sample));
                }
                None => {
                    packet.push(0);
                    missing += 1;
                }
            }
        }
        drop(queue);
        if missing > 0 {
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        let rms = (sum_sq / needed as f64).sqrt().min(1.0) as f32;
        let prev = f32::from_bits(self.level_bits.load(Ordering::Relaxed));
        let smoothed = if rms > prev {
            prev * 0.45 + rms * 0.55
        } else {
            prev * 0.80 + rms * 0.20
        };
        self.level_bits.store(smoothed.to_bits(), Ordering::Relaxed);
        packet
    }

    pub fn audio_level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
        self.level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
    }

    /// Trims stale handshake audio while keeping a small pre-buffer (~75ms) to prevent startup underruns.
    pub fn trim_for_stream(&self) {
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        while queue.len() > PREBUFFER_SAMPLES {
            let _ = queue.pop_front();
            let _ = queue.pop_front();
        }
        drop(queue);
        self.underruns.store(0, Ordering::Relaxed);
        self.overruns.store(0, Ordering::Relaxed);
    }

    pub fn stats(&self) -> QueueStats {
        let len = self
            .inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len();
        QueueStats {
            len,
            underruns: self.underruns.load(Ordering::Relaxed),
            overruns: self.overruns.load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
    }
}

#[derive(Clone)]
pub struct CaptureHealth {
    alive: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
}

impl CaptureHealth {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    pub queue: PcmQueue,
    pub health: CaptureHealth,
}

impl Capture {
    pub fn start() -> Result<Self, String> {
        let queue = PcmQueue::new();
        let stop = Arc::new(AtomicBool::new(false));
        let health = CaptureHealth {
            alive: Arc::new(AtomicBool::new(true)),
            last_error: Arc::new(Mutex::new(None)),
        };
        let thread_queue = queue.clone();
        let thread_stop = stop.clone();
        let thread_health = health.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("nestcast-capture".into())
            .spawn(move || {
                if let Err(err) = capture_loop(thread_queue, thread_stop, ready_tx) {
                    log::error!("Audio capture stopped with error: {err}");
                    if let Ok(mut last) = thread_health.last_error.lock() {
                        *last = Some(err);
                    }
                } else {
                    log::info!("Audio capture loop exited cleanly");
                }
                thread_health.alive.store(false, Ordering::Relaxed);
            })
            .map_err(|err| err.to_string())?;

        match ready_rx.recv_timeout(Duration::from_secs(4)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                worker: Some(worker),
                queue,
                health,
            }),
            Ok(Err(err)) => {
                log::error!("Audio capture failed to initialize: {err}");
                stop.store(true, Ordering::SeqCst);
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                log::error!("Audio capture timed out during initialization");
                stop.store(true, Ordering::SeqCst);
                let _ = worker.join();
                Err("Windows audio capture did not start.".into())
            }
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.queue.clear();
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Stateful linear resampler that carries fractional phase and last frame across WASAPI chunks.
pub struct Resampler {
    phase: f64,
    prev: Option<(f32, f32)>,
}

impl Resampler {
    pub fn new() -> Self {
        Self {
            phase: 0.0,
            prev: None,
        }
    }

    pub fn process(&mut self, input: &[f32], input_rate: u32, input_channels: usize) -> Vec<i16> {
        if input.is_empty() || input_rate == 0 || input_channels == 0 {
            return Vec::new();
        }
        let frames = input.len() / input_channels;
        if frames == 0 {
            return Vec::new();
        }

        let sample_at = |idx: usize| -> (f32, f32) {
            let base = idx * input_channels;
            let left = input[base];
            let right = if input_channels > 1 {
                input[base + 1]
            } else {
                left
            };
            (left, right)
        };

        if input_rate == SAMPLE_RATE {
            let mut out = Vec::with_capacity(frames * CHANNELS);
            for frame in 0..frames {
                let (l, r) = sample_at(frame);
                out.push(to_i16(l));
                out.push(to_i16(r));
            }
            self.prev = Some(sample_at(frames - 1));
            self.phase = 0.0;
            return out;
        }

        let step = f64::from(input_rate) / f64::from(SAMPLE_RATE);
        let prev = self.prev.unwrap_or_else(|| sample_at(0));
        // Virtual timeline: index 0 is `prev`, indices 1..=frames are current chunk.
        let mut out = Vec::with_capacity(((frames as f64 / step) as usize + 2) * CHANNELS);
        let mut pos = self.phase;
        let last = frames as f64;

        while pos <= last {
            let idx0 = pos.floor() as usize;
            let frac = (pos - idx0 as f64) as f32;
            let (l0, r0) = if idx0 == 0 { prev } else { sample_at(idx0 - 1) };
            let idx1 = (idx0 + 1).min(frames);
            let (l1, r1) = if idx1 == 0 { prev } else { sample_at(idx1 - 1) };
            out.push(to_i16(l0 + (l1 - l0) * frac));
            out.push(to_i16(r0 + (r1 - r0) * frac));
            pos += step;
        }

        self.phase = (pos - last).max(0.0);
        self.prev = Some(sample_at(frames - 1));
        out
    }
}

#[cfg(test)]
pub fn convert_to_stereo_44100(
    input: &[f32],
    input_rate: u32,
    input_channels: usize,
) -> Vec<i16> {
    let mut resampler = Resampler::new();
    resampler.process(input, input_rate, input_channels)
}

fn to_i16(sample: f32) -> i16 {
    let clipped = sample.clamp(-1.0, 1.0);
    (clipped * 32767.0).round() as i16
}

#[cfg(windows)]
fn capture_loop(
    queue: PcmQueue,
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    windows_capture::run(queue, stop, ready)
}

#[cfg(not(windows))]
fn capture_loop(
    _queue: PcmQueue,
    _stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let _ = ready.send(Err("System audio capture is available on Windows.".into()));
    Ok(())
}

#[cfg(windows)]
mod windows_capture {
    use super::{PcmQueue, Resampler};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
        WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
    use windows::core::GUID;

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    pub fn run(
        queue: PcmQueue,
        stop: Arc<AtomicBool>,
        ready: std::sync::mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|err| format!("Windows audio could not start: {err}"))?;
        }
        let mut task_index = 0u32;
        let _ = unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut task_index) };

        let result = capture_device(&queue, &stop, &ready);
        unsafe { CoUninitialize() };
        result
    }

    fn capture_device(
        queue: &PcmQueue,
        stop: &AtomicBool,
        ready: &std::sync::mpsc::SyncSender<Result<(), String>>,
    ) -> Result<(), String> {
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|err| format!("Windows audio device list is unavailable: {err}"))?
        };
        let device = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|_| "No default Windows output device is available.".to_string())?
        };
        let client: IAudioClient = unsafe {
            device
                .Activate(CLSCTX_ALL, None)
                .map_err(|err| format!("Windows audio output could not be opened: {err}"))?
        };
        let mix = unsafe {
            client
                .GetMixFormat()
                .map_err(|err| format!("Windows audio format could not be read: {err}"))?
        };
        let format = unsafe { read_format(mix) };
        log::info!(
            "WASAPI loopback mix format: rate={}Hz, channels={}, bits={}, float={}",
            format.sample_rate,
            format.channels,
            format.bits,
            format.float
        );
        if !((format.float && format.bits == 32)
            || format.bits == 16
            || format.bits == 24
            || (format.bits == 32 && !format.float))
        {
            log::warn!(
                "WASAPI mix format ({} bits, float={}) is not decoded; silence will be captured",
                format.bits,
                format.float
            );
        }
        let init = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                0,
                0,
                mix,
                None,
            )
        };
        unsafe { CoTaskMemFree(Some(mix.cast())) };
        init.map_err(|err| format!("Windows loopback capture could not start: {err}"))?;

        let capture: IAudioCaptureClient = unsafe {
            client
                .GetService()
                .map_err(|err| format!("Windows audio capture client is unavailable: {err}"))?
        };
        unsafe {
            client
                .Start()
                .map_err(|err| format!("Windows audio capture could not start: {err}"))?;
        }
        let _ = ready.send(Ok(()));
        let mut resampler = Resampler::new();

        while !stop.load(Ordering::SeqCst) {
            let packet = unsafe { capture.GetNextPacketSize() }.unwrap_or(0);
            if packet == 0 {
                std::thread::sleep(std::time::Duration::from_millis(4));
                continue;
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            unsafe {
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|err| format!("Windows audio capture failed: {err}"))?;
            }
            if frames > 0 {
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0.0; frames as usize * format.channels]
                } else {
                    unsafe { decode_frames(data, frames as usize, &format) }
                };
                let converted =
                    resampler.process(&samples, format.sample_rate, format.channels);
                queue.push_samples(&converted);
            }
            unsafe {
                let _ = capture.ReleaseBuffer(frames);
            }
        }

        unsafe {
            let _ = client.Stop();
        }
        Ok(())
    }

    struct MixFormat {
        sample_rate: u32,
        channels: usize,
        bits: u16,
        float: bool,
    }

    unsafe fn read_format(mix: *const WAVEFORMATEX) -> MixFormat {
        let format = unsafe { &*mix };
        let mut float = format.wFormatTag == WAVE_FORMAT_IEEE_FLOAT;
        if format.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            let extensible = unsafe { &*(mix as *const WAVEFORMATEXTENSIBLE) };
            let subformat = unsafe { std::ptr::addr_of!(extensible.SubFormat).read_unaligned() };
            float = subformat == SUBTYPE_FLOAT;
            let _ = SUBTYPE_PCM;
        } else if format.wFormatTag == WAVE_FORMAT_PCM {
            float = false;
        }
        MixFormat {
            sample_rate: format.nSamplesPerSec,
            channels: format.nChannels as usize,
            bits: format.wBitsPerSample,
            float,
        }
    }

    unsafe fn decode_frames(data: *const u8, frames: usize, format: &MixFormat) -> Vec<f32> {
        let mut samples = Vec::with_capacity(frames * format.channels);
        if format.float && format.bits == 32 {
            let floats = unsafe {
                std::slice::from_raw_parts(data as *const f32, frames * format.channels)
            };
            samples.extend_from_slice(floats);
            return samples;
        }
        if format.bits == 16 {
            let pcm =
                unsafe { std::slice::from_raw_parts(data as *const i16, frames * format.channels) };
            samples.extend(pcm.iter().map(|sample| f32::from(*sample) / 32768.0));
            return samples;
        }
        if format.bits == 24 && !format.float {
            let bytes =
                unsafe { std::slice::from_raw_parts(data, frames * format.channels * 3) };
            for chunk in bytes.chunks_exact(3) {
                let raw = ((chunk[2] as i8 as i32) << 16)
                    | ((chunk[1] as i32) << 8)
                    | (chunk[0] as i32);
                samples.push(raw as f32 / 8_388_608.0);
            }
            return samples;
        }
        if format.bits == 32 && !format.float {
            let pcm =
                unsafe { std::slice::from_raw_parts(data as *const i32, frames * format.channels) };
            samples.extend(pcm.iter().map(|sample| *sample as f32 / 2147483648.0));
            return samples;
        }
        vec![0.0; frames * format.channels]
    }
}

#[cfg(test)]
mod tests {
    use super::{convert_to_stereo_44100, PcmQueue, CHANNELS, FRAMES_PER_PACKET, MAX_SAMPLES};

    #[test]
    fn converts_stereo_float_to_44100() {
        let input = [0.0f32, 0.5, -0.5, 1.0];
        let out = convert_to_stereo_44100(&input, 44_100, 2);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 16384);
        assert_eq!(out[2], -16384);
        assert_eq!(out[3], 32767);
    }

    #[test]
    fn duplicates_mono_and_resamples() {
        let input = [0.25f32, 0.25, 0.25, 0.25];
        let out = convert_to_stereo_44100(&input, 22_050, 1);
        assert_eq!(out.len() % CHANNELS, 0);
        assert!(out.len() >= 8);
        assert_eq!(out[0], out[1]);
    }

    #[test]
    fn queue_drops_oldest_after_200_ms() {
        let queue = PcmQueue::new();
        let overflow: Vec<i16> = (0..(MAX_SAMPLES + 8) as i16).collect();
        queue.push_samples(&overflow);
        assert_eq!(queue.len(), MAX_SAMPLES);
        let packet = queue.pull_packet();
        assert_eq!(packet.len(), FRAMES_PER_PACKET * CHANNELS);
        assert_eq!(packet[0], 8);
    }

    #[test]
    fn stateful_resampler_preserves_phase_across_chunks() {
        // 100 chunks of 480 stereo frames (1.0s at 48kHz) should yield ~44100 stereo frames continuously.
        let mut resampler = super::Resampler::new();
        let chunk = vec![0.25f32; 480 * 2];
        let mut total_samples = 0usize;
        for _ in 0..100 {
            let out = resampler.process(&chunk, 48_000, 2);
            assert_eq!(out.len() % CHANNELS, 0);
            total_samples += out.len();
        }
        let total_frames = total_samples / CHANNELS;
        assert!((44_095..=44_105).contains(&total_frames), "got {total_frames} frames");
    }
}
