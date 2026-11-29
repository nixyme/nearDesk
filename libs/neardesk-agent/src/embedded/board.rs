//! Read-only device protocols. No shell, firmware writes, or generic protocol injection.
use super::Serial;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    AifpvInfo,
    AifpvLogs,
    BetaflightStatus,
}
impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::AifpvInfo => "aifpv_info",
            Self::AifpvLogs => "aifpv_logs",
            Self::BetaflightStatus => "betaflight_status",
        }
    }
}

const MAX_FRAME: usize = 128 * 1024;
const MAX_ARCHIVE: u64 = 8 * 1024 * 1024;

pub(super) fn run(
    settings: &Serial,
    operation: Operation,
    duration: Duration,
    mut cancelled: impl FnMut() -> bool,
    mut output: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<Value, String> {
    let mut port = open_port(settings)?;
    execute(&mut port, operation, duration, &mut cancelled, &mut output)
}

fn execute(
    port: &mut (impl Read + Write),
    operation: Operation,
    duration: Duration,
    cancelled: &mut impl FnMut() -> bool,
    output: &mut impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<Value, String> {
    let mut wire = Wire {
        port,
        deadline: Instant::now() + duration,
        cancelled,
    };
    match operation {
        Operation::AifpvInfo => {
            let (kind, data) = wire.webota(1, json!({"ping":true}))?;
            if kind != 0x82 {
                return Err("device did not return WebOTA identity".into());
            }
            // Keep cryptographic/session material out of the ordinary tool result.
            let mut info = serde_json::Map::new();
            for key in [
                "uid",
                "webota_protocol",
                "system_version",
                "runtime_version",
                "production_mode",
                "app_runtime_ready",
                "app_boot_error",
            ] {
                if let Some(value) = data.get(key) {
                    info.insert(key.into(), value.clone());
                }
            }
            Ok(
                json!({"operation":operation.name(),"protocol":"webota","checksum_verified":true,"device":info}),
            )
        }
        Operation::AifpvLogs => {
            let mut offset = 0u64;
            let mut total = None;
            let mut metadata = None;
            let mut hash = Sha256::new();
            for sequence in 1..=256u32 {
                let (kind, data) = wire.webota(
                    sequence,
                    json!({"request":"flight_logs","offset":offset,"chunk_size":65536}),
                )?;
                if kind != 0x80 || data["status"] != "flight_logs" {
                    return Err("device refused flight log export".into());
                }
                if data["encoding"] != "base64" {
                    return Err("unexpected log encoding".into());
                }
                let size = number(&data, "total_bytes")?;
                if size > MAX_ARCHIVE || size == 0 {
                    return Err(
                        "device log archive exceeds configured protocol limit or is empty".into(),
                    );
                }
                if total.is_some_and(|previous| previous != size) {
                    return Err("log archive size changed during transfer".into());
                }
                total = Some(size);
                let identity = (
                    data["filename"].clone(),
                    data["file_count"].clone(),
                    data["truncated"].clone(),
                );
                if metadata
                    .as_ref()
                    .is_some_and(|previous| previous != &identity)
                {
                    return Err("log archive metadata changed during transfer".into());
                }
                metadata = Some(identity);
                let bytes = decode_base64(data["data"].as_str().ok_or("missing log data")?)?;
                let next = offset
                    .checked_add(bytes.len() as u64)
                    .ok_or("log offset overflow")?;
                let done = data["done"]
                    .as_bool()
                    .ok_or("missing log completion flag")?;
                if number(&data, "offset")? != offset
                    || number(&data, "chunk_bytes")? != bytes.len() as u64
                    || number(&data, "next_offset")? != next
                    || next > size
                    || bytes.is_empty()
                    || done != (next == size)
                {
                    return Err("inconsistent log chunk offsets or completion flag".into());
                }
                output(&bytes)?;
                hash.update(&bytes);
                offset = next;
                if done {
                    let truncated = data["truncated"]
                        .as_bool()
                        .ok_or("missing log truncation flag")?;
                    return Ok(
                        json!({"operation":operation.name(),"protocol":"webota","mime":"application/x-tar",
                        "bytes":offset,"sha256":hex::encode(hash.finalize()),"file_count":number(&data,"file_count")?,
                        "source_truncated":truncated,"transfer_complete":true,"checksum_verified":true}),
                    );
                }
            }
            Err("device log transfer exceeded chunk limit".into())
        }
        Operation::BetaflightStatus => {
            let api = wire.msp(1)?;
            let variant = wire.msp(2)?;
            let version = wire.msp(3)?;
            let status = wire.msp(101)?;
            let boxes = wire.msp(119)?;
            let flash = wire.msp(70)?;
            let config = wire.msp(80)?;
            if api.len() < 3
                || version.len() < 3
                || status.len() < 10
                || flash.len() != 13
                || config.len() < 2
            {
                return Err("incomplete Betaflight status reply".into());
            }
            if variant != b"BTFL" {
                return Err("device is not a Betaflight controller".into());
            }
            let flags = le32(&status[6..10]);
            let armed = boxes
                .iter()
                .position(|id| *id == 0)
                .filter(|index| *index < 32)
                .map(|index| flags & (1 << index) != 0);
            Ok(
                json!({"operation":operation.name(),"protocol":"msp","checksum_verified":true,
                "firmware":format!("Betaflight {}.{}.{}",version[0],version[1],version[2]),
                "api_version":format!("{}.{}",api[1],api[2]),"armed":armed,
                "blackbox":{"supported":config[0]!=0,"device":config[1],"flash_supported":flash[0]&2!=0,
                    "flash_ready":flash[0]&1!=0,"capacity_bytes":le32(&flash[5..9]),"used_bytes":le32(&flash[9..13])}}),
            )
        }
    }
}

fn number(value: &Value, key: &str) -> Result<u64, String> {
    value[key]
        .as_u64()
        .ok_or_else(|| format!("missing or invalid {key}"))
}
fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for byte in bytes {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}
struct Wire<'a, T, F> {
    port: &'a mut T,
    deadline: Instant,
    cancelled: &'a mut F,
}
impl<T: Read + Write, F: FnMut() -> bool> Wire<'_, T, F> {
    fn check(&mut self) -> Result<(), String> {
        if (self.cancelled)() {
            return Err("device read cancelled".into());
        }
        if Instant::now() >= self.deadline {
            return Err("device read timed out".into());
        }
        Ok(())
    }
    fn read(&mut self, count: usize) -> Result<Vec<u8>, String> {
        if count > MAX_FRAME {
            return Err("device response exceeds frame limit".into());
        }
        let mut bytes = vec![0; count];
        let mut offset = 0;
        while offset < count {
            self.check()?;
            match self.port.read(&mut bytes[offset..]) {
                Ok(0) => std::thread::sleep(Duration::from_millis(1)),
                Ok(n) => offset += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(format!("device read failed: {e}")),
            }
        }
        Ok(bytes)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut offset = 0;
        while offset < bytes.len() {
            self.check()?;
            match self.port.write(&bytes[offset..]) {
                Ok(0) => return Err("device query write made no progress".into()),
                Ok(n) => offset += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("device query write failed: {e}")),
            }
        }
        Ok(())
    }
    fn webota(&mut self, sequence: u32, value: Value) -> Result<(u8, Value), String> {
        let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        let mut frame = vec![0x4f, 0x57, 1, 0x10, 4, 0];
        frame.extend(sequence.to_le_bytes());
        frame.extend((bytes.len() as u32).to_le_bytes());
        frame.extend([0, 0]);
        frame.extend(&bytes);
        frame.extend(crc16(&bytes).to_le_bytes());
        self.write(&frame)?;
        for _ in 0..4 {
            let header = self.read(16)?;
            if header[..3] != [0x4f, 0x57, 1] {
                return Err("unexpected WebOTA frame header".into());
            }
            let bytes = self.read(le32(&header[10..14]) as usize)?;
            let crc = self.read(2)?;
            if crc16(&bytes) != u16::from_le_bytes([crc[0], crc[1]]) {
                return Err("WebOTA response CRC mismatch".into());
            }
            if le32(&header[6..10]) == sequence {
                let value =
                    serde_json::from_slice(&bytes).map_err(|_| "invalid WebOTA response JSON")?;
                return Ok((header[3], value));
            }
        }
        Err("no matching WebOTA response sequence".into())
    }
    fn msp(&mut self, command: u8) -> Result<Vec<u8>, String> {
        self.write(&[b'$', b'M', b'<', 0, command, command])?;
        let mut matched = 0;
        loop {
            let byte = self.read(1)?[0];
            match matched {
                0 => {
                    matched = usize::from(byte == b'$');
                    continue;
                }
                1 => {
                    matched = if byte == b'M' {
                        2
                    } else {
                        usize::from(byte == b'$')
                    };
                    continue;
                }
                _ => matched = 0,
            }
            if byte != b'>' && byte != b'!' {
                continue;
            }
            let header = self.read(2)?;
            let data = self.read(header[0] as usize)?;
            let crc = self.read(1)?[0];
            if data.iter().fold(header[0] ^ header[1], |sum, b| sum ^ b) != crc {
                return Err("MSP checksum mismatch".into());
            }
            if header[1] != command {
                continue;
            }
            if byte == b'!' {
                return Err(format!("Betaflight refused read command {command}"));
            }
            return Ok(data);
        }
    }
}

fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    // WebOTA uses standard padded base64. Keep malformed or non-canonical frames out of archives.
    if text.len() % 4 != 0 || text.len() > 87384 {
        return Err("invalid base64 log length".into());
    }
    let mut output = Vec::with_capacity(text.len() / 4 * 3);
    let groups = text.as_bytes().chunks_exact(4);
    let count = groups.len();
    for (index, group) in groups.enumerate() {
        let digit = |b: u8| -> Result<u8, String> {
            match b {
                b'A'..=b'Z' => Ok(b - b'A'),
                b'a'..=b'z' => Ok(b - b'a' + 26),
                b'0'..=b'9' => Ok(b - b'0' + 52),
                b'+' => Ok(62),
                b'/' => Ok(63),
                _ => Err("invalid base64 log data".into()),
            }
        };
        let a = digit(group[0])?;
        let b = digit(group[1])?;
        output.push((a << 2) | (b >> 4));
        if group[2] == b'=' {
            if group[3] != b'=' || index + 1 != count || b & 15 != 0 {
                return Err("invalid base64 padding".into());
            }
            continue;
        }
        let c = digit(group[2])?;
        output.push((b << 4) | (c >> 2));
        if group[3] == b'=' {
            if index + 1 != count || c & 3 != 0 {
                return Err("invalid base64 padding".into());
            }
        } else {
            output.push((c << 6) | digit(group[3])?);
        }
    }
    Ok(output)
}

#[cfg(test)]
#[path = "board_tests.rs"]
mod tests;

#[cfg(windows)]
#[path = "board_port_windows.rs"]
mod windows_port;
#[cfg(windows)]
fn open_port(settings: &Serial) -> Result<serial::SystemPort, String> {
    windows_port::open(&settings.port, settings.baud)
}
#[cfg(not(windows))]
fn open_port(settings: &Serial) -> Result<serial::SystemPort, String> {
    use serial::{BaudRate, CharSize, FlowControl, Parity, PortSettings, SerialPort, StopBits};
    let mut port = serial::open(&settings.port).map_err(|e| format!("serial open failed: {e}"))?;
    port.configure(&PortSettings {
        baud_rate: BaudRate::from_speed(settings.baud),
        char_size: CharSize::Bits8,
        parity: Parity::ParityNone,
        stop_bits: StopBits::Stop1,
        flow_control: FlowControl::FlowNone,
    })
    .map_err(|e| format!("serial configuration failed: {e}"))?;
    port.set_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    port.set_dtr(false)
        .map_err(|e| format!("cannot disable DTR: {e}"))?;
    port.set_rts(false)
        .map_err(|e| format!("cannot disable RTS: {e}"))?;
    Ok(port)
}
