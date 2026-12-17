use super::*;
use std::{io::Write, net::TcpListener, sync::mpsc, thread};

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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/object", listener.local_addr().unwrap());
    let payload: Vec<u8> = (0..5_000_000).map(|n| (n % 251) as u8).collect();
    let served = payload.clone();
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        loop {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                let mut byte = [0]; stream.read_exact(&mut byte).unwrap(); headers.push(byte[0]);
            }
            let headers = String::from_utf8(headers).unwrap().to_ascii_lowercase();
            let range = headers.lines().find_map(|l| l.strip_prefix("range: bytes=")).unwrap();
            let (start, end) = range.split_once('-').unwrap();
            let start: usize = start.parse().unwrap(); let end: usize = end.parse().unwrap();
            tx.send((start, end)).unwrap();
            write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", start, end, served.len(), end + 1 - start).unwrap();
            stream.write_all(&served[start..=end]).unwrap();
            if end + 1 == served.len() { break; }
        }
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let mut download = ObjectDownload::new(client, url, payload.len() as u64, 1234, || true, || false);
    let mut received = Vec::new(); download.read_to_end(&mut received).unwrap(); server.join().unwrap();
    assert_eq!(received, payload[1234..]);
    let ranges: Vec<_> = rx.into_iter().collect();
    assert_eq!(ranges[0], (1234, 1234 + 65536 - 1));
    assert!(ranges.windows(2).all(|w| w[0].1 + 1 == w[1].0));
    assert!(ranges.iter().all(|(a, b)| b + 1 - a <= OBJECT_CHUNK as usize));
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
            || false,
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
        format!("bytes 0-{}/{}", INITIAL_OBJECT_CHUNK - 1, OBJECT_CHUNK + 1),
        vec![7; INITIAL_OBJECT_CHUNK as usize],
    )]);
    let proceed = Arc::new(AtomicBool::new(true));
    let flag = proceed.clone();
    let mut download = ObjectDownload::new(
        Network::default().client().unwrap(),
        url,
        OBJECT_CHUNK + 1,
        0,
        move || flag.load(Ordering::Acquire),
        || false,
    );
    assert_eq!(download.read(&mut [0; 16]).unwrap(), 16);
    proceed.store(false, Ordering::Release);
    assert!(download.read(&mut [0; 16]).is_err());
    assert_eq!(worker.join().unwrap().len(), 1);
}

#[test]
fn download_adapts_to_slow_links_without_reducing_fast_link_limit() {
    assert_eq!(next_chunk_size(65536, Duration::from_secs(8)), 16384);
    assert_eq!(next_chunk_size(65536, Duration::from_secs(2)), 65536);
    assert_eq!(next_chunk_size(65536, Duration::from_millis(10)), OBJECT_CHUNK);
}

#[test]
fn activity_limits_the_next_range_even_after_a_fast_idle_download() {
    let (url, worker) = object_server(vec![(
        206,
        format!("bytes 0-{}/{}", ACTIVE_OBJECT_CHUNK - 1, OBJECT_CHUNK),
        vec![7; ACTIVE_OBJECT_CHUNK as usize],
    )]);
    let mut download = ObjectDownload::new(
        Client::builder().no_proxy().build().unwrap(), url, OBJECT_CHUNK, 0, || true, || true,
    );
    download.request_bytes = OBJECT_CHUNK;
    assert_eq!(download.read(&mut [0; 65536]).unwrap(), 16384);
    assert!(worker.join().unwrap()[0].contains("range: bytes=0-262143"));
}
