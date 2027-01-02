use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

pub struct LocalMute {
    endpoint: String,
    previous_mute: bool,
    marker: MuteMarker,
}

static ACTIVE: Mutex<Option<LocalMute>> = Mutex::new(None);
static MARKER_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Unmutes an output that an earlier NestCast run muted and never restored.
/// Call once at startup, before playback can begin.
pub fn recover(config_dir: &Path) {
    let path = MARKER_PATH.get_or_init(|| config_dir.join("muted-output.json"));
    // A separate thread keeps COM's threading mode on the window thread untouched.
    let _ = std::thread::spawn(move || {
        recover_from(path, |endpoint| set_endpoint_mute(endpoint, false));
    })
    .join();
}

pub fn set_speaker_only(enabled: bool) -> Result<(), String> {
    let mut active = ACTIVE.lock().unwrap_or_else(|err| err.into_inner());
    if enabled {
        if active.is_none() {
            *active = Some(LocalMute::engage()?);
        }
        Ok(())
    } else {
        if let Some(guard) = active.take() {
            guard.release()?;
        }
        Ok(())
    }
}

pub fn restore() {
    let _ = set_speaker_only(false);
}

impl LocalMute {
    fn engage() -> Result<Self, String> {
        let path = MARKER_PATH
            .get()
            .ok_or_else(|| "NestCast has no settings folder to record the mute in.".to_string())?;
        let (endpoint, previous_mute) = default_endpoint()?;
        let marker = MuteMarker::create(path, &endpoint, previous_mute)?;
        if let Err(err) = set_endpoint_mute(&endpoint, true) {
            log::warn!("Local mute engage failed on endpoint={endpoint}: {err}");
            marker.clear();
            return Err(err);
        }
        log::info!("Local mute engaged on endpoint={endpoint} (previous_mute={previous_mute})");
        Ok(Self {
            endpoint,
            previous_mute,
            marker,
        })
    }

    fn release(self) -> Result<(), String> {
        // On failure the marker stays on disk, so the next start tries again.
        if let Err(err) = set_endpoint_mute(&self.endpoint, self.previous_mute) {
            log::error!(
                "Local mute restore failed on endpoint={} (target={}): {err}",
                self.endpoint,
                self.previous_mute
            );
            return Err(err);
        }
        log::info!(
            "Local mute restored on endpoint={} (previous_mute={})",
            self.endpoint,
            self.previous_mute
        );
        self.marker.clear();
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MutedOutput {
    endpoint: String,
    previous_mute: bool,
}

/// On-disk note that NestCast muted an output. The file stays open, and unshared, while the
/// mute is active, so another copy of NestCast can tell a live session from a crashed one.
struct MuteMarker {
    path: PathBuf,
    file: File,
}

impl MuteMarker {
    fn create(path: &Path, endpoint: &str, previous_mute: bool) -> Result<Self, String> {
        let failed = |err: std::io::Error| format!("NestCast could not record the mute: {err}");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        let raw = serde_json::to_vec(&MutedOutput {
            endpoint: endpoint.into(),
            previous_mute,
        })
        .map_err(|err| err.to_string())?;
        let mut file = unshared(OpenOptions::new().write(true).create(true).truncate(true))
            .open(path)
            .map_err(failed)?;
        file.write_all(&raw).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        Ok(Self {
            path: path.into(),
            file,
        })
    }

    fn clear(self) {
        drop(self.file);
        let _ = fs::remove_file(self.path);
    }
}

fn recover_from(path: &Path, unmute: impl FnOnce(&str) -> Result<(), String>) {
    let mut raw = String::new();
    match unshared(OpenOptions::new().read(true)).open(path) {
        Ok(mut file) => {
            if file.read_to_string(&mut raw).is_err() {
                return;
            }
        }
        // Missing, or held by a running copy.
        Err(_) => return,
    }
    if let Ok(muted) = serde_json::from_str::<MutedOutput>(&raw) {
        if !muted.previous_mute {
            match unmute(&muted.endpoint) {
                Ok(()) => {
                    log::info!(
                        "Recovered stale mute marker: unmuted endpoint={}",
                        muted.endpoint
                    );
                }
                Err(err) => {
                    log::warn!(
                        "Failed to recover stale mute marker on endpoint={}: {err}",
                        muted.endpoint
                    );
                    return;
                }
            }
        } else {
            log::info!(
                "Cleared stale mute marker (user had already muted endpoint={})",
                muted.endpoint
            );
        }
    }
    let _ = fs::remove_file(path);
}

#[cfg(windows)]
fn unshared(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    options.share_mode(0)
}

#[cfg(not(windows))]
fn unshared(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

/// The default output's id and whether it is muted.
#[cfg(windows)]
fn default_endpoint() -> Result<(String, bool), String> {
    use windows::Win32::Media::Audio::{eConsole, eRender};
    use windows::Win32::System::Com::CoTaskMemFree;

    unsafe {
        let device = device_enumerator()?
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|_| "No default Windows output device is available.".to_string())?;
        let id = device
            .GetId()
            .map_err(|err| format!("Windows output could not be identified: {err}"))?;
        let endpoint = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        let endpoint = endpoint.map_err(|err| err.to_string())?;
        let muted = endpoint_volume(&device)?
            .GetMute()
            .map_err(|err| format!("Windows output mute failed: {err}"))?;
        Ok((endpoint, muted.as_bool()))
    }
}

#[cfg(windows)]
fn set_endpoint_mute(endpoint: &str, mute: bool) -> Result<(), String> {
    unsafe {
        let device = device_enumerator()?
            .GetDevice(&windows::core::HSTRING::from(endpoint))
            .map_err(|err| format!("The muted Windows output is unavailable: {err}"))?;
        endpoint_volume(&device)?
            .SetMute(mute, std::ptr::null())
            .map_err(|err| format!("Windows output mute failed: {err}"))
    }
}

#[cfg(windows)]
unsafe fn device_enumerator() -> Result<windows::Win32::Media::Audio::IMMDeviceEnumerator, String> {
    use windows::Win32::Media::Audio::MMDeviceEnumerator;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|err| format!("Windows audio device list is unavailable: {err}"))
    }
}

#[cfg(windows)]
unsafe fn endpoint_volume(
    device: &windows::Win32::Media::Audio::IMMDevice,
) -> Result<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume, String> {
    unsafe {
        device
            .Activate(windows::Win32::System::Com::CLSCTX_ALL, None)
            .map_err(|err| format!("Windows output mute is unavailable: {err}"))
    }
}

#[cfg(not(windows))]
fn default_endpoint() -> Result<(String, bool), String> {
    Err("Local mute is available on Windows.".into())
}

#[cfg(not(windows))]
fn set_endpoint_mute(_endpoint: &str, _mute: bool) -> Result<(), String> {
    Err("Local mute is available on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::{recover_from, MuteMarker};
    use std::path::PathBuf;

    fn marker_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nestcast-mute-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("muted-output.json")
    }

    fn recovered(path: &std::path::Path, result: Result<(), String>) -> Option<String> {
        let mut unmuted = None;
        recover_from(path, |endpoint| {
            unmuted = Some(endpoint.to_string());
            result
        });
        unmuted
    }

    #[test]
    fn crash_unmutes_the_output_that_was_muted() {
        let path = marker_path("crash");
        // Dropping without clear() is what the operating system does after a crash.
        drop(MuteMarker::create(&path, "{speakers}", false).expect("marker"));
        assert_eq!(recovered(&path, Ok(())).as_deref(), Some("{speakers}"));
        assert_eq!(recovered(&path, Ok(())), None);
    }

    #[test]
    fn crash_leaves_an_output_the_user_had_muted() {
        let path = marker_path("user-muted");
        drop(MuteMarker::create(&path, "{speakers}", true).expect("marker"));
        assert!(path.exists());
        assert_eq!(recovered(&path, Ok(())), None);
        assert!(!path.exists());
    }

    #[test]
    fn normal_stop_leaves_nothing_to_recover() {
        let path = marker_path("clean");
        let marker = MuteMarker::create(&path, "{speakers}", false).expect("marker");
        assert!(path.exists());
        marker.clear();
        assert!(!path.exists());
    }

    #[test]
    fn failed_recovery_is_tried_again_next_time() {
        let path = marker_path("retry");
        drop(MuteMarker::create(&path, "{speakers}", false).expect("marker"));
        assert!(recovered(&path, Err("unplugged".into())).is_some());
        assert!(recovered(&path, Ok(())).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_second_copy_does_not_unmute_a_live_session() {
        let path = marker_path("live");
        let marker = MuteMarker::create(&path, "{speakers}", false).expect("marker");
        assert!(path.exists());
        assert_eq!(recovered(&path, Ok(())), None);
        assert!(path.exists());
        marker.clear();
    }

    /// Reads the current output and writes back the mute state it already has.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_output_can_be_addressed_by_id() {
        let (endpoint, muted) = super::default_endpoint().expect("default output");
        super::set_endpoint_mute(&endpoint, muted).expect("same mute state");
        assert_eq!(super::default_endpoint().expect("default output"), (endpoint, muted));
    }
}
