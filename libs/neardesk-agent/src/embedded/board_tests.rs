use super::*;
use std::io::{self, Cursor};

struct Port {
    incoming: Cursor<Vec<u8>>,
    writes: Vec<u8>,
}
impl Port {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            incoming: Cursor::new(bytes),
            writes: vec![],
        }
    }
}
impl Read for Port {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let count = into.len().min(3);
        self.incoming.read(&mut into[..count])
    }
}
impl Write for Port {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes.extend(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn reply(sequence: u32, kind: u8, value: Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut frame = vec![0x4f, 0x57, 1, kind, 0, 0];
    frame.extend(sequence.to_le_bytes());
    frame.extend((bytes.len() as u32).to_le_bytes());
    frame.extend([0, 0]);
    frame.extend(&bytes);
    frame.extend(crc16(&bytes).to_le_bytes());
    frame
}
fn chunk(offset: u64, next: u64, data: &str, done: bool) -> Value {
    json!({"status":"flight_logs","encoding":"base64","filename":"logs.tar","file_count":1,
        "total_bytes":6,"offset":offset,"next_offset":next,"chunk_bytes":next-offset,"data":data,"done":done,"truncated":false})
}
#[test]
fn archive_chunks_are_checked_before_output_and_hashes_cover_binary_bytes() {
    let mut bytes = reply(0, 0x82, json!({"runtime_version":"boot"}));
    bytes.extend(reply(1, 0x80, chunk(0, 3, "AAH/", false)));
    bytes.extend(reply(2, 0x80, chunk(3, 6, "YWJj", true)));
    let mut port = Port::new(bytes);
    let mut output: Vec<u8> = vec![];
    let result = execute(
        &mut port,
        Operation::AifpvLogs,
        Duration::from_secs(1),
        &mut || false,
        &mut |b| {
            output.extend(b);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(output, b"\0\x01\xffabc");
    assert_eq!(result["bytes"], 6);
    assert_eq!(result["sha256"], hex::encode(Sha256::digest(&output)));
    assert_eq!(result["source_truncated"], false);
    let mut requests = port.writes.as_slice();
    for offset in [0, 3] {
        assert_eq!(&requests[..6], &[0x4f, 0x57, 1, 0x10, 4, 0]);
        let n = le32(&requests[10..14]) as usize;
        let request: Value = serde_json::from_slice(&requests[16..16 + n]).unwrap();
        assert_eq!(
            request,
            json!({"request":"flight_logs","offset":offset,"chunk_size":65536})
        );
        requests = &requests[18 + n..];
    }
    assert!(requests.is_empty());
}
#[test]
fn corrupt_crc_bad_offsets_and_source_truncation_are_not_hidden() {
    let good = chunk(0, 6, "AAH/YWJj", true);
    for key in ["next_offset", "total_bytes"] {
        let mut payload = good.clone();
        payload[key] = json!(7);
        let mut output: Vec<u8> = vec![];
        let mut port = Port::new(reply(1, 0x80, payload));
        assert!(execute(
            &mut port,
            Operation::AifpvLogs,
            Duration::from_secs(1),
            &mut || false,
            &mut |b| {
                output.extend(b);
                Ok(())
            }
        )
        .is_err());
        assert!(output.is_empty());
    }
    let mut corrupt = reply(1, 0x80, good.clone());
    *corrupt.last_mut().unwrap() ^= 1;
    let mut port = Port::new(corrupt);
    assert!(execute(
        &mut port,
        Operation::AifpvLogs,
        Duration::from_secs(1),
        &mut || false,
        &mut |_| panic!("corrupt bytes exported")
    )
    .unwrap_err()
    .contains("CRC"));
    let mut truncated = good;
    truncated["truncated"] = json!(true);
    let result = execute(
        &mut Port::new(reply(1, 0x80, truncated)),
        Operation::AifpvLogs,
        Duration::from_secs(1),
        &mut || false,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(result["source_truncated"], true);
}
#[test]
fn bounded_io_honors_cancellation_and_rejects_oversized_frames() {
    assert_eq!(crc16(b"123456789"), 0x29b1);
    let mut port = Port::new(vec![]);
    assert!(execute(
        &mut port,
        Operation::AifpvInfo,
        Duration::from_secs(1),
        &mut || true,
        &mut |_| Ok(())
    )
    .unwrap_err()
    .contains("cancelled"));
    assert!(port.writes.is_empty());
    assert!(execute(
        &mut port,
        Operation::AifpvInfo,
        Duration::from_millis(2),
        &mut || false,
        &mut |_| Ok(())
    )
    .unwrap_err()
    .contains("timed out"));
    let mut oversized = reply(1, 0x82, json!({}));
    oversized[10..14].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(execute(
        &mut Port::new(oversized),
        Operation::AifpvInfo,
        Duration::from_secs(1),
        &mut || false,
        &mut |_| Ok(())
    )
    .unwrap_err()
    .contains("frame limit"));
    for invalid in ["A===", "AA=A", "AA==AAAA", "AB==", "AAB=", "a", "####"] {
        assert!(decode_base64(invalid).is_err(), "{invalid}");
    }
    assert_eq!(decode_base64("AAE=").unwrap(), [0, 1]);
}

#[test]
fn partial_query_writes_check_cancellation_and_deadlines() {
    struct SlowWrite(Vec<u8>);
    impl Read for SlowWrite {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            unreachable!()
        }
    }
    impl Write for SlowWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            std::thread::sleep(Duration::from_millis(5));
            self.0.push(bytes[0]);
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut port = SlowWrite(vec![]);
    let mut checks = 0;
    let mut cancelled = || {
        checks += 1;
        checks > 1
    };
    let mut wire = Wire {
        port: &mut port,
        deadline: Instant::now() + Duration::from_secs(5),
        cancelled: &mut cancelled,
    };
    assert!(wire.write(b"query").unwrap_err().contains("cancelled"));
    assert_eq!(port.0, b"q");

    let mut cancelled = || false;
    let mut wire = Wire {
        port: &mut port,
        deadline: Instant::now() + Duration::from_millis(1),
        cancelled: &mut cancelled,
    };
    assert!(wire.write(b"query").unwrap_err().contains("timed out"));
    assert!(port.0.len() <= 2);
}
#[test]
fn identity_response_does_not_export_session_key_material() {
    let value = json!({"uid":"board-1","runtime_version":"test","x25519_pk":"excluded","secret":"excluded"});
    let result = execute(
        &mut Port::new(reply(1, 0x82, value)),
        Operation::AifpvInfo,
        Duration::from_secs(1),
        &mut || false,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        result["device"],
        json!({"uid":"board-1","runtime_version":"test"})
    );
}
fn msp(command: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = vec![b'$', b'M', b'>', data.len() as u8, command];
    frame.extend(data);
    frame.push(
        data.iter()
            .fold(data.len() as u8 ^ command, |sum, b| sum ^ b),
    );
    frame
}
#[test]
fn betaflight_uses_only_read_queries_and_reports_empty_disabled_blackbox() {
    let mut input = vec![];
    for (cmd, data) in [
        (1, vec![0, 1, 47]),
        (2, b"BTFL".to_vec()),
        (3, vec![4, 6, 0]),
        (101, vec![0; 10]),
        (119, vec![0]),
        (70, hex::decode("03000100000000000100000000").unwrap()),
        (80, vec![1, 0]),
    ] {
        input.extend(msp(cmd, &data));
    }
    let mut port = Port::new(input);
    let result = execute(
        &mut port,
        Operation::BetaflightStatus,
        Duration::from_secs(1),
        &mut || false,
        &mut |_| panic!("no raw archive for MSP status"),
    )
    .unwrap();
    assert_eq!(result["firmware"], "Betaflight 4.6.0");
    assert_eq!(result["armed"], false);
    assert_eq!(result["blackbox"]["capacity_bytes"], 16777216);
    assert_eq!(result["blackbox"]["used_bytes"], 0);
    assert_eq!(result["blackbox"]["device"], 0);
    let commands: Vec<_> = port
        .writes
        .chunks_exact(6)
        .map(|frame| {
            assert_eq!(&frame[..4], b"$M<\0");
            frame[4]
        })
        .collect();
    assert_eq!(commands, [1, 2, 3, 101, 119, 70, 80]);
}
