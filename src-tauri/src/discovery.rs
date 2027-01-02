use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

pub const CAST_SERVICE: &str = "_googlecast._tcp.local.";
pub const RAOP_SERVICE: &str = "_raop._tcp.local.";
pub const AIRPLAY_SERVICE: &str = "_airplay._tcp.local.";

const SERVICES: [&str; 3] = [CAST_SERVICE, RAOP_SERVICE, AIRPLAY_SERVICE];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CastDevice {
    pub id: String,
    pub fullname: String,
    pub name: String,
    pub model: Option<String>,
    pub host: String,
    pub ip: String,
    pub port: u16,
    pub online: bool,
    pub last_seen_ms: u64,
    pub protocol: String,
    pub role: String,
    pub kind: String,
}

impl CastDevice {
    pub fn with_profile(mut self) -> Self {
        let profile = crate::classify::classify(&self.protocol, self.model.as_deref(), &self.name);
        self.role = profile.role.into();
        self.kind = profile.kind.into();
        self
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryStatus {
    pub running: bool,
    pub error: Option<String>,
    pub service_type: String,
}

struct DiscoveryInner {
    daemon: Option<ServiceDaemon>,
    generation: Arc<AtomicU64>,
}

pub struct Discovery {
    devices: Arc<Mutex<HashMap<String, CastDevice>>>,
    status: Arc<Mutex<DiscoveryStatus>>,
    inner: Mutex<DiscoveryInner>,
    probing: AtomicBool,
}

impl Discovery {
    pub fn list(&self) -> Vec<CastDevice> {
        snapshot(&self.devices)
    }

    pub fn status(&self) -> DiscoveryStatus {
        self.status
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    pub fn ensure_running(&self, app: &AppHandle) -> Result<(), String> {
        if self.status().running {
            return Ok(());
        }
        self.restart(app)
    }

    pub fn probe_unicast(&self, app: &AppHandle) {
        if self
            .probing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let started = std::time::Instant::now();
        let found = crate::unicast::scan();
        self.probing.store(false, Ordering::SeqCst);
        log::debug!(
            "Unicast scan finished in {}ms (found={})",
            started.elapsed().as_millis(),
            found.len()
        );
        if found.is_empty() {
            return;
        }
        {
            let mut map = self.devices.lock().unwrap_or_else(|err| err.into_inner());
            for device in found {
                if device_is_computer(&device) {
                    map.remove(&device.fullname);
                    continue;
                }
                let previous = map.get(&device.fullname);
                if previous.is_none_or(|prev| !prev.online || prev.ip != device.ip || prev.port != device.port) {
                    log::info!(
                        "Device resolved (unicast): name={:?} id={} ip={} port={} model={:?}",
                        device.name,
                        device.id,
                        device.ip,
                        device.port,
                        device.model
                    );
                }
                map.insert(device.fullname.clone(), device);
            }
        }
        let _ = app.emit("cast-devices", self.list());
    }

    fn restart(&self, app: &AppHandle) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(daemon) = inner.daemon.take() {
            let _ = daemon.shutdown();
        }

        match spawn_browse(
            app.clone(),
            self.devices.clone(),
            self.status.clone(),
            inner.generation.clone(),
            generation,
        ) {
            Ok(daemon) => {
                inner.daemon = Some(daemon);
                set_status(&self.status, true, None);
                let _ = app.emit("discovery-status", self.status());
                Ok(())
            }
            Err(err) => {
                set_status(&self.status, false, Some(err.clone()));
                let _ = app.emit("discovery-status", self.status());
                Err(err)
            }
        }
    }
}

pub fn start(app: &AppHandle) {
    let devices = Arc::new(Mutex::new(HashMap::new()));
    let status = Arc::new(Mutex::new(DiscoveryStatus {
        running: false,
        error: None,
        service_type: "Google Cast and AirPlay".into(),
    }));
    let generation = Arc::new(AtomicU64::new(1));

    let daemon = match spawn_browse(
        app.clone(),
        devices.clone(),
        status.clone(),
        generation.clone(),
        1,
    ) {
        Ok(daemon) => {
            log::info!("mDNS discovery started");
            set_status(&status, true, None);
            Some(daemon)
        }
        Err(err) => {
            log::error!("Speaker discovery failed to start: {err}");
            eprintln!("Speaker discovery failed to start: {err}");
            set_status(&status, false, Some(err));
            None
        }
    };

    app.manage(Discovery {
        devices,
        status,
        inner: Mutex::new(DiscoveryInner { daemon, generation }),
        probing: AtomicBool::new(false),
    });

    let handle = app.clone();
    std::thread::spawn(move || loop {
        let streaming = handle
            .try_state::<crate::stream::Playback>()
            .is_some_and(|playback| {
                matches!(playback.status().state.as_str(), "pairing" | "streaming")
            });
        if !streaming {
            if let Some(discovery) = handle.try_state::<Discovery>() {
                discovery.probe_unicast(&handle);
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(20));
    });
}

fn spawn_browse(
    app: AppHandle,
    devices: Arc<Mutex<HashMap<String, CastDevice>>>,
    status: Arc<Mutex<DiscoveryStatus>>,
    generation: Arc<AtomicU64>,
    mine: u64,
) -> Result<ServiceDaemon, String> {
    let daemon = ServiceDaemon::new().map_err(|err| err.to_string())?;
    let mut receivers = Vec::new();
    for service in SERVICES {
        let receiver = daemon.browse(service).map_err(|err| err.to_string())?;
        receivers.push(receiver);
    }

    for receiver in receivers {
        spawn_listener(
            app.clone(),
            devices.clone(),
            status.clone(),
            generation.clone(),
            mine,
            receiver,
        )?;
    }

    Ok(daemon)
}

fn spawn_listener(
    app: AppHandle,
    devices: Arc<Mutex<HashMap<String, CastDevice>>>,
    status: Arc<Mutex<DiscoveryStatus>>,
    generation: Arc<AtomicU64>,
    mine: u64,
    receiver: Receiver<ServiceEvent>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("nestcast-mdns".into())
        .spawn(move || {
            while let Ok(event) = receiver.recv() {
                if generation.load(Ordering::SeqCst) != mine {
                    break;
                }
                let changed = match event {
                    ServiceEvent::ServiceResolved(resolved) => {
                        let mut map = devices.lock().unwrap_or_else(|err| err.into_inner());
                        let fullname = resolved.get_fullname().to_string();
                        let previous = map.get(&fullname).cloned();
                        let device = device_from_resolved(&resolved, previous.as_ref());
                        if device_is_computer(&device) {
                            map.remove(&fullname);
                        } else {
                            if previous.as_ref().is_none_or(|prev| {
                                !prev.online || prev.ip != device.ip || prev.port != device.port
                            }) {
                                log::info!(
                                    "Device resolved (mdns): name={:?} id={} ip={} port={} model={:?}",
                                    device.name,
                                    device.id,
                                    device.ip,
                                    device.port,
                                    device.model
                                );
                            }
                            map.insert(fullname, device);
                        }
                        true
                    }
                    ServiceEvent::ServiceRemoved(_service_type, fullname) => {
                        let mut map = devices.lock().unwrap_or_else(|err| err.into_inner());
                        if let Some(device) = map.get_mut(&fullname) {
                            if device.online {
                                log::info!(
                                    "Device went offline (mdns): name={:?} id={}",
                                    device.name,
                                    device.id
                                );
                            }
                            device.online = false;
                            device.last_seen_ms = now_ms();
                            true
                        } else {
                            false
                        }
                    }
                    ServiceEvent::SearchStarted(_) => {
                        if generation.load(Ordering::SeqCst) == mine {
                            set_status(&status, true, None);
                        }
                        false
                    }
                    _ => false,
                };

                if changed && generation.load(Ordering::SeqCst) == mine {
                    let _ = app.emit("cast-devices", snapshot(&devices));
                }
            }

            if generation.load(Ordering::SeqCst) != mine {
                return;
            }
            set_status(
                &status,
                false,
                Some("Speaker discovery stopped unexpectedly.".into()),
            );
            let _ = app.emit(
                "discovery-status",
                status.lock().map(|value| value.clone()).unwrap_or(DiscoveryStatus {
                    running: false,
                    error: Some("Speaker discovery stopped unexpectedly.".into()),
                    service_type: "Google Cast and AirPlay".into(),
                }),
            );
        })
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn set_status(status: &Mutex<DiscoveryStatus>, running: bool, error: Option<String>) {
    if let Ok(mut status) = status.lock() {
        status.running = running;
        status.error = error;
    }
}

fn snapshot(devices: &Mutex<HashMap<String, CastDevice>>) -> Vec<CastDevice> {
    let map = devices.lock().unwrap_or_else(|err| err.into_inner());
    let mut by_id: HashMap<String, CastDevice> = HashMap::new();
    for device in map.values() {
        if device_is_computer(device) {
            continue;
        }
        by_id
            .entry(device.id.clone())
            .and_modify(|existing| {
                if prefer_device(device, existing) {
                    *existing = device.clone();
                }
            })
            .or_insert_with(|| device.clone());
    }
    let mut list: Vec<CastDevice> = by_id.into_values().collect();
    list.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    list
}

pub fn prefer_device(candidate: &CastDevice, existing: &CastDevice) -> bool {
    match (candidate.online, existing.online) {
        (true, false) => true,
        (false, true) => false,
        _ if candidate.last_seen_ms != existing.last_seen_ms => {
            candidate.last_seen_ms > existing.last_seen_ms
        }
        _ => candidate.fullname < existing.fullname,
    }
}

pub fn display_name(friendly: Option<&str>, fullname: &str) -> String {
    if let Some(name) = friendly.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_string();
    }
    let instance = mdns_sd::instance_name_unescaped(fullname);
    if instance.is_empty() {
        fullname.to_string()
    } else {
        instance
    }
}

pub fn airplay_display_name(instance: &str) -> String {
    instance
        .split_once('@')
        .map(|(_, name)| name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(instance)
        .to_string()
}

pub fn normalize_hardware_id(raw: &str) -> Option<String> {
    let hex: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    (hex.len() == 12).then_some(hex)
}

pub fn pick_ipv4(addresses: impl IntoIterator<Item = Ipv4Addr>) -> Option<String> {
    let addresses: Vec<Ipv4Addr> = addresses.into_iter().collect();
    addresses
        .iter()
        .copied()
        .find(|ip| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified())
        .or_else(|| addresses.first().copied())
        .map(|ip| ip.to_string())
}

fn device_from_resolved(
    service: &mdns_sd::ResolvedService,
    previous: Option<&CastDevice>,
) -> CastDevice {
    let fullname = service.get_fullname().to_string();
    let airplay = !service.ty_domain.contains("googlecast");
    let instance = mdns_sd::instance_name_unescaped(&fullname);
    let friendly = if airplay {
        None
    } else {
        service.get_property_val_str("fn")
    };
    let raw_id = if airplay {
        service
            .get_property_val_str("deviceid")
            .map(str::to_string)
            .or_else(|| instance.split_once('@').map(|(mac, _)| mac.to_string()))
            .unwrap_or_else(|| fullname.clone())
    } else {
        service
            .get_property_val_str("id")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(fullname.as_str())
            .to_string()
    };
    let stable = if airplay {
        normalize_hardware_id(&raw_id).unwrap_or(raw_id)
    } else {
        raw_id
    };
    let protocol = if airplay { "airplay" } else { "cast" };
    let model_key = if airplay { "model" } else { "md" };
    let model = service
        .get_property_val_str(model_key)
        .or_else(|| airplay.then(|| service.get_property_val_str("am")).flatten())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let ip = pick_ipv4(service.get_addresses_v4()).unwrap_or_else(|| {
        service
            .get_addresses()
            .iter()
            .map(|address| address.to_ip_addr().to_string())
            .find(|address| !address.is_empty())
            .or_else(|| previous.map(|device| device.ip.clone()))
            .unwrap_or_default()
    });
    let name = if airplay {
        airplay_display_name(&instance)
    } else {
        display_name(friendly, &fullname)
    };

    CastDevice {
        id: format!("{protocol}:{stable}"),
        fullname,
        name,
        model,
        host: service.get_hostname().trim_end_matches('.').to_string(),
        ip,
        port: service.get_port(),
        online: true,
        last_seen_ms: now_ms(),
        protocol: protocol.into(),
        role: String::new(),
        kind: String::new(),
    }
    .with_profile()
}

fn device_is_computer(device: &CastDevice) -> bool {
    crate::classify::is_computer(device.model.as_deref(), &device.name, &device.host)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{
        airplay_display_name, display_name, normalize_hardware_id, pick_ipv4, prefer_device,
        CastDevice,
    };
    use std::net::Ipv4Addr;

    fn device(id: &str, online: bool, seen: u64, fullname: &str) -> CastDevice {
        CastDevice {
            id: id.into(),
            fullname: fullname.into(),
            name: "Speaker".into(),
            model: None,
            host: String::new(),
            ip: "192.168.1.8".into(),
            port: 8009,
            online,
            last_seen_ms: seen,
            protocol: "cast".into(),
            role: "audio".into(),
            kind: "Cast speaker".into(),
        }
    }

    #[test]
    fn prefers_cast_friendly_name() {
        assert_eq!(
            display_name(
                Some("Living Room speaker"),
                "Living\\ Room._googlecast._tcp.local."
            ),
            "Living Room speaker"
        );
    }

    #[test]
    fn falls_back_to_unescaped_instance_name() {
        assert_eq!(
            display_name(None, "Kitchen Speaker._googlecast._tcp.local."),
            "Kitchen Speaker"
        );
        assert_eq!(
            display_name(None, "Living\\.Room._googlecast._tcp.local."),
            "Living.Room"
        );
    }

    #[test]
    fn ignores_blank_friendly_name() {
        assert_eq!(
            display_name(Some("   "), "Nest._googlecast._tcp.local."),
            "Nest"
        );
    }

    #[test]
    fn prefers_routable_ipv4_over_link_local() {
        let picked = pick_ipv4([
            Ipv4Addr::new(169, 254, 4, 8),
            Ipv4Addr::new(192, 168, 1, 42),
        ]);
        assert_eq!(picked.as_deref(), Some("192.168.1.42"));
    }

    #[test]
    fn newer_online_advertisement_wins() {
        let older = device("cast:1", true, 10, "a._googlecast._tcp.local.");
        let newer = device("cast:1", true, 20, "b._googlecast._tcp.local.");
        assert!(prefer_device(&newer, &older));
        assert!(!prefer_device(&older, &newer));
    }

    #[test]
    fn online_advertisement_beats_offline() {
        let online = device("cast:1", true, 5, "a._googlecast._tcp.local.");
        let offline = device("cast:1", false, 50, "b._googlecast._tcp.local.");
        assert!(prefer_device(&online, &offline));
    }

    #[test]
    fn airplay_name_drops_hardware_prefix() {
        assert_eq!(
            airplay_display_name("AABBCCDDEEFF@Living Room"),
            "Living Room"
        );
    }

    #[test]
    fn hardware_ids_ignore_separators() {
        assert_eq!(
            normalize_hardware_id("AA:BB:CC:DD:EE:FF").as_deref(),
            Some("aabbccddeeff")
        );
    }
}
