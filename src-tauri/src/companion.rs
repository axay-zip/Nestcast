use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use cidermill_airplay::pairing::{HapCredentials, PairSetup, PairSetupStep, SetupMode, SetupSecrets};
use cidermill_airplay::tlv8::{tag, Tlv8};
use cidermill_airplay::OsRng;

const COMPANION_SERVICE: &str = "_companion-link._tcp.local.";
const PS_START: u8 = 0x03;
const PS_NEXT: u8 = 0x04;

pub fn pair(
    ip: Ipv4Addr,
    wait_for_pin: &dyn Fn() -> Result<String, String>,
) -> Result<HapCredentials, String> {
    let port = companion_port(ip).ok_or_else(|| {
        log::warn!("Companion mDNS port lookup found nothing for {ip}");
        "This Apple TV did not advertise Companion pairing on the local network.".to_string()
    })?;
    log::info!("Companion pairing connecting to {ip}:{port}");
    let mut stream = TcpStream::connect_timeout(
        &SocketAddr::from((ip, port)),
        Duration::from_secs(4),
    )
    .map_err(|err| {
        log::warn!("Companion TCP connect to {ip}:{port} failed: kind={:?} os={:?} msg={err}", err.kind(), err.raw_os_error());
        "Could not open Companion pairing to the Apple TV.".to_string()
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .map_err(|err| err.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(8)))
        .map_err(|err| err.to_string())?;
    let _ = stream.set_nodelay(true);

    let mut setup = PairSetup::new(SetupMode::Pin, &mut OsRng).with_method_first();
    let mut extra = Tlv8::new();
    extra.push(tag::INFO, opack_name("NestCast"));
    setup.set_m5_extra(extra);

    let mut step = PairSetupStep::Send(setup.start().map_err(pair_error)?);
    let mut first = true;
    loop {
        match step {
            PairSetupStep::Send(message) => {
                let frame = if first { PS_START } else { PS_NEXT };
                first = false;
                write_frame(&mut stream, frame, &pair_payload(&message.encode()))?;
                let reply = read_pairing_data(&mut stream)?;
                step = setup.handle(&reply).map_err(pair_error)?;
            }
            PairSetupStep::NeedPin => {
                let pin = wait_for_pin()?;
                step = setup.resume_with_pin(pin).map_err(pair_error)?;
            }
            PairSetupStep::Done(SetupSecrets::Paired(credentials)) => return Ok(credentials),
            PairSetupStep::Done(_) => {
                return Err("Companion pairing finished without a stored credential.".into());
            }
            _ => return Err("Companion pairing returned an unexpected step.".into()),
        }
    }
}

fn pair_payload(tlv: &[u8]) -> Vec<u8> {
    let mut dict = HashMap::new();
    dict.insert("_pd".to_string(), Opack::Data(tlv.to_vec()));
    dict.insert("_pwTy".to_string(), Opack::Int(1));
    pack(&Opack::Dict(dict))
}

fn read_pairing_data(stream: &mut TcpStream) -> Result<Tlv8, String> {
    let payload = read_frame(stream)?;
    let value = unpack(&payload)?;
    let Opack::Dict(map) = value else {
        return Err("The Apple TV sent an unexpected Companion reply.".into());
    };
    match map.get("_pd") {
        Some(Opack::Data(bytes)) => Tlv8::decode(bytes).map_err(|_| {
            "The Apple TV sent pairing data NestCast could not read.".to_string()
        }),
        _ => {
            if let Some(Opack::Str(message)) = map.get("_em") {
                if message.to_ascii_lowercase().contains("non-home") {
                    return Err(
                        "This speaker only allows AirPlay from people sharing its Home. In the Home app, allow anyone on the same network."
                            .into(),
                    );
                }
                return Err(format!("The speaker refused pairing: {message}"));
            }
            Err("The speaker pairing reply did not include pairing data.".into())
        }
    }
}

fn write_frame(stream: &mut TcpStream, kind: u8, payload: &[u8]) -> Result<(), String> {
    if payload.len() > 0xFF_FFFF {
        return Err("Companion pairing message is too large.".into());
    }
    let mut header = [0u8; 4];
    header[0] = kind;
    header[1] = ((payload.len() >> 16) & 0xFF) as u8;
    header[2] = ((payload.len() >> 8) & 0xFF) as u8;
    header[3] = (payload.len() & 0xFF) as u8;
    stream
        .write_all(&header)
        .and_then(|_| stream.write_all(payload))
        .map_err(|err| {
            log::warn!("Companion frame write failed: kind={:?} os={:?} msg={err}", err.kind(), err.raw_os_error());
            "Companion pairing connection closed.".to_string()
        })
}

fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    stream
        .read_exact(&mut header)
        .map_err(|err| {
            log::warn!("Companion header read failed: kind={:?} os={:?} msg={err}", err.kind(), err.raw_os_error());
            "The Apple TV closed Companion pairing.".to_string()
        })?;
    let len = ((header[1] as usize) << 16) | ((header[2] as usize) << 8) | header[3] as usize;
    if len > 64 * 1024 {
        return Err("The Apple TV sent an oversized Companion reply.".into());
    }
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .map_err(|err| {
            log::warn!("Companion payload read failed (expected {len} bytes): kind={:?} os={:?} msg={err}", err.kind(), err.raw_os_error());
            "The Apple TV closed Companion pairing.".to_string()
        })?;
    Ok(payload)
}

fn companion_port(ip: Ipv4Addr) -> Option<u16> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket
        .set_read_timeout(Some(Duration::from_millis(250)))
        .ok()?;
    let query = ptr_query(COMPANION_SERVICE)?;
    let target = SocketAddr::from((ip, 5353));
    let _ = socket.send_to(&query, target);
    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let Ok((len, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        if from.ip() != std::net::IpAddr::V4(ip) {
            continue;
        }
        if let Some(port) = srv_port(&buf[..len], COMPANION_SERVICE) {
            return Some(port);
        }
    }
    None
}

fn ptr_query(service: &str) -> Option<Vec<u8>> {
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

fn srv_port(packet: &[u8], service: &str) -> Option<u16> {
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
    let mut instance = None;
    let mut port = None;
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
        if rtype == 12 && name.eq_ignore_ascii_case(service) {
            instance = read_name(packet, &mut offset);
        } else if rtype == 33 && rdlen >= 6 {
            let record_port = u16::from_be_bytes([packet[offset + 4], packet[offset + 5]]);
            if instance
                .as_ref()
                .is_some_and(|target| name.eq_ignore_ascii_case(target))
                || name.to_ascii_lowercase().contains("companion-link")
            {
                port = Some(record_port);
            }
        }
        offset = end;
    }
    port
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
    Some(labels.join("."))
}

fn pair_error(err: cidermill_airplay::AirPlayError) -> String {
    let text = err.to_string();
    log::warn!("Companion pair step error: kind={:?} msg={text}", err.kind());
    if text.to_ascii_lowercase().contains("pin") {
        "The PIN was not accepted.".into()
    } else {
        "The Apple TV refused Companion pairing.".into()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Opack {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Data(Vec<u8>),
    Dict(HashMap<String, Opack>),
    List(Vec<Opack>),
}

fn opack_name(name: &str) -> Vec<u8> {
    let mut dict = HashMap::new();
    dict.insert("name".into(), Opack::Str(name.into()));
    pack(&Opack::Dict(dict))
}

fn pack(value: &Opack) -> Vec<u8> {
    match value {
        Opack::Null => vec![0x04],
        Opack::Bool(true) => vec![0x01],
        Opack::Bool(false) => vec![0x02],
        Opack::Int(number) if *number >= 0 && *number < 0x28 => vec![(*number as u8) + 8],
        Opack::Int(number) if *number >= 0 && *number <= 0xFF => {
            vec![0x30, *number as u8]
        }
        Opack::Int(number) => {
            let mut out = vec![0x33];
            out.extend_from_slice(&number.to_le_bytes());
            out
        }
        Opack::Str(text) => pack_bytes(text.as_bytes(), 0x40, 0x61),
        Opack::Data(bytes) => pack_bytes(bytes, 0x70, 0x91),
        Opack::List(items) => {
            let mut out = vec![0xD0 + items.len().min(0x0F) as u8];
            for item in items {
                out.extend(pack(item));
            }
            if items.len() >= 0x0F {
                out.push(0x03);
            }
            out
        }
        Opack::Dict(map) => {
            let mut out = vec![0xE0 + map.len().min(0x0F) as u8];
            for (key, item) in map {
                out.extend(pack(&Opack::Str(key.clone())));
                out.extend(pack(item));
            }
            if map.len() >= 0x0F {
                out.push(0x03);
            }
            out
        }
    }
}

fn pack_bytes(bytes: &[u8], inline_base: u8, sized_base: u8) -> Vec<u8> {
    if bytes.len() <= 0x20 {
        let mut out = vec![inline_base + bytes.len() as u8];
        out.extend_from_slice(bytes);
        return out;
    }
    let (marker, width) = if bytes.len() <= 0xFF {
        (sized_base, 1)
    } else if bytes.len() <= 0xFFFF {
        (sized_base + 1, 2)
    } else {
        (sized_base + 2, 4)
    };
    let mut out = vec![marker];
    out.extend_from_slice(&bytes.len().to_le_bytes()[..width]);
    out.extend_from_slice(bytes);
    out
}

fn unpack(data: &[u8]) -> Result<Opack, String> {
    let (value, _) = unpack_at(data, &mut Vec::new())?;
    Ok(value)
}

fn unpack_at(data: &[u8], objects: &mut Vec<Opack>) -> Result<(Opack, usize), String> {
    if data.is_empty() {
        return Err("Companion reply ended early.".into());
    }
    let marker = data[0];
    let (value, used, remember) = match marker {
        0x01 => (Opack::Bool(true), 1, false),
        0x02 => (Opack::Bool(false), 1, false),
        0x04 => (Opack::Null, 1, false),
        0x08..=0x2F => (Opack::Int(i64::from(marker - 8)), 1, false),
        0x30..=0x33 => {
            let width = 1usize << (marker - 0x30);
            if data.len() < 1 + width {
                return Err("Companion reply ended early.".into());
            }
            let mut bytes = [0u8; 8];
            bytes[..width].copy_from_slice(&data[1..1 + width]);
            (Opack::Int(i64::from_le_bytes(bytes)), 1 + width, true)
        }
        0x40..=0x60 => read_inline(data, marker - 0x40, true)?,
        0x61..=0x64 => read_sized(data, 1 << (marker - 0x61), true)?,
        0x70..=0x90 => read_inline(data, marker - 0x70, false)?,
        0x91..=0x94 => read_sized(data, 1 << (marker - 0x91), false)?,
        0xA0..=0xC0 => {
            let index = (marker - 0xA0) as usize;
            let value = objects
                .get(index)
                .cloned()
                .ok_or_else(|| "Companion reply used an unknown reference.".to_string())?;
            (value, 1, false)
        }
        0xD0..=0xDF => {
            let count = (marker & 0x0F) as usize;
            let mut offset = 1;
            let mut items = Vec::new();
            if count == 0x0F {
                while offset < data.len() && data[offset] != 0x03 {
                    let (item, used) = unpack_at(&data[offset..], objects)?;
                    items.push(item);
                    offset += used;
                }
                if offset >= data.len() {
                    return Err("Companion reply list was not terminated.".into());
                }
                offset += 1;
            } else {
                for _ in 0..count {
                    let (item, used) = unpack_at(&data[offset..], objects)?;
                    items.push(item);
                    offset += used;
                }
            }
            (Opack::List(items), offset, false)
        }
        0xE0..=0xEF => {
            let count = (marker & 0x0F) as usize;
            let mut offset = 1;
            let mut map = HashMap::new();
            let read_pair = |offset: &mut usize, map: &mut HashMap<String, Opack>, objects: &mut Vec<Opack>| {
                let (key, used) = unpack_at(&data[*offset..], objects)?;
                *offset += used;
                let (value, used) = unpack_at(&data[*offset..], objects)?;
                *offset += used;
                if let Opack::Str(name) = key {
                    map.insert(name, value);
                }
                Ok::<(), String>(())
            };
            if count == 0x0F {
                while offset < data.len() && data[offset] != 0x03 {
                    read_pair(&mut offset, &mut map, objects)?;
                }
                if offset >= data.len() {
                    return Err("Companion reply dict was not terminated.".into());
                }
                offset += 1;
            } else {
                for _ in 0..count {
                    read_pair(&mut offset, &mut map, objects)?;
                }
            }
            (Opack::Dict(map), offset, false)
        }
        _ => return Err("Companion reply used an unsupported value.".into()),
    };
    if remember {
        objects.push(value.clone());
    }
    Ok((value, used))
}

fn read_inline(data: &[u8], len: u8, string: bool) -> Result<(Opack, usize, bool), String> {
    let len = len as usize;
    if data.len() < 1 + len {
        return Err("Companion reply ended early.".into());
    }
    let bytes = data[1..1 + len].to_vec();
    let value = if string {
        Opack::Str(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Opack::Data(bytes)
    };
    Ok((value, 1 + len, true))
}

fn read_sized(data: &[u8], width: usize, string: bool) -> Result<(Opack, usize, bool), String> {
    if data.len() < 1 + width {
        return Err("Companion reply ended early.".into());
    }
    let mut len_bytes = [0u8; 8];
    len_bytes[..width].copy_from_slice(&data[1..1 + width]);
    let len = u64::from_le_bytes(len_bytes) as usize;
    if data.len() < 1 + width + len {
        return Err("Companion reply ended early.".into());
    }
    let bytes = data[1 + width..1 + width + len].to_vec();
    let value = if string {
        Opack::Str(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Opack::Data(bytes)
    };
    Ok((value, 1 + width + len, true))
}

#[cfg(test)]
mod tests {
    use super::{pack, unpack, Opack};
    use std::collections::HashMap;

    #[test]
    fn packs_companion_m1_shape() {
        let mut dict = HashMap::new();
        dict.insert("_pd".into(), Opack::Data(vec![0x00, 0x01, 0x00, 0x06, 0x01, 0x01]));
        dict.insert("_pwTy".into(), Opack::Int(1));
        let packed = pack(&Opack::Dict(dict));
        let unpacked = unpack(&packed).expect("unpack");
        match unpacked {
            Opack::Dict(map) => {
                assert_eq!(map.get("_pwTy"), Some(&Opack::Int(1)));
                assert_eq!(
                    map.get("_pd"),
                    Some(&Opack::Data(vec![0x00, 0x01, 0x00, 0x06, 0x01, 0x01]))
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
