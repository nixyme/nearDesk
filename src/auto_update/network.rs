use neardesk_update::{Result, VerifiedRelease, MAX_MANIFEST_BYTES};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, CACHE_CONTROL, ETAG, IF_NONE_MATCH},
    StatusCode,
};
use std::{
    io::{self, Cursor, Read},
    time::{Duration, Instant},
};

const OBJECT_CHUNK: u64 = 2 * 1024 * 1024;
const ACTIVE_OBJECT_CHUNK: u64 = 256 * 1024;
const ACTIVE_BYTES_PER_SECOND: u64 = 64 * 1024;
const INITIAL_OBJECT_CHUNK: u64 = 64 * 1024;

fn next_chunk_size(bytes: u64, elapsed: Duration) -> u64 {
    // Target two seconds per request. A slow link must make durable progress inside the
    // ten-second cancellation bound. Fast idle links need fewer round trips.
    let rate = bytes as f64 / elapsed.as_secs_f64().max(0.001);
    ((rate * 2.0) as u64).clamp(16 * 1024, OBJECT_CHUNK)
}

/// Every request is bounded in size and time. Pacing happens between buffered reads, so a
/// large object does not inherit one short whole-response timeout, and UI actions can
/// interrupt it between requests. The store owns the resumable prefix and final hash.
pub(super) struct ObjectDownload {
    client: Client,
    url: String,
    size: u64,
    offset: u64,
    chunk: Cursor<Vec<u8>>,
    next_read: Instant,
    proceed: Box<dyn Fn() -> bool>,
    active: Box<dyn Fn() -> bool>,
    paced: bool,
    request_bytes: u64,
}

impl ObjectDownload {
    pub fn new(
        client: Client,
        url: String,
        size: u64,
        offset: u64,
        proceed: impl Fn() -> bool + 'static,
        active: impl Fn() -> bool + 'static,
    ) -> Self {
        Self {
            client,
            url,
            size,
            offset,
            chunk: Cursor::new(Vec::new()),
            next_read: Instant::now(),
            proceed: Box::new(proceed),
            active: Box::new(active),
            paced: false,
            request_bytes: INITIAL_OBJECT_CHUNK,
        }
    }

    fn refill(&mut self) -> Result<()> {
        self.paced = (self.active)();
        if self.paced {
            self.request_bytes = self.request_bytes.min(ACTIVE_OBJECT_CHUNK);
        }
        let started = Instant::now();
        let end = (self.offset + self.request_bytes).min(self.size) - 1;
        let response = self
            .client
            .get(&self.url)
            .header(
                reqwest::header::RANGE,
                format!("bytes={}-{}", self.offset, end),
            )
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(10))
            .send()?
            .error_for_status()?;
        let expected = end + 1 - self.offset;
        match response.status() {
            StatusCode::PARTIAL_CONTENT => {
                let range = format!("bytes {}-{}/{}", self.offset, end, self.size);
                if response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    != Some(range.as_str())
                {
                    return Err(
                        "artifact response range differs from the signed size and requested offset"
                            .into(),
                    );
                }
            }
            StatusCode::OK if self.offset == 0 && expected == self.size => (),
            _ => {
                return Err(
                    "update server must support HTTP byte ranges for large artifacts".into(),
                )
            }
        }
        if response
            .content_length()
            .is_some_and(|length| length != expected)
        {
            return Err("artifact response length differs from the requested range".into());
        }
        let bytes = self.chunk.get_mut();
        bytes.clear();
        bytes.reserve(expected as usize + 1);
        response.take(expected + 1).read_to_end(bytes)?;
        if bytes.len() as u64 != expected {
            return Err("incomplete or oversized artifact range".into());
        }
        self.request_bytes = next_chunk_size(expected, started.elapsed());
        self.chunk.set_position(0);
        Ok(())
    }
}

impl Read for ObjectDownload {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if !(self.proceed)() {
            return Err(io::Error::other(
                "update download interrupted by a user action or setting change",
            ));
        }
        if self.offset == self.size {
            return Ok(0);
        }
        if self.paced {
            std::thread::sleep(self.next_read.saturating_duration_since(Instant::now()));
        }
        if self.chunk.position() == self.chunk.get_ref().len() as u64 {
            self.refill()
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
        let limit = if self.paced { buffer.len().min(16 * 1024) } else { buffer.len() };
        let count = self.chunk.read(&mut buffer[..limit])?;
        self.offset += count as u64;
        if self.paced {
            self.next_read = Instant::now()
                + Duration::from_secs_f64(count as f64 / ACTIVE_BYTES_PER_SECOND as f64);
        }
        Ok(count)
    }
}

#[derive(Default)]
pub(super) struct Network {
    client: Option<Client>,
    cached: Option<CachedManifest>,
}

struct CachedManifest {
    base: String,
    etag: HeaderValue,
    bytes: Vec<u8>,
}

impl Network {
    pub fn client(&mut self) -> Result<Client> {
        if self.client.is_none() {
            self.client = Some(
                Client::builder()
                    .use_rustls_tls()
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(5))
                    .timeout(Duration::from_secs(60))
                    .build()?,
            );
        }
        self.client
            .as_ref()
            .cloned()
            .ok_or_else(|| "update client is unavailable".into())
    }

    pub fn fetch(&mut self, base: &str, platform: &str, now: u64) -> Result<VerifiedRelease> {
        self.fetch_verified(base, platform, now, VerifiedRelease::verify)
    }

    fn fetch_verified(
        &mut self,
        base: &str,
        platform: &str,
        now: u64,
        verify: impl Fn(&[u8], &str, u64) -> Result<VerifiedRelease>,
    ) -> Result<VerifiedRelease> {
        let parsed = url::Url::parse(base)?;
        if !matches!(parsed.scheme(), "https" | "http")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err("invalid update source".into());
        }
        let mut request = self
            .client()?
            .get(format!("{base}/manifest.json"))
            .header(CACHE_CONTROL, "no-cache")
            .timeout(Duration::from_secs(10));
        let cached = self.cached.as_ref().filter(|cached| cached.base == base);
        if let Some(cached) = cached {
            request = request.header(IF_NONE_MATCH, cached.etag.clone());
        }
        let response = request.send()?.error_for_status()?;
        if response.status() == StatusCode::NOT_MODIFIED {
            let cached = cached.ok_or("received 304 without a verified cached manifest")?;
            // A 304 cannot extend a signed release's lifetime.
            return verify(&cached.bytes, platform, now);
        }
        if response.status() != StatusCode::OK {
            return Err("unexpected manifest response status".into());
        }
        let etag = response
            .headers()
            .get(ETAG)
            .filter(|v| v.as_bytes().len() <= 512)
            .cloned();
        let mut bytes = Vec::new();
        response
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let release = verify(&bytes, platform, now)?;
        self.cached = etag.map(|etag| CachedManifest {
            base: base.into(),
            etag,
            bytes,
        });
        Ok(release)
    }
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
