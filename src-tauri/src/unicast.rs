use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::discovery::{
    airplay_display_name, normalize_hardware_id, CastDevice, AIRPLAY_SERVICE, CAST_SERVICE,
    RAOP_SERVICE,
};

const COLLECT_FOR: Duration = Duration::from_millis(1800);
const SERVICES: [&str; 3] = [AIRPLAY_SERVICE, RAOP_SERVICE, CAST_SERVICE];

pub fn scan() -> Vec<CastDevice> {
    let hosts = local_hosts();
    if hosts.is_empty() {
        return Vec::new();
    }

    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    if socket
        .set_read_timeout(Some(Duration::from_millis(150)))
        .is_err()
    {
        return Vec::new();
    }

    let queries: Vec<(&str, Vec<u8>)> = SERVICES
        .iter()
        .filter_map(|service| build_ptr_query(service).map(|packet| (*service, packet)))
        .collect();
    for host in &hosts {
        let target = SocketAddr::new(IpAddr::V4(*host), 5353);
        for (_, packet) in &queries {
            let _ = socket.send_to(packet, target);
        }
    }

    let deadline = Instant::now() + COLLECT_FOR;
    let mut found = HashMap::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let Ok((len, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let IpAddr::V4(host) = from.ip() else {
            continue;
        };
        for service in SERVICES {
            if let Some(device) = device_from_packet(&buf[..len], service, host) {
                if crate::classify::is_computer(device.model.as_deref(), &device.name, &device.host) {
                    continue;
                }
                found.insert(device.fullname.clone(), device);
            }
        }
    }
    found.into_values().collect()
}

fn local_hosts() -> Vec<Ipv4Addr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut hosts = Vec::new();
    for interface in interfaces {
        let if_addrs::IfAddr::V4(v4) = interface.addr else {
            continue;
        };
        if v4.ip.is_loopback() || v4.ip.is_link_local() {
            continue;
        }
        let ip = u32::from(v4.ip);
        let mask = u32::from(v4.netmask);
        if mask == 0 || mask == u32::MAX {
            continue;
        }
        let network = ip & mask;
        let broadcast = network | !mask;
        let count = broadcast.saturating_sub(network);
        if count > 512 {
            continue;
        }
        for host in (network + 1)..broadcast {
            let addr = Ipv4Addr::from(host);
            if addr != v4.ip {
                hosts.push(addr);
            }
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

fn build_ptr_query(service: &str) -> Option<Vec<u8>> {
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in service.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0);
    packet.extend_from_slice(&[0, 12, 0x80, 1]);
    Some(packet)
}

fn device_from_packet(packet: &[u8], service: &str, host: Ipv4Addr) -> Option<CastDevice> {
    let records = parse_records(packet)?;
    let instance = records.iter().find_map(|record| match record {
        Record::Ptr { name, target } if name.eq_ignore_ascii_case(service) => Some(target.clone()),
        _ => None,
    })?;
    let (port, srv_host) = records.iter().find_map(|record| match record {
        Record::Srv { name, port, target } if name.eq_ignore_ascii_case(&instance) => {
            Some((*port, target.clone()))
        }
        _ => None,
    })?;
    let props = records.iter().find_map(|record| match record {
        Record::Txt { name, props } if name.eq_ignore_ascii_case(&instance) => Some(props.clone()),
        _ => None,
    }).unwrap_or_default();

    let airplay = !service.contains("googlecast");
    let protocol = if airplay { "airplay" } else { "cast" };
    let instance_name = instance
        .strip_suffix(service)
        .unwrap_or(instance.as_str())
        .trim_end_matches('.')
        .to_string();
    let raw_id = if airplay {
        props
            .get("deviceid")
            .cloned()
            .or_else(|| instance_name.split_once('@').map(|(mac, _)| mac.to_string()))
            .unwrap_or_else(|| instance.clone())
    } else {
        props
            .get("id")
            .cloned()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| instance.clone())
    };
    let stable = if airplay {
        normalize_hardware_id(&raw_id).unwrap_or(raw_id)
    } else {
        raw_id
    };
    let name = if airplay {
        airplay_display_name(&instance_name)
    } else {
        props
            .get("fn")
            .cloned()
            .filter(|value| !value.is_empty())
            .unwrap_or(instance_name)
    };
    let model = props
        .get(if airplay { "model" } else { "md" })
        .cloned()
        .or_else(|| props.get("am").cloned())
        .filter(|value| !value.is_empty());

    Some(
        CastDevice {
            id: format!("{protocol}:{stable}"),
            fullname: instance,
            name,
            model,
            host: srv_host.trim_end_matches('.').to_string(),
            ip: host.to_string(),
            port,
            online: true,
            last_seen_ms: crate::discovery::now_ms(),
            protocol: protocol.into(),
            role: String::new(),
            kind: String::new(),
        }
        .with_profile(),
    )
}

#[derive(Debug)]
enum Record {
    Ptr { name: String, target: String },
    Srv { name: String, port: u16, target: String },
    Txt { name: String, props: HashMap<String, String> },
    Other,
}

fn parse_records(packet: &[u8]) -> Option<Vec<Record>> {
    if packet.len() < 12 {
        return None;
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let answers = u16::from_be_bytes([packet[6], packet[7]]) as usize
        + u16::from_be_bytes([packet[8], packet[9]]) as usize
        + u16::from_be_bytes([packet[10], packet[11]]) as usize;
    let mut offset = 12;
    for _ in 0..questions {
        read_name(packet, &mut offset)?;
        offset = offset.checked_add(4)?;
    }
    let mut records = Vec::new();
    for _ in 0..answers {
        let name = read_name(packet, &mut offset)?;
        if offset + 10 > packet.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let rdlen = u16::from_be_bytes([packet[offset + 8], packet[offset + 9]]) as usize;
        offset += 10;
        let end = offset.checked_add(rdlen)?;
        if end > packet.len() {
            return None;
        }
        let record = match rtype {
            12 => Record::Ptr {
                name,
                target: read_name(packet, &mut offset)?,
            },
            33 => {
                if rdlen < 6 {
                    return None;
                }
                let port = u16::from_be_bytes([packet[offset + 4], packet[offset + 5]]);
                let mut cursor = offset + 6;
                let target = read_name(packet, &mut cursor)?;
                Record::Srv { name, port, target }
            }
            16 => Record::Txt {
                name,
                props: parse_txt(&packet[offset..end]),
            },
            _ => Record::Other,
        };
        offset = end;
        records.push(record);
    }
    Some(records)
}

fn parse_txt(data: &[u8]) -> HashMap<String, String> {
    let mut props = HashMap::new();
    let mut offset = 0;
    while offset < data.len() {
        let len = data[offset] as usize;
        offset += 1;
        if offset + len > data.len() {
            break;
        }
        let entry = &data[offset..offset + len];
        offset += len;
        if let Some(split) = entry.iter().position(|byte| *byte == b'=') {
            let key = String::from_utf8_lossy(&entry[..split]).to_ascii_lowercase();
            let value = String::from_utf8_lossy(&entry[split + 1..]).to_string();
            props.insert(key, value);
        }
    }
    props
}

fn read_name(packet: &[u8], offset: &mut usize) -> Option<String> {
    let mut labels = Vec::new();
    let mut cursor = *offset;
    let mut jumped = false;
    let mut hops = 0;
    loop {
        if cursor >= packet.len() || hops > 10 {
            return None;
        }
        let len = packet[cursor];
        if len & 0xC0 == 0xC0 {
            if cursor + 1 >= packet.len() {
                return None;
            }
            let pointer = (((len & 0x3F) as usize) << 8) | packet[cursor + 1] as usize;
            if !jumped {
                *offset = cursor + 2;
            }
            cursor = pointer;
            jumped = true;
            hops += 1;
            continue;
        }
        if len == 0 {
            if !jumped {
                *offset = cursor + 1;
            }
            break;
        }
        cursor += 1;
        let end = cursor.checked_add(len as usize)?;
        if end > packet.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&packet[cursor..end]).into_owned());
        cursor = end;
        if !jumped {
            *offset = cursor;
        }
    }
    let mut name = labels.join(".");
    if !name.is_empty() {
        name.push('.');
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::{build_ptr_query, parse_txt, read_name};

    #[test]
    fn builds_airplay_query() {
        let packet = build_ptr_query("_airplay._tcp.local.").expect("query");
        assert_eq!(&packet[packet.len() - 4..], &[0, 12, 0x80, 1]);
    }

    #[test]
    fn reads_compressed_dns_name() {
        let mut packet = vec![0; 12];
        packet.extend_from_slice(&[7]);
        packet.extend_from_slice(b"Bedroom");
        packet.extend_from_slice(&[0]);
        let pointer_at = packet.len();
        packet.extend_from_slice(&[0xC0, 12]);
        let mut offset = pointer_at;
        assert_eq!(read_name(&packet, &mut offset).as_deref(), Some("Bedroom."));
        assert_eq!(offset, pointer_at + 2);
    }

    #[test]
    fn parses_txt_pairs() {
        let props = parse_txt(&[
            11, b'm', b'o', b'd', b'e', b'l', b'=', b'A', b'p', b'p', b'l', b'e',
        ]);
        assert_eq!(props.get("model").map(String::as_str), Some("Apple"));
    }
}
