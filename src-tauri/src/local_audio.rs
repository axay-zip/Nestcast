use std::sync::Mutex;

pub struct LocalMute {
    previous_mute: bool,
}

static ACTIVE: Mutex<Option<LocalMute>> = Mutex::new(None);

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
        let previous_mute = endpoint_mute()?;
        set_endpoint_mute(true)?;
        Ok(Self { previous_mute })
    }

    fn release(self) -> Result<(), String> {
        set_endpoint_mute(self.previous_mute)
    }
}

#[cfg(windows)]
fn endpoint_mute() -> Result<bool, String> {
    with_endpoint(|volume| unsafe { volume.GetMute().map(|value| value.as_bool()) })
}

#[cfg(windows)]
fn set_endpoint_mute(mute: bool) -> Result<(), String> {
    with_endpoint(|volume| unsafe { volume.SetMute(mute, std::ptr::null()) })
}

#[cfg(windows)]
fn with_endpoint<T>(
    op: impl FnOnce(&windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume) -> windows::core::Result<T>,
) -> Result<T, String> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|err| format!("Windows audio device list is unavailable: {err}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|_| "No default Windows output device is available.".to_string())?;
        let volume: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|err| format!("Windows output mute is unavailable: {err}"))?;
        op(&volume).map_err(|err| format!("Windows output mute failed: {err}"))
    }
}

#[cfg(not(windows))]
fn endpoint_mute() -> Result<bool, String> {
    Err("Local mute is available on Windows.".into())
}

#[cfg(not(windows))]
fn set_endpoint_mute(_mute: bool) -> Result<(), String> {
    Err("Local mute is available on Windows.".into())
}
