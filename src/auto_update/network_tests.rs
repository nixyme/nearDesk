use super::*;
use std::{io::Write, net::TcpListener, thread};

fn fixture() -> (Vec<u8>, [u8; 32]) {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("network_test.json")).unwrap();
    let key: Vec<u8> = serde_json::from_value(fixture["public_key"].clone()).unwrap();
    (
        fixture["envelope"].as_str().unwrap().as_bytes().to_vec(),
        key.try_into().unwrap(),
    )
}

fn server(replies: Vec<(u16, &'static str, Vec<u8>)>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, etag, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                assert!(request.len() < 8192);
            }
            requests.push(String::from_utf8(request).unwrap().to_lowercase());
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nETag: {etag}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(&body).unwrap();
        }
        requests
    });
    (base, worker)
}

#[test]
fn conditional_requests_revalidate_signature_expiry_and_preserve_exact_payload() {
    let (bytes, key) = fixture();
    let verify = |bytes: &[u8], platform: &str, now: u64| {
        VerifiedRelease::verify_with_key(bytes, &key, platform, now)
    };
    let (base, worker) = server(vec![
        (200, "\"one\"", bytes),
        (304, "\"one\"", vec![]),
        (304, "\"one\"", vec![]),
    ]);
    let mut network = Network::default();
    let first = network
        .fetch_verified(&base, "windows-x86_64", 1, verify)
        .unwrap();
    let second = network
        .fetch_verified(&base, "windows-x86_64", 2, verify)
        .unwrap();
    assert_eq!(first.digest(), second.digest());
    assert!(network
        .fetch_verified(
            &base,
            "windows-x86_64",
            first.manifest().expires_unix,
            verify
        )
        .is_err());
    let requests = worker.join().unwrap();
    assert!(!requests[0].contains("if-none-match"));
    assert!(requests[1].contains("if-none-match: \"one\""));
    assert!(requests[2].contains("if-none-match: \"one\""));
}

#[test]
fn unverified_responses_do_not_poison_cache_and_source_change_drops_validator() {
    let (bytes, key) = fixture();
    let verify = |bytes: &[u8], platform: &str, now: u64| {
        VerifiedRelease::verify_with_key(bytes, &key, platform, now)
    };
    let (base, worker) = server(vec![
        (200, "\"good\"", bytes.clone()),
        (200, "\"bad\"", b"{}".to_vec()),
        (304, "\"good\"", vec![]),
    ]);
    let mut network = Network::default();
    network
        .fetch_verified(&base, "windows-x86_64", 1, verify)
        .unwrap();
    assert!(network
        .fetch_verified(&base, "windows-x86_64", 2, verify)
        .is_err());
    network
        .fetch_verified(&base, "windows-x86_64", 3, verify)
        .unwrap();
    assert!(worker.join().unwrap()[2].contains("if-none-match: \"good\""));
    let (other, worker) = server(vec![(304, "\"good\"", vec![]), (200, "\"new\"", bytes)]);
    assert!(network
        .fetch_verified(&other, "windows-x86_64", 4, verify)
        .is_err());
    network
        .fetch_verified(&other, "windows-x86_64", 5, verify)
        .unwrap();
    assert!(worker
        .join()
        .unwrap()
        .iter()
        .all(|request| !request.contains("if-none-match")));
}

fn object_server(
    replies: Vec<(u16, String, Vec<u8>)>,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/object", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, range, bytes) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                assert!(request.len() < 8192);
            }
            requests.push(String::from_utf8(request).unwrap().to_lowercase());
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nContent-Range: {range}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
            // Rejected headers can cause the client to close before reading the body.
            let _ = stream.write_all(&bytes);
        }
        requests
    });
    (url, worker)
}

#[test]
fn object_download_resumes_at_exact_offset_and_bounds_each_http_request() {
    let content: Vec<u8> = (0..OBJECT_CHUNK * 2 + 99)
        .map(|index| (index % 251) as u8)
        .collect();
    let start = 19;
    let mut replies = Vec::new();
    let mut offset = start;
    while offset < content.len() {
        let end = (offset + OBJECT_CHUNK as usize).min(content.len());
        replies.push((
            206,
            format!("bytes {}-{}/{}", offset, end - 1, content.len()),
            content[offset..end].to_vec(),
        ));
        offset = end;
    }
    let (url, worker) = object_server(replies);
    let mut download = ObjectDownload::new(
        Network::default().client().unwrap(),
        url,
        content.len() as u64,
        start as u64,
        || true,
        || 1_000_000_000,
    );
    let mut actual = Vec::new();
    download.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, content[start..]);
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].contains("range: bytes=19-262162"));
    assert!(requests[1].contains("range: bytes=262163-524306"));
    assert!(requests[2].contains("range: bytes=524307-524386"));
}

#[test]
fn object_download_rejects_wrong_ranges_ignored_ranges_and_truncated_bodies() {
    for (status, range, bytes, total) in [
        (206, "bytes 1-3/4", b"bad!".to_vec(), 4),
        (206, "bytes 0-3/4", b"bad".to_vec(), 4),
        (200, "", vec![0; OBJECT_CHUNK as usize], OBJECT_CHUNK + 1),
    ] {
        let (url, worker) = object_server(vec![(status, range.into(), bytes)]);
        let mut download = ObjectDownload::new(
            Network::default().client().unwrap(),
            url,
            total,
            0,
            || true,
            || 1_000_000_000,
        );
        assert!(download.read_to_end(&mut Vec::new()).is_err());
        assert_eq!(worker.join().unwrap().len(), 1);
    }
}

#[test]
fn user_action_interrupts_before_the_next_object_request() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let (url, worker) = object_server(vec![(
        206,
        "bytes 0-262143/262145".into(),
        vec![7; OBJECT_CHUNK as usize],
    )]);
    let proceed = Arc::new(AtomicBool::new(true));
    let flag = proceed.clone();
    let mut download = ObjectDownload::new(
        Network::default().client().unwrap(),
        url,
        OBJECT_CHUNK + 1,
        0,
        move || flag.load(Ordering::Acquire),
        || 1_000_000_000,
    );
    assert_eq!(download.read(&mut [0; 16]).unwrap(), 16);
    proceed.store(false, Ordering::Release);
    assert!(download.read(&mut [0; 16]).is_err());
    assert_eq!(worker.join().unwrap().len(), 1);
}
