use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use crate::discovery::CastDevice;

pub struct MirrorControl<'a> {
    pub session_id: u64,
    pub stop: &'a AtomicBool,
    pub wait_for_pin: &'a dyn Fn() -> Result<String, String>,
    pub credentials_path: &'a Path,
    pub on_pairing: &'a dyn Fn(bool),
    pub on_streaming: &'a dyn Fn(),
}

pub fn mirror_device(device: &CastDevice, control: MirrorControl<'_>) -> Result<(), String> {
    let sid = control.session_id;
    let helper = find_helper()?;
    let target = mirror_target(&device.ip)?;
    if let Some(parent) = control.credentials_path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }

    let port = if device.port == 0 { 7000 } else { device.port };
    log::info!(
        "[s{sid}] Mirror session start: name={:?} id={} model={:?} target={target}:{port} helper={}",
        device.name,
        device.id,
        device.model,
        helper.display()
    );
    let mut command = Command::new(&helper);
    command
        .arg("-target")
        .arg(&target)
        .arg("-port")
        .arg(port.to_string())
        .arg("-creds")
        .arg(control.credentials_path)
        .arg("-cred-backend")
        .arg("file")
        .arg("-s")
        .arg("1920x1080@30")
        .arg("-fps")
        .arg("30")
        .arg("-video-codec")
        .arg("h264")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut command);

    let mut child = command
        .spawn()
        .map_err(|err| {
            log::error!("[s{sid}] Failed to spawn doubletake: {err}");
            format!("Could not start screen mirroring: {err}")
        })?;
    log::info!("[s{sid}] doubletake started (pid={})", child.id());
    let _guard = match HelperGuard::attach(&child) {
        Ok(guard) => guard,
        Err(err) => {
            stop_child(&mut child);
            return Err(err);
        }
    };
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Screen mirroring could not open the helper input.".to_string())?;
    let chunks = merge_output(&mut child);
    let mut output = HelperOutput::default();
    let mut streaming = false;
    let mut line_buf = String::new();

    loop {
        if control.stop.load(Ordering::SeqCst) {
            log::info!("[s{sid}] Stop requested; terminating doubletake");
            stop_child(&mut child);
            return Ok(());
        }

        while let Ok(chunk) = chunks.try_recv() {
            output.push(&chunk);
            line_buf.push_str(&chunk);
            while let Some(pos) = line_buf.find('\n') {
                let line = line_buf[..pos].trim().to_string();
                line_buf.drain(..=pos);
                if !line.is_empty() && !line.chars().all(|ch| ch.is_ascii_digit()) {
                    log::debug!("[s{sid}] doubletake: {line}");
                }
            }
        }

        if asks_for_pin(&output.recent) {
            log::info!("[s{sid}] doubletake requested pairing PIN");
            (control.on_pairing)(true);
            let pin = match (control.wait_for_pin)() {
                Ok(pin) => pin,
                Err(err) => {
                    log::warn!("[s{sid}] Mirror PIN wait ended: {err}");
                    stop_child(&mut child);
                    return Err(err);
                }
            };
            writeln!(stdin, "{pin}").map_err(|err| {
                log::error!("[s{sid}] Could not write PIN to doubletake stdin: {err}");
                "Could not send the PIN to screen mirroring.".to_string()
            })?;
            let _ = stdin.flush();
            log::info!("[s{sid}] Pairing PIN forwarded to doubletake");
            output.recent.clear();
            (control.on_pairing)(false);
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                let tail = line_buf.trim();
                if !tail.is_empty() && !tail.chars().all(|ch| ch.is_ascii_digit()) {
                    log::debug!("[s{sid}] doubletake: {tail}");
                }
                if control.stop.load(Ordering::SeqCst) {
                    log::info!("[s{sid}] doubletake exited after stop (code={:?})", status.code());
                    return Ok(());
                }
                let err = mirror_error(&device.name, status.code(), &output.recent);
                log::error!("[s{sid}] doubletake exited unexpectedly: code={:?} msg={err}", status.code());
                return Err(err);
            }
            Ok(None) => {}
            Err(err) => {
                log::error!("[s{sid}] Failed checking doubletake status: {err}");
                stop_child(&mut child);
                return Err(format!("Screen mirroring stopped: {err}"));
            }
        }

        if output.ready && !streaming {
            streaming = true;
            log::info!("[s{sid}] doubletake reported mirror session ready");
            (control.on_streaming)();
        }

        thread::sleep(Duration::from_millis(80));
    }
}

/// Text the helper has printed recently, and whether it has reported a live mirror.
#[derive(Default)]
struct HelperOutput {
    recent: String,
    ready: bool,
}

impl HelperOutput {
    fn push(&mut self, chunk: &str) {
        self.recent.push_str(chunk);
        // Printed by doubletake 0.7.0 once the receiver has accepted the mirror session.
        self.ready |= self.recent.contains("mirror session ready");
        if self.recent.len() > 4000 {
            let mut start = self.recent.len() - 3000;
            while !self.recent.is_char_boundary(start) {
                start += 1;
            }
            self.recent.drain(..start);
        }
    }
}

/// Ends the helper when dropped. Windows also closes the job, and so ends the helper,
/// if NestCast exits or crashes without dropping it.
#[cfg(windows)]
struct HelperGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl HelperGuard {
    fn attach(child: &Child) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let failed = |err| format!("Screen mirroring could not be tied to NestCast: {err}");
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            let guard = Self(CreateJobObjectW(None, windows::core::PCWSTR::null()).map_err(failed)?);
            SetInformationJobObject(
                guard.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
            .map_err(failed)?;
            AssignProcessToJobObject(guard.0, HANDLE(child.as_raw_handle())).map_err(failed)?;
            Ok(guard)
        }
    }
}

#[cfg(windows)]
impl Drop for HelperGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
struct HelperGuard;

#[cfg(not(windows))]
impl HelperGuard {
    fn attach(_child: &Child) -> Result<Self, String> {
        Ok(Self)
    }
}

pub fn find_helper() -> Result<PathBuf, String> {
    if let Ok(explicit) = env::var("NESTCAST_DOUBLETAKE") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Ok(path);
        }
    }

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    // The repository copy is only for development builds.
    let dev_root = if cfg!(debug_assertions) {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent()
    } else {
        None
    };
    let candidates = helper_candidates(exe_dir.as_deref(), dev_root, env::var_os("PATH").as_deref());

    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            "Screen mirroring needs doubletake.exe. Put it in tools/doubletake or set NESTCAST_DOUBLETAKE.".into()
        })
}

/// Places the helper may be started from. Parent folders are never searched: any user can create
/// `C:\\tools`, so a planted `doubletake.exe` there would otherwise run.
fn helper_candidates(exe_dir: Option<&Path>, dev_root: Option<&Path>, path: Option<&OsStr>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("doubletake.exe"));
    }
    for root in [exe_dir, dev_root].into_iter().flatten() {
        candidates.push(root.join("tools").join("doubletake").join("doubletake.exe"));
    }
    if let Some(path) = path {
        candidates.extend(
            env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("doubletake.exe")),
        );
    }
    candidates
}

pub fn asks_for_pin(output: &str) -> bool {
    let text = output.to_ascii_lowercase();
    text.contains("enter the pin shown on the receiver")
        || text.contains("enter the receiver's configured password or pairing pin")
        || text.contains("enter the code shown on the receiver")
        || text.contains("enter the receiver's pairing password")
}

fn mirror_target(ip: &str) -> Result<String, String> {
    let addr: Ipv4Addr = ip
        .parse()
        .map_err(|_| "That TV has no usable network address yet.".to_string())?;
    if addr.is_private() || addr.is_link_local() {
        Ok(addr.to_string())
    } else {
        Err("NestCast mirrors only to a TV on the local network.".into())
    }
}

fn merge_output(child: &mut Child) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || read_chunks(stdout, tx));
    }
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || read_chunks(stderr, tx));
    }
    rx
}

fn read_chunks(mut reader: impl Read, tx: mpsc::Sender<String>) {
    let mut buf = [0u8; 512];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if tx
                    .send(String::from_utf8_lossy(&buf[..count]).into_owned())
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn mirror_error(name: &str, code: Option<i32>, output: &str) -> String {
    let detail = output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !asks_for_pin(line) && !line.chars().all(|ch| ch.is_ascii_digit()))
        .unwrap_or("The mirror helper exited.");
    match code {
        Some(code) => format!("{name} stopped mirroring ({code}): {detail}"),
        None => format!("{name} stopped mirroring: {detail}"),
    }
}

#[cfg(windows)]
fn hide_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_command: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::{asks_for_pin, helper_candidates, mirror_target, HelperGuard, HelperOutput};
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn looks_for_the_helper_only_in_known_folders() {
        let base = env::temp_dir();
        let exe_dir = base.join("apps").join("NestCast");
        let on_path = base.join("bin");
        let path = env::join_paths([on_path.as_path(), Path::new("relative")]).unwrap();
        let expected: Vec<PathBuf> = vec![
            exe_dir.join("doubletake.exe"),
            exe_dir.join("tools").join("doubletake").join("doubletake.exe"),
            on_path.join("doubletake.exe"),
        ];
        assert_eq!(helper_candidates(Some(&exe_dir), None, Some(&path)), expected);
    }

    #[test]
    fn not_ready_until_the_helper_reports_a_session() {
        let mut output = HelperOutput::default();
        output.push("pairing complete\nscreen capture started at 1920x1080 using h264\n");
        assert!(output.recent.contains("pairing complete"));
        assert!(!output.ready);
    }

    #[test]
    fn ready_when_the_report_is_split_across_reads() {
        let mut output = HelperOutput::default();
        output.push("2026/12/23 10:00:00 mirror sess");
        output.push("ion ready (data port: 7100)\n");
        assert!(output.ready);
    }

    #[test]
    fn long_non_ascii_output_is_trimmed_safely() {
        let mut output = HelperOutput::default();
        output.push(&format!("{}x", "\u{e9}".repeat(2001)));
        assert!(output.recent.ends_with('x'));
        assert!(output.recent.len() <= 3000);
    }

    #[cfg(windows)]
    fn long_running() -> Command {
        let mut command = Command::new("ping");
        command.args(["-n", "20", "127.0.0.1"]);
        command
    }

    #[cfg(windows)]
    #[test]
    fn dropping_the_guard_ends_the_helper() {
        let mut child = long_running().stdout(Stdio::null()).spawn().expect("ping");
        let guard = HelperGuard::attach(&child).expect("guard");
        assert!(child.try_wait().expect("running").is_none());
        drop(guard);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ended = false;
        while !ended && Instant::now() < deadline {
            ended = child.try_wait().expect("status").is_some();
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        assert!(ended);
    }

    /// Run by `helper_ends_when_nestcast_crashes` in its own process.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn crash_with_a_running_helper() {
        if std::env::var_os("NESTCAST_TEST_CRASH").is_none() {
            return;
        }
        let child = long_running().spawn().expect("ping");
        let _guard = HelperGuard::attach(&child).expect("guard");
        std::process::abort();
    }

    #[cfg(windows)]
    #[test]
    fn helper_ends_when_nestcast_crashes() {
        let started = Instant::now();
        // The helper inherits this pipe, so output() returns only once it has ended too.
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "mirror::tests::crash_with_a_running_helper", "--ignored", "--nocapture"])
            .env("NESTCAST_TEST_CRASH", "1")
            .output()
            .expect("crashing process");
        assert!(!output.status.success());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn detects_pin_prompts() {
        assert!(asks_for_pin("Enter the PIN shown on the receiver: "));
        assert!(asks_for_pin(
            "Enter the receiver's configured password or pairing PIN: "
        ));
        assert!(!asks_for_pin("streaming video to ExampleTV"));
    }

    #[test]
    fn accepts_only_local_targets() {
        assert_eq!(mirror_target("192.168.1.8").unwrap(), "192.168.1.8");
        assert!(mirror_target("8.8.8.8").is_err());
        assert!(mirror_target("not-an-ip").is_err());
    }
}
