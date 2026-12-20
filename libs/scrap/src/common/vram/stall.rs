//! A sustained decoder stall is local to this display and stream. Keep the
//! active prediction chain until a proven alternative reproduces a whole IDR.
use super::*;
use crate::dxgi::{prepare_comparison, same_picture};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::{Duration, Instant};

const STALL: Duration = Duration::from_millis(100);
const WINDOW: Duration = Duration::from_secs(10);

pub(super) struct Recovery {
    previous: Option<Instant>,
    attempts: u8,
    candidate: Option<SyncSender<(Bytes, SyncSender<Decoder>)>>,
}

fn alternative(ctx: &DecodeContext) -> Option<DecodeContext> {
    if ctx.vendor != Driver::MFX
        || ctx.hevc_i444
        || ctx.data_format != DataFormat::H265
        || ctx.luid == 0
        || ctx.device.is_some()
    {
        return None;
    }
    let driver = match ctx.driver {
        Driver::FFMPEG => Driver::MFX,
        Driver::MFX => Driver::FFMPEG,
        _ => return None,
    };
    Some(DecodeContext {
        driver,
        ..ctx.clone()
    })
}

impl Recovery {
    pub(super) fn new(ctx: &DecodeContext) -> Self {
        Self {
            previous: None,
            attempts: if alternative(ctx).is_some() { 2 } else { 0 },
            candidate: None,
        }
    }

    pub(super) fn start(&self, key: bool) -> Option<Instant> {
        (!key && self.attempts > 0 && self.candidate.is_none()).then(Instant::now)
    }

    fn repeated(&mut self, started: Instant, now: Instant) -> bool {
        now.duration_since(started) >= STALL
            && self
                .previous
                .replace(now)
                .is_some_and(|last| now.duration_since(last) <= WINDOW)
    }

    pub(super) fn observe(&mut self, ctx: &DecodeContext, started: Instant) {
        if !self.repeated(started, Instant::now()) {
            return;
        }
        self.attempts -= 1;
        self.previous = None;
        let Some(next) = alternative(ctx) else { return };
        if !VRamDecoder::available(CodecFormat::H265, Some(ctx.luid)).contains(&next) {
            self.attempts = 0;
            return;
        }
        let (tx, rx) = sync_channel::<(Bytes, SyncSender<Decoder>)>(1);
        if std::thread::Builder::new()
            .name("decoder-recovery".into())
            .spawn(move || {
                let Ok(mut device) = Decoder::new(next) else {
                    return;
                };
                if !prepare_comparison() {
                    return;
                }
                let Ok((data, reply)) = rx.recv_timeout(WINDOW) else {
                    return;
                };
                if device.decode(&data).is_ok() {
                    let _ = reply.send(device);
                }
            })
            .is_ok()
        {
            self.candidate = Some(tx);
        }
    }

    pub(super) fn submit(&mut self, key: &EncodedVideoFrame) -> Option<Receiver<Decoder>> {
        let request = self.candidate.take()?;
        if !key.key || !enable_vram_option(false) {
            return None;
        }
        let (reply, rx) = sync_channel(0);
        request.try_send((key.data.clone(), reply)).ok()?;
        Some(rx)
    }
}

pub(super) fn try_switch(
    active: &mut Decoder,
    trial: Receiver<Decoder>,
    texture: &mut ImageTexture,
) {
    // The trial runs concurrently with the normal decode. Never join a stalled
    // driver. The worker owns and releases the candidate if this wait expires.
    let Ok(next) = trial.recv_timeout(Duration::from_millis(4)) else {
        return;
    };
    let [frame] = next.frames() else { return };
    if (texture.w, texture.h) != (frame.width as usize, frame.height as usize) {
        return;
    }
    // Both decoders own completed BGRA surfaces. Compare the full image on GPU
    // and read only the per-tile flags (about 2 KiB for UHD).
    if !unsafe { same_picture(texture.texture, frame.texture) }.unwrap_or(false) {
        return;
    }
    texture.texture = frame.texture;
    log::info!(
        "switching Intel HEVC decoder to {:?} after repeated stalls",
        next.ctx.driver
    );
    *active = next;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intel() -> DecodeContext {
        DecodeContext {
            device: None,
            hevc_i444: false,
            luid: 17,
            driver: Driver::FFMPEG,
            vendor: Driver::MFX,
            data_format: DataFormat::H265,
        }
    }

    #[test]
    fn leaves_other_devices_formats_and_chroma_alone() {
        let next = alternative(&intel()).unwrap();
        assert_eq!(next.driver, Driver::MFX);
        assert_eq!(alternative(&next), Some(intel()));
        for context in [
            DecodeContext {
                vendor: Driver::NV,
                ..intel()
            },
            DecodeContext {
                data_format: DataFormat::H264,
                ..intel()
            },
            DecodeContext {
                hevc_i444: true,
                ..intel()
            },
            DecodeContext { luid: 0, ..intel() },
        ] {
            assert!(alternative(&context).is_none());
            assert!(Recovery::new(&context).start(false).is_none());
        }
    }

    #[test]
    fn isolated_stalls_and_keyframes_do_not_trigger_recovery() {
        let mut recovery = Recovery::new(&intel());
        assert!(recovery.start(true).is_none());
        let now = recovery.start(false).unwrap();
        assert!(!recovery.repeated(now, now + STALL));
        let later = now + WINDOW + STALL;
        assert!(!recovery.repeated(later, later + STALL));
        assert!(!recovery.repeated(later + STALL, later + STALL + STALL / 2));
        assert!(recovery.repeated(later + STALL, later + STALL * 2));
        recovery.attempts = 0;
        assert!(recovery.start(false).is_none());
    }

    #[test]
    #[ignore = "requires Intel D3D11VA and MFX HEVC on one adapter"]
    fn intel_hevc_equivalent_handoff() {
        let contexts = decode::available();
        let ff = contexts
            .iter()
            .find(|ctx| {
                ctx.driver == Driver::FFMPEG
                    && alternative(ctx).is_some_and(|next| contexts.contains(&next))
            })
            .unwrap();
        let mfx = alternative(ff).unwrap();
        let key = EncodedVideoFrame {
            key: true,
            data: include_bytes!("../../../../hwcodec/src/res/720p.h265")
                .as_slice()
                .into(),
            ..Default::default()
        };
        let mut active = VRamDecoder::from_device(Decoder::new(ff.clone()).unwrap());
        let mut image = ImageTexture::default();
        for ctx in [mfx, ff.clone()] {
            let mut candidate = Decoder::new(ctx.clone()).unwrap();
            assert!(candidate
                .decode_packet(&key.data, false)
                .unwrap()
                .is_empty());
            assert!(active
                .decode_to_texture(std::slice::from_ref(&key), &mut image)
                .unwrap());
            assert!(prepare_comparison());
            candidate.decode(&key.data).unwrap();
            let (tx, rx) = sync_channel(1);
            tx.send(candidate).ok().unwrap();
            try_switch(&mut active.decoder, rx, &mut image);
            assert_eq!(active.decoder.ctx, ctx);
            assert_eq!((image.w, image.h), (1280, 720));
            assert!(!image.texture.is_null());
        }
    }
}
