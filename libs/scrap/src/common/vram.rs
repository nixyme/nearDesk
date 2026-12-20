use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{Arc, Mutex},
};

use crate::{
    codec::{enable_vram_option, EncoderApi, EncoderCfg},
    hwcodec::{HwCodecConfig, HwRamDecoder},
    AdapterDevice, CodecFormat, EncodeInput, EncodeYuvFormat, ImageTexture, Pixfmt,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log, ResultType,
};
use hwcodec::{
    common::{DataFormat, Driver, MAX_GOP},
    vram::{
        decode::{self, DecodeFrame, Decoder},
        encode::{self, EncodeFrame, Encoder},
        Available, DecodeContext, DynamicContext, EncodeContext, FeatureContext,
    },
};

// https://www.reddit.com/r/buildapc/comments/d2m4ny/two_graphics_cards_two_monitors/
// https://www.reddit.com/r/techsupport/comments/t2v9u6/dual_monitor_setup_with_dual_gpu/
// https://cybersided.com/two-monitors-two-gpus/
// https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-getadapterluid#remarks
lazy_static::lazy_static! {
    static ref ENOCDE_NOT_USE: Arc<Mutex<HashMap<String, bool>>> = Default::default();
    static ref FALLBACK_GDI_DISPLAYS: Arc<Mutex<HashSet<String>>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct VRamEncoderConfig {
    pub device: AdapterDevice,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub feature: FeatureContext,
    pub keyframe_interval: Option<usize>,
}

pub struct VRamEncoder {
    encoder: Encoder,
    pub format: DataFormat,
    ctx: EncodeContext,
    quality: f32,
    rate_hint: u32,
    bitrate: u32,
    last_frame_len: usize,
    same_bad_len_counter: usize,
    static_frame: bool,
    force_idr: bool,
}

// FFmpeg can pass the small device probe yet reject the desktop's actual
// dimensions or rate. Retry only a proven native front end for that adapter.
fn open_texture_encoder<T>(
    mut ctx: EncodeContext,
    adapter: AdapterDevice,
    available: impl FnOnce(CodecFormat) -> Vec<FeatureContext>,
    mut open: impl FnMut(EncodeContext) -> Result<T, ()>,
) -> Result<T, ()> {
    if ctx.d.yuv444 && (ctx.f.data_format != DataFormat::H265
        || ctx.f.driver != Driver::NV || ctx.f.vendor != Driver::NV)
    {
        return Err(());
    }
    if let Ok(encoder) = open(ctx.clone()) {
        return Ok(encoder);
    }
    if ctx.f.driver != Driver::FFMPEG || ctx.f.vendor != Driver::NV
        || adapter.vendor_id != 0x10de || adapter.luid != ctx.f.luid
        || adapter.device.is_null() || ctx.d.device != Some(adapter.device)
    {
        return Err(());
    }
    let format = match ctx.f.data_format {
        DataFormat::H264 => CodecFormat::H264,
        DataFormat::H265 => CodecFormat::H265,
        _ => return Err(()),
    };
    ctx.f.driver = Driver::NV;
    if !available(format).contains(&ctx.f) {
        return Err(());
    }
    let encoder = open(ctx)?;
    log::info!("FFmpeg NVENC initialization failed, using native NVENC for {format:?}");
    Ok(encoder)
}

impl EncoderApi for VRamEncoder {
    fn new(cfg: EncoderCfg, i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            EncoderCfg::VRAM(config) => {
                let bitrate = Self::bitrate(
                    config.feature.data_format,
                    config.width,
                    config.height,
                    config.quality,
                );
                let gop = config.keyframe_interval.unwrap_or(MAX_GOP as _) as i32;
                let ctx = EncodeContext {
                    f: config.feature,
                    d: DynamicContext {
                        device: Some(config.device.device),
                        width: config.width as _,
                        height: config.height as _,
                        kbitrate: bitrate as _,
                        framerate: crate::hwcodec::DEFAULT_FPS,
                        gop,
                        yuv444: i444,
                    },
                };
                let encoder = open_texture_encoder(ctx, config.device, Self::available, Encoder::new)
                    .map_err(|_| anyhow!("Failed to create encoder"))?;
                Ok(VRamEncoder {
                    ctx: encoder.ctx.clone(),
                    format: encoder.ctx.f.data_format,
                    encoder,
                    quality: config.quality,
                    rate_hint: crate::performance::REFERENCE_FPS,
                    bitrate,
                    last_frame_len: 0,
                    same_bad_len_counter: 0,
                    static_frame: false,
                    force_idr: false,
                })
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(
        &mut self,
        frame: EncodeInput,
        ms: i64,
    ) -> ResultType<base::message_proto::VideoFrame> {
        let (texture, rotation) = frame.texture()?;
        if rotation != 0 {
            // to-do: support rotation
            // Both the encoder and display(w,h) information need to be changed.
            bail!("rotation not supported");
        }
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        let packets = if std::mem::take(&mut self.force_idr) {
            let packets = self.encoder
                .encode_idr(texture, ms)
                .map_err(|_| anyhow!(crate::codec::ENCODE_REFRESH_FAILED))?;
            std::mem::take(packets)
        } else {
            self.encode(texture, ms).with_context(|| "Failed to encode")?
        };
        for frame in packets {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if frames.len() > 0 {
            // This kind of problem is occurred after a period of time when using AMD encoding,
            // the encoding length is fixed at about 40, and the picture is still
            const MIN_BAD_LEN: usize = 100;
            const MAX_BAD_COUNTER: usize = 30;
            let this_frame_len = frames[0].data.len();
            if self.static_frame {
                // A tiny repeated packet is expected once refinement converges.
                self.same_bad_len_counter = 0;
            } else if this_frame_len < MIN_BAD_LEN && this_frame_len == self.last_frame_len {
                self.same_bad_len_counter += 1;
                if self.same_bad_len_counter >= MAX_BAD_COUNTER {
                    log::info!(
                        "{} times encoding len is {}, switch",
                        self.same_bad_len_counter,
                        self.last_frame_len
                    );
                    bail!(crate::codec::ENCODE_NEED_SWITCH);
                }
            } else {
                self.same_bad_len_counter = 0;
            }
            self.last_frame_len = this_frame_len;
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                _ => bail!("{:?} not supported", self.format),
            }
            Ok(vf)
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn request_keyframe(&mut self) -> bool {
        if self.ctx.f.driver == Driver::FFMPEG && self.ctx.f.vendor == Driver::AMF {
            return false;
        }
        self.force_idr = true;
        true
    }

    fn yuvfmt(&self) -> EncodeYuvFormat {
        // useless
        EncodeYuvFormat {
            pixfmt: Pixfmt::BGRA,
            w: self.ctx.d.width as _,
            h: self.ctx.d.height as _,
            stride: Vec::new(),
            u: 0,
            v: 0,
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        true
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let base = Self::bitrate(
            self.ctx.f.data_format,
            self.ctx.d.width as _,
            self.ctx.d.height as _,
            ratio,
        );
        let bitrate = crate::performance::bitrate_at_rate(base, self.rate_hint);
        if bitrate > 0 {
            self.encoder
                .set_bitrate(bitrate as _)
                .map_err(|e| anyhow!("VRAM bitrate update failed: {e}"))?;
            self.bitrate = bitrate;
            self.quality = ratio;
        }
        Ok(())
    }

    fn set_rate_hint(&mut self, fps: u32) -> ResultType<()> {
        let fps = fps
            .max(crate::performance::REFERENCE_FPS)
            .min(i32::MAX as u32);
        // Scale the bitrate only after the driver accepts the matching budget
        // rate. Otherwise the unchanged nominal rate already preserves bits/frame.
        if let Err(err) = self.encoder.set_framerate(fps as i32) {
            log::debug!("VRAM rate hint unsupported: {err}");
            return Ok(());
        }
        self.rate_hint = fps;
        self.set_quality(self.quality)
    }

    fn set_static_frame(&mut self, is_static: bool) {
        self.static_frame = is_static;
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        true
    }

    fn latency_free(&self) -> bool {
        true
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        HwCodecConfig::clear(true, true);
    }
}

impl VRamEncoder {
    pub fn try_get(device: &AdapterDevice, format: CodecFormat) -> Option<FeatureContext> {
        Self::try_get_ex(device, format, false)
    }

    /// Whether any adapter exposes a native-NV H265 encode feature — the only
    /// backend carrying the yuv444 knob (task 07 A5). The negotiation gate
    /// uses this to promise HEVC 4:4:4 only where it can actually be encoded;
    /// otherwise VP9 4:4:4 takes over without codec oscillation.
    pub fn has_nv_native_h265() -> bool {
        Self::available(CodecFormat::H265)
            .iter()
            .any(|c| c.driver == Driver::NV)
    }

    /// `i444` set means the session negotiated HEVC 4:4:4: only the native NV
    /// backend carries the yuv444 knob (task 07 A5), so prefer it and decline
    /// VRAM entirely when this adapter has no NV feature — the composition
    /// then falls through to VP9 4:4:4 instead of silently encoding 4:2:0
    /// under an "i444" log line.
    pub fn try_get_ex(
        device: &AdapterDevice,
        format: CodecFormat,
        i444: bool,
    ) -> Option<FeatureContext> {
        let v: Vec<_> = Self::available(format)
            .drain(..)
            .filter(|e| e.luid == device.luid)
            .collect();
        if i444 && format == CodecFormat::H265 {
            return v.iter().find(|c| c.driver == Driver::NV).cloned();
        }
        if v.len() > 0 {
            // prefer ffmpeg
            if let Some(ctx) = v.iter().find(|c| c.driver == Driver::FFMPEG) {
                return Some(ctx.clone());
            }
            Some(v[0].clone())
        } else {
            None
        }
    }

    pub fn available(format: CodecFormat) -> Vec<FeatureContext> {
        let fallbacks = FALLBACK_GDI_DISPLAYS.lock().unwrap().clone();
        if !fallbacks.is_empty() {
            log::info!("fallback gdi displays not empty: {fallbacks:?}");
            return vec![];
        }
        let not_use = ENOCDE_NOT_USE.lock().unwrap().clone();
        if not_use.values().any(|not_use| *not_use) {
            log::info!("currently not use vram encoders: {not_use:?}");
            return vec![];
        }
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            _ => return vec![],
        };
        let v: Vec<_> = crate::hwcodec::HwCodecConfig::get()
            .vram_encode
            .drain(..)
            .filter(|c| c.data_format == data_format)
            .collect();
        if crate::hwcodec::HwRamEncoder::try_get(format).is_some() {
            // has fallback, no need to require all adapters support
            v
        } else {
            let Ok(displays) = crate::Display::all() else {
                log::error!("failed to get displays");
                return vec![];
            };
            if displays.is_empty() {
                log::error!("no display found");
                return vec![];
            }
            let luids = displays
                .iter()
                .map(|d| d.adapter_luid())
                .collect::<Vec<_>>();
            if luids
                .iter()
                .all(|luid| v.iter().any(|f| Some(f.luid) == *luid))
            {
                v
            } else {
                log::info!("not all adapters support {data_format:?}, luids = {luids:?}");
                vec![]
            }
        }
    }

    pub fn encode(&mut self, texture: *mut c_void, ms: i64) -> ResultType<Vec<EncodeFrame>> {
        match self.encoder.encode(texture, ms) {
            Ok(v) => {
                let mut data = Vec::<EncodeFrame>::new();
                data.append(v);
                Ok(data)
            }
            Err(_) => Ok(Vec::<EncodeFrame>::new()),
        }
    }

    pub fn bitrate(fmt: DataFormat, width: usize, height: usize, ratio: f32) -> u32 {
        crate::hwcodec::HwRamEncoder::calc_bitrate(width, height, ratio, fmt == DataFormat::H264)
    }

    pub fn set_not_use(video_service_name: String, not_use: bool) {
        log::info!("set {video_service_name} not use vram encode to {not_use}");
        ENOCDE_NOT_USE
            .lock()
            .unwrap()
            .insert(video_service_name, not_use);
    }

    pub fn set_fallback_gdi(video_service_name: String, fallback: bool) {
        if fallback {
            FALLBACK_GDI_DISPLAYS
                .lock()
                .unwrap()
                .insert(video_service_name);
        } else {
            FALLBACK_GDI_DISPLAYS
                .lock()
                .unwrap()
                .remove(&video_service_name);
        }
    }
}

/// Owns a fresh device. No stream data can be submitted before adoption.
pub struct PreparedDecoder(PreparedDevice);

enum PreparedDevice {
    Texture(Decoder),
    #[cfg(windows)]
    Ram { luid: Option<i64>, signature: u64, decoder: Box<HwRamDecoder> },
}

impl PreparedDecoder {
    fn texture(ctx: DecodeContext) -> Option<Self> {
        // A speculative allocation failure must never invalidate the hardware cache.
        Decoder::new(ctx).ok().map(|decoder| Self(PreparedDevice::Texture(decoder)))
    }

    /// Match the normal playback preference. If a texture device was selected
    /// but failed to open, let the normal first-frame path retry it.
    pub fn prepare_playback(format: CodecFormat, luid: Option<i64>) -> Option<Self> {
        if enable_vram_option(false) {
            if let Some(ctx) = VRamDecoder::try_get(format, luid) {
                return Self::texture(ctx);
            }
        }
        #[cfg(windows)]
        {
            let (signature, info) = HwRamDecoder::hardware(format)?;
            let decoder = Box::new(HwRamDecoder::prepare(info)?);
            Some(Self(PreparedDevice::Ram { luid, signature, decoder }))
        }
        #[cfg(not(windows))]
        None
    }

    /// Recheck capabilities and mode at handoff. A newly available texture
    /// path always wins, including when the worker prepared a RAM device.
    pub(crate) fn open_or_reuse(
        format: CodecFormat,
        luid: Option<i64>,
        prepared: Option<Self>,
    ) -> (Option<VRamDecoder>, Option<HwRamDecoder>) {
        if enable_vram_option(false) {
            if let Some(ctx) = VRamDecoder::try_get(format, luid) {
                if let Some(Self(PreparedDevice::Texture(decoder))) = prepared {
                    if decoder.ctx == ctx {
                        log::info!("using prepared texture decoder for {format:?}");
                        return (Some(VRamDecoder::from_device(decoder)), None);
                    }
                }
                return (VRamDecoder::open(ctx), None);
            }
        }
        #[cfg(windows)]
        if let Some(candidate) = prepared {
            if let Some(decoder) = candidate.take_ram(luid, || HwRamDecoder::hardware(format)) {
                log::info!("using prepared RAM decoder for {format:?}");
                return (None, Some(decoder));
            }
        }
        (None, None)
    }

    #[cfg(windows)]
    fn take_ram(
        self,
        luid: Option<i64>,
        current: impl FnOnce() -> Option<(u64, hwcodec::ffmpeg_ram::CodecInfo)>,
    ) -> Option<HwRamDecoder> {
        let PreparedDevice::Ram { luid: original, signature, decoder } = self.0 else { return None };
        if original != luid { return None; }
        let (gpu, info) = current()?;
        (signature == gpu && decoder.info == info).then_some(*decoder)
    }
}

#[cfg(dxgi)]
mod stall;

pub struct VRamDecoder {
    decoder: Decoder,
    #[cfg(dxgi)]
    recovery: stall::Recovery,
}

impl VRamDecoder {
    pub fn try_get(format: CodecFormat, luid: Option<i64>) -> Option<DecodeContext> {
        Self::select_context(Self::available(format, luid))
    }

    fn select_context(contexts: Vec<DecodeContext>) -> Option<DecodeContext> {
        if let Some(ctx) = contexts.iter().find(|ctx| ctx.hevc_i444) {
            return Some(ctx.clone());
        }
        contexts.iter()
            .find(|ctx| ctx.driver == Driver::FFMPEG)
            .or_else(|| contexts.first())
            .cloned()
    }

    pub fn available(format: CodecFormat, luid: Option<i64>) -> Vec<DecodeContext> {
        let luid = luid.unwrap_or_default();
        if luid == 0 {
            return vec![];
        }
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            _ => return vec![],
        };
        crate::hwcodec::HwCodecConfig::get()
            .vram_decode
            .drain(..)
            .filter(|c| c.data_format == data_format && c.luid == luid)
            .collect()
    }

    pub fn possible_available_without_check() -> (bool, bool) {
        if !enable_vram_option(false) {
            return (false, false);
        }
        let v = crate::hwcodec::HwCodecConfig::get().vram_decode;
        (
            v.iter().any(|d| d.data_format == DataFormat::H264),
            v.iter().any(|d| d.data_format == DataFormat::H265),
        )
    }

    pub fn new(format: CodecFormat, luid: Option<i64>) -> ResultType<Self> {
        Self::try_get(format, luid).and_then(Self::open)
            .with_context(|| format!("Failed to open texture decoder for {format:?}"))
    }

    fn from_device(decoder: Decoder) -> Self {
        Self {
            #[cfg(dxgi)]
            recovery: stall::Recovery::new(&decoder.ctx),
            decoder,
        }
    }

    pub(crate) fn open(ctx: DecodeContext) -> Option<Self> {
        log::info!("try create vram decoder: {ctx:?}");
        match Decoder::new(ctx) {
            Ok(decoder) => Some(Self::from_device(decoder)),
            Err(()) => {
                log::warn!("failed to open the probed texture decoder");
                HwCodecConfig::clear(true, false);
                None
            }
        }
    }

    pub fn output_i444(&self) -> bool {
        self.decoder.output_i444()
    }

    pub(crate) fn decode_to_texture(
        &mut self,
        packets: &[EncodedVideoFrame],
        texture: &mut ImageTexture,
    ) -> ResultType<bool> {
        let mut drawn = false;
        for (index, packet) in packets.iter().enumerate() {
            let output = index + 1 == packets.len();
            #[cfg(dxgi)]
            let start = self.recovery.start(packet.key);
            #[cfg(dxgi)]
            let trial = if output && packet.key { self.recovery.submit(packet) } else { None };
            let frames = self
                .decoder
                .decode_packet(&packet.data, output)
                .map_err(|error| anyhow!(error))?;
            if let Some(frame) = frames.last() {
                *texture = ImageTexture {
                    texture: frame.texture,
                    w: frame.width as _,
                    h: frame.height as _,
                };
                drawn = true;
            }
            #[cfg(dxgi)]
            if let Some(start) = start {
                self.recovery.observe(&self.decoder.ctx, start);
            } else if let Some(trial) = trial.filter(|_| drawn) {
                stall::try_switch(&mut self.decoder, trial, texture);
            }
        }
        Ok(drawn)
    }

    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<VRamDecoderImage<'a>>> {
        match self.decoder.decode(data) {
            Ok(v) => Ok(v.iter().map(|f| VRamDecoderImage { frame: f }).collect()),
            Err(e) => Err(anyhow!(e)),
        }
    }
}

pub struct VRamDecoderImage<'a> {
    pub frame: &'a DecodeFrame,
}

impl VRamDecoderImage<'_> {}

pub(crate) fn check_available_vram() -> (Vec<FeatureContext>, Vec<DecodeContext>, String) {
    let d = DynamicContext {
        device: None,
        width: 1280,
        height: 720,
        kbitrate: 5000,
        framerate: 60,
        gop: MAX_GOP as _,
        yuv444: false,
    };
    let encoders = encode::available(d);
    let decoders = decode::available();
    let available = Available {
        e: encoders.clone(),
        d: decoders.clone(),
    };
    (
        encoders,
        decoders,
        available.serialize().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn speculative_playback_rejects_software_without_touching_global_settings() {
        fn require_send<T: Send>() {}
        require_send::<PreparedDecoder>();
        let soft = hwcodec::ffmpeg_ram::CodecInfo::soft();
        assert!(HwRamDecoder::prepare(soft.h264.unwrap()).is_none());
        assert!(HwRamDecoder::prepare(soft.h265.unwrap()).is_none());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Windows D3D11VA H.264 and HEVC playback"]
    fn prepared_ram_handoff_preserves_pixels_and_chroma() {
        use crate::{ImageFormat, ImageRgb};
        use hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
        use hwcodec::ffmpeg_ram::CodecInfo;
        let soft = CodecInfo::soft();
        let avc = include_bytes!("../../../hwcodec/src/res/720p.h264").as_slice();
        let hevc = include_bytes!("../../../hwcodec/src/res/720p.h265").as_slice();
        let full = include_bytes!("../../../hwcodec/src/res/full-chroma-96x64.h265").as_slice();
        for (mut info, packets) in [
            (soft.h264.unwrap(), vec![avc]),
            (soft.h265.unwrap(), vec![hevc, full, hevc]),
        ] {
            info.hwdevice = AV_HWDEVICE_TYPE_D3D11VA;
            // Compare independent sessions. A second live hardware device
            // needlessly competes with the first one for driver resources.
            let decode = |mut decoder: HwRamDecoder| {
                packets.iter().map(|packet| {
                    let mut rgb = ImageRgb::new(ImageFormat::ABGR, 1);
                    let mut chroma = None;
                    let drawn = decoder.decode_to_rgb(packet, &mut rgb, &mut Vec::new(), &mut chroma).ok()?;
                    (drawn && !rgb.raw.is_empty()).then_some((rgb, chroma))
                }).collect::<Option<Vec<_>>>()
            };
            let mut alternate = false;
            let reference = HwRamDecoder::prepare(info.clone()).and_then(decode).unwrap_or_else(|| {
                eprintln!("{:?} default device failed, checking an alternate D3D11VA adapter", info.format);
                alternate = true;
                decode(HwRamDecoder::alternate(info.clone()).unwrap()).unwrap()
            });
            let prepare = || {
                let selected = info.clone();
                std::thread::spawn(move || PreparedDecoder(PreparedDevice::Ram {
                    luid: None,
                    signature: 12,
                    decoder: Box::new(if alternate {
                        HwRamDecoder::alternate(selected)
                    } else {
                        HwRamDecoder::prepare(selected)
                    }.unwrap()),
                })).join().unwrap()
            };
            let warm = prepare().take_ram(None, || Some((12, info.clone()))).unwrap();
            for ((got, actual), (expected, wanted)) in decode(warm).unwrap().into_iter().zip(reference) {
                assert_eq!((got.w, got.h, actual), (expected.w, expected.h, wanted));
                assert!(got.raw == expected.raw, "prepared decoder changed pixels");
            }
            assert!(prepare().take_ram(Some(17), || panic!("wrong adapter")).is_none());
            assert!(prepare().take_ram(None, || None).is_none());
            assert!(prepare().take_ram(None, || Some((13, info.clone()))).is_none());
            assert!(prepare().take_ram(None, || Some((12, CodecInfo::default()))).is_none());
        }
    }

    fn nvenc_context(data_format: DataFormat) -> (EncodeContext, AdapterDevice) {
        let adapter = AdapterDevice {
            device: std::ptr::NonNull::<u8>::dangling().as_ptr().cast(),
            vendor_id: 0x10de,
            luid: 17,
        };
        let ctx = EncodeContext {
            f: FeatureContext { driver: Driver::FFMPEG, vendor: Driver::NV, luid: adapter.luid, data_format },
            d: DynamicContext {
                device: Some(adapter.device), width: 3840, height: 2160,
                kbitrate: 2850, framerate: 60, gop: MAX_GOP as _, yuv444: false,
            },
        };
        (ctx, adapter)
    }

    #[test]
    fn nvenc_retry_preserves_device_format_rate_and_chroma_once() {
        for (data, format) in [(DataFormat::H264, CodecFormat::H264), (DataFormat::H265, CodecFormat::H265)] {
            let (ctx, adapter) = nvenc_context(data);
            let mut native = ctx.clone();
            native.f.driver = Driver::NV;
            for success in [false, true] {
                let mut attempts = Vec::new();
                let result = open_texture_encoder(ctx.clone(), adapter, |requested| {
                    assert_eq!(requested, format);
                    vec![native.f.clone(), native.f.clone()]
                }, |candidate| {
                    attempts.push(candidate.clone());
                    if success && candidate.f.driver == Driver::NV { Ok(candidate) } else { Err(()) }
                });
                assert_eq!(attempts, [ctx.clone(), native.clone()]);
                assert_eq!(result.ok(), success.then_some(native.clone()));
            }
        }
    }

    #[test]
    fn nvenc_retry_requires_matching_probe_and_only_follows_ffmpeg_nv_failure() {
        let (ctx, adapter) = nvenc_context(DataFormat::H265);
        let native = FeatureContext { driver: Driver::NV, ..ctx.f.clone() };
        for candidate in [
            FeatureContext { luid: 18, ..native.clone() },
            FeatureContext { data_format: DataFormat::H264, ..native.clone() },
            FeatureContext { vendor: Driver::MFX, ..native.clone() },
            ctx.f.clone(),
        ] {
            let mut attempts = 0;
            let result = open_texture_encoder(ctx.clone(), adapter, |_| vec![candidate], |_| {
                attempts += 1;
                Err::<(), _>(())
            });
            assert!(result.is_err());
            assert_eq!(attempts, 1);
        }
        let no_lookup = |_| -> Vec<FeatureContext> { panic!("unexpected fallback") };
        assert_eq!(open_texture_encoder(ctx.clone(), adapter, no_lookup, Ok), Ok(ctx.clone()));
        let fail = |_| Err::<(), _>(());
        assert!(open_texture_encoder(ctx.clone(), AdapterDevice { luid: 18, ..adapter }, no_lookup, fail).is_err());
        let mut intel = ctx.clone();
        intel.f.vendor = Driver::MFX;
        assert!(open_texture_encoder(intel, adapter, no_lookup, fail).is_err());
        let mut full = ctx;
        full.d.yuv444 = true;
        let no_open = |_| -> Result<(), ()> { panic!("4:2:0 backend cannot accept 4:4:4") };
        assert!(open_texture_encoder::<()>(full.clone(), adapter, no_lookup, no_open).is_err());
        full.f = native;
        assert_eq!(open_texture_encoder(full.clone(), adapter, no_lookup, Ok), Ok(full.clone()));
        assert!(open_texture_encoder(full.clone(), adapter, no_lookup, fail).is_err());
        full.f.data_format = DataFormat::H264;
        assert!(open_texture_encoder::<()>(full, adapter, no_lookup, no_open).is_err());
    }

    #[test]
    fn texture_selection_uses_proven_chroma_or_keeps_subsampled_playback_on_gpu() {
        let cached: DecodeContext = hbb_common::serde_json::from_str(
            r#"{"driver":"FFMPEG","vendor":"NV","data_format":"H265","luid":17}"#,
        ).unwrap();
        assert!(!cached.hevc_i444);
        assert_eq!(VRamDecoder::select_context(vec![cached.clone()]), Some(cached.clone()));
        let proven = DecodeContext { driver: Driver::NV, hevc_i444: true, ..cached.clone() };
        assert_eq!(VRamDecoder::select_context(vec![cached, proven.clone()]), Some(proven));
        assert!(VRamDecoder::select_context(vec![]).is_none());
    }
}
