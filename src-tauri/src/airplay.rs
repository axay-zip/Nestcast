use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cidermill_airplay::audio::{
    Action, AudioSendConfig, AudioSendState, RealtimeAction, RealtimeSender, Step, StreamFormat,
    StreamType, TimingMode,
};
use cidermill_airplay::legacy::LegacyCredentials;
use cidermill_airplay::pairing::{HapCredentials, TransientStyle};
use cidermill_airplay::rtsp::{Request, Response};
use cidermill_airplay::session::events::EventInbox;
use cidermill_airplay::session::EventChannel;
use cidermill_airplay::{AirPlayError, Auth, ControlChannel, NtpTimestamp, OsRng};

use crate::capture::{CaptureHealth, PcmQueue};
use crate::companion;
use crate::credentials::{self, CredentialKind, StoredCredential};
use crate::discovery::CastDevice;

const HEALTH_LOG_INTERVAL: Duration = Duration::from_secs(10);
const METRICS_INTERVAL: Duration = Duration::from_secs(1);
// +0.25s beyond the receiver's 0.25s base (~0.5s total) absorbs 200-300ms Wi-Fi spikes smoothly.
const AIRPLAY_EXTRA_LATENCY_FRAMES: u32 = 11_025;

#[derive(Debug, Clone, Copy)]
pub struct StreamMetrics {
    pub elapsed_sec: u64,
    pub rtt_ms: Option<u64>,
    pub retransmits: u64,
    pub underruns: u64,
    pub audio_level: f32,
}

#[derive(Debug, Clone)]
pub struct StreamError {
    pub user: String,
    pub detail: String,
}

impl StreamError {
    fn new(user: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            detail: detail.into(),
        }
    }

    fn from_msg(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            user: msg.clone(),
            detail: msg,
        }
    }
}

pub struct SessionControl<'a> {
    pub session_id: u64,
    pub stop: &'a AtomicBool,
    pub wait_for_pin: &'a dyn Fn() -> Result<String, String>,
    pub credentials_dir: &'a std::path::Path,
    pub health: Option<&'a CaptureHealth>,
    pub volume_percent: Option<&'a AtomicU32>,
    pub volume_seq: Option<&'a AtomicU64>,
    pub on_pairing: &'a dyn Fn(bool),
    pub on_streaming: &'a dyn Fn(),
    pub on_metrics: &'a dyn Fn(StreamMetrics),
}

pub fn stream_device(
    device: &CastDevice,
    queue: &PcmQueue,
    control: SessionControl<'_>,
) -> Result<(), StreamError> {
    if control.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    let sid = control.session_id;
    let started = Instant::now();
    let port = if device.port == 0 { 7000 } else { device.port };
    log::info!(
        "[s{sid}] AirPlay audio session start: name={:?} id={} model={:?} target={}:{} protocol={}",
        device.name,
        device.id,
        device.model,
        device.ip,
        port,
        device.protocol
    );

    let mut channel = ControlChannel::builder(device.ip.clone())
        .port(port)
        .app_name("NestCast")
        .client_name("NestCast")
        .timeout(Duration::from_secs(6))
        .connect()
        .map_err(|err| {
            let detail = format!("connect {addr}:{port} failed: {}", format_airplay_error(&err), addr = device.ip);
            log::error!("[s{sid}] {detail}");
            StreamError::new(format!("Could not connect to {}.", device.name), detail)
        })?;

    log::info!(
        "[s{sid}] Control channel connected (local_ip={})",
        channel.connection().local_ip()
    );

    authenticate(&mut channel, device, &control).map_err(|err| {
        log::error!("[s{sid}] Authentication failed: {}", err.detail);
        err
    })?;
    if control.stop.load(Ordering::SeqCst) {
        log::info!("[s{sid}] Stop requested after authentication");
        return Ok(());
    }

    let mut session = channel.start_media_session().map_err(|err| {
        let detail = format!("start_media_session failed: {}", format_airplay_error(&err));
        log::error!("[s{sid}] {detail}");
        StreamError::new(
            format!(
                "{} did not start an AirPlay session. Allow NestCast through Windows Firewall, including inbound UDP.",
                device.name
            ),
            detail,
        )
    })?;
    log::info!(
        "[s{sid}] Media session started (elapsed={}ms, event_port={}, timing_port={})",
        started.elapsed().as_millis(),
        session.setup.event_port,
        session.setup.timing_port
    );

    let mut channel_opt = Some(channel);
    let result = run_audio_session(
        sid,
        started,
        device,
        queue,
        &control,
        &mut channel_opt,
        session.events.as_mut(),
    );

    if let Some(ch) = channel_opt.as_mut() {
        if let Err(err) = ch.teardown() {
            log::debug!("[s{sid}] final teardown returned: {}", format_airplay_error(&err));
        }
    }
    drop(session);
    log::info!(
        "[s{sid}] AirPlay audio session ended (elapsed={}ms, stop_requested={})",
        started.elapsed().as_millis(),
        control.stop.load(Ordering::SeqCst)
    );
    result
}

struct ControlWorker {
    req_tx: Option<mpsc::SyncSender<(Step, Request)>>,
    resp_rx: mpsc::Receiver<(Step, Result<Response, AirPlayError>, u128)>,
    thread: JoinHandle<ControlChannel>,
}

impl ControlWorker {
    fn spawn(channel: ControlChannel, sid: u64) -> Self {
        let (req_tx, req_rx) = mpsc::sync_channel::<(Step, Request)>(4);
        let (resp_tx, resp_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name(format!("nestcast-rtsp-{sid}"))
            .spawn(move || {
                let mut channel = channel;
                while let Ok((step, request)) = req_rx.recv() {
                    let req_started = Instant::now();
                    let result = channel.session_request(request);
                    let rtt_ms = req_started.elapsed().as_millis();
                    if resp_tx.send((step, result, rtt_ms)).is_err() {
                        break;
                    }
                }
                channel
            })
            .expect("spawn rtsp feedback worker");
        Self {
            req_tx: Some(req_tx),
            resp_rx,
            thread,
        }
    }

    fn send(&self, step: Step, request: Request) -> Result<(), String> {
        self.req_tx
            .as_ref()
            .ok_or_else(|| "Control worker closed.".to_string())?
            .try_send((step, request))
            .map_err(|err| format!("Control worker busy: {err}"))
    }

    fn try_recv(&self) -> Option<(Step, Result<Response, AirPlayError>, u128)> {
        self.resp_rx.try_recv().ok()
    }

    fn finish(mut self) -> Option<ControlChannel> {
        drop(self.req_tx.take());
        self.thread.join().ok()
    }
}

fn poll_event_channel(
    events: Option<&mut EventChannel>,
    inbox: &mut EventInbox,
    failed: &mut bool,
    sid: u64,
) {
    if *failed {
        return;
    }
    let Some(events) = events else {
        return;
    };
    let bytes = match events.poll() {
        Ok(bytes) => bytes,
        Err(err) => {
            *failed = true;
            log::warn!(
                "[s{sid}] EventChannel closed/failed: {} (retired={:?})",
                format_airplay_error(&err),
                events.failure()
            );
            return;
        }
    };
    if bytes.is_empty() {
        return;
    }
    let pushed = inbox.push(&bytes);
    for (message, _reply) in pushed.exchanges() {
        log::info!("[s{sid}] EventChannel rx: {}", message.summary());
    }
    for (err, count) in pushed.dropped() {
        log::warn!("[s{sid}] EventChannel dropped {count} bytes: {err:?}");
    }
    let reply = pushed.reply_bytes();
    if !reply.is_empty() {
        if let Err(err) = events.respond(&reply) {
            *failed = true;
            log::warn!(
                "[s{sid}] EventChannel respond failed: {} (retired={:?})",
                format_airplay_error(&err),
                events.failure()
            );
        } else {
            log::debug!("[s{sid}] EventChannel replied ({} bytes)", reply.len());
        }
    }
    if let Some(err) = pushed.desynced() {
        *failed = true;
        log::warn!("[s{sid}] EventChannel desynced: {err:?}");
    }
}

fn run_audio_session(
    sid: u64,
    started: Instant,
    device: &CastDevice,
    queue: &PcmQueue,
    control: &SessionControl<'_>,
    channel_opt: &mut Option<ControlChannel>,
    mut events: Option<&mut EventChannel>,
) -> Result<(), StreamError> {
    let channel_ref = channel_opt
        .as_ref()
        .ok_or_else(|| StreamError::from_msg("Control channel missing."))?;
    let local = channel_ref.connection().local_ip();
    let data = UdpSocket::bind((local, 0)).map_err(|err| {
        let detail = format!("bind data UDP socket on {local} failed: {}", format_io_error(&err));
        log::error!("[s{sid}] {detail}");
        StreamError::new(err.to_string(), detail)
    })?;
    let audio_control = UdpSocket::bind((local, 0)).map_err(|err| {
        let detail = format!("bind control UDP socket on {local} failed: {}", format_io_error(&err));
        log::error!("[s{sid}] {detail}");
        StreamError::new(err.to_string(), detail)
    })?;
    let data_local_port = data.local_addr().map(|addr| addr.port()).unwrap_or(0);
    let ctrl_local_port = audio_control
        .local_addr()
        .map_err(|err| StreamError::from_msg(err.to_string()))?
        .port();
    log::info!(
        "[s{sid}] UDP sockets bound: local={local} data_port={data_local_port} control_port={ctrl_local_port}"
    );

    let config = AudioSendConfig::generate(
        channel_opt.as_ref().unwrap().connection(),
        StreamType::Realtime,
        StreamFormat::ALAC_44100_16_STEREO,
        ctrl_local_port,
        TimingMode::Ntp,
        &mut OsRng,
    );
    let mut state = AudioSendState::new(config);
    let clock = Instant::now();
    let mut streaming: Option<RealtimeSender> = None;
    let mut buffer = [0u8; 2048];
    let host = device.ip.clone();
    let mut control_send_errors = 0u64;
    let mut last_health_log = Instant::now();
    let mut last_metrics_emit = Instant::now();
    let mut last_feedback_rtt_ms: Option<u128> = None;
    let mut last_loop_tick = Instant::now();
    let mut max_loop_stall_ms = 0u128;
    let mut streamed_at: Option<Instant> = None;
    let mut event_inbox = EventInbox::new();
    let mut event_failed = false;
    let mut last_event_poll = Instant::now();
    let mut async_channel: Option<ControlWorker> = None;
    let mut seen_volume_seq = control
        .volume_seq
        .map(|seq| seq.load(Ordering::Relaxed))
        .unwrap_or(0);

    let mut session_err: Option<StreamError> = None;
    while !control.stop.load(Ordering::SeqCst) {
        let tick = Instant::now();
        let stall = tick.saturating_duration_since(last_loop_tick).as_millis();
        last_loop_tick = tick;
        if streaming.is_some() && stall > max_loop_stall_ms {
            max_loop_stall_ms = stall;
        }

        if last_event_poll.elapsed() >= Duration::from_millis(25) {
            poll_event_channel(events.as_deref_mut(), &mut event_inbox, &mut event_failed, sid);
            last_event_poll = Instant::now();
        }

        if let Some(worker) = async_channel.as_ref() {
            if let Some((step, result, rtt_ms)) = worker.try_recv() {
                match result {
                    Ok(response) => {
                        let is_feedback = step == Step::Feedback;
                        if is_feedback {
                            last_feedback_rtt_ms = Some(rtt_ms);
                            if !response.is_success() || rtt_ms > 500 {
                                log::warn!(
                                    "[s{sid}] step={step:?} status={} rtt={}ms",
                                    response.status,
                                    rtt_ms
                                );
                            } else {
                                log::debug!(
                                    "[s{sid}] step={step:?} status={} rtt={}ms",
                                    response.status,
                                    rtt_ms
                                );
                            }
                        } else {
                            log::info!(
                                "[s{sid}] step={step:?} status={} rtt={}ms",
                                response.status,
                                rtt_ms
                            );
                        }
                        if let Err(err) = state.on_response(&response) {
                            let detail = format!(
                                "step={step:?} refused status={} elapsed={}ms err={}",
                                response.status,
                                started.elapsed().as_millis(),
                                format_airplay_error(&err)
                            );
                            log::error!("[s{sid}] {detail}");
                            session_err = Some(StreamError::new(
                                format!("{} refused the AirPlay audio stream.", device.name),
                                detail,
                            ));
                            break;
                        }
                    }
                    Err(err) => {
                        let streamed_ms = streamed_at.map(|t| t.elapsed().as_millis());
                        let detail = format!(
                            "step={step:?} failed elapsed={}ms streamed={streamed_ms:?}ms err={}",
                            started.elapsed().as_millis(),
                            format_airplay_error(&err)
                        );
                        log::error!("[s{sid}] {detail}");
                        if let Some(sender) = streaming.as_ref() {
                            log_stream_health(
                                sid,
                                "disconnect",
                                sender,
                                queue,
                                control.health,
                                control_send_errors,
                                last_feedback_rtt_ms,
                                max_loop_stall_ms,
                            );
                        }
                        session_err = Some(StreamError::new(
                            format!("{} closed the AirPlay session.", device.name),
                            detail,
                        ));
                        break;
                    }
                }
            }
        }

        let now = clock.elapsed();
        match state.poll(now) {
            Action::Send { step, request, .. } => {
                if let Some(worker) = async_channel.as_ref() {
                    if let Err(detail) = worker.send(step, request) {
                        log::error!("[s{sid}] {detail}");
                        session_err = Some(StreamError::new(
                            format!("{} closed the AirPlay session.", device.name),
                            detail,
                        ));
                        break;
                    }
                    continue;
                }
                let req_started = Instant::now();
                let Some(channel) = channel_opt.as_mut() else {
                    session_err = Some(StreamError::from_msg("Control channel missing."));
                    break;
                };
                let response = match channel.session_request(request) {
                    Ok(response) => response,
                    Err(err) => {
                        let streamed_ms = streamed_at.map(|t| t.elapsed().as_millis());
                        let detail = format!(
                            "step={step:?} failed elapsed={}ms streamed={streamed_ms:?}ms err={} retired={:?}",
                            started.elapsed().as_millis(),
                            format_airplay_error(&err),
                            channel.failure()
                        );
                        log::error!("[s{sid}] {detail}");
                        if let Some(sender) = streaming.as_ref() {
                            log_stream_health(
                                sid,
                                "disconnect",
                                sender,
                                queue,
                                control.health,
                                control_send_errors,
                                last_feedback_rtt_ms,
                                max_loop_stall_ms,
                            );
                        }
                        session_err = Some(StreamError::new(
                            format!("{} closed the AirPlay session.", device.name),
                            detail,
                        ));
                        break;
                    }
                };
                let rtt_ms = req_started.elapsed().as_millis();
                let is_feedback = step == Step::Feedback;
                if is_feedback {
                    last_feedback_rtt_ms = Some(rtt_ms);
                    if !response.is_success() || rtt_ms > 500 {
                        log::warn!(
                            "[s{sid}] step={step:?} status={} rtt={}ms",
                            response.status,
                            rtt_ms
                        );
                    } else {
                        log::debug!(
                            "[s{sid}] step={step:?} status={} rtt={}ms",
                            response.status,
                            rtt_ms
                        );
                    }
                } else {
                    log::info!(
                        "[s{sid}] step={step:?} status={} rtt={}ms",
                        response.status,
                        rtt_ms
                    );
                }
                if let Err(err) = state.on_response(&response) {
                    let detail = format!(
                        "step={step:?} refused status={} elapsed={}ms err={}",
                        response.status,
                        started.elapsed().as_millis(),
                        format_airplay_error(&err)
                    );
                    log::error!("[s{sid}] {detail}");
                    session_err = Some(StreamError::new(
                        format!("{} refused the AirPlay audio stream.", device.name),
                        detail,
                    ));
                    break;
                }
            }
            Action::ConnectData {
                data_port,
                control_port,
                ..
            } => {
                log::info!(
                    "[s{sid}] ConnectData: remote={host} data_port={data_port} control_port={control_port}"
                );
                if let Err(err) = data.connect((host.as_str(), data_port)) {
                    let detail = format!(
                        "UDP data connect {host}:{data_port} failed: {}",
                        format_io_error(&err)
                    );
                    log::error!("[s{sid}] {detail}");
                    session_err = Some(StreamError::new(
                        format!("Could not open the audio path to {}.", device.name),
                        detail,
                    ));
                    break;
                }
                if let Err(err) = audio_control.set_nonblocking(true) {
                    let detail = format!("set_nonblocking failed: {}", format_io_error(&err));
                    log::error!("[s{sid}] {detail}");
                    session_err = Some(StreamError::new(err.to_string(), detail));
                    break;
                }
                state.data_connected();
            }
            Action::StartStreaming {
                first_sequence,
                first_timestamp,
                ..
            } => {
                let peer = match data.peer_addr() {
                    Ok(addr) => addr.ip(),
                    Err(err) => {
                        session_err = Some(StreamError::from_msg(err.to_string()));
                        break;
                    }
                };
                let sender = match RealtimeSender::from_state(&state, peer, now) {
                    Ok(sender) => sender.with_latency_frames(AIRPLAY_EXTRA_LATENCY_FRAMES),
                    Err(err) => {
                        let detail =
                            format!("RealtimeSender init failed: {}", format_airplay_error(&err));
                        log::error!("[s{sid}] {detail}");
                        session_err = Some(StreamError::new(
                            "AirPlay audio could not start.".to_string(),
                            detail,
                        ));
                        break;
                    }
                };
                queue.trim_for_stream();
                streamed_at = Some(Instant::now());
                last_health_log = Instant::now();
                last_metrics_emit = Instant::now();
                last_loop_tick = Instant::now();
                // Move blocking RTSP /feedback off the real-time audio pacing thread.
                if let Some(moved) = channel_opt.take() {
                    async_channel = Some(ControlWorker::spawn(moved, sid));
                }
                log::info!(
                    "[s{sid}] Streaming started (elapsed={}ms, peer={peer}, first_seq={first_sequence}, first_ts={first_timestamp}, latency_frames={AIRPLAY_EXTRA_LATENCY_FRAMES})",
                    started.elapsed().as_millis()
                );
                streaming = Some(sender);
                (control.on_streaming)();
            }
            Action::Finished => {
                log::info!(
                    "[s{sid}] AudioSendState returned Finished (elapsed={}ms)",
                    started.elapsed().as_millis()
                );
                break;
            }
            Action::Failed {
                step,
                status,
                reason,
                ..
            } => {
                let detail = format!(
                    "AudioSendState failed step={step:?} status={status:?} elapsed={}ms reason={reason}",
                    started.elapsed().as_millis()
                );
                log::error!("[s{sid}] {detail}");
                if let Some(sender) = streaming.as_ref() {
                    log_stream_health(
                        sid,
                        "failed",
                        sender,
                        queue,
                        control.health,
                        control_send_errors,
                        last_feedback_rtt_ms,
                        max_loop_stall_ms,
                    );
                }
                session_err = Some(StreamError::new(
                    format!("{} stopped playback: {reason}", device.name),
                    detail,
                ));
                break;
            }
            _ => {
                let Some(sender) = streaming.as_mut() else {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                };
                while let Ok((read, from)) = audio_control.recv_from(&mut buffer) {
                    sender.receive_control(&buffer[..read], from);
                }
                match sender.next_action(now, NtpTimestamp::now()) {
                    RealtimeAction::Send(out) => {
                        if let Err(err) = audio_control.send_to(out.data, out.to) {
                            control_send_errors += 1;
                            if control_send_errors == 1 {
                                log::warn!(
                                    "[s{sid}] UDP control send failed to {}: {}",
                                    out.to,
                                    format_io_error(&err)
                                );
                            }
                        }
                    }
                    RealtimeAction::Audio => {
                        sender.skip_to_backlog(sender.next_packet_due(), now);
                        let packet = queue.pull_packet();
                        let bytes = match sender.packet(&packet) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                let detail =
                                    format!("packet build failed: {}", format_airplay_error(&err));
                                log::error!("[s{sid}] {detail}");
                                session_err = Some(StreamError::new(
                                    "AirPlay audio packet failed.".to_string(),
                                    detail,
                                ));
                                break;
                            }
                        };
                        if let Err(err) = data.send(bytes) {
                            let detail = format!(
                                "UDP data send failed elapsed={}ms err={}",
                                started.elapsed().as_millis(),
                                format_io_error(&err)
                            );
                            log::error!("[s{sid}] {detail}");
                            log_stream_health(
                                sid,
                                "data_send_error",
                                sender,
                                queue,
                                control.health,
                                control_send_errors,
                                last_feedback_rtt_ms,
                                max_loop_stall_ms,
                            );
                            session_err = Some(StreamError::new(
                                format!("{} stopped receiving audio.", device.name),
                                detail,
                            ));
                            break;
                        }
                    }
                    RealtimeAction::Wait(until) => {
                        std::thread::sleep(until.saturating_sub(now).min(Duration::from_millis(8)));
                    }
                }
                if let (Some(seq), Some(vol)) = (control.volume_seq, control.volume_percent) {
                    let current = seq.load(Ordering::Relaxed);
                    if current != seen_volume_seq {
                        seen_volume_seq = current;
                        let percent = f32::from_bits(vol.load(Ordering::Relaxed)).clamp(0.0, 100.0);
                        let db = percent_to_airplay_db(percent);
                        log::debug!("[s{sid}] Setting AirPlay volume: {percent:.0}% ({db:.2} dB)");
                        state.set_volume(db);
                    }
                }
                if last_metrics_emit.elapsed() >= METRICS_INTERVAL {
                    let rs = sender.stats();
                    let qs = queue.stats();
                    (control.on_metrics)(StreamMetrics {
                        elapsed_sec: streamed_at.map(|t| t.elapsed().as_secs()).unwrap_or(0),
                        rtt_ms: last_feedback_rtt_ms.map(|v| v as u64),
                        retransmits: rs.retransmit_requests,
                        underruns: qs.underruns,
                        audio_level: queue.audio_level(),
                    });
                    last_metrics_emit = Instant::now();
                }
                if last_health_log.elapsed() >= HEALTH_LOG_INTERVAL {
                    log_stream_health(
                        sid,
                        "health",
                        sender,
                        queue,
                        control.health,
                        control_send_errors,
                        last_feedback_rtt_ms,
                        max_loop_stall_ms,
                    );
                    max_loop_stall_ms = 0;
                    last_health_log = Instant::now();
                }
            }
        }
    }

    if let Some(worker) = async_channel.take() {
        *channel_opt = worker.finish();
    }

    if let Some(sender) = streaming.as_ref() {
        log_stream_health(
            sid,
            "end",
            sender,
            queue,
            control.health,
            control_send_errors,
            last_feedback_rtt_ms,
            max_loop_stall_ms,
        );
    }

    if session_err.is_none() {
        if let Some(channel) = channel_opt.as_mut() {
            state.stop();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                match state.poll(clock.elapsed()) {
                    Action::Send { step, request, .. } => match channel.session_request(request) {
                        Ok(response) => {
                            log::info!("[s{sid}] teardown step={step:?} status={}", response.status);
                            let _ = state.on_response(&response);
                        }
                        Err(err) => {
                            log::warn!(
                                "[s{sid}] teardown step={step:?} failed: {}",
                                format_airplay_error(&err)
                            );
                        }
                    },
                    Action::Finished => break,
                    Action::Failed {
                        step,
                        status,
                        reason,
                        ..
                    } => {
                        log::warn!(
                            "[s{sid}] teardown state failed step={step:?} status={status:?} reason={reason}"
                        );
                        break;
                    }
                    _ => std::thread::sleep(Duration::from_millis(8)),
                }
            }
        }
    }
    match session_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn log_stream_health(
    sid: u64,
    tag: &str,
    sender: &RealtimeSender,
    queue: &PcmQueue,
    capture: Option<&CaptureHealth>,
    control_send_errors: u64,
    last_feedback_rtt_ms: Option<u128>,
    max_loop_stall_ms: u128,
) {
    let rs = sender.stats();
    let qs = queue.stats();
    let capture_alive = capture.map(|h| h.is_alive());
    let capture_err = capture.and_then(|h| h.last_error());
    log::info!(
        "[s{sid}] {tag}: built={} sync={} retx_req={} retx_pkt_req={} retx_sent={} displaced={} over_budget={} unavail={} ctrl_other={} ctrl_foreign={} skipped={} ctrl_send_err={} q_len={} q_underrun={} q_overrun={} cap_alive={capture_alive:?} cap_err={capture_err:?} fb_rtt_ms={last_feedback_rtt_ms:?} max_stall_ms={max_loop_stall_ms}",
        rs.packets_built,
        rs.sync_packets,
        rs.retransmit_requests,
        rs.packets_requested,
        rs.packets_retransmitted,
        rs.replies_displaced,
        rs.replies_over_budget,
        rs.replies_unavailable,
        rs.control_other,
        rs.control_foreign,
        rs.skipped,
        control_send_errors,
        qs.len,
        qs.underruns,
        qs.overruns,
    );
}

fn authenticate(
    channel: &mut ControlChannel,
    device: &CastDevice,
    control: &SessionControl<'_>,
) -> Result<(), StreamError> {
    let sid = control.session_id;
    if let Some(stored) = credentials::load(control.credentials_dir, &device.id)
        .map_err(StreamError::from_msg)?
    {
        log::info!("[s{sid}] Trying stored credential kind={:?}", stored.kind);
        match stored.kind {
            CredentialKind::Hap => {
                let credentials = HapCredentials::parse(&stored.storage).map_err(|err| {
                    let detail = format!("stored HAP parse failed: {}", format_airplay_error(&err));
                    log::error!("[s{sid}] {detail}");
                    StreamError::new("The saved pairing could not be read.".to_string(), detail)
                })?;
                match channel.authenticate(Auth::Stored(&credentials), &mut OsRng) {
                    Ok(()) => {
                        log::info!("[s{sid}] Authenticated with stored HAP credential");
                        return Ok(());
                    }
                    Err(err) => {
                        let rejected = err.is_credential_rejected();
                        let detail = format_airplay_error(&err);
                        log::warn!("[s{sid}] Stored HAP auth failed (rejected={rejected}): {detail}");
                        if !rejected {
                            return Err(StreamError::new(
                                format!("Could not verify pairing with {}.", device.name),
                                format!("stored HAP verify failed: {detail}"),
                            ));
                        }
                    }
                }
            }
            CredentialKind::Legacy => {
                let credentials = LegacyCredentials::parse(&stored.storage).map_err(|err| {
                    let detail =
                        format!("stored Legacy parse failed: {}", format_airplay_error(&err));
                    log::error!("[s{sid}] {detail}");
                    StreamError::new("The saved pairing could not be read.".to_string(), detail)
                })?;
                match channel.authenticate(Auth::Legacy(&credentials), &mut OsRng) {
                    Ok(()) => {
                        log::info!("[s{sid}] Authenticated with stored Legacy credential");
                        return Ok(());
                    }
                    Err(err) => {
                        let rejected = err.is_credential_rejected();
                        let detail = format_airplay_error(&err);
                        log::warn!(
                            "[s{sid}] Stored Legacy auth failed (rejected={rejected}): {detail}"
                        );
                        if !rejected {
                            return Err(StreamError::new(
                                format!("Could not verify pairing with {}.", device.name),
                                format!("stored Legacy verify failed: {detail}"),
                            ));
                        }
                    }
                }
            }
        }
        log::warn!("[s{sid}] Removing stored credential after rejection");
        let _ = credentials::remove(control.credentials_dir, &device.id);
        reconnect(channel, device, sid)?;
    }

    if is_homepod(device) {
        (control.on_pairing)(false);
        log::info!("[s{sid}] Trying transient pairing (TransientStyle::Ios26)");
        match channel.authenticate(Auth::Transient(TransientStyle::Ios26), &mut OsRng) {
            Ok(()) => {
                log::info!("[s{sid}] Authenticated transiently (Ios26)");
                return Ok(());
            }
            Err(err) => {
                let err_detail = format_airplay_error(&err);
                log::warn!("[s{sid}] Transient pairing (Ios26) failed: {err_detail}");
                let transient = StreamError::new(
                    pairing_error(&device.name, &err.to_string()),
                    format!("transient Ios26 failed: {err_detail}"),
                );
                reconnect(channel, device, sid)?;
                if let Ok(ip) = device.ip.parse::<Ipv4Addr>() {
                    log::info!("[s{sid}] Falling back to Companion pairing on {ip}");
                    match companion::pair(ip, control.wait_for_pin) {
                        Ok(credentials) => {
                            credentials::save(
                                control.credentials_dir,
                                &device.id,
                                &StoredCredential {
                                    kind: CredentialKind::Hap,
                                    storage: credentials.to_storage_string(),
                                },
                            )
                            .map_err(StreamError::from_msg)?;
                            reconnect(channel, device, sid)?;
                            channel
                                .authenticate(Auth::Stored(&credentials), &mut OsRng)
                                .map_err(|auth_err| {
                                    let detail = format!(
                                        "post-companion HAP verify failed: {}",
                                        format_airplay_error(&auth_err)
                                    );
                                    StreamError::new(
                                        format!("{} refused the new pairing.", device.name),
                                        detail,
                                    )
                                })?;
                            log::info!("[s{sid}] Authenticated via Companion pairing");
                            return Ok(());
                        }
                        Err(companion_err) if companion_err.contains("Home") => {
                            log::warn!("[s{sid}] Companion pairing refused (Home): {companion_err}");
                            return Err(StreamError::from_msg(companion_err));
                        }
                        Err(companion_err) => {
                            log::warn!("[s{sid}] Companion pairing fallback failed: {companion_err}");
                            return Err(StreamError::new(
                                transient.user,
                                format!("{}; companion: {companion_err}", transient.detail),
                            ));
                        }
                    }
                }
                return Err(transient);
            }
        }
    }

    (control.on_pairing)(true);
    if let Ok(ip) = device.ip.parse::<Ipv4Addr>() {
        log::info!("[s{sid}] Trying Companion pairing on {ip}");
        match companion::pair(ip, control.wait_for_pin) {
            Ok(credentials) => {
                credentials::save(
                    control.credentials_dir,
                    &device.id,
                    &StoredCredential {
                        kind: CredentialKind::Hap,
                        storage: credentials.to_storage_string(),
                    },
                )
                .map_err(StreamError::from_msg)?;
                reconnect(channel, device, sid)?;
                channel
                    .authenticate(Auth::Stored(&credentials), &mut OsRng)
                    .map_err(|err| {
                        let detail = format!(
                            "post-companion HAP verify failed: {}",
                            format_airplay_error(&err)
                        );
                        StreamError::new(
                            format!("{} refused the new pairing.", device.name),
                            detail,
                        )
                    })?;
                log::info!("[s{sid}] Authenticated via Companion pairing");
                return Ok(());
            }
            Err(err) if err.contains("PIN") || err.contains("Home") => {
                log::warn!("[s{sid}] Companion pairing stopped: {err}");
                return Err(StreamError::from_msg(err));
            }
            Err(err) => {
                log::warn!("[s{sid}] Companion pairing failed, falling back to legacy PIN: {err}");
            }
        }
    }

    (control.on_pairing)(true);
    log::info!("[s{sid}] Trying legacy PIN pairing");
    channel
        .show_pin(cidermill_airplay::client::PinKind::Legacy)
        .map_err(|err| {
            let detail = format!("show_pin(Legacy) failed: {}", format_airplay_error(&err));
            StreamError::new(format!("{} did not offer PIN pairing.", device.name), detail)
        })?;
    let pin = (control.wait_for_pin)().map_err(StreamError::from_msg)?;
    let generated = LegacyCredentials::generate(&mut OsRng);
    let stored = channel
        .pair_legacy(generated, &pin, &mut OsRng)
        .map_err(|err| {
            let detail = format!("pair_legacy failed: {}", format_airplay_error(&err));
            StreamError::new("The PIN was not accepted.".to_string(), detail)
        })?;
    credentials::save(
        control.credentials_dir,
        &device.id,
        &StoredCredential {
            kind: CredentialKind::Legacy,
            storage: stored.to_storage_string(),
        },
    )
    .map_err(StreamError::from_msg)?;
    channel
        .authenticate(Auth::Legacy(&stored), &mut OsRng)
        .map_err(|err| {
            let detail = format!(
                "post-legacy auth failed: {}",
                format_airplay_error(&err)
            );
            StreamError::new(format!("{} refused the new pairing.", device.name), detail)
        })?;
    log::info!("[s{sid}] Authenticated via legacy PIN pairing");
    Ok(())
}

fn reconnect(channel: &mut ControlChannel, device: &CastDevice, sid: u64) -> Result<(), StreamError> {
    let port = if device.port == 0 { 7000 } else { device.port };
    log::info!("[s{sid}] Reconnecting control channel to {}:{}", device.ip, port);
    *channel = ControlChannel::builder(device.ip.clone())
        .port(port)
        .app_name("NestCast")
        .client_name("NestCast")
        .timeout(Duration::from_secs(6))
        .connect()
        .map_err(|err| {
            let detail = format!("reconnect {}:{} failed: {}", device.ip, port, format_airplay_error(&err));
            StreamError::new(format!("Could not reconnect to {}.", device.name), detail)
        })?;
    Ok(())
}

fn format_airplay_error(err: &AirPlayError) -> String {
    match err {
        AirPlayError::Io(io_err) => format!(
            "Io(kind={:?}, os={:?}, msg={io_err})",
            io_err.kind(),
            io_err.raw_os_error()
        ),
        AirPlayError::Connect { addr, source } => format!(
            "Connect(addr={addr}, kind={:?}, os={:?}, msg={source})",
            source.kind(),
            source.raw_os_error()
        ),
        other => format!("{:?}: {other}", other.kind()),
    }
}

fn format_io_error(err: &std::io::Error) -> String {
    format!("kind={:?}, os={:?}, msg={err}", err.kind(), err.raw_os_error())
}

fn percent_to_airplay_db(percent: f32) -> f64 {
    if percent <= 0.5 {
        -144.0
    } else {
        (20.0 * f64::from(percent / 100.0).log10()).clamp(-45.0, 0.0)
    }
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
                session_id: 0,
                stop: &stop,
                wait_for_pin: &|| Err("PIN required".into()),
                credentials_dir: &dir,
                health: None,
                volume_percent: None,
                volume_seq: None,
                on_pairing: &|_| {},
                on_streaming: &|| {},
                on_metrics: &|_| {},
            },
        )
        .expect("live stream");
    }
}
