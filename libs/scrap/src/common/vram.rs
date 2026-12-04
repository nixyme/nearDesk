use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{Arc, Mutex},
};

use crate::{
    codec::{enable_vram_option, EncoderApi, EncoderCfg},
    hwcodec::HwCodecConfig,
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
                // HEVC-only 4:4:4: NVENC converts the ARGB input texture to
                // YUV444 in hardware when the encoder is created with
                // yuv444=1 (chromaFormatIDC=3, RExt profile). H264 and other
                // backends ignore the flag and stay 4:2:0.
                let yuv444 = i444 && config.feature.data_format == DataFormat::H265;
                let ctx = EncodeContext {
                    f: config.feature.clone(),
                    d: DynamicContext {
                        device: Some(config.device.device),
                        width: config.width as _,
                        height: config.height as _,
                        kbitrate: bitrate as _,
                        framerate: crate::hwcodec::DEFAULT_FPS,
                        gop,
                        yuv444,
                    },
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(VRamEncoder {
                        encoder,
                        ctx,
                        format: config.feature.data_format,
                        quality: config.quality,
                        rate_hint: crate::performance::REFERENCE_FPS,
                        bitrate,
                        last_frame_len: 0,
                        same_bad_len_counter: 0,
                        static_frame: false,
                        force_idr: false,
                    }),
                    Err(_) => Err(anyhow!(format!("Failed to create encoder"))),
                }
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
        self.force_idr = self.ctx.f.driver == Driver::NV;
        self.force_idr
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

pub struct VRamDecoder {
    decoder: Decoder,
}

impl VRamDecoder {
    pub fn try_get(format: CodecFormat, luid: Option<i64>) -> Option<DecodeContext> {
        let contexts = Self::available(format, luid);
        if contexts.is_empty() {
            return None;
        }
        let prefer_ram_for_chroma = format == CodecFormat::H265
            && hbb_common::config::LocalConfig::get_option(base::config::keys::OPTION_ALLOW_D3D_RENDER)
                .is_empty()
            && crate::hwcodec::HwRamDecoder::try_get(format).is_some();
        Self::select_context(contexts, prefer_ram_for_chroma)
    }

    fn select_context(
        contexts: Vec<DecodeContext>,
        prefer_ram_for_chroma: bool,
    ) -> Option<DecodeContext> {
        if let Some(ctx) = contexts.iter().find(|ctx| ctx.hevc_i444) {
            return Some(ctx.clone());
        }
        // Keep full-chroma RAM output in automatic mode if only 4:2:0 textures were verified.
        if prefer_ram_for_chroma {
            return None;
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

    pub(crate) fn open(ctx: DecodeContext) -> Option<Self> {
        log::info!("try create vram decoder: {ctx:?}");
        match Decoder::new(ctx) {
            Ok(decoder) => Some(Self { decoder }),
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

    #[test]
    fn automatic_texture_selection_preserves_full_chroma_on_older_adapters() {
        let cached: DecodeContext = hbb_common::serde_json::from_str(
            r#"{"driver":"FFMPEG","vendor":"NV","data_format":"H265","luid":17}"#,
        ).unwrap();
        assert!(!cached.hevc_i444);
        assert!(VRamDecoder::select_context(vec![cached.clone()], true).is_none());
        assert_eq!(VRamDecoder::select_context(vec![cached.clone()], false), Some(cached.clone()));
        let proven = DecodeContext { driver: Driver::NV, hevc_i444: true, ..cached.clone() };
        assert_eq!(VRamDecoder::select_context(vec![cached, proven.clone()], true), Some(proven));
        assert!(VRamDecoder::select_context(vec![], false).is_none());
    }
}
