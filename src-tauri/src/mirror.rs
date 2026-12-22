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
use std::time::{Duration, Instant};

use crate::discovery::CastDevice;

pub struct MirrorControl<'a> {
    pub stop: &'a AtomicBool,
    pub wait_for_pin: &'a dyn Fn() -> Result<String, String>,
    pub credentials_path: &'a Path,
    pub on_pairing: &'a dyn Fn(bool),
    pub on_streaming: &'a dyn Fn(),
}

pub fn mirror_device(device: &CastDevice, control: MirrorControl<'_>) -> Result<(), String> {
    let helper = find_helper()?;
    let target = mirror_target(&device.ip)?;
    if let Some(parent) = control.credentials_path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }

    let port = if device.port == 0 { 7000 } else { device.port };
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
        .map_err(|err| format!("Could not start screen mirroring: {err}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Screen mirroring could not open the helper input.".to_string())?;
    let output = merge_output(&mut child);
    let started = Instant::now();
    let mut recent = String::new();
    let mut streaming = false;

    loop {
        if control.stop.load(Ordering::SeqCst) {
            stop_child(&mut child);
            return Ok(());
        }

        while let Ok(chunk) = output.try_recv() {
            recent.push_str(&chunk);
            if recent.len() > 4000 {
                recent = recent[recent.len() - 3000..].to_string();
            }
        }

        if asks_for_pin(&recent) {
            (control.on_pairing)(true);
            let pin = match (control.wait_for_pin)() {
                Ok(pin) => pin,
                Err(err) => {
                    stop_child(&mut child);
                    return Err(err);
                }
            };
            writeln!(stdin, "{pin}").map_err(|_| "Could not send the PIN to screen mirroring.".to_string())?;
            let _ = stdin.flush();
            recent.clear();
            (control.on_pairing)(false);
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                if control.stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                return Err(mirror_error(&device.name, status.code(), &recent));
            }
            Ok(None) => {}
            Err(err) => {
                stop_child(&mut child);
                return Err(format!("Screen mirroring stopped: {err}"));
            }
        }

        if !streaming && started.elapsed() >= Duration::from_millis(2500) {
            streaming = true;
            (control.on_streaming)();
        }

        thread::sleep(Duration::from_millis(80));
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
    use super::{asks_for_pin, helper_candidates, mirror_target};
    use std::env;
    use std::path::{Path, PathBuf};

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
