use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::airplay::{self, SessionControl};
use crate::capture::Capture;
use crate::credentials;
use crate::discovery::{CastDevice, Discovery};
use crate::settings;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackStatus {
    pub state: String,
    pub device_id: Option<String>,
    pub error: Option<String>,
    pub needs_pin: bool,
}

impl PlaybackStatus {
    fn idle() -> Self {
        Self {
            state: "idle".into(),
            device_id: None,
            error: None,
            needs_pin: false,
        }
    }
}

pub struct Playback {
    status: Mutex<PlaybackStatus>,
    stop: Arc<AtomicBool>,
    pin_tx: Mutex<Option<Sender<String>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Playback {
    pub fn new() -> Self {
        Self {
            status: Mutex::new(PlaybackStatus::idle()),
            stop: Arc::new(AtomicBool::new(false)),
            pin_tx: Mutex::new(None),
            worker: Mutex::new(None),
        }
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

        self.stop.store(false, Ordering::SeqCst);
        self.set_status(
            app,
            PlaybackStatus {
                state: "pairing".into(),
                device_id: Some(device.id.clone()),
                error: None,
                needs_pin: false,
            },
        );
        if let Err(err) = self.apply_local_playback(app) {
            crate::local_audio::restore();
            self.set_status(app, PlaybackStatus::idle());
            return Err(err);
        }

        let (pin_tx, pin_rx) = mpsc::channel();
        *self.pin_tx.lock().unwrap_or_else(|err| err.into_inner()) = Some(pin_tx);

        let handle = app.clone();
        let stop = self.stop.clone();
        let worker = match thread::Builder::new()
            .name("nestcast-stream".into())
            .spawn(move || run_session(handle, device, stop, pin_rx))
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
        self.stop.store(true, Ordering::SeqCst);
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
        let streaming = matches!(self.status().state.as_str(), "pairing" | "streaming");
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
        let _ = app.emit("playback-status", status);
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
) {
    let publish = |state: &str, error: Option<String>, needs_pin: bool| {
        if let Some(playback) = app.try_state::<Playback>() {
            playback.set_status(
                &app,
                PlaybackStatus {
                    state: state.into(),
                    device_id: Some(device.id.clone()),
                    error,
                    needs_pin,
                },
            );
        }
    };

    let display = crate::classify::is_display(&device.protocol, device.model.as_deref(), &device.name)
        || device.role == "display";
    if display {
        run_mirror_session(app, device, stop, pin_rx);
        return;
    }

    let capture = match Capture::start() {
        Ok(capture) => capture,
        Err(err) => {
            crate::local_audio::restore();
            publish("error", Some(err), false);
            return;
        }
    };

    let credentials_dir = match settings::config_dir(&app) {
        Ok(dir) => credentials::credentials_dir(&dir),
        Err(err) => {
            capture.stop();
            crate::local_audio::restore();
            publish("error", Some(err), false);
            return;
        }
    };

    let wait_for_pin = || {
        publish("pairing", None, true);
        match pin_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(pin) if pin.is_empty() => Err("Pairing was cancelled.".into()),
            Ok(pin) => {
                publish("pairing", None, false);
                Ok(pin)
            }
            Err(_) => Err("Timed out waiting for the PIN.".into()),
        }
    };
    let on_pairing = |needs_pin: bool| {
        publish("pairing", None, needs_pin);
    };
    let device_id = device.id.clone();
    let stream_app = app.clone();
    let on_streaming = || {
        mark_streaming(&stream_app, &device_id);
    };

    publish("pairing", None, false);
    let result = airplay::stream_device(
        &device,
        &capture.queue,
        SessionControl {
            stop: &stop,
            wait_for_pin: &wait_for_pin,
            credentials_dir: &credentials_dir,
            on_pairing: &on_pairing,
            on_streaming: &on_streaming,
        },
    );

    let stopped = stop.load(Ordering::SeqCst);
    capture.stop();
    crate::local_audio::restore();
    if stopped {
        publish("idle", None, false);
        return;
    }
    match result {
        Ok(()) => {
            // Streaming started; mark that once packets flow. If we returned Ok without stop,
            // the session ended on its own.
            if let Some(playback) = app.try_state::<Playback>() {
                if playback.status().state != "error" {
                    publish("idle", None, false);
                }
            }
        }
        Err(err) => publish("error", Some(err), false),
    }
}

fn run_mirror_session(
    app: AppHandle,
    device: CastDevice,
    stop: Arc<AtomicBool>,
    pin_rx: Receiver<String>,
) {
    let publish = |state: &str, error: Option<String>, needs_pin: bool| {
        if let Some(playback) = app.try_state::<Playback>() {
            playback.set_status(
                &app,
                PlaybackStatus {
                    state: state.into(),
                    device_id: Some(device.id.clone()),
                    error,
                    needs_pin,
                },
            );
        }
    };
    let credentials_path = match settings::config_dir(&app) {
        Ok(dir) => dir.join("doubletake-credentials.json"),
        Err(err) => {
            crate::local_audio::restore();
            publish("error", Some(err), false);
            return;
        }
    };
    let wait_for_pin = || {
        publish("pairing", None, true);
        match pin_rx.recv_timeout(Duration::from_secs(120)) {
            Ok(pin) if pin.is_empty() => Err("Pairing was cancelled.".into()),
            Ok(pin) => {
                publish("pairing", None, false);
                Ok(pin)
            }
            Err(_) => Err("Timed out waiting for the PIN.".into()),
        }
    };
    let on_pairing = |needs_pin: bool| {
        publish("pairing", None, needs_pin);
    };
    let device_id = device.id.clone();
    let stream_app = app.clone();
    let on_streaming = || {
        mark_streaming(&stream_app, &device_id);
    };

    publish("pairing", None, false);
    let result = crate::mirror::mirror_device(
        &device,
        crate::mirror::MirrorControl {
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
        publish("idle", None, false);
        return;
    }
    match result {
        Ok(()) => publish("idle", None, false),
        Err(err) => publish("error", Some(err), false),
    }
}

pub fn mark_streaming(app: &AppHandle, device_id: &str) {
    if let Some(playback) = app.try_state::<Playback>() {
        playback.set_status(
            app,
            PlaybackStatus {
                state: "streaming".into(),
                device_id: Some(device_id.into()),
                error: None,
                needs_pin: false,
            },
        );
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
        let (stop, done) = (playback.stop.clone(), ended.clone());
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
        tv.name = "BedroomTV".into();
        tv.role = "display".into();
        tv.kind = "Apple TV".into();
        assert!(validate_start(Some(&tv)).is_ok());
        tv.protocol = "cast".into();
        tv.kind = "Android TV".into();
        assert!(validate_start(Some(&tv)).is_err());
    }
}
