use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::airplay::{self, SessionControl, StreamMetrics};
use crate::capture::Capture;
use crate::credentials;
use crate::discovery::{CastDevice, Discovery};
use crate::logging;
use crate::settings;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackMetrics {
    pub elapsed_sec: u64,
    pub rtt_ms: Option<u64>,
    pub retransmits: u64,
    pub underruns: u64,
    pub quality: String,
    pub audio_level: f32,
    pub supports_volume: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackStatus {
    pub state: String,
    pub device_id: Option<String>,
    pub error: Option<String>,
    pub detail: Option<String>,
    pub needs_pin: bool,
}

impl PlaybackStatus {
    pub fn idle() -> Self {
        Self {
            state: "idle".into(),
            device_id: None,
            error: None,
            detail: None,
            needs_pin: false,
        }
    }
}

pub struct Playback {
    status: Mutex<PlaybackStatus>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    volume_percent: Arc<AtomicU32>,
    volume_seq: Arc<AtomicU64>,
    pin_tx: Mutex<Option<Sender<String>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Playback {
    pub fn new() -> Self {
        Self {
            status: Mutex::new(PlaybackStatus::idle()),
            stop: Mutex::new(None),
            volume_percent: Arc::new(AtomicU32::new(80.0f32.to_bits())),
            volume_seq: Arc::new(AtomicU64::new(0)),
            pin_tx: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn set_volume(&self, percent: f64) -> f64 {
        let clamped = (percent as f32).clamp(0.0, 100.0);
        self.volume_percent
            .store(clamped.to_bits(), Ordering::Relaxed);
        self.volume_seq.fetch_add(1, Ordering::Relaxed);
        f64::from(clamped)
    }

    pub fn get_volume(&self) -> f64 {
        f64::from(f32::from_bits(self.volume_percent.load(Ordering::Relaxed)))
    }

    pub fn status(&self) -> PlaybackStatus {
        self.status
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    pub fn start(&self, app: &AppHandle, device_id: &str) -> Result<PlaybackStatus, String> {
        self.join_finished();
        {
            let status = self.status();
            if status.state == "pairing" || status.state == "streaming" {
                return Err("Playback is already running.".into());
            }
        }

        let device = lookup_device(app, device_id)?;
        validate_start(Some(&device))?;

        // Give each session its own stop flag so a slow exiting worker can never be un-stopped.
        let session_stop = Arc::new(AtomicBool::new(false));
        *self.stop.lock().unwrap_or_else(|err| err.into_inner()) = Some(session_stop.clone());
        self.set_status(
            app,
            PlaybackStatus {
                state: "pairing".into(),
                device_id: Some(device.id.clone()),
                error: None,
                detail: None,
                needs_pin: false,
            },
        );
        logging::record_activity(
            app,
            "info",
            format!("Connecting to {}…", device.name),
            Some(format!("{} · {}:{}", device.kind, device.ip, device.port)),
        );

        let (pin_tx, pin_rx) = mpsc::channel();
        *self.pin_tx.lock().unwrap_or_else(|err| err.into_inner()) = Some(pin_tx);

        let handle = app.clone();
        let stop = session_stop;
        let volume_percent = self.volume_percent.clone();
        let volume_seq = self.volume_seq.clone();
        let worker = match thread::Builder::new()
            .name("nestcast-stream".into())
            .spawn(move || run_session(handle, device, stop, pin_rx, volume_percent, volume_seq))
        {
            Ok(worker) => worker,
            Err(err) => {
                crate::local_audio::restore();
                self.set_status(app, PlaybackStatus::idle());
                return Err(err.to_string());
            }
        };
        *self.worker.lock().unwrap_or_else(|err| err.into_inner()) = Some(worker);
        Ok(self.status())
    }

    pub fn stop_playback(&self, app: &AppHandle) -> PlaybackStatus {
        log::info!("Stop playback requested by user");
        self.signal_stop();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            let _ = worker.join();
        }
        crate::local_audio::restore();
        self.set_status(app, PlaybackStatus::idle());
        logging::record_activity(app, "info", "Playback stopped", None);
        self.status()
    }

    /// Ends playback while NestCast is closing, without waiting longer than `limit`.
    pub fn shutdown(&self, limit: Duration) {
        self.signal_stop();
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        if let Some(worker) = worker {
            let deadline = Instant::now() + limit;
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
        crate::local_audio::restore();
    }

    fn signal_stop(&self) {
        if let Some(flag) = self
            .stop
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
        {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(tx) = self
            .pin_tx
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            let _ = tx.send(String::new());
        }
    }

    pub fn apply_local_playback(&self, app: &AppHandle) -> Result<(), String> {
        let speaker_only = settings::load(app)
            .map(|settings| settings.local_playback == "speaker")
            .unwrap_or(false);
        // Only mute this PC once playback is actually streaming (not while pairing / waiting for PIN).
        let streaming = self.status().state == "streaming";
        crate::local_audio::set_speaker_only(speaker_only && streaming)
    }

    pub fn submit_pin(&self, pin: String) -> Result<(), String> {
        let pin = pin.trim().to_string();
        if pin.len() < 4 || !pin.chars().all(|ch| ch.is_ascii_digit()) {
            return Err("Enter the PIN shown on the Apple TV.".into());
        }
        let tx = self
            .pin_tx
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
            .ok_or_else(|| "NestCast is not waiting for a PIN.".to_string())?;
        tx.send(pin)
            .map_err(|_| "NestCast is not waiting for a PIN.".to_string())
    }

    fn join_finished(&self) {
        let finished = self
            .worker
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            .is_some_and(|worker| worker.is_finished());
        if finished {
            if let Some(worker) = self
                .worker
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take()
            {
                let _ = worker.join();
            }
        }
    }

    fn set_status(&self, app: &AppHandle, status: PlaybackStatus) {
        *self.status.lock().unwrap_or_else(|err| err.into_inner()) = status.clone();
        let _ = app.emit("playback-status", status.clone());
        crate::update_tray_tooltip(app, &status);
    }
}

pub fn validate_start(device: Option<&CastDevice>) -> Result<(), String> {
    let Some(device) = device else {
        return Err("Choose a speaker first.".into());
    };
    let display = crate::classify::is_display(&device.protocol, device.model.as_deref(), &device.name)
        || device.role == "display";
    if display && device.protocol != "airplay" {
        return Err(format!(
            "{} is a {}. Cast video is not available yet.",
            device.name, device.kind
        ));
    }
    if !display && device.protocol != "airplay" {
        return Err(format!(
            "{} is a {}. Cast audio is not available yet.",
            device.name, device.kind
        ));
    }
    if !device.online {
        return Err(format!("{} is offline.", device.name));
    }
    if device.ip.trim().is_empty() {
        return Err(format!("{} has no network address yet.", device.name));
    }
    Ok(())
}

fn lookup_device(app: &AppHandle, device_id: &str) -> Result<CastDevice, String> {
    let discovery = app
        .try_state::<Discovery>()
        .ok_or_else(|| "Speaker discovery is not running.".to_string())?;
    discovery
        .list()
        .into_iter()
        .find(|device| device.id == device_id)
        .ok_or_else(|| "That speaker is no longer listed.".to_string())
}

fn run_session(
    app: AppHandle,
    device: CastDevice,
    stop: Arc<AtomicBool>,
    pin_rx: Receiver<String>,
    volume_percent: Arc<AtomicU32>,
    volume_seq: Arc<AtomicU64>,
) {
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let publish = |state: &str, error: Option<String>, detail: Option<String>, needs_pin: bool| {
        if let Some(playback) = app.try_state::<Playback>() {
            playback.set_status(
                &app,
                PlaybackStatus {
                    state: state.into(),
                    device_id: Some(device.id.clone()),
                    error,
                    detail,
                    needs_pin,
                },
            );
        }
    };

    let display = crate::classify::is_display(&device.protocol, device.model.as_deref(), &device.name)
        || device.role == "display";
    if display {
        run_mirror_session(session_id, app, device, stop, pin_rx);
        return;
    }

    let capture = match Capture::start() {
        Ok(capture) => capture,
        Err(err) => {
            log::error!("[s{session_id}] Capture failed to start: {err}");
            logging::record_activity(&app, "error", "Audio capture failed to start", Some(err.clone()));
            crate::local_audio::restore();
            publish("error", Some(err.clone()), Some(err), false);
            return;
        }
    };

    let credentials_dir = match settings::config_dir(&app) {
        Ok(dir) => credentials::credentials_dir(&dir),
        Err(err) => {
            log::error!("[s{session_id}] Config dir unavailable: {err}");
            capture.stop();
            crate::local_audio::restore();
            publish("error", Some(err.clone()), Some(err), false);
            return;
        }
    };

    let wait_for_pin = || {
        log::info!("[s{session_id}] Waiting for pairing PIN from user");
        logging::record_activity(&app, "info", format!("Waiting for PIN on {}", device.name), None);
        publish("pairing", None, None, true);
        match pin_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(pin) if pin.is_empty() => Err("Pairing was cancelled.".into()),
            Ok(pin) => {
                log::info!("[s{session_id}] Pairing PIN received from user");
                publish("pairing", None, None, false);
                Ok(pin)
            }
            Err(_) => Err("Timed out waiting for the PIN.".into()),
        }
    };
    let on_pairing = |needs_pin: bool| {
        publish("pairing", None, None, needs_pin);
    };
    let device_id = device.id.clone();
    let device_name = device.name.clone();
    let stream_app = app.clone();
    let on_streaming = || {
        mark_streaming(&stream_app, &device_id, &device_name, false);
    };
    let metrics_app = app.clone();
    let on_metrics = |metrics: StreamMetrics| {
        let quality = match (metrics.rtt_ms, metrics.underruns) {
            (_, u) if u > 20 => "unstable",
            (Some(rtt), _) if rtt > 200 => "unstable",
            (Some(rtt), _) if rtt > 80 => "fair",
            _ => "good",
        };
        let _ = metrics_app.emit(
            "playback-metrics",
            PlaybackMetrics {
                elapsed_sec: metrics.elapsed_sec,
                rtt_ms: metrics.rtt_ms,
                retransmits: metrics.retransmits,
                underruns: metrics.underruns,
                quality: quality.into(),
                audio_level: metrics.audio_level,
                supports_volume: true,
            },
        );
    };

    publish("pairing", None, None, false);
    let result = airplay::stream_device(
        &device,
        &capture.queue,
        SessionControl {
            session_id,
            stop: &stop,
            wait_for_pin: &wait_for_pin,
            credentials_dir: &credentials_dir,
            health: Some(&capture.health),
            volume_percent: Some(&volume_percent),
            volume_seq: Some(&volume_seq),
            on_pairing: &on_pairing,
            on_streaming: &on_streaming,
            on_metrics: &on_metrics,
        },
    );

    let stopped = stop.load(Ordering::SeqCst);
    capture.stop();
    crate::local_audio::restore();
    if stopped {
        // stop_playback() publishes idle after joining this worker.
        return;
    }
    match result {
        Ok(()) => {
            log::warn!("[s{session_id}] Audio session returned Ok without stop request");
            if let Some(playback) = app.try_state::<Playback>() {
                if playback.status().state != "error" {
                    publish("idle", None, None, false);
                }
            }
        }
        Err(err) => {
            log::error!("[s{session_id}] Audio session error: {} ({})", err.user, err.detail);
            logging::record_activity(&app, "error", err.user.clone(), Some(err.detail.clone()));
            publish("error", Some(err.user), Some(err.detail), false);
        }
    }
}

fn run_mirror_session(
    session_id: u64,
    app: AppHandle,
    device: CastDevice,
    stop: Arc<AtomicBool>,
    pin_rx: Receiver<String>,
) {
    let publish = |state: &str, error: Option<String>, detail: Option<String>, needs_pin: bool| {
        if let Some(playback) = app.try_state::<Playback>() {
            playback.set_status(
                &app,
                PlaybackStatus {
                    state: state.into(),
                    device_id: Some(device.id.clone()),
                    error,
                    detail,
                    needs_pin,
                },
            );
        }
    };
    let credentials_path = match settings::config_dir(&app) {
        Ok(dir) => dir.join("doubletake-credentials.json"),
        Err(err) => {
            log::error!("[s{session_id}] Config dir unavailable for mirroring: {err}");
            crate::local_audio::restore();
            publish("error", Some(err.clone()), Some(err), false);
            return;
        }
    };
    let wait_for_pin = || {
        log::info!("[s{session_id}] Mirror waiting for pairing PIN from user");
        publish("pairing", None, None, true);
        match pin_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(pin) if pin.is_empty() => Err("Pairing was cancelled.".into()),
            Ok(pin) => {
                log::info!("[s{session_id}] Mirror pairing PIN received from user");
                publish("pairing", None, None, false);
                Ok(pin)
            }
            Err(_) => Err("Timed out waiting for the PIN.".into()),
        }
    };
    let on_pairing = |needs_pin: bool| {
        publish("pairing", None, None, needs_pin);
    };
    let device_id = device.id.clone();
    let device_name = device.name.clone();
    let stream_app = app.clone();
    let on_streaming = || {
        mark_streaming(&stream_app, &device_id, &device_name, true);
    };

    publish("pairing", None, None, false);
    let result = crate::mirror::mirror_device(
        &device,
        crate::mirror::MirrorControl {
            session_id,
            stop: &stop,
            wait_for_pin: &wait_for_pin,
            credentials_path: &credentials_path,
            on_pairing: &on_pairing,
            on_streaming: &on_streaming,
        },
    );

    let stopped = stop.load(Ordering::SeqCst);
    crate::local_audio::restore();
    if stopped {
        // stop_playback() publishes idle after joining this worker.
        return;
    }
    match result {
        Ok(()) => publish("idle", None, None, false),
        Err(err) => {
            log::error!("[s{session_id}] Mirror session error: {err}");
            logging::record_activity(&app, "error", err.clone(), Some(err.clone()));
            publish("error", Some(err.clone()), Some(err), false);
        }
    }
}

pub fn mark_streaming(app: &AppHandle, device_id: &str, device_name: &str, is_mirror: bool) {
    if let Some(playback) = app.try_state::<Playback>() {
        playback.set_status(
            app,
            PlaybackStatus {
                state: "streaming".into(),
                device_id: Some(device_id.into()),
                error: None,
                detail: None,
                needs_pin: false,
            },
        );
        if let Err(err) = playback.apply_local_playback(app) {
            log::warn!("Could not apply local playback mode on stream start: {err}");
        }
        let action = if is_mirror { "Mirroring to" } else { "Streaming to" };
        logging::record_activity(app, "info", format!("{action} {device_name}"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_start, Playback};
    use crate::discovery::CastDevice;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn shutdown_waits_for_the_session_to_end() {
        let playback = Playback::new();
        let ended = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        *playback.stop.lock().unwrap() = Some(stop.clone());
        let done = ended.clone();
        *playback.worker.lock().unwrap() = Some(std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
            done.store(true, Ordering::SeqCst);
        }));
        playback.shutdown(Duration::from_secs(5));
        assert!(ended.load(Ordering::SeqCst));
    }

    #[test]
    fn shutdown_gives_up_on_a_stuck_session() {
        let playback = Playback::new();
        *playback.worker.lock().unwrap() =
            Some(std::thread::spawn(|| std::thread::sleep(Duration::from_secs(8))));
        let started = Instant::now();
        playback.shutdown(Duration::from_millis(200));
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    fn device(protocol: &str, online: bool) -> CastDevice {
        CastDevice {
            id: format!("{protocol}:1"),
            fullname: "speaker".into(),
            name: "Speaker".into(),
            model: None,
            host: String::new(),
            ip: "192.168.1.8".into(),
            port: 7000,
            online,
            last_seen_ms: 1,
            protocol: protocol.into(),
            role: "audio".into(),
            kind: if protocol == "cast" {
                "Cast speaker".into()
            } else {
                "AirPlay speaker".into()
            },
        }
    }

    #[test]
    fn rejects_cast_and_offline_devices() {
        assert!(validate_start(None).is_err());
        assert!(validate_start(Some(&device("cast", true))).is_err());
        assert!(validate_start(Some(&device("airplay", false))).is_err());
        assert!(validate_start(Some(&device("airplay", true))).is_ok());
        let mut tv = device("airplay", true);
        tv.model = Some("AppleTV11,1".into());
        tv.name = "ExampleTV".into();
        tv.role = "display".into();
        tv.kind = "Apple TV".into();
        assert!(validate_start(Some(&tv)).is_ok());
        tv.protocol = "cast".into();
        tv.kind = "Android TV".into();
        assert!(validate_start(Some(&tv)).is_err());
    }
}
