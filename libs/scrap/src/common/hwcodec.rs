use crate::{
    codec::{base_bitrate_hw, codec_thread_num, enable_hwcodec_option, EncoderApi, EncoderCfg},
    convert::*,
    CodecFormat, EncodeInput, ImageFormat, ImageRgb, Pixfmt, HW_STRIDE_ALIGN,
};
use base::message_proto::{Chroma, EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log,
    serde_derive::{Deserialize, Serialize},
    serde_json, ResultType,
};
use hwcodec::{
    common::{
        DataFormat, HwcodecErrno,
        Quality::{self, *},
        RateControl::{self, *},
    },
    ffmpeg::AVPixelFormat,
    ffmpeg_ram::{
        decode::{DecodeContext, DecodeFrame, Decoder},
        encode::{EncodeContext, EncodeFrame, Encoder},
        ffmpeg_linesize_offset_length, CodecInfo,
    },
};

const DEFAULT_PIXFMT: AVPixelFormat = AVPixelFormat::AV_PIX_FMT_NV12;
// Nominal rate-control reference; capture is never paced by this value.
pub const DEFAULT_FPS: i32 = crate::performance::REFERENCE_FPS as i32;
const DEFAULT_GOP: i32 = i32::MAX;
const DEFAULT_HW_QUALITY: Quality = Quality_Default;
pub const ERR_HEVC_POC: i32 = HwcodecErrno::HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC as i32;

crate::generate_call_macro!(call_yuv, false);

#[cfg(windows)]
mod nv12;
#[cfg(windows)]
mod i444;

#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref CONFIG: std::sync::Arc<std::sync::Mutex<Option<HwCodecConfig>>> = Default::default();
    static ref CONFIG_SET_BY_IPC: std::sync::Arc<std::sync::Mutex<bool>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct HwRamEncoderConfig {
    pub name: String,
    pub mc_name: Option<String>,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub keyframe_interval: Option<usize>,
}

pub struct HwRamEncoder {
    encoder: Encoder,
    force_idr: bool,
    pub format: DataFormat,
    pub pixfmt: AVPixelFormat,
    bitrate: u32, //kbs
    config: HwRamEncoderConfig,
}

impl EncoderApi for HwRamEncoder {
    fn new(cfg: EncoderCfg, _i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            EncoderCfg::HWRAM(config) => {
                let rc = Self::rate_control(&config);
                let mut bitrate =
                    Self::bitrate(&config.name, config.width, config.height, config.quality);
                bitrate = Self::check_bitrate_range(&config, bitrate);
                let gop = config.keyframe_interval.unwrap_or(DEFAULT_GOP as _) as i32;
                let ctx = EncodeContext {
                    name: config.name.clone(),
                    mc_name: config.mc_name.clone(),
                    width: config.width as _,
                    height: config.height as _,
                    pixfmt: DEFAULT_PIXFMT,
                    align: HW_STRIDE_ALIGN as _,
                    kbs: bitrate as i32,
                    fps: DEFAULT_FPS,
                    gop,
                    quality: DEFAULT_HW_QUALITY,
                    rc,
                    q: -1,
                    thread_count: codec_thread_num(16) as _, // ffmpeg's thread_count is used for cpu
                };
                let format = match Encoder::format_from_name(config.name.clone()) {
                    Ok(format) => format,
                    Err(_) => {
                        return Err(anyhow!(format!(
                            "failed to get format from name:{}",
                            config.name
                        )))
                    }
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(HwRamEncoder {
                        encoder,
                        force_idr: false,
                        format,
                        pixfmt: ctx.pixfmt,
                        bitrate,
                        config,
                    }),
                    Err(_) => Err(anyhow!(format!("Failed to create encoder"))),
                }
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        for frame in self.encode(input.yuv()?, ms)? {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if frames.len() > 0 {
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                _ => bail!("unsupported format: {:?}", self.format),
            }
            Ok(vf)
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn request_keyframe(&mut self) -> bool {
        if self.config.name.ends_with("_amf") {
            return false;
        }
        self.force_idr = true;
        true
    }

    fn yuvfmt(&self) -> crate::EncodeYuvFormat {
        let pixfmt = if self.pixfmt == AVPixelFormat::AV_PIX_FMT_NV12 {
            Pixfmt::NV12
        } else {
            Pixfmt::I420
        };
        let stride = self
            .encoder
            .linesize
            .clone()
            .drain(..)
            .map(|i| i as usize)
            .collect();
        crate::EncodeYuvFormat {
            pixfmt,
            w: self.encoder.ctx.width as _,
            h: self.encoder.ctx.height as _,
            stride,
            u: self.encoder.offset[0] as _,
            v: if pixfmt == Pixfmt::NV12 {
                0
            } else {
                self.encoder.offset[1] as _
            },
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let mut bitrate = Self::bitrate(
            &self.config.name,
            self.config.width,
            self.config.height,
            ratio,
        );
        if bitrate > 0 {
            bitrate = Self::check_bitrate_range(&self.config, bitrate);
            self.encoder
                .set_bitrate(bitrate as _)
                .map_err(|_| anyhow!("hardware bitrate update failed"))?;
            self.bitrate = bitrate;
        }
        self.config.quality = ratio;
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        ["vaapi"].iter().all(|&x| !self.config.name.contains(x))
    }

    fn latency_free(&self) -> bool {
        ["mediacodec", "videotoolbox"]
            .iter()
            .all(|&x| !self.config.name.contains(x))
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        HwCodecConfig::clear(false, true);
    }
}

impl HwRamEncoder {
    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        let mut info = None;
        let best = CodecInfo::prioritized(HwCodecConfig::get().ram_encode);
        match format {
            CodecFormat::H264 => {
                if let Some(v) = best.h264 {
                    info = Some(v);
                }
            }
            CodecFormat::H265 => {
                if let Some(v) = best.h265 {
                    info = Some(v);
                }
            }
            _ => {}
        }
        info
    }

    pub fn encode(&mut self, yuv: &[u8], ms: i64) -> ResultType<Vec<EncodeFrame>> {
        let force_idr = std::mem::take(&mut self.force_idr);
        match self.encoder.encode_frame(yuv, ms, force_idr) {
            Ok(v) => {
                let mut data = Vec::<EncodeFrame>::new();
                data.append(v);
                Ok(data)
            }
            Err(_) if force_idr => bail!(crate::codec::ENCODE_REFRESH_FAILED),
            Err(_) => Ok(Vec::<EncodeFrame>::new()),
        }
    }

    fn rate_control(_config: &HwRamEncoderConfig) -> RateControl {
        #[cfg(target_os = "android")]
        if _config.name.contains("mediacodec") {
            return RC_VBR;
        }
        RC_CBR
    }

    pub fn bitrate(name: &str, width: usize, height: usize, ratio: f32) -> u32 {
        Self::calc_bitrate(width, height, ratio, name.contains("h264"))
    }

    pub fn calc_bitrate(width: usize, height: usize, ratio: f32, h264: bool) -> u32 {
        let base = base_bitrate_hw(width as _, height as _) as f32 * ratio;
        let threshold = 2000.0;
        let decay_rate = 0.001; // 1000 * 0.001 = 1
        let factor: f32 = if cfg!(target_os = "android") {
            // https://stackoverflow.com/questions/26110337/what-are-valid-bit-rates-to-set-for-mediacodec?rq=3
            if base > threshold {
                1.0 + 4.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                5.0
            }
        } else if h264 {
            if base > threshold {
                1.0 + 1.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                2.0
            }
        } else {
            if base > threshold {
                1.0 + 0.5 / (1.0 + (base - threshold) * decay_rate)
            } else {
                1.5
            }
        };
        (base * factor) as u32
    }

    pub fn check_bitrate_range(_config: &HwRamEncoderConfig, bitrate: u32) -> u32 {
        #[cfg(target_os = "android")]
        if _config.name.contains("mediacodec") {
            let info = crate::android::ffi::get_codec_info();
            if let Some(info) = info {
                if let Some(codec) = info
                    .codecs
                    .iter()
                    .find(|c| Some(c.name.clone()) == _config.mc_name && c.is_encoder)
                {
                    if codec.max_bitrate > codec.min_bitrate {
                        if bitrate > codec.max_bitrate {
                            return codec.max_bitrate;
                        }
                        if bitrate < codec.min_bitrate {
                            return codec.min_bitrate;
                        }
                    }
                }
            }
        }
        bitrate
    }
}

pub struct HwRamDecoder {
    decoder: Decoder,
    pub info: CodecInfo,
    #[cfg(windows)]
    nv12: nv12::Converter,
}

impl HwRamDecoder {
    // Recreate the Windows playback baseline without reading or changing the user's codec cache.
    #[cfg(all(test, windows, feature = "vram"))]
    pub(crate) fn d3d11va_for_test(format: DataFormat) -> Self {
        let soft = CodecInfo::soft();
        let mut info = match format {
            DataFormat::H264 => soft.h264.unwrap(),
            DataFormat::H265 => soft.h265.unwrap(),
            _ => panic!("expected H.264 or HEVC"),
        };
        info.hwdevice = hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
        let decoder = Decoder::new_for_playback(DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice,
            thread_count: codec_thread_num(16) as _,
        }, false)
        .unwrap();
        Self {
            decoder,
            info,
            nv12: Default::default(),
        }
    }

    pub(crate) fn hardware(format: CodecFormat) -> Option<(u64, CodecInfo)> {
        if !enable_hwcodec_option() {
            return None;
        }
        let selected = Self::select_hardware(format, HwCodecConfig::get())?;
        #[cfg(all(windows, feature = "vram"))]
        if Self::prefer_software_readback(&selected.1, crate::codec::software_playback_threads) {
            return None;
        }
        Some(selected)
    }

    // A texture probe proves decoding, not the cost of downloading every frame.
    // For desktop HEVC, eight available slice workers beat that round trip on
    // a secondary adapter. Keep native textures and proven RAM devices first.
    #[cfg(all(windows, feature = "vram"))]
    fn prefer_software_readback(info: &CodecInfo, threads: impl FnOnce() -> usize) -> bool {
        info.adapter_luid.is_some() && info.format == DataFormat::H265 && threads() >= 8
    }

    fn select_hardware(format: CodecFormat, config: HwCodecConfig) -> Option<(u64, CodecInfo)> {
        let best = CodecInfo::prioritized(config.ram_decode);
        let info = match format {
            CodecFormat::H264 => best.h264?,
            CodecFormat::H265 => best.h265?,
            _ => return None,
        };
        // The RAM probe checks only the default GPU. The texture probe tests
        // actual pictures on each adapter, even when we present CPU pixels.
        #[cfg(windows)]
        let info = if info.hwdevice == hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
            #[cfg(not(feature = "vram"))]
            return None;
            #[cfg(feature = "vram")]
            {
                let device = config.vram_decode.iter().find(|ctx| {
                    ctx.luid != 0 && ctx.driver == hwcodec::common::Driver::FFMPEG
                        && ctx.data_format == info.format
                })?;
                CodecInfo {
                    hwdevice: hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                    adapter_luid: Some(device.luid),
                    ..info
                }
            }
        } else {
            info
        };
        #[cfg(all(windows, feature = "vram"))]
        let info = CodecInfo {
            cuda_i444: info.adapter_luid.is_none() && info.format == DataFormat::H265
                && config.vram_decode.iter().any(|d| d.driver == hwcodec::common::Driver::NV
                    && d.luid != 0 && d.data_format == DataFormat::H265 && d.hevc_i444),
            ..info
        };
        Some((config.signature, info))
    }

    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        Self::hardware(format).map(|(_, info)| info).or_else(|| match format {
            CodecFormat::H264 => CodecInfo::soft().h264,
            CodecFormat::H265 => CodecInfo::soft().h265,
            _ => None,
        })
    }

    #[cfg(all(windows, feature = "vram"))]
    pub(crate) fn prepare(info: CodecInfo) -> Option<Self> {
        if info.adapter_luid.is_some() {
            return Self::alternate(info);
        }
        // FFmpeg uses a single thread with hardware devices. Do not clear the
        // capability cache on an unsuccessful speculative allocation.
        let decoder = Decoder::new_prepared_playback(DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice,
            thread_count: 1,
        }, info.cuda_i444).ok()?;
        Some(Self { decoder, info, nv12: Default::default() })
    }

    #[cfg(windows)]
    pub(crate) fn alternate(info: CodecInfo) -> Option<Self> {
        let decoder = Decoder::new_adapter_playback(DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice,
            thread_count: 1,
        }, info.adapter_luid).ok()?;
        Some(Self { decoder, info, nv12: Default::default() })
    }

    #[cfg(windows)]
    pub(crate) fn software(format: CodecFormat) -> Option<Self> {
        let info = match format {
            CodecFormat::H264 => CodecInfo::soft().h264?,
            CodecFormat::H265 => CodecInfo::soft().h265?,
            _ => return None,
        };
        let decoder = Decoder::new_for_playback(DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice,
            thread_count: crate::codec::software_playback_threads() as _,
        }, false).ok()?;
        Some(Self { decoder, info, nv12: Default::default() })
    }

    pub fn new(format: CodecFormat) -> ResultType<Self> {
        let info = HwRamDecoder::try_get(format);
        log::info!("try create {info:?} ram decoder");
        let Some(info) = info else {
            bail!("unsupported format: {:?}", format);
        };
        #[cfg(windows)]
        if info.hwdevice == hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
            return Self::software(format).context("failed to create software decoder");
        } else if info.adapter_luid.is_some() {
            // A GPU may have been unplugged since probing or warmup.
            return Self::alternate(info).or_else(|| Self::software(format))
                .context("failed to create playback decoder");
        }
        let ctx = DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice.clone(),
            #[cfg(windows)]
            thread_count: 1,
            #[cfg(not(windows))]
            thread_count: codec_thread_num(16) as _,
        };
        #[cfg(windows)]
        let cuda_i444 = info.cuda_i444;
        #[cfg(not(windows))]
        let cuda_i444 = false;
        match Decoder::new_for_playback(ctx, cuda_i444) {
            Ok(decoder) => Ok(HwRamDecoder {
                decoder,
                info,
                #[cfg(windows)]
                nv12: Default::default(),
            }),
            Err(_) => {
                // A temporary device allocation failure must not disable
                // playback in other sessions or invalidate the probe cache.
                #[cfg(not(windows))]
                HwCodecConfig::clear(false, false);
                Err(anyhow!(format!("Failed to create decoder")))
            }
        }
    }
    #[cfg(windows)]
    pub(crate) fn recover_first(
        format: CodecFormat,
        info: CodecInfo,
        packets: &[EncodedVideoFrame],
        rgb: &mut ImageRgb,
        i420: &mut Vec<u8>,
        chroma: &mut Option<Chroma>,
    ) -> Option<Self> {
        if info.hwdevice != hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA
            || !packets.first().is_some_and(|packet| packet.key) {
            return None;
        }
        // Driver initialization can succeed while BeginFrame fails. Keep the
        // original decoder and output until a candidate has produced pixels.
        for hardware in [true, false] {
            if hardware && info.adapter_luid.is_some() {
                continue;
            }
            let attempt = if hardware { Self::alternate(info.clone()) } else { Self::software(format) };
            let Some(mut candidate) = attempt else { continue };
            let mut image = ImageRgb::new(rgb.fmt(), rgb.align());
            let mut candidate_chroma = None;
            if matches!(candidate.decode_batch_to_rgb(packets, &mut image, i420, &mut candidate_chroma), Ok(true))
                && !image.raw.is_empty() {
                log::warn!("{format:?} first picture recovered using {}", if hardware { "alternate adapter" } else { "software" });
                *rgb = image;
                *chroma = candidate_chroma;
                return Some(candidate);
            }
        }
        None
    }

    #[cfg(windows)]
    pub(crate) fn decode_to_rgb(
        &mut self,
        data: &[u8],
        rgb: &mut ImageRgb,
        i420: &mut Vec<u8>,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        if self.info.format == DataFormat::H265 {
            return i444::decode(self, data, rgb, i420, chroma);
        }
        let frames = self.decoder.decode(data).map_err(|error| anyhow!(error))?;
        let mut converted = false;
        for frame in frames.iter() {
            match self.nv12.convert(&HwRamDecoderImage { frame }, rgb, i420) {
                Ok(()) => {
                    converted = true;
                    *chroma = Some(HwRamDecoderImage { frame }.chroma());
                }
                Err(error) => log::debug!("Decoded image conversion failed: {error}"),
            }
        }
        Ok(converted)
    }

    #[cfg(windows)]
    pub(crate) fn decode_batch_to_rgb(
        &mut self,
        packets: &[EncodedVideoFrame],
        rgb: &mut ImageRgb,
        i420: &mut Vec<u8>,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let Some((last, references)) = packets.split_last() else {
            return Ok(false);
        };
        // Keep the prediction chain, then download the picture the viewer needs.
        for packet in references {
            self.decoder
                .decode_no_output(&packet.data)
                .map_err(|error| anyhow!(error))?;
        }
        self.decode_to_rgb(&last.data, rgb, i420, chroma)
    }

    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<HwRamDecoderImage<'a>>> {
        match self.decoder.decode(data) {
            Ok(v) => Ok(v.iter().map(|f| HwRamDecoderImage { frame: f }).collect()),
            Err(e) => Err(anyhow!(e)),
        }
    }
}

pub struct HwRamDecoderImage<'a> {
    frame: &'a DecodeFrame,
}

// The dependency's planar offsets use height / 2; libyuv writes ceil(height / 2) chroma rows.
fn i420_layout(strides: &[i32], height: i32) -> ResultType<([usize; 2], usize)> {
    if height <= 0 || strides.len() < 3 || strides[..3].iter().any(|stride| *stride <= 0) {
        bail!("Invalid I420 buffer layout");
    }
    let height = height as usize;
    let chroma_height = height / 2 + height % 2;
    let y = (strides[0] as usize).checked_mul(height).context("I420 Y size overflow")?;
    let u = (strides[1] as usize).checked_mul(chroma_height).context("I420 U size overflow")?;
    let v = (strides[2] as usize).checked_mul(chroma_height).context("I420 V size overflow")?;
    let v_offset = y.checked_add(u).context("I420 V offset overflow")?;
    let len = v_offset.checked_add(v).filter(|len| *len <= isize::MAX as usize)
        .context("I420 buffer size overflow")?;
    Ok(([y, v_offset], len))
}

impl HwRamDecoderImage<'_> {
    pub(crate) fn chroma(&self) -> Chroma {
        if self.frame.pixfmt == AVPixelFormat::AV_PIX_FMT_YUV444P {
            Chroma::I444
        } else {
            Chroma::I420
        }
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    pub fn to_fmt(&self, rgb: &mut ImageRgb, i420: &mut Vec<u8>) -> ResultType<()> {
        let frame = self.frame;
        let width = frame.width;
        let height = frame.height;
        if frame.pixfmt == AVPixelFormat::AV_PIX_FMT_YUV444P {
            if frame.data.len() < 3 || frame.linesize.len() < 3 || width <= 0 || height <= 0 {
                bail!("Invalid I444 buffer layout");
            }
            for plane in 0..3 {
                if frame.linesize[plane] < width || (frame.linesize[plane] as usize)
                    .checked_mul(height as usize).is_none_or(|len| frame.data[plane].len() < len)
                {
                    bail!("Invalid I444 plane length");
                }
            }
        }
        rgb.w = width as _;
        rgb.h = height as _;
        let dst_align = rgb.align();
        let bytes_per_row = (rgb.w * 4 + dst_align - 1) & !(dst_align - 1);
        rgb.raw.resize(rgb.h * bytes_per_row, 0);
        match frame.pixfmt {
            AVPixelFormat::AV_PIX_FMT_NV12 => {
                // Retained for CPUs where the measured planar path is faster.
                if cfg!(windows) {
                    let Ok((linesize_i420, _, _)) = ffmpeg_linesize_offset_length(
                        AVPixelFormat::AV_PIX_FMT_YUV420P,
                        width as _,
                        height as _,
                        HW_STRIDE_ALIGN,
                    ) else {
                        bail!("failed to get i420 linesize, offset, length");
                    };
                    let (offset_i420, len_i420) = i420_layout(&linesize_i420, height)?;
                    i420.resize(len_i420 as _, 0);
                    let i420_offset_y = unsafe { i420.as_ptr().add(0) as _ };
                    let i420_offset_u = unsafe { i420.as_ptr().add(offset_i420[0] as _) as _ };
                    let i420_offset_v = unsafe { i420.as_ptr().add(offset_i420[1] as _) as _ };
                    call_yuv!(NV12ToI420(
                        frame.data[0].as_ptr(),
                        frame.linesize[0],
                        frame.data[1].as_ptr(),
                        frame.linesize[1],
                        i420_offset_y,
                        linesize_i420[0],
                        i420_offset_u,
                        linesize_i420[1],
                        i420_offset_v,
                        linesize_i420[2],
                        width,
                        height,
                    ));
                    let f = match rgb.fmt() {
                        ImageFormat::ARGB => I420ToARGB,
                        ImageFormat::ABGR => I420ToABGR,
                        _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                    };
                    call_yuv!(f(
                        i420_offset_y,
                        linesize_i420[0],
                        i420_offset_u,
                        linesize_i420[1],
                        i420_offset_v,
                        linesize_i420[2],
                        rgb.raw.as_mut_ptr(),
                        bytes_per_row as _,
                        width,
                        height,
                    ));
                } else {
                    let f = match rgb.fmt() {
                        ImageFormat::ARGB => NV12ToARGB,
                        ImageFormat::ABGR => NV12ToABGR,
                        _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                    };
                    call_yuv!(f(
                        frame.data[0].as_ptr(),
                        frame.linesize[0],
                        frame.data[1].as_ptr(),
                        frame.linesize[1],
                        rgb.raw.as_mut_ptr(),
                        bytes_per_row as _,
                        width,
                        height,
                    ));
                }
            }
            AVPixelFormat::AV_PIX_FMT_YUV444P => {
                let f = match rgb.fmt() {
                    ImageFormat::ARGB => I444ToARGB,
                    ImageFormat::ABGR => I444ToABGR,
                    _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                };
                call_yuv!(f(
                    frame.data[0].as_ptr(), frame.linesize[0],
                    frame.data[1].as_ptr(), frame.linesize[1],
                    frame.data[2].as_ptr(), frame.linesize[2],
                    rgb.raw.as_mut_ptr(), bytes_per_row as _, width, height,
                ));
            }
            AVPixelFormat::AV_PIX_FMT_YUV420P => {
                let f = match rgb.fmt() {
                    ImageFormat::ARGB => I420ToARGB,
                    ImageFormat::ABGR => I420ToABGR,
                    _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                };
                call_yuv!(f(
                    frame.data[0].as_ptr(),
                    frame.linesize[0],
                    frame.data[1].as_ptr(),
                    frame.linesize[1],
                    frame.data[2].as_ptr(),
                    frame.linesize[2],
                    rgb.raw.as_mut_ptr(),
                    bytes_per_row as _,
                    width,
                    height,
                ));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "android")]
fn get_mime_type(codec: DataFormat) -> &'static str {
    match codec {
        DataFormat::VP8 => "video/x-vnd.on2.vp8",
        DataFormat::VP9 => "video/x-vnd.on2.vp9",
        DataFormat::AV1 => "video/av01",
        DataFormat::H264 => "video/avc",
        DataFormat::H265 => "video/hevc",
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct HwCodecConfig {
    #[serde(default)]
    pub signature: u64,
    #[serde(default)]
    pub ram_encode: Vec<CodecInfo>,
    #[serde(default)]
    pub ram_decode: Vec<CodecInfo>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_encode: Vec<hwcodec::vram::FeatureContext>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_decode: Vec<hwcodec::vram::DecodeContext>,
}

// HwCodecConfig2 is used to store the config in json format,
// confy can't serde HwCodecConfig successfully if the non-first struct Vec is empty due to old toml version.
// struct T { a: Vec<A>, b: Vec<String>} will fail if b is empty, but struct T { a: Vec<String>, b: Vec<String>} is ok.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
struct HwCodecConfig2 {
    #[serde(default)]
    pub config: String,
}

// ipc server process start check process once, other process get from ipc server once
// install: --server start check process, check process send to --server,  ui get from --server
// portable: ui start check process, check process send to ui
// sciter and unilink: get from ipc server
impl HwCodecConfig {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn set(config: String) {
        let config = serde_json::from_str(&config).unwrap_or_default();
        log::info!("set hwcodec config");
        log::debug!("{config:?}");
        #[cfg(any(windows, target_os = "macos"))]
        hbb_common::config::common_store(
            &HwCodecConfig2 {
                config: serde_json::to_string_pretty(&config).unwrap_or_default(),
            },
            "_hwcodec",
        );
        *CONFIG.lock().unwrap() = Some(config);
        *CONFIG_SET_BY_IPC.lock().unwrap() = true;
    }

    pub fn get() -> HwCodecConfig {
        #[cfg(target_os = "android")]
        {
            let info = crate::android::ffi::get_codec_info();
            log::info!("all codec info: {info:?}");
            struct T {
                name_prefix: &'static str,
                data_format: DataFormat,
            }
            let ts = vec![
                T {
                    name_prefix: "h264",
                    data_format: DataFormat::H264,
                },
                T {
                    name_prefix: "hevc",
                    data_format: DataFormat::H265,
                },
            ];
            let mut e = vec![];
            if let Some(info) = info {
                ts.iter().for_each(|t| {
                    let codecs: Vec<_> = info
                        .codecs
                        .iter()
                        .filter(|c| {
                            c.is_encoder
                                && c.mime_type.as_str() == get_mime_type(t.data_format)
                                && c.nv12
                                && c.hw == Some(true) //only use hardware codec
                        })
                        .collect();
                    let screen_wh = std::cmp::max(info.w, info.h);
                    let mut best = None;
                    if let Some(codec) = codecs
                        .iter()
                        .find(|c| c.max_width >= screen_wh && c.max_height >= screen_wh)
                    {
                        best = Some(codec.name.clone());
                    } else {
                        // find the max resolution
                        let mut max_area = 0;
                        for codec in codecs.iter() {
                            if codec.max_width * codec.max_height > max_area {
                                best = Some(codec.name.clone());
                                max_area = codec.max_width * codec.max_height;
                            }
                        }
                    }
                    if let Some(best) = best {
                        e.push(CodecInfo {
                            name: format!("{}_mediacodec", t.name_prefix),
                            mc_name: Some(best),
                            format: t.data_format,
                            hwdevice: hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE,
                            priority: 0,
                        });
                    }
                });
            }
            log::debug!("e: {e:?}");
            HwCodecConfig {
                ram_encode: e,
                ..Default::default()
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let config = CONFIG.lock().unwrap().clone();
            match config {
                Some(c) => c,
                None => {
                    log::info!("try load cached hwcodec config");
                    let c = hbb_common::config::common_load::<HwCodecConfig2>("_hwcodec");
                    let c: HwCodecConfig = serde_json::from_str(&c.config).unwrap_or_default();
                    let new_signature = hwcodec::common::get_gpu_signature();
                    if c.signature == new_signature {
                        log::debug!("load cached hwcodec config: {c:?}");
                        *CONFIG.lock().unwrap() = Some(c.clone());
                        c
                    } else {
                        log::info!(
                            "gpu signature changed, {} -> {}",
                            c.signature,
                            new_signature
                        );
                        HwCodecConfig::default()
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            CONFIG.lock().unwrap().clone().unwrap_or_default()
        }
        #[cfg(target_os = "ios")]
        {
            HwCodecConfig::default()
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn get_set_value() -> Option<HwCodecConfig> {
        let set = CONFIG_SET_BY_IPC.lock().unwrap().clone();
        if set {
            CONFIG.lock().unwrap().clone()
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn already_set() -> bool {
        CONFIG_SET_BY_IPC.lock().unwrap().clone()
    }

    pub fn clear(vram: bool, encode: bool) {
        log::info!("clear hwcodec config, vram: {vram}, encode: {encode}");
        #[cfg(target_os = "android")]
        crate::android::ffi::clear_codec_info();
        #[cfg(not(target_os = "android"))]
        {
            let mut c = CONFIG.lock().unwrap();
            if let Some(c) = c.as_mut() {
                if vram {
                    #[cfg(feature = "vram")]
                    if encode {
                        c.vram_encode = vec![];
                    } else {
                        c.vram_decode = vec![];
                    }
                } else {
                    if encode {
                        c.ram_encode = vec![];
                    } else {
                        c.ram_decode = vec![];
                    }
                }
            }
        }
        crate::codec::Encoder::update(crate::codec::EncodingUpdate::Check);
    }
}

pub fn check_available_hwcodec() -> String {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    hwcodec::common::setup_parent_death_signal();
    let ctx = EncodeContext {
        name: String::from(""),
        mc_name: None,
        width: 1280,
        height: 720,
        pixfmt: DEFAULT_PIXFMT,
        align: HW_STRIDE_ALIGN as _,
        kbs: 1000,
        fps: DEFAULT_FPS,
        gop: DEFAULT_GOP,
        quality: DEFAULT_HW_QUALITY,
        rc: RC_CBR,
        q: -1,
        thread_count: 4,
    };
    #[cfg(feature = "vram")]
    let vram = crate::vram::check_available_vram();
    #[cfg(feature = "vram")]
    let vram_string = vram.2;
    #[cfg(not(feature = "vram"))]
    let vram_string = "".to_owned();
    let c = HwCodecConfig {
        ram_encode: Encoder::available_encoders(ctx, Some(vram_string)),
        ram_decode: Decoder::available_decoders(),
        #[cfg(feature = "vram")]
        vram_encode: vram.0,
        #[cfg(feature = "vram")]
        vram_decode: vram.1,
        signature: hwcodec::common::get_gpu_signature(),
    };
    log::debug!("{c:?}");
    serde_json::to_string(&c).unwrap_or_default()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn start_check_process() {
    if !enable_hwcodec_option() || HwCodecConfig::already_set() {
        return;
    }
    use hbb_common::allow_err;
    use std::sync::Once;
    let f = || {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(_) = exe.file_name().to_owned() {
                let arg = "--check-hwcodec-config";
                if let Ok(mut child) = std::process::Command::new(exe).arg(arg).spawn() {
                    #[cfg(windows)]
                    hwcodec::common::child_exit_when_parent_exit(child.id());
                    // wait up to 30 seconds, it maybe slow on windows startup for poorly performing machines
                    for _ in 0..30 {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                    }
                    allow_err!(child.kill());
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            log::info!("Check hwcodec config, exit with: {status}")
                        }
                        Ok(None) => {
                            log::info!(
                                "Check hwcodec config, status not ready yet, let's really wait"
                            );
                            let res = child.wait();
                            log::info!("Check hwcodec config, wait result: {res:?}");
                        }
                        Err(e) => {
                            log::error!("Check hwcodec config, error attempting to wait: {e}")
                        }
                    }
                }
            }
        };
    };
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(f);
    });
}

#[cfg(test)]
mod i444_tests {
    use super::*;

    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn readback_preference_only_applies_to_secondary_hevc_with_spare_threads() {
        let mut info = CodecInfo::soft().h265.unwrap();
        info.hwdevice = hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
        assert!(!HwRamDecoder::prefer_software_readback(&info, || unreachable!()));
        info.adapter_luid = Some(29);
        assert!(!HwRamDecoder::prefer_software_readback(&info, || 4));
        assert!(HwRamDecoder::prefer_software_readback(&info, || 8));
        info.format = DataFormat::H264;
        assert!(!HwRamDecoder::prefer_software_readback(&info, || unreachable!()));
    }

    #[cfg(all(windows, feature = "vram"))]
    #[test]
    fn ram_playback_uses_only_a_matching_verified_adapter() {
        use hwcodec::common::Driver;
        use hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
        let soft = CodecInfo::soft().h265.unwrap();
        let mut config = HwCodecConfig {
            ram_decode: vec![soft.clone()],
            signature: 15,
            ..Default::default()
        };
        let select = |c| HwRamDecoder::select_hardware(CodecFormat::H265, c);
        assert!(select(config.clone()).is_none());
        config.vram_decode.push(hwcodec::vram::DecodeContext {
            hevc_i444: false, device: None, driver: Driver::FFMPEG, vendor: Driver::AMF,
            luid: 17, data_format: DataFormat::H264,
        });
        assert!(select(config.clone()).is_none());
        config.vram_decode[0].data_format = DataFormat::H265;
        config.vram_decode[0].luid = 0;
        assert!(select(config.clone()).is_none());
        config.vram_decode[0].luid = 29;
        let (signature, info) = select(config.clone()).unwrap();
        assert_eq!((signature, info.adapter_luid, info.hwdevice), (15, Some(29), AV_HWDEVICE_TYPE_D3D11VA));
        config.ram_decode[0].hwdevice = AV_HWDEVICE_TYPE_D3D11VA;
        assert!(!select(config.clone()).unwrap().1.cuda_i444);
        config.vram_decode[0].driver = Driver::NV;
        config.vram_decode[0].hevc_i444 = true;
        assert!(select(config.clone()).unwrap().1.cuda_i444);
        assert_eq!(select(config).unwrap().1.adapter_luid, None);
    }

    #[cfg(windows)]
    #[test]
    fn first_picture_recovery_requires_a_keyframe_and_real_pixels() {
        use hwcodec::ffmpeg::AVHWDeviceType::{AV_HWDEVICE_TYPE_D3D11VA, AV_HWDEVICE_TYPE_NONE};
        let mut image = ImageRgb::new(ImageFormat::ABGR, 1);
        let mut chroma = None;
        // An invalid device codec forces the same software retry on single-
        // and multi-GPU machines, without consulting or changing their cache.
        let mut info = CodecInfo::soft().h265.unwrap();
        info.name = "missing-decoder".into();
        info.hwdevice = AV_HWDEVICE_TYPE_D3D11VA;
        let mut packet = EncodedVideoFrame {
            data: include_bytes!("../../../hwcodec/src/res/720p.h265").as_slice().into(),
            ..Default::default()
        };
        let mut recover = |info: &CodecInfo, packet: &EncodedVideoFrame| {
            HwRamDecoder::recover_first(CodecFormat::H265, info.clone(), std::slice::from_ref(packet),
                &mut image, &mut Vec::new(), &mut chroma)
        };
        assert!(recover(&info, &packet).is_none());
        packet.key = true;
        assert!(recover(&CodecInfo::soft().h265.unwrap(), &packet).is_none());
        let broken = EncodedVideoFrame { key: true, data: vec![1, 2, 3].into(), ..Default::default() };
        assert!(recover(&info, &broken).is_none());
        let decoder = recover(&info, &packet).unwrap();
        assert_eq!(decoder.info.hwdevice, AV_HWDEVICE_TYPE_NONE);
        assert_eq!((image.w, image.h, chroma), (1280, 720, Some(Chroma::I420)));
        assert!(!image.raw.is_empty());
    }

    #[test]
    fn full_chroma_survives_odd_sizes_padding_and_rgb_channel_order() {
        let colors = [(82, 90, 240, [255u8, 0, 0]), (145, 54, 34, [0, 255, 0]),
                      (41, 240, 110, [0, 0, 255])];
        let mut frame = DecodeFrame { pixfmt: AVPixelFormat::AV_PIX_FMT_YUV444P,
            width: 3, height: 3, data: vec![vec![0; 15]; 3],
            linesize: vec![5; 3], key: true };
        for y in 0..3 { for x in 0..3 {
            let (luma, u, v, _) = colors[(x + y) % 3];
            frame.data[0][y * 5 + x] = luma;
            frame.data[1][y * 5 + x] = u;
            frame.data[2][y * 5 + x] = v;
        }}
        let image = HwRamDecoderImage { frame: &frame };
        assert_eq!(image.chroma(), Chroma::I444);
        for format in [ImageFormat::ARGB, ImageFormat::ABGR] {
            let mut rgb = ImageRgb::new(format, 16);
            image.to_fmt(&mut rgb, &mut Vec::new()).unwrap();
            assert_eq!((rgb.w, rgb.h, rgb.raw.len()), (3, 3, 48));
            for y in 0..3 { for x in 0..3 {
                let expected = colors[(x + y) % 3].3;
                let pixel = &rgb.raw[y * 16 + x * 4..][..4];
                for channel in 0..3 {
                    let index = if matches!(format, ImageFormat::ARGB) { 2 - channel } else { channel };
                    assert!(pixel[index].abs_diff(expected[channel]) <= 3,
                        "wrong full-chroma pixel ({}, {}): {:?}", x, y, pixel);
                }
                assert_eq!(pixel[3], 255);
            }}
        }
    }

    #[test]
    fn truncated_full_chroma_plane_is_rejected_before_conversion() {
        let frame = DecodeFrame { pixfmt: AVPixelFormat::AV_PIX_FMT_YUV444P,
            width: 3, height: 3, data: vec![vec![128; 9], vec![128; 6], vec![128; 9]],
            linesize: vec![3; 3], key: true };
        let mut rgb = ImageRgb::new(ImageFormat::ARGB, 1);
        assert!(HwRamDecoderImage { frame: &frame }.to_fmt(&mut rgb, &mut Vec::new()).is_err());
        assert!(rgb.raw.is_empty());
    }
}
