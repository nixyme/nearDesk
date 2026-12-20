//! Overlap device creation with receiving the first picture. The worker never
//! sees a bitstream and has no influence on codec or chroma negotiation.
use super::LoginConfigHandler;
use base::message_proto::SupportedEncoding;
use scrap::{vram::PreparedDecoder, CodecFormat};
use std::{
    sync::mpsc::{sync_channel, SyncSender},
    time::{Duration, Instant},
};

const MAX_IDLE: Duration = Duration::from_secs(2);
const HANDOFF_BUDGET: Duration = Duration::from_millis(4);
const DEVICE_BUDGET: Duration = Duration::from_millis(50);

// A small first packet can arrive before D3D device creation completes. Give
// that in-flight allocation the remainder of its ordinary 40–50 ms window.
fn remaining(elapsed: Duration) -> Duration {
    DEVICE_BUDGET.saturating_sub(elapsed).max(HANDOFF_BUDGET)
}

// The worker retains ownership until the video thread asks for this device.
// A disconnect or mismatched first frame releases it off the network loop.
pub(crate) struct Warmup {
    started: Instant,
    // Before the peer replies the device has no display or stream state.
    display: Option<usize>,
    format: CodecFormat,
    luid: Option<i64>,
    request: SyncSender<SyncSender<PreparedDecoder>>,
}

fn predict(
    preference: &str,
    encoding: &SupportedEncoding,
    unsupported: &[CodecFormat],
) -> Option<CodecFormat> {
    use CodecFormat::*;
    match preference {
        "h265" | "auto" | "" if encoding.h265 && !unsupported.contains(&H265) => Some(H265),
        "h264" | "auto" | "" if encoding.h264 && !unsupported.contains(&H264) => Some(H264),
        _ => None,
    }
}

impl Warmup {
    /// The same session worker will either use this blank device or drop it.
    /// Never allocate a decoder for a parked network connection or file transfer.
    pub(crate) fn on_dial(lc: &LoginConfigHandler) -> Option<Self> {
        if !lc.info.platform.eq_ignore_ascii_case("windows") {
            return None;
        }
        let guess = SupportedEncoding {
            h265: true,
            h264: true,
            ..Default::default()
        };
        let format = predict(
            &lc.get_option("codec-preference"),
            &guess,
            &lc.mark_unsupported,
        )?;
        Self::spawn(None, format, lc.adapter_luid.filter(|&l| l != 0))
    }

    pub(crate) fn on_login(
        pending: Option<Self>,
        lc: &LoginConfigHandler,
        display: i32,
        encoding: &SupportedEncoding,
    ) -> Option<Self> {
        let display = usize::try_from(display).ok()?;
        let luid = lc
            .adapter_luid
            .filter(|&l| l != 0 && !lc.gpu_texture_fallback.contains(display));
        let format = predict(
            &lc.get_option("codec-preference"),
            encoding,
            &lc.mark_unsupported,
        )?;
        if let Some(mut existing) = pending {
            if existing.matches(display, format, luid) && existing.started.elapsed() < MAX_IDLE {
                existing.display = Some(display);
                return Some(existing);
            }
        }
        Self::spawn(Some(display), format, luid)
    }

    fn matches(&self, display: usize, format: CodecFormat, luid: Option<i64>) -> bool {
        self.display.is_none_or(|d| d == display) && self.format == format && self.luid == luid
    }

    fn spawn(display: Option<usize>, format: CodecFormat, luid: Option<i64>) -> Option<Self> {
        if !scrap::codec::enable_hwcodec_option() {
            return None;
        }
        let started = Instant::now();
        let (request, rx) = sync_channel::<SyncSender<PreparedDecoder>>(1);
        std::thread::Builder::new()
            .name("decoder-warmup".into())
            .spawn(move || {
                super::get_hwcodec_config();
                if let Some(device) = PreparedDecoder::prepare_playback(format, luid) {
                    if let Ok(reply) = rx.recv_timeout(MAX_IDLE) {
                        let _ = reply.send(device);
                    }
                }
            })
            .ok()?;
        Some(Self {
            started,
            display,
            format,
            luid,
            request,
        })
    }

    pub(super) fn take(
        self,
        display: usize,
        format: CodecFormat,
        luid: Option<i64>,
    ) -> Option<PreparedDecoder> {
        if self.display != Some(display) || !self.matches(display, format, luid) {
            return None;
        }
        let (reply, rx) = sync_channel(0);
        self.request.send(reply).ok()?;
        rx.recv_timeout(remaining(self.started.elapsed())).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CodecFormat::*;

    #[test]
    fn a_small_first_frame_shares_the_device_creation_budget() {
        assert_eq!(remaining(Duration::ZERO), DEVICE_BUDGET);
        assert_eq!(
            remaining(Duration::from_millis(40)),
            Duration::from_millis(10)
        );
        assert_eq!(remaining(Duration::from_secs(1)), HANDOFF_BUDGET);
    }

    #[test]
    fn prediction_respects_peer_preference_and_failures() {
        let mut peer = SupportedEncoding {
            h265: true,
            h264: true,
            ..Default::default()
        };
        assert_eq!(predict("", &peer, &[]), Some(H265));
        assert_eq!(predict("auto", &peer, &[H265]), Some(H264));
        assert_eq!(predict("h264", &peer, &[]), Some(H264));
        assert_eq!(predict("h265", &peer, &[H265]), None);
        assert_eq!(predict("vp9", &peer, &[]), None);
        peer.h265 = false;
        assert_eq!(predict("h265", &peer, &[]), None);
        assert_eq!(predict("auto", &peer, &[H264]), None);
    }

    #[test]
    fn predicted_device_needs_a_confirmed_display_and_matching_output() {
        let (request, rx) = sync_channel(1);
        let mut warmup = Warmup {
            started: Instant::now(),
            display: None,
            format: H265,
            luid: None,
            request,
        };
        assert!(warmup.matches(2, H265, None));
        assert!(!warmup.matches(2, H264, None));
        assert!(!warmup.matches(2, H265, Some(9)));
        warmup.display = Some(2);
        assert!(!warmup.matches(1, H265, None));
        warmup.display = None;
        assert!(warmup.take(2, H265, None).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn wrong_display_format_or_adapter_never_requests_a_device() {
        for (display, format, luid) in [
            (1, H265, Some(9)),
            (0, VP9, Some(9)),
            (0, H265, None),
            (0, H265, Some(10)),
        ] {
            let (request, rx) = sync_channel(1);
            let warmup = Warmup {
                started: Instant::now(),
                display: Some(0),
                format: H265,
                luid: Some(9),
                request,
            };
            assert!(warmup.take(display, format, luid).is_none());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn expired_or_busy_worker_falls_back_without_joining() {
        let (request, rx) = sync_channel(1);
        let warmup = Warmup {
            started: Instant::now(),
            display: Some(0),
            format: H265,
            luid: Some(9),
            request,
        };
        drop(rx);
        assert!(warmup.take(0, H265, Some(9)).is_none());
        let (request, rx) = sync_channel(1);
        let warmup = Warmup {
            started: Instant::now() - DEVICE_BUDGET,
            display: Some(0),
            format: H265,
            luid: Some(9),
            request,
        };
        assert!(warmup.take(0, H265, Some(9)).is_none());
        assert!(rx.try_recv().is_ok());
    }
}
