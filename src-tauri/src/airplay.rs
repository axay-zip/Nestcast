use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use cidermill_airplay::audio::{
    Action, AudioSendConfig, AudioSendState, RealtimeAction, RealtimeSender, StreamFormat,
    StreamType, TimingMode,
};
use cidermill_airplay::legacy::LegacyCredentials;
use cidermill_airplay::pairing::{HapCredentials, TransientStyle};
use cidermill_airplay::{Auth, ControlChannel, NtpTimestamp, OsRng};

use crate::capture::PcmQueue;
use crate::companion;
use crate::credentials::{self, CredentialKind, StoredCredential};
use crate::discovery::CastDevice;

pub struct SessionControl<'a> {
    pub stop: &'a AtomicBool,
    pub wait_for_pin: &'a dyn Fn() -> Result<String, String>,
    pub credentials_dir: &'a std::path::Path,
    pub on_pairing: &'a dyn Fn(bool),
    pub on_streaming: &'a dyn Fn(),
}

pub fn stream_device(
    device: &CastDevice,
    queue: &PcmQueue,
    control: SessionControl<'_>,
) -> Result<(), String> {
    if control.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let port = if device.port == 0 { 7000 } else { device.port };
    let mut channel = ControlChannel::builder(device.ip.clone())
        .port(port)
        .app_name("NestCast")
        .client_name("NestCast")
        .timeout(Duration::from_secs(6))
        .connect()
        .map_err(|_| format!("Could not connect to {}.", device.name))?;

    authenticate(&mut channel, device, &control)?;
    if control.stop.load(Ordering::SeqCst) {
        return Ok(());
    }

    let session = channel
        .start_media_session()
        .map_err(|_| format!("{} did not start an AirPlay session. Allow NestCast through Windows Firewall, including inbound UDP.", device.name))?;

    let local = channel.connection().local_ip();
    let data = UdpSocket::bind((local, 0)).map_err(|err| err.to_string())?;
    let audio_control = UdpSocket::bind((local, 0)).map_err(|err| err.to_string())?;
    let config = AudioSendConfig::generate(
        channel.connection(),
        StreamType::Realtime,
        StreamFormat::ALAC_44100_16_STEREO,
        audio_control
            .local_addr()
            .map_err(|err| err.to_string())?
            .port(),
        TimingMode::Ntp,
        &mut OsRng,
    );
    let mut state = AudioSendState::new(config);
    let clock = Instant::now();
    let mut streaming: Option<RealtimeSender> = None;
    let mut buffer = [0u8; 2048];
    let host = device.ip.clone();

    while !control.stop.load(Ordering::SeqCst) {
        let now = clock.elapsed();
        match state.poll(now) {
            Action::Send { request, .. } => {
                let response = channel
                    .session_request(request)
                    .map_err(|_| format!("{} closed the AirPlay session.", device.name))?;
                state
                    .on_response(&response)
                    .map_err(|_| format!("{} refused the AirPlay audio stream.", device.name))?;
            }
            Action::ConnectData { data_port, .. } => {
                data.connect((host.as_str(), data_port))
                    .map_err(|_| format!("Could not open the audio path to {}.", device.name))?;
                audio_control
                    .set_nonblocking(true)
                    .map_err(|err| err.to_string())?;
                state.data_connected();
            }
            Action::StartStreaming { .. } => {
                let peer = data
                    .peer_addr()
                    .map_err(|err| err.to_string())?
                    .ip();
                let sender = RealtimeSender::from_state(&state, peer, now)
                    .map_err(|_| "AirPlay audio could not start.".to_string())?
                    .with_latency_frames(0);
                streaming = Some(sender);
                (control.on_streaming)();
            }
            Action::Finished => break,
            Action::Failed { reason, .. } => {
                return Err(format!("{} stopped playback: {reason}", device.name));
            }
            _ => {
                let Some(sender) = streaming.as_mut() else {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                };
                if let Ok((read, from)) = audio_control.recv_from(&mut buffer) {
                    sender.receive_control(&buffer[..read], from);
                }
                match sender.next_action(now, NtpTimestamp::now()) {
                    RealtimeAction::Send(out) => {
                        let _ = audio_control.send_to(out.data, out.to);
                    }
                    RealtimeAction::Audio => {
                        sender.skip_to_backlog(sender.next_packet_due(), now);
                        let packet = queue.pull_packet();
                        let bytes = sender
                            .packet(&packet)
                            .map_err(|_| "AirPlay audio packet failed.".to_string())?;
                        data.send(bytes)
                            .map_err(|_| format!("{} stopped receiving audio.", device.name))?;
                    }
                    RealtimeAction::Wait(until) => {
                        std::thread::sleep(until.saturating_sub(now).min(Duration::from_millis(8)));
                    }
                }
            }
        }
    }

    state.stop();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match state.poll(clock.elapsed()) {
            Action::Send { request, .. } => {
                if let Ok(response) = channel.session_request(request) {
                    let _ = state.on_response(&response);
                }
            }
            Action::Finished | Action::Failed { .. } => break,
            _ => std::thread::sleep(Duration::from_millis(8)),
        }
    }
    let _ = channel.teardown();
    drop(session);
    Ok(())
}

fn authenticate(
    channel: &mut ControlChannel,
    device: &CastDevice,
    control: &SessionControl<'_>,
) -> Result<(), String> {
    if let Some(stored) = credentials::load(control.credentials_dir, &device.id)? {
        match stored.kind {
            CredentialKind::Hap => {
                let credentials = HapCredentials::parse(&stored.storage)
                    .map_err(|_| "The saved pairing could not be read.".to_string())?;
                if channel
                    .authenticate(Auth::Stored(&credentials), &mut OsRng)
                    .is_ok()
                {
                    return Ok(());
                }
            }
            CredentialKind::Legacy => {
                let credentials = LegacyCredentials::parse(&stored.storage)
                    .map_err(|_| "The saved pairing could not be read.".to_string())?;
                if channel
                    .authenticate(Auth::Legacy(&credentials), &mut OsRng)
                    .is_ok()
                {
                    return Ok(());
                }
            }
        }
        let _ = credentials::remove(control.credentials_dir, &device.id);
        reconnect(channel, device)?;
    }

    if is_homepod(device) {
        (control.on_pairing)(false);
        match channel.authenticate(Auth::Transient(TransientStyle::Ios26), &mut OsRng) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let transient = pairing_error(&device.name, &err.to_string());
                reconnect(channel, device)?;
                if let Ok(ip) = device.ip.parse::<Ipv4Addr>() {
                    match companion::pair(ip, control.wait_for_pin) {
                        Ok(credentials) => {
                            credentials::save(
                                control.credentials_dir,
                                &device.id,
                                &StoredCredential {
                                    kind: CredentialKind::Hap,
                                    storage: credentials.to_storage_string(),
                                },
                            )?;
                            reconnect(channel, device)?;
                            channel
                                .authenticate(Auth::Stored(&credentials), &mut OsRng)
                                .map_err(|_| format!("{} refused the new pairing.", device.name))?;
                            return Ok(());
                        }
                        Err(companion_err) if companion_err.contains("Home") => {
                            return Err(companion_err);
                        }
                        Err(_) => return Err(transient),
                    }
                }
                return Err(transient);
            }
        }
    }

    (control.on_pairing)(true);
    if let Ok(ip) = device.ip.parse::<Ipv4Addr>() {
        match companion::pair(ip, control.wait_for_pin) {
            Ok(credentials) => {
                credentials::save(
                    control.credentials_dir,
                    &device.id,
                    &StoredCredential {
                        kind: CredentialKind::Hap,
                        storage: credentials.to_storage_string(),
                    },
                )?;
                reconnect(channel, device)?;
                channel
                    .authenticate(Auth::Stored(&credentials), &mut OsRng)
                    .map_err(|_| format!("{} refused the new pairing.", device.name))?;
                return Ok(());
            }
            Err(err) if err.contains("PIN") || err.contains("Home") => return Err(err),
            Err(_) => {}
        }
    }

    (control.on_pairing)(true);
    channel
        .show_pin(cidermill_airplay::client::PinKind::Legacy)
        .map_err(|_| format!("{} did not offer PIN pairing.", device.name))?;
    let pin = (control.wait_for_pin)()?;
    let generated = LegacyCredentials::generate(&mut OsRng);
    let stored = channel
        .pair_legacy(generated, &pin, &mut OsRng)
        .map_err(|_| "The PIN was not accepted.".to_string())?;
    credentials::save(
        control.credentials_dir,
        &device.id,
        &StoredCredential {
            kind: CredentialKind::Legacy,
            storage: stored.to_storage_string(),
        },
    )?;
    channel
        .authenticate(Auth::Legacy(&stored), &mut OsRng)
        .map_err(|_| format!("{} refused the new pairing.", device.name))?;
    Ok(())
}

fn reconnect(channel: &mut ControlChannel, device: &CastDevice) -> Result<(), String> {
    let port = if device.port == 0 { 7000 } else { device.port };
    *channel = ControlChannel::builder(device.ip.clone())
        .port(port)
        .app_name("NestCast")
        .client_name("NestCast")
        .timeout(Duration::from_secs(6))
        .connect()
        .map_err(|_| format!("Could not reconnect to {}.", device.name))?;
    Ok(())
}

fn pairing_error(name: &str, err: &str) -> String {
    if err.contains("403") {
        format!(
            "{name} refused pairing. In the Home app, allow AirPlay from anyone on the same network."
        )
    } else {
        format!("{name} refused AirPlay pairing.")
    }
}

fn is_homepod(device: &CastDevice) -> bool {
    device
        .model
        .as_deref()
        .is_some_and(|model| model.starts_with("AudioAccessory"))
}

#[cfg(test)]
mod tests {
    use super::{stream_device, SessionControl};
    use crate::capture::PcmQueue;
    use crate::discovery::CastDevice;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    #[ignore]
    fn live_airplay_from_env() {
        let ip = std::env::var("NESTCAST_LIVE_HOST").expect("NESTCAST_LIVE_HOST");
        let model = std::env::var("NESTCAST_LIVE_MODEL").unwrap_or_else(|_| "AudioAccessory6,1".into());
        let device = CastDevice {
            id: format!("airplay:live-{ip}"),
            fullname: "live".into(),
            name: "Live".into(),
            model: Some(model),
            host: ip.clone(),
            ip,
            port: 7000,
            online: true,
            last_seen_ms: 1,
            protocol: "airplay".into(),
            role: "audio".into(),
            kind: "HomePod".into(),
        };
        let queue = PcmQueue::new();
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            stopper.store(true, Ordering::SeqCst);
        });
        let dir = std::env::temp_dir().join("nestcast-live-creds");
        stream_device(
            &device,
            &queue,
            SessionControl {
                stop: &stop,
                wait_for_pin: &|| Err("PIN required".into()),
                credentials_dir: &dir,
                on_pairing: &|_| {},
                on_streaming: &|| {},
            },
        )
        .expect("live stream");
    }
}
