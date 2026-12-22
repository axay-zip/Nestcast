use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: usize = 2;
pub const FRAMES_PER_PACKET: usize = 352;
const QUEUE_MS: u32 = 200;
const MAX_SAMPLES: usize = (SAMPLE_RATE as usize) * CHANNELS * (QUEUE_MS as usize) / 1000;

#[derive(Clone)]
pub struct PcmQueue {
    inner: Arc<Mutex<VecDeque<i16>>>,
}

impl PcmQueue {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_SAMPLES))),
        }
    }

    pub fn push_samples(&self, samples: &[i16]) {
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        for sample in samples {
            if queue.len() >= MAX_SAMPLES {
                queue.pop_front();
            }
            queue.push_back(*sample);
        }
    }

    pub fn pull_packet(&self) -> Vec<i32> {
        let needed = FRAMES_PER_PACKET * CHANNELS;
        let mut queue = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let mut packet = Vec::with_capacity(needed);
        for _ in 0..needed {
            packet.push(i32::from(queue.pop_front().unwrap_or(0)));
        }
        packet
    }

    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
    }
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    pub queue: PcmQueue,
}

impl Capture {
    pub fn start() -> Result<Self, String> {
        let queue = PcmQueue::new();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_queue = queue.clone();
        let thread_stop = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("nestcast-capture".into())
            .spawn(move || {
                if let Err(err) = capture_loop(thread_queue, thread_stop, ready_tx) {
                    eprintln!("Audio capture stopped: {err}");
                }
            })
            .map_err(|err| err.to_string())?;

        match ready_rx.recv_timeout(Duration::from_secs(4)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                worker: Some(worker),
                queue,
            }),
            Ok(Err(err)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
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

pub fn convert_to_stereo_44100(
    input: &[f32],
    input_rate: u32,
    input_channels: usize,
) -> Vec<i16> {
    if input.is_empty() || input_rate == 0 || input_channels == 0 {
        return Vec::new();
    }
    let frames = input.len() / input_channels;
    if frames == 0 {
        return Vec::new();
    }

    let stereo: Vec<(f32, f32)> = (0..frames)
        .map(|frame| {
            let base = frame * input_channels;
            let left = input[base];
            let right = if input_channels > 1 {
                input[base + 1]
            } else {
                left
            };
            (left, right)
        })
        .collect();

    let out_frames = if input_rate == SAMPLE_RATE {
        frames
    } else {
        ((frames as u64) * u64::from(SAMPLE_RATE) / u64::from(input_rate)) as usize
    };

    let mut out = Vec::with_capacity(out_frames * CHANNELS);
    for index in 0..out_frames {
        let src = if input_rate == SAMPLE_RATE {
            index as f32
        } else {
            index as f32 * input_rate as f32 / SAMPLE_RATE as f32
        };
        let left_index = src.floor() as usize;
        let right_index = (left_index + 1).min(frames - 1);
        let frac = src - left_index as f32;
        let (l0, r0) = stereo[left_index.min(frames - 1)];
        let (l1, r1) = stereo[right_index];
        out.push(to_i16(l0 + (l1 - l0) * frac));
        out.push(to_i16(r0 + (r1 - r0) * frac));
    }
    out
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
    use super::{convert_to_stereo_44100, PcmQueue};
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
                    convert_to_stereo_44100(&samples, format.sample_rate, format.channels);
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
}
