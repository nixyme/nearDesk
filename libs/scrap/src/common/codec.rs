use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[cfg(feature = "hwcodec")]
use crate::hwcodec::*;
#[cfg(feature = "mediacodec")]
use crate::mediacodec::{MediaCodecDecoder, H264_DECODER_SUPPORT, H265_DECODER_SUPPORT};
#[cfg(feature = "vram")]
use crate::vram::*;
use crate::{
    aom::{self, AomDecoder, AomEncoder, AomEncoderConfig},
    common::GoogleImage,
    vpxcodec::{self, VpxDecoder, VpxDecoderConfig, VpxEncoder, VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, EncodeInput, EncodeYuvFormat, ImageRgb, ImageTexture,
};

#[cfg(any(feature = "hwcodec", feature = "vram"))]
use base::message_proto::EncodedVideoFrame;
use base::message_proto::{
    supported_decoding::PreferCodec, video_frame, Chroma, CodecAbility, EncodedVideoFrames,
    SupportedDecoding, SupportedEncoding, VideoFrame,
};
#[cfg(any(
    feature = "hwcodec",
    feature = "mediacodec",
    feature = "vram",
    target_os = "windows"
))]
use hbb_common::config::option2bool;
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{Config, PeerConfig},
    lazy_static, log,
    sysinfo::System,
    ResultType,
};

lazy_static::lazy_static! {
    static ref PEER_DECODINGS: Arc<Mutex<HashMap<i32, SupportedDecoding>>> = Default::default();
    static ref ENCODING: Mutex<NegotiatedEncoding> = Mutex::new(NegotiatedEncoding::plain(CodecFormat::VP9));
    static ref THREAD_LOG_TIME: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    static ref USABLE_ENCODING: Arc<Mutex<Option<SupportedEncoding>>> = Arc::new(Mutex::new(None));
    static ref VP9_I444_PROBE: Mutex<OfficeProbe> = Default::default();
}

struct NegotiatedEncoding {
    format: CodecFormat,
    hevc_i444: bool,
}

impl NegotiatedEncoding {
    fn plain(format: CodecFormat) -> Self {
        Self {
            format,
            hevc_i444: false,
        }
    }
}

#[derive(Default)]
struct OfficeProbe {
    target: Option<(u32, u32, u32)>,
    needed: bool,
    running: bool,
    result: Option<bool>,
}

// Test-only probe override: 0 = real measurement, 1 = force pass, 2 = force
// fail, so the negotiation order stays testable without encoding 4K frames.
#[cfg(test)]
static TEST_VP9_I444_PROBE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub const ENCODE_NEED_SWITCH: &'static str = "ENCODE_NEED_SWITCH";

#[derive(Debug, Clone)]
pub enum EncoderCfg {
    VPX(VpxEncoderConfig),
    AOM(AomEncoderConfig),
    #[cfg(feature = "hwcodec")]
    HWRAM(HwRamEncoderConfig),
    #[cfg(feature = "vram")]
    VRAM(VRamEncoderConfig),
}

pub const ENCODE_REFRESH_FAILED: &str = "encoder could not produce a requested IDR";

pub trait EncoderApi {
    fn new(cfg: EncoderCfg, i444: bool) -> ResultType<Self>
    where
        Self: Sized;

    fn encode_to_message(&mut self, frame: EncodeInput, ms: i64) -> ResultType<VideoFrame>;

    fn yuvfmt(&self) -> EncodeYuvFormat;

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool;

    fn set_quality(&mut self, ratio: f32) -> ResultType<()>;

    fn bitrate(&self) -> u32;

    fn support_changing_quality(&self) -> bool;

    fn latency_free(&self) -> bool;

    fn is_hardware(&self) -> bool;

    /// Change the software encoder's realtime speed. No-op for hardware
    /// encoders; returns whether the speed could apply.
    fn set_speed(&mut self, _value: i32) -> bool {
        false
    }

    // Throughput feedback for bitrate/VBV calibration; never a pacing request.
    fn set_rate_hint(&mut self, _fps: u32) -> ResultType<()> {
        Ok(())
    }

    fn set_static_frame(&mut self, _is_static: bool) {}

    fn request_keyframe(&mut self) -> bool {
        false
    }

    fn disable(&self);
}

pub struct Encoder {
    pub codec: Box<dyn EncoderApi>,
}

impl Deref for Encoder {
    type Target = Box<dyn EncoderApi>;

    fn deref(&self) -> &Self::Target {
        &self.codec
    }
}

impl DerefMut for Encoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.codec
    }
}

pub struct Decoder {
    vp8: Option<VpxDecoder>,
    vp9: Option<VpxDecoder>,
    av1: Option<AomDecoder>,
    #[cfg(feature = "hwcodec")]
    h264_ram: Option<HwRamDecoder>,
    #[cfg(feature = "hwcodec")]
    h265_ram: Option<HwRamDecoder>,
    #[cfg(feature = "vram")]
    h264_vram: Option<VRamDecoder>,
    #[cfg(feature = "vram")]
    h265_vram: Option<VRamDecoder>,
    #[cfg(feature = "mediacodec")]
    h264_media_codec: MediaCodecDecoder,
    #[cfg(feature = "mediacodec")]
    h265_media_codec: MediaCodecDecoder,
    format: CodecFormat,
    valid: bool,
    #[cfg(feature = "hwcodec")]
    i420: Vec<u8>,
    #[cfg(all(windows, feature = "hwcodec"))]
    first_ram_batch: bool,
}

#[derive(Debug, Clone)]
pub enum EncodingUpdate {
    Update(i32, SupportedDecoding),
    Remove(i32),
    NewOnlyVP9(i32),
    Check,
}

// Test-only hardware negotiation control: 0 = real devices, 1 = pretend
// hardware encoders are present, 2 = pretend they are absent. Keeps the
// negotiation order testable on machines with or without a GPU.
#[cfg(test)]
static TEST_HW_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

// Test-only native-NV feature presence for the HEVC 4:4:4 gate (task 07 A5):
// real probing enumerates nothing on the dev machines, so the hardware-444
// negotiation branch needs a controllable stand-in.
#[cfg(test)]
static TEST_NV_NATIVE_H265: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
fn test_hw_mode() -> u8 {
    TEST_HW_MODE.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(not(test))]
fn test_hw_mode() -> u8 {
    0
}

impl Encoder {
    pub fn all_support_desktop_blocks() -> bool {
        let peers = PEER_DECODINGS.lock().unwrap();
        !peers.is_empty() && peers.values().all(|peer| peer.desktop_blocks
            && peer.prefer.enum_value_or_default() == PreferCodec::Auto)
    }

    pub fn new(config: EncoderCfg, i444: bool) -> ResultType<Encoder> {
        log::info!("new encoder: {config:?}, i444: {i444}");
        match config {
            EncoderCfg::VPX(_) => Ok(Encoder {
                codec: Box::new(VpxEncoder::new(config, i444)?),
            }),
            EncoderCfg::AOM(_) => Ok(Encoder {
                codec: Box::new(AomEncoder::new(config, i444)?),
            }),

            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(_) => match HwRamEncoder::new(config, i444) {
                Ok(hw) => Ok(Encoder {
                    codec: Box::new(hw),
                }),
                Err(e) => {
                    log::error!("new hw encoder failed: {e:?}, clear config");
                    HwCodecConfig::clear(false, true);
                    *ENCODING.lock().unwrap() = NegotiatedEncoding::plain(CodecFormat::VP9);
                    Err(e)
                }
            },
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(_) => match VRamEncoder::new(config, i444) {
                Ok(tex) => Ok(Encoder {
                    codec: Box::new(tex),
                }),
                Err(e) => {
                    log::error!("new vram encoder failed: {e:?}, clear config");
                    HwCodecConfig::clear(true, true);
                    *ENCODING.lock().unwrap() = NegotiatedEncoding::plain(CodecFormat::VP9);
                    Err(e)
                }
            },
        }
    }

pub fn update(update: EncodingUpdate) {
        log::info!("update:{:?}", update);
        let mut decodings = PEER_DECODINGS.lock().unwrap();
        match update {
            EncodingUpdate::Update(id, decoding) => {
                decodings.insert(id, decoding);
            }
            EncodingUpdate::Remove(id) => {
                decodings.remove(&id);
            }
            EncodingUpdate::NewOnlyVP9(id) => {
                decodings.insert(
                    id,
                    SupportedDecoding {
                        ability_vp9: 1,
                        ..Default::default()
                    },
                );
            }
            EncodingUpdate::Check => {}
        }

        let vp8_useable = decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_vp8 > 0);
        let av1_useable = decodings.len() > 0
            && decodings.iter().all(|(_, s)| s.ability_av1 > 0)
            && !disable_av1();
        let _all_support_h264_decoding =
            decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_h264 > 0);
        let _all_support_h265_decoding =
            decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_h265 > 0);
        #[allow(unused_mut)]
        let mut h264vram_encoding = false;
        #[allow(unused_mut)]
        let mut h265vram_encoding = false;
        #[cfg(feature = "vram")]
        if test_hw_mode() == 0 && enable_vram_option(true) {
            if _all_support_h264_decoding {
                if VRamEncoder::available(CodecFormat::H264).len() > 0 {
                    h264vram_encoding = true;
                }
            }
            if _all_support_h265_decoding {
                if VRamEncoder::available(CodecFormat::H265).len() > 0 {
                    h265vram_encoding = true;
                }
            }
        }
        #[cfg(all(test, feature = "vram"))]
        if test_hw_mode() == 1 {
            h264vram_encoding = _all_support_h264_decoding;
            h265vram_encoding = _all_support_h265_decoding;
        }
        #[allow(unused_mut)]
        let mut h264hw_encoding: Option<String> = None;
        #[allow(unused_mut)]
        let mut h265hw_encoding: Option<String> = None;
        #[cfg(feature = "hwcodec")]
        {
            let mode = test_hw_mode();
            if mode == 0 && enable_hwcodec_option() {
                if _all_support_h264_decoding {
                    h264hw_encoding = HwRamEncoder::try_get(CodecFormat::H264).map(|c| c.name);
                }
                if _all_support_h265_decoding {
                    h265hw_encoding = HwRamEncoder::try_get(CodecFormat::H265).map(|c| c.name);
                }
            }
            #[cfg(test)]
            if mode == 1 {
                h264hw_encoding = _all_support_h264_decoding.then(|| "test-h264".to_owned());
                h265hw_encoding = _all_support_h265_decoding.then(|| "test-h265".to_owned());
            }
        }
        let h264_useable =
            _all_support_h264_decoding && (h264vram_encoding || h264hw_encoding.is_some());
        let h265_useable =
            _all_support_h265_decoding && (h265vram_encoding || h265hw_encoding.is_some());
        let preferences: Vec<_> = decodings
            .iter()
            .filter(|(_, s)| {
                s.prefer == PreferCodec::VP9.into()
                    || s.prefer == PreferCodec::VP8.into() && vp8_useable
                    || s.prefer == PreferCodec::AV1.into() && av1_useable
                    || s.prefer == PreferCodec::H264.into() && h264_useable
                    || s.prefer == PreferCodec::H265.into() && h265_useable
            })
            .map(|(_, s)| s.prefer)
            .collect();
        *USABLE_ENCODING.lock().unwrap() = Some(SupportedEncoding {
            vp8: vp8_useable,
            av1: av1_useable,
            h264: h264_useable,
            h265: h265_useable,
            ..Default::default()
        });
        // find the most frequent preference
        let mut counts = Vec::new();
        for pref in &preferences {
            match counts.iter_mut().find(|(p, _)| p == pref) {
                Some((_, count)) => *count += 1,
                None => counts.push((pref.clone(), 1)),
            }
        }
        let max_count = counts.iter().map(|(_, count)| *count).max().unwrap_or(0);
        let (most_frequent, _) = counts
            .into_iter()
            .find(|(_, count)| *count == max_count)
            .unwrap_or((PreferCodec::Auto.into(), 0));
        let preference = most_frequent.enum_value_or(PreferCodec::Auto);

        // auto: h265 > h264 > av1/vp9/vp8
        let av1_test = Config::get_option(base::config::keys::OPTION_AV1_TEST) != "N";
        let mut auto_codec = if av1_useable && av1_test {
            CodecFormat::AV1
        } else {
            CodecFormat::VP9
        };
        if h264_useable {
            auto_codec = CodecFormat::H264;
        }
        if h265_useable {
            auto_codec = CodecFormat::H265;
        }
        let prefer_i444 = !decodings.is_empty()
            && decodings
                .values()
                .all(|d| d.prefer_chroma == Chroma::I444.into());
        let vp9_i444 = prefer_i444 && decodings.values().all(|d| d.ability_vp9 > 0 && d.i444.vp9);
        let av1_i444 = prefer_i444 && av1_useable && decodings.values().all(|d| d.i444.av1);
        // 硬件 4:4:4（任务07 A5，NVENC HEVC YUV444）：观看端一致要 4:4:4、
        // 全都报了 HEVC 4:4:4 解码能力、且原生 NV H265 特征真实在场时，
        // 硬件 4:4:4 直接胜出。NV 特征缺席（如 Blackwell 上 ffmpeg-only
        // 枚举）就不承诺 H265-444，避免协商与组合层在 H265/VP9 间振荡。
        #[cfg(all(feature = "vram", test))]
        let nv_native_h265 = TEST_NV_NATIVE_H265.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(all(feature = "vram", not(test)))]
        let nv_native_h265 = VRamEncoder::has_nv_native_h265();
        #[cfg(not(feature = "vram"))]
        let nv_native_h265 = false;
        let h265vram_i444 = prefer_i444
            && h265vram_encoding
            && nv_native_h265
            && decodings.values().all(|d| d.i444.h265);
        #[cfg(not(test))]
        {
            let mut probe = VP9_I444_PROBE.lock().unwrap();
            probe.needed = vp9_i444 && !h265vram_i444 && (h264_useable || h265_useable);
            if decodings.is_empty() {
                probe.target = None;
                probe.result = None;
            }
            start_office_probe(&mut probe);
        }
        // 画质门（需求05 优先级栈：输入>保底帧率>画质>高帧率）：观看端
        // 一致偏好 4:4:4 时，文字清晰度（ClearType 彩边、彩色文字）由色度
        // 抽样决定，4:2:0 硬编靠码率补不回来。本机 VP9 4:4:4 软编探针通过
        // （4K 实时跟得上）就让软编胜过 4:2:0 硬编；未测完或未通过则维持
        // 硬件优先，保输入实时性。观看端显式指定编码器仍然优先于自动协商。
        if h265vram_i444 {
            auto_codec = CodecFormat::H265;
        } else if vp9_i444 && vp9_i444_ready() {
            auto_codec = CodecFormat::VP9;
        } else if !h264_useable && !h265_useable {
            if vp9_i444 {
                auto_codec = CodecFormat::VP9;
            } else if av1_i444 {
                auto_codec = CodecFormat::AV1;
            }
        }
        if !vp9_i444
            && !av1_i444
            && (auto_codec == CodecFormat::VP9 || auto_codec == CodecFormat::AV1)
        {
            let mut system = System::new();
            system.refresh_memory();
            if vp8_useable && system.total_memory() <= 4 * 1024 * 1024 * 1024 {
                // 4 Gb
                auto_codec = CodecFormat::VP8
            }
        }

        let format = match preference {
            PreferCodec::VP8 => CodecFormat::VP8,
            PreferCodec::VP9 => CodecFormat::VP9,
            PreferCodec::AV1 => CodecFormat::AV1,
            PreferCodec::H264 => {
                if h264vram_encoding || h264hw_encoding.is_some() {
                    CodecFormat::H264
                } else {
                    auto_codec
                }
            }
            PreferCodec::H265 => {
                if h265vram_encoding || h265hw_encoding.is_some() {
                    CodecFormat::H265
                } else {
                    auto_codec
                }
            }
            PreferCodec::Auto => auto_codec,
        };
        // Publish the source and viewer decision together. A viewer with a
        // 4:4:4 decoder must not disqualify an Intel 4:2:0 encoder.
        *ENCODING.lock().unwrap() = NegotiatedEncoding {
            format,
            hevc_i444: format == CodecFormat::H265 && h265vram_i444,
        };
        if decodings.len() > 0 {
            log::info!(
                "usable: vp8={vp8_useable}, av1={av1_useable}, h264={h264_useable}, h265={h265_useable}",
            );
            log::info!(
                "connection count: {}, used preference: {:?}, encoder: {:?}",
                decodings.len(),
                preference,
                format
            )
        }
    }

    #[inline]

    pub fn negotiated_codec() -> CodecFormat {
        ENCODING.lock().unwrap().format
    }

    pub fn vp9_full_chroma_requested() -> bool {
        let peers = PEER_DECODINGS.lock().unwrap();
        !peers.is_empty() && peers.values().all(|d| d.i444.vp9 && d.prefer_chroma == Chroma::I444.into())
    }

    /// 编码组合层仅在两端都支持 HEVC 4:4:4 时要求原生 NV 特征。
    pub fn hw_hevc_i444_intent() -> bool {
        ENCODING.lock().unwrap().hevc_i444
    }

    pub fn supported_encoding() -> SupportedEncoding {
        #[allow(unused_mut)]
        let mut encoding = SupportedEncoding {
            vp8: true,
            av1: !disable_av1(),
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        #[cfg(feature = "hwcodec")]
        if enable_hwcodec_option() {
            encoding.h264 |= HwRamEncoder::try_get(CodecFormat::H264).is_some();
            encoding.h265 |= HwRamEncoder::try_get(CodecFormat::H265).is_some();
        }
        #[cfg(feature = "vram")]
        if enable_vram_option(true) {
            encoding.h264 |= VRamEncoder::available(CodecFormat::H264).len() > 0;
            encoding.h265 |= VRamEncoder::available(CodecFormat::H265).len() > 0;
        }
        encoding
    }

    pub fn usable_encoding() -> Option<SupportedEncoding> {
        USABLE_ENCODING.lock().unwrap().clone()
    }

    pub fn set_fallback(config: &EncoderCfg) {
        let format = match config {
            EncoderCfg::VPX(vpx) => match vpx.codec {
                VpxVideoCodecId::VP8 => CodecFormat::VP8,
                VpxVideoCodecId::VP9 => CodecFormat::VP9,
            },
            EncoderCfg::AOM(_) => CodecFormat::AV1,
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(hw) => {
                let name = hw.name.to_lowercase();
                if name.contains("vp8") {
                    CodecFormat::VP8
                } else if name.contains("vp9") {
                    CodecFormat::VP9
                } else if name.contains("av1") {
                    CodecFormat::AV1
                } else if name.contains("h264") {
                    CodecFormat::H264
                } else {
                    CodecFormat::H265
                }
            }
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(vram) => match vram.feature.data_format {
                hwcodec::common::DataFormat::H264 => CodecFormat::H264,
                hwcodec::common::DataFormat::H265 => CodecFormat::H265,
                _ => {
                    log::error!(
                        "should not reach here, vram not support {:?}",
                        vram.feature.data_format
                    );
                    return;
                }
            },
        };
        let mut current = ENCODING.lock().unwrap();
        if current.format != format {
            log::info!("codec fallback: {:?} -> {:?}", current.format, format);
            *current = NegotiatedEncoding::plain(format);
        }
    }

    pub fn use_i444(config: &EncoderCfg) -> bool {
        let decodings = PEER_DECODINGS.lock().unwrap();
        let prefer_i444 = decodings
            .iter()
            .all(|d| d.1.prefer_chroma == Chroma::I444.into());
        let i444_useable = match config {
            EncoderCfg::VPX(vpx) => match vpx.codec {
                VpxVideoCodecId::VP8 => false,
                VpxVideoCodecId::VP9 => decodings.iter().all(|d| d.1.i444.vp9),
            },
            EncoderCfg::AOM(_) => decodings.iter().all(|d| d.1.i444.av1),
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(_) => false,
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(vram) => {
                vram.feature.data_format == hwcodec::common::DataFormat::H265
                    && vram.feature.driver == hwcodec::common::Driver::NV
                    && decodings.iter().all(|d| d.1.i444.h265)
            }
        };
        prefer_i444 && i444_useable && !decodings.is_empty()
    }
}

/// VP9 4:4:4 软编实测结果（None = 尚未测量）。
pub fn vp9_i444_probe_result() -> Option<bool> {
    #[cfg(test)]
    match TEST_VP9_I444_PROBE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => return Some(true),
        2 => return Some(false),
        _ => {}
    }
    VP9_I444_PROBE.lock().unwrap().result
}

fn vp9_i444_ready() -> bool {
    vp9_i444_probe_result() == Some(true)
}

pub fn set_office_probe_target(width: usize, height: usize, fps: u32) {
    let mut probe = VP9_I444_PROBE.lock().unwrap();
    let (mut w, mut h, mut hz) = (width as u32, height as u32, fps.clamp(1, 240));
    if let Some((old_w, old_h, old_hz)) = probe.target {
        if u64::from(w) * u64::from(h) <= u64::from(old_w) * u64::from(old_h) {
            (w, h) = (old_w, old_h);
        }
        hz = hz.max(old_hz);
    }
    if probe.target != Some((w, h, hz)) {
        probe.target = Some((w, h, hz));
        probe.result = None;
    }
    start_office_probe(&mut probe);
}

fn start_office_probe(probe: &mut OfficeProbe) {
    let Some(mut target) = probe.target else { return; };
    if !probe.needed || probe.running || probe.result.is_some() { return; }
    probe.running = true;
    std::thread::spawn(move || loop {
        let (pass, key, predicted) = run_vp9_i444_probe(target);
        log::info!("VP9 4:4:4 {:?}: pass={pass}, key={key:?}, predicted={predicted:?}", target);
        let mut probe = VP9_I444_PROBE.lock().unwrap();
        if probe.target == Some(target) {
            probe.result = Some(pass);
        } else if let Some(new_target) = probe.target.filter(|_| probe.needed) {
            target = new_target;
            continue;
        }
        probe.running = false;
        drop(probe);
        Encoder::update(EncodingUpdate::Check);
        break;
    });
}

fn encode_office_probe_frame(encoder: &mut VpxEncoder, yuv: &[u8], pts: i64) -> bool {
    // The live encoder drains libvpx before sending. Timing submission alone can credit a buffered frame.
    matches!(encoder.encode_to_message(EncodeInput::YUV(yuv), pts).map(|frame| frame.union),
        Ok(Some(video_frame::Union::Vp9s(packets))) if packets.frames.iter().any(|frame|
            frame.pts == pts && !frame.data.is_empty() && (pts != 0 || frame.key)))
}

type OfficeProbeMeasurement = (bool, Duration, Duration);
const OFFICE_PROBE_FRAMES: u32 = 10;

fn check_office_rate_modes(
    mut measure: impl FnMut(f32) -> OfficeProbeMeasurement,
) -> OfficeProbeMeasurement {
    // Adaptive quality can take a passing constant-quality encoder into CBR, where
    // libvpx may drop every predicted picture after an expensive first keyframe.
    let mut key = Duration::ZERO;
    let mut predicted = Duration::ZERO;
    for quality in [BR_BEST, BR_SPEED] {
        let sample = measure(quality);
        if !sample.0 {
            return sample;
        }
        key = key.max(sample.1);
        predicted = predicted.max(sample.2);
    }
    (true, key, predicted)
}

fn run_vp9_i444_probe(target: (u32, u32, u32)) -> OfficeProbeMeasurement {
    let (width, height, fps) = target;
    // Keep automatic background benchmarking within the 4K memory budget.
    if width == 0 || height == 0 || fps == 0 || width.max(height) > 8192 || u64::from(width) * u64::from(height) > 4096 * 2160 {
        return (false, Duration::ZERO, Duration::ZERO);
    }

    // Each encoder sees the same scroll. Pattern generation is outside the timed interval.
    let mut page = vec![0u8; (width * (height + OFFICE_PROBE_FRAMES * 9)) as usize];
    for (y, row) in page.chunks_exact_mut(width as usize).enumerate() {
        for (x, pixel) in row.iter_mut().enumerate() {
            let cell = (y / 18) as u32 * 131 + (x / 10) as u32;
            let glyph = cell.wrapping_mul(0x9e37_79b9).rotate_left((y % 18) as u32);
            if y % 18 < 14 && x % 10 < 8 && (glyph >> (x % 10)) & 1 != 0 {
                *pixel = 1 + (cell % 3) as u8;
            }
        }
    }
    let mut yuv = Vec::new();
    check_office_rate_modes(|quality| measure_office_scroll(target, quality, &page, &mut yuv))
}

fn measure_office_scroll(
    (width, height, fps): (u32, u32, u32),
    quality: f32,
    page: &[u8],
    yuv: &mut Vec<u8>,
) -> OfficeProbeMeasurement {
    let encoder = VpxEncoder::new(
        EncoderCfg::VPX(VpxEncoderConfig {
            width,
            height,
            quality,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        }),
        true,
    );
    let Ok(mut encoder) = encoder else {
        return (false, Duration::ZERO, Duration::ZERO);
    };
    let fmt = encoder.yuvfmt();
    yuv.resize(fmt.v + fmt.stride[2] * fmt.h, 0);
    let colors = [(232, 128, 128), (72, 168, 208), (126, 66, 96), (48, 178, 114)];

    let mut key_frame_time = Duration::ZERO;
    let mut non_key_frame_time_sum = Duration::ZERO;

    for i in 0..OFFICE_PROBE_FRAMES {
        for y in 0..height as usize {
            let offset = (y + (i * 9) as usize) * width as usize;
            for (x, &color) in page[offset..offset + width as usize].iter().enumerate() {
                let (luma, cb, cr) = colors[color as usize];
                yuv[y * fmt.stride[0] + x] = luma;
                yuv[fmt.u + y * fmt.stride[1] + x] = cb;
                yuv[fmt.v + y * fmt.stride[2] + x] = cr;
            }
        }
        let start = Instant::now();
        if !encode_office_probe_frame(&mut encoder, yuv, i64::from(i) * 1000 / i64::from(fps)) {
            log::info!("VP9 4:4:4 probe at quality {quality} produced no matching picture at input {i}");
            let mean = non_key_frame_time_sum.checked_div(i.saturating_sub(1)).unwrap_or_default();
            return (false, key_frame_time, mean);
        }
        if i == 0 {
            key_frame_time = start.elapsed();
        } else {
            non_key_frame_time_sum += start.elapsed();
        }
    }
    let non_key_frame_time = non_key_frame_time_sum / (OFFICE_PROBE_FRAMES - 1);
    let pass = key_frame_time <= Duration::from_millis(250)
        && non_key_frame_time <= Duration::from_secs_f64(0.85 / f64::from(fps));
    (pass, key_frame_time, non_key_frame_time)
}

impl Decoder {
    pub fn supported_decodings(
        id_for_perfer: Option<&str>,
        _use_texture_render: bool,
        _luid: Option<i64>,
        mark_unsupported: &Vec<CodecFormat>,
    ) -> SupportedDecoding {
        let (prefer, prefer_chroma) = Self::preference(id_for_perfer);

        #[cfg(feature = "vram")]
        let hevc_texture = if _use_texture_render && enable_vram_option(false) {
            VRamDecoder::try_get(CodecFormat::H265, _luid).map(|ctx| ctx.hevc_i444)
        } else {
            None
        };
        #[cfg(not(feature = "vram"))]
        let hevc_texture: Option<bool> = None;
        // A generic HEVC software decoder also accepts 4:4:4, but its presence
        // does not establish that it can sustain desktop playback.
        let can_h265_i444 = hevc_texture.unwrap_or(false);
        #[allow(unused_mut)]
        let mut decoding = SupportedDecoding {
            ability_vp8: 1,
            ability_vp9: 1,
            ability_av1: if disable_av1() { 0 } else { 1 },
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                h265: can_h265_i444,
                ..Default::default()
            })
            .into(),
            prefer: prefer.into(),
            prefer_chroma: prefer_chroma.into(),
            ..Default::default()
        };
        #[cfg(feature = "hwcodec")]
        {
            decoding.ability_h264 |= if HwRamDecoder::try_get(CodecFormat::H264).is_some() {
                1
            } else {
                0
            };
            decoding.ability_h265 |= if HwRamDecoder::try_get(CodecFormat::H265).is_some() {
                1
            } else {
                0
            };
        }
        #[cfg(feature = "vram")]
        if enable_vram_option(false) && _use_texture_render {
            decoding.ability_h264 |= if VRamDecoder::available(CodecFormat::H264, _luid).len() > 0 {
                1
            } else {
                0
            };
            decoding.ability_h265 |= if VRamDecoder::available(CodecFormat::H265, _luid).len() > 0 {
                1
            } else {
                0
            };
        }
        #[cfg(feature = "mediacodec")]
        if enable_hwcodec_option() {
            decoding.ability_h264 =
                if H264_DECODER_SUPPORT.load(std::sync::atomic::Ordering::SeqCst) {
                    1
                } else {
                    0
                };
            decoding.ability_h265 =
                if H265_DECODER_SUPPORT.load(std::sync::atomic::Ordering::SeqCst) {
                    1
                } else {
                    0
                };
        }
        for unsupported in mark_unsupported {
            match unsupported {
                CodecFormat::VP8 => decoding.ability_vp8 = 0,
                CodecFormat::VP9 => decoding.ability_vp9 = 0,
                CodecFormat::AV1 => decoding.ability_av1 = 0,
                CodecFormat::H264 => decoding.ability_h264 = 0,
                CodecFormat::H265 => decoding.ability_h265 = 0,
                _ => {}
            }
        }
        decoding
    }

    pub fn new(format: CodecFormat, _luid: Option<i64>) -> Decoder {
        Self::with_prepared(
            format,
            _luid,
            #[cfg(feature = "vram")]
            None,
        )
    }

    pub fn with_prepared(
        format: CodecFormat,
        _luid: Option<i64>,
        #[cfg(feature = "vram")] prepared: Option<PreparedDecoder>,
    ) -> Decoder {
        log::info!("try create new decoder, format: {format:?}, _luid: {_luid:?}");
        let (mut vp8, mut vp9, mut av1) = (None, None, None);
        #[cfg(feature = "hwcodec")]
        let (mut h264_ram, mut h265_ram) = (None, None);
        #[cfg(feature = "vram")]
        let (mut h264_vram, mut h265_vram) = (None, None);
        #[cfg(feature = "mediacodec")]
        let (mut h264_media_codec, mut h265_media_codec) = (None, None);
        let mut valid = false;

        match format {
            CodecFormat::VP8 => {
                match VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP8,
                }) {
                    Ok(v) => vp8 = Some(v),
                    Err(e) => log::error!("create VP8 decoder failed: {}", e),
                }
                valid = vp8.is_some();
            }
            CodecFormat::VP9 => {
                match VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP9,
                }) {
                    Ok(v) => vp9 = Some(v),
                    Err(e) => log::error!("create VP9 decoder failed: {}", e),
                }
                valid = vp9.is_some();
            }
            CodecFormat::AV1 => {
                match AomDecoder::new() {
                    Ok(v) => av1 = Some(v),
                    Err(e) => log::error!("create AV1 decoder failed: {}", e),
                }
                valid = av1.is_some();
            }
            CodecFormat::H264 => {
                #[cfg(feature = "vram")]
                {
                    (h264_vram, h264_ram) = PreparedDecoder::open_or_reuse(format, _luid, prepared);
                    valid = h264_vram.is_some() || h264_ram.is_some();
                }
                #[cfg(feature = "hwcodec")]
                if !valid {
                    match HwRamDecoder::new(format) {
                        Ok(v) => h264_ram = Some(v),
                        Err(e) => log::error!("create H264 ram decoder failed: {}", e),
                    }
                    valid = h264_ram.is_some();
                }
                #[cfg(feature = "mediacodec")]
                if !valid && enable_hwcodec_option() {
                    h264_media_codec = MediaCodecDecoder::new(format);
                    if h264_media_codec.is_none() {
                        log::error!("create H264 media codec decoder failed");
                    }
                    valid = h264_media_codec.is_some();
                }
            }
            CodecFormat::H265 => {
                #[cfg(feature = "vram")]
                {
                    (h265_vram, h265_ram) = PreparedDecoder::open_or_reuse(format, _luid, prepared);
                    valid = h265_vram.is_some() || h265_ram.is_some();
                }
                #[cfg(feature = "hwcodec")]
                if !valid {
                    match HwRamDecoder::new(format) {
                        Ok(v) => h265_ram = Some(v),
                        Err(e) => log::error!("create H265 ram decoder failed: {}", e),
                    }
                    valid = h265_ram.is_some();
                }
                #[cfg(feature = "mediacodec")]
                if !valid && enable_hwcodec_option() {
                    h265_media_codec = MediaCodecDecoder::new(format);
                    if h265_media_codec.is_none() {
                        log::error!("create H265 media codec decoder failed");
                    }
                    valid = h265_media_codec.is_some();
                }
            }
            // Native desktop composition owns these pixels, outside codec prediction state.
            CodecFormat::DesktopBlocks => { valid = true; }
            CodecFormat::Unknown => {
                log::error!("unknown codec format, cannot create decoder");
            }
        }
        if !valid {
            log::error!("failed to create {format:?} decoder");
        } else {
            log::info!("create {format:?} decoder success");
        }
        Decoder {
            vp8,
            vp9,
            av1,
            #[cfg(feature = "hwcodec")]
            h264_ram,
            #[cfg(feature = "hwcodec")]
            h265_ram,
            #[cfg(feature = "vram")]
            h264_vram,
            #[cfg(feature = "vram")]
            h265_vram,
            #[cfg(feature = "mediacodec")]
            h264_media_codec,
            #[cfg(feature = "mediacodec")]
            h265_media_codec,
            format,
            valid,
            #[cfg(feature = "hwcodec")]
            i420: vec![],
            #[cfg(all(windows, feature = "hwcodec"))]
            first_ram_batch: true,
        }
    }

    pub fn format(&self) -> CodecFormat {
        self.format
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    pub fn handle_video_frame(
        &mut self,
        frame: &video_frame::Union,
        rgb: &mut ImageRgb,
        _texture: &mut ImageTexture,
        _pixelbuffer: &mut bool,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        match frame {
            video_frame::Union::Vp8s(vp8s) => {
                if let Some(vp8) = &mut self.vp8 {
                    Decoder::handle_vpxs_video_frame(vp8, vp8s, rgb, chroma)
                } else {
                    bail!("vp8 decoder not available");
                }
            }
            video_frame::Union::Vp9s(vp9s) => {
                if let Some(vp9) = &mut self.vp9 {
                    Decoder::handle_vpxs_video_frame(vp9, vp9s, rgb, chroma)
                } else {
                    bail!("vp9 decoder not available");
                }
            }
            video_frame::Union::Av1s(av1s) => {
                if let Some(av1) = &mut self.av1 {
                    Decoder::handle_av1s_video_frame(av1, av1s, rgb, chroma)
                } else {
                    bail!("av1 decoder not available");
                }
            }
            #[cfg(any(feature = "hwcodec", feature = "vram"))]
            video_frame::Union::H264s(frames) => self.handle_h26x_video_frame(
                CodecFormat::H264,
                &frames.frames,
                rgb,
                _texture,
                _pixelbuffer,
                chroma,
            ),
            #[cfg(any(feature = "hwcodec", feature = "vram"))]
            video_frame::Union::H265s(frames) => self.handle_h26x_video_frame(
                CodecFormat::H265,
                &frames.frames,
                rgb,
                _texture,
                _pixelbuffer,
                chroma,
            ),
            #[cfg(feature = "mediacodec")]
            video_frame::Union::H264s(h264s) => {
                *chroma = Some(Chroma::I420);
                if let Some(decoder) = &mut self.h264_media_codec {
                    Decoder::handle_mediacodec_video_frame(decoder, h264s, rgb)
                } else {
                    Err(anyhow!("don't support h264!"))
                }
            }
            #[cfg(feature = "mediacodec")]
            video_frame::Union::H265s(h265s) => {
                *chroma = Some(Chroma::I420);
                if let Some(decoder) = &mut self.h265_media_codec {
                    Decoder::handle_mediacodec_video_frame(decoder, h265s, rgb)
                } else {
                    Err(anyhow!("don't support h265!"))
                }
            }
            _ => Err(anyhow!("unsupported video frame type!")),
        }
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    fn handle_vpxs_video_frame(
        decoder: &mut VpxDecoder,
        vpxs: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let mut last_frame = vpxcodec::Image::new();
        for vpx in vpxs.frames.iter() {
            for frame in decoder.decode(&vpx.data)? {
                drop(last_frame);
                last_frame = frame;
            }
        }
        for frame in decoder.flush()? {
            drop(last_frame);
            last_frame = frame;
        }
        if last_frame.is_null() {
            Ok(false)
        } else {
            *chroma = Some(last_frame.chroma());
            last_frame.to(rgb);
            Ok(true)
        }
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    fn handle_av1s_video_frame(
        decoder: &mut AomDecoder,
        av1s: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let mut last_frame = aom::Image::new();
        for av1 in av1s.frames.iter() {
            for frame in decoder.decode(&av1.data)? {
                drop(last_frame);
                last_frame = frame;
            }
        }
        for frame in decoder.flush()? {
            drop(last_frame);
            last_frame = frame;
        }
        if last_frame.is_null() {
            Ok(false)
        } else {
            *chroma = Some(last_frame.chroma());
            last_frame.to(rgb);
            Ok(true)
        }
    }

    #[cfg(any(feature = "hwcodec", feature = "vram"))]
    fn handle_h26x_video_frame(
        &mut self,
        format: CodecFormat,
        packets: &[EncodedVideoFrame],
        rgb: &mut ImageRgb,
        _texture: &mut ImageTexture,
        pixelbuffer: &mut bool,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        *chroma = Some(Chroma::I420);
        #[cfg(all(feature = "hwcodec", feature = "vram"))]
        let mut packets = packets;
        #[cfg(feature = "hwcodec")]
        let ram = if format == CodecFormat::H264 {
            &mut self.h264_ram
        } else {
            &mut self.h265_ram
        };
        #[cfg(feature = "vram")]
        {
            let vram = if format == CodecFormat::H264 {
                &mut self.h264_vram
            } else {
                &mut self.h265_vram
            };
            if let Some(decoder) = vram.as_mut() {
                match decoder.decode_to_texture(packets, _texture) {
                    Ok(drawn) => {
                        *pixelbuffer = false;
                        if drawn && decoder.output_i444() {
                            *chroma = Some(Chroma::I444);
                        }
                        return Ok(drawn);
                    }
                    Err(error) => {
                        #[cfg(not(feature = "hwcodec"))]
                        return Err(error);
                        #[cfg(feature = "hwcodec")]
                        {
                            // A new decoder can restart at an IDR anywhere in the queued batch.
                            let Some(start) = packets.iter().rposition(|p| p.key) else {
                                return Err(error);
                            };
                            log::warn!("texture decode failed, retrying from keyframe with RAM output: {error}");
                            *ram = match HwRamDecoder::new(format) {
                                Ok(decoder) => Some(decoder),
                                #[cfg(windows)]
                                Err(error) => {
                                    log::warn!("RAM decoder unavailable: {error}");
                                    None
                                }
                                #[cfg(not(windows))]
                                Err(error) => return Err(error),
                            };
                            *vram = None;
                            packets = &packets[start..];
                        }
                    }
                }
            }
        }
        #[cfg(all(windows, feature = "hwcodec"))]
        {
            *pixelbuffer = true;
            let first = !packets.is_empty() && std::mem::take(&mut self.first_ram_batch);
            let result = match ram.as_mut() {
                Some(decoder) => decoder.decode_batch_to_rgb(packets, rgb, &mut self.i420, chroma),
                None => Err(anyhow!("no decoder for {format:?}")),
            };
            // A failed conversion can return Ok(false) after decoding. On a
            // static desktop this keyframe may be the only picture we get.
            if !first || matches!(result, Ok(true)) { return result; }
            let Some(start) = packets.iter().rposition(|packet| packet.key) else { return result };
            let hardware = match ram {
                Some(decoder) => Some(decoder.info.clone()),
                None => HwRamDecoder::hardware(format).map(|(_, info)| info),
            };
            let Some(info) = hardware else { return result };
            let Some(replacement) = HwRamDecoder::recover_first(
                format, info, &packets[start..], rgb, &mut self.i420, chroma,
            ) else { return result };
            *ram = Some(replacement);
            self.valid = true;
            return Ok(true);
        }
        #[cfg(all(not(windows), feature = "hwcodec"))]
        if let Some(decoder) = ram {
            *pixelbuffer = true;
            let mut drawn = false;
            for packet in packets {
                for image in decoder.decode(&packet.data)? {
                    if image.to_fmt(rgb, &mut self.i420).is_ok() {
                        *chroma = Some(image.chroma());
                        drawn = true;
                    }
                }
            }
            return Ok(drawn);
        }
        #[cfg(not(all(windows, feature = "hwcodec")))]
        Err(anyhow!("no decoder for {format:?}"))
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    #[cfg(feature = "mediacodec")]
    fn handle_mediacodec_video_frame(
        decoder: &mut MediaCodecDecoder,
        frames: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
    ) -> ResultType<bool> {
        let mut ret = false;
        for h264 in frames.frames.iter() {
            return decoder.decode(&h264.data, rgb);
        }
        return Ok(false);
    }

    fn preference(id: Option<&str>) -> (PreferCodec, Chroma) {
        let id = id.unwrap_or_default();
        if id.is_empty() {
            return (PreferCodec::Auto, Chroma::I420);
        }
        let options = PeerConfig::load(id).options;
        let codec = options
            .get("codec-preference")
            .map_or("".to_owned(), |c| c.to_owned());
        let codec = if codec == "vp8" {
            PreferCodec::VP8
        } else if codec == "vp9" {
            PreferCodec::VP9
        } else if codec == "av1" {
            PreferCodec::AV1
        } else if codec == "h264" {
            PreferCodec::H264
        } else if codec == "h265" {
            PreferCodec::H265
        } else {
            PreferCodec::Auto
        };
        let chroma = if options.get("i444").map(String::as_str) != Some("N") {
            Chroma::I444
        } else {
            Chroma::I420
        };
        (codec, chroma)
    }
}

#[cfg(any(feature = "hwcodec", feature = "mediacodec"))]
pub fn enable_hwcodec_option() -> bool {
    use base::config::keys::OPTION_ENABLE_HWCODEC;

    if !cfg!(target_os = "ios") {
        return option2bool(
            OPTION_ENABLE_HWCODEC,
            &Config::get_option(OPTION_ENABLE_HWCODEC),
        );
    }
    false
}
#[cfg(feature = "vram")]
pub fn enable_vram_option(encode: bool) -> bool {
    use base::config::keys::OPTION_ENABLE_HWCODEC;

    if cfg!(windows) {
        let enable = option2bool(
            OPTION_ENABLE_HWCODEC,
            &Config::get_option(OPTION_ENABLE_HWCODEC),
        );
        if encode {
            enable && enable_directx_capture()
        } else {
            enable && allow_d3d_render()
        }
    } else {
        false
    }
}

#[cfg(windows)]
pub fn enable_directx_capture() -> bool {
    use base::config::keys::OPTION_ENABLE_DIRECTX_CAPTURE as OPTION;
    option2bool(OPTION, &Config::get_option(OPTION))
}

#[cfg(windows)]
pub fn allow_d3d_render() -> bool {
    use base::config::keys::OPTION_ALLOW_D3D_RENDER as OPTION;
    option2bool(OPTION, &hbb_common::config::LocalConfig::get_option(OPTION))
}

pub const BR_BEST: f32 = 1.5;
pub const BR_BALANCED: f32 = 0.67;
pub const BR_SPEED: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Quality {
    Best,
    Balanced,
    Low,
    Custom(f32),
}

impl Default for Quality {
    fn default() -> Self {
        Self::Balanced
    }
}

impl Quality {
    pub fn is_custom(&self) -> bool {
        match self {
            Quality::Custom(_) => true,
            _ => false,
        }
    }

    pub fn ratio(&self) -> f32 {
        match self {
            Quality::Best => BR_BEST,
            Quality::Balanced => BR_BALANCED,
            Quality::Low => BR_SPEED,
            Quality::Custom(v) => *v,
        }
    }
}

pub fn base_bitrate(width: u32, height: u32) -> u32 {
    bitrate_for(width, height, false)
}

// Hardware encoders have headroom software codecs do not: chasing a 4K
// high-frame-rate budget in software only burns CPU the encoder cannot
// deliver bits with, starving everything else on the machine. Software
// keeps the conservative presets; hardware gets the high-rate budget.
// High-resolution budgets were raised 2026-09-30: chroma detail (4:4:4
// text, ClearType fringes) needs materially more bits than 4:2:0 did.
// Hardware 1080p-4K budgets were raised again 2026-11-27 after a same-LAN
// session: the old 1080p hardware budget (2073 kbps, the same as software)
// put the encoder at ~3 Mbps, and the picture stayed visibly blocky while
// the direct path was idle. The latency valve still reduces the ratio on
// slow paths, so a capable path is no longer limited by this table.
pub fn base_bitrate_hw(width: u32, height: u32) -> u32 {
    bitrate_for(width, height, true)
}

fn bitrate_for(width: u32, height: u32, high_budget: bool) -> u32 {
    // (w, h, software_kbps, hardware_kbps)
    const RESOLUTION_PRESETS: &[(u32, u32, u32, u32)] = &[
        (640, 480, 400, 400),     // VGA, 307k pixels
        (800, 600, 500, 500),     // SVGA, 480k pixels
        (1024, 768, 800, 800),    // XGA, 786k pixels
        (1280, 720, 1000, 1000),  // 720p, 921k pixels
        (1366, 768, 1100, 1100),  // HD, 1049k pixels
        (1440, 900, 1300, 1300),  // WXGA+, 1296k pixels
        (1600, 900, 1500, 1500),  // HD+, 1440k pixels
        (1920, 1080, 2073, 8000), // 1080p, 2073k pixels
        (2048, 1080, 2200, 8000), // 2K DCI, 2211k pixels
        (2560, 1440, 4000, 16000), // 2K QHD, 3686k pixels
        (3440, 1440, 5000, 20000), // UWQHD, 4953k pixels
        (3840, 2160, 8000, 38000), // 4K UHD, 8294k pixels
        (7680, 4320, 16000, 80000), // 8K UHD, 33177k pixels
    ];
    let pick = |bitrate: &(u32, u32, u32, u32)| {
        if high_budget {
            bitrate.3
        } else {
            bitrate.2
        }
    };
    let pixels = width * height;

    let (preset_pixels, preset_bitrate) = RESOLUTION_PRESETS
        .iter()
        .map(|(w, h, _, _)| (w * h, ()))
        .zip(RESOLUTION_PRESETS.iter())
        .min_by_key(|((preset_pixels, _), _)| {
            if *preset_pixels >= pixels {
                *preset_pixels - pixels
            } else {
                pixels - *preset_pixels
            }
        })
        .map(|((preset_pixels, _), preset)| (preset_pixels, pick(preset)))
        .unwrap_or(((1920 * 1080) as u32, if high_budget { 10000 } else { 2073 })); // default 1080p

    let bitrate = (preset_bitrate as f32 * (pixels as f32 / preset_pixels as f32)).round() as u32;

    #[cfg(target_os = "android")]
    {
        let fix = crate::Display::fix_quality() as u32;
        log::debug!("Android screen, fix quality:{}", fix);
        bitrate * fix
    }
    #[cfg(not(target_os = "android"))]
    {
        bitrate
    }
}

pub fn codec_thread_num(limit: usize) -> usize {
    codec_threads(limit, 0)
}

#[cfg(windows)]
pub(crate) fn software_playback_threads() -> usize {
    // The service load sample expires between sessions. Reserve at most a
    // quarter of the CPUs for slice decoding until we have a fresh sample.
    codec_threads(16, (num_cpus::get() / 4).min(8))
}

#[cfg(windows)]
fn windows_thread_budget(cpus: usize, load: Option<f64>, fallback: usize) -> usize {
    match load {
        Some(usage) => ((100.0 - usage) * cpus as f64 / 200.0).round() as usize,
        None => fallback,
    }
}

#[cfg(all(windows, test))]
#[test]
fn windows_thread_budget_respects_fresh_load() {
    assert_eq!(windows_thread_budget(32, None, 8), 8);
    assert_eq!(windows_thread_budget(32, None, 0), 0);
    assert_eq!(windows_thread_budget(32, Some(100.0), 8), 0);
    assert_eq!(windows_thread_budget(32, Some(50.0), 8), 8);
}

fn codec_threads(limit: usize, _fallback: usize) -> usize {
    #[cfg(test)]
    if let Some(threads) = super::codec_benchmark::thread_override() {
        return threads.min(limit).max(1);
    }
    let max: usize = num_cpus::get();
    let mut res;
    let info;
    let mut s = System::new();
    s.refresh_memory();
    let memory = s.available_memory() / 1024 / 1024 / 1024;
    #[cfg(windows)]
    {
        let percent = base::platform::windows::cpu_uage_one_minute();
        info = format!("cpu usage: {:?}", percent);
        res = windows_thread_budget(max, percent, _fallback);
    }
    #[cfg(not(windows))]
    {
        s.refresh_cpu_usage();
        // https://man7.org/linux/man-pages/man3/getloadavg.3.html
        let avg = s.load_average();
        info = format!("cpu loadavg: {}", avg.one);
        res = (((max as f64) - avg.one) * 0.5).round() as usize;
    }
    res = std::cmp::min(res, max / 2);
    res = std::cmp::min(res, memory as usize / 2);
    //  Use common thread count
    res = match res {
        _ if res >= 64 => 64,
        _ if res >= 32 => 32,
        _ if res >= 16 => 16,
        _ if res >= 8 => 8,
        _ if res >= 4 => 4,
        _ if res >= 2 => 2,
        _ => 1,
    };
    // https://aomedia.googlesource.com/aom/+/refs/heads/main/av1/av1_cx_iface.c#677
    // https://aomedia.googlesource.com/aom/+/refs/heads/main/aom_util/aom_thread.h#26
    // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp8/vp8_cx_iface.c#148
    // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp9/vp9_cx_iface.c#190
    // https://github.com/FFmpeg/FFmpeg/blob/7c16bf0829802534004326c8e65fb6cdbdb634fa/libavcodec/pthread.c#L65
    // https://github.com/FFmpeg/FFmpeg/blob/7c16bf0829802534004326c8e65fb6cdbdb634fa/libavcodec/pthread_internal.h#L26
    // libaom: MAX_NUM_THREADS = 64
    // libvpx: MAX_NUM_THREADS = 64
    // ffmpeg: MAX_AUTO_THREADS = 16
    res = std::cmp::min(res, limit);
    // avoid frequent log
    let log = match THREAD_LOG_TIME.lock().unwrap().clone() {
        Some(instant) => instant.elapsed().as_secs() > 1,
        None => true,
    };
    if log {
        log::info!("cpu num: {max}, {info}, available memory: {memory}G, codec thread: {res}");
        *THREAD_LOG_TIME.lock().unwrap() = Some(Instant::now());
    }
    res
}

fn disable_av1() -> bool {
    // aom is very slow for x86 sciter version on windows x64
    // disable it for all 32 bit platforms
    std::mem::size_of::<usize>() == 4
}

#[cfg(not(target_os = "ios"))]
pub fn test_av1() {
    use base::config::keys::OPTION_AV1_TEST;
    use hbb_common::rand::Rng;
    use std::{sync::Once, time::Duration};

    if disable_av1() || !Config::get_option(OPTION_AV1_TEST).is_empty() {
        log::info!("skip test av1");
        return;
    }

    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let f = || {
            let (width, height, quality, keyframe_interval, i444) = (1920, 1080, 1.0, None, false);
            let frame_count = 10;
            let block_size = 300;
            let move_step = 50;
            let generate_fake_data =
                |frame_index: u32, dst_fmt: EncodeYuvFormat| -> ResultType<Vec<u8>> {
                    let mut rng = hbb_common::rand::thread_rng();
                    let mut bgra = vec![0u8; (width * height * 4) as usize];
                    let gradient = frame_index as f32 / frame_count as f32;
                    // floating block
                    let x0 = (frame_index * move_step) % (width - block_size);
                    let y0 = (frame_index * move_step) % (height - block_size);
                    // Fill the block with random colors
                    for y in 0..block_size {
                        for x in 0..block_size {
                            let index = (((y0 + y) * width + x0 + x) * 4) as usize;
                            if index + 3 < bgra.len() {
                                let noise = rng.gen_range(0..255) as f32 / 255.0;
                                let value = (255.0 * gradient + noise * 50.0) as u8;
                                bgra[index] = value;
                                bgra[index + 1] = value;
                                bgra[index + 2] = value;
                                bgra[index + 3] = 255;
                            }
                        }
                    }
                    let dst_stride_y = dst_fmt.stride[0];
                    let dst_stride_uv = dst_fmt.stride[1];
                    let mut dst = vec![0u8; (dst_fmt.h * dst_stride_y * 2) as usize];
                    let dst_y = dst.as_mut_ptr();
                    let dst_u = dst[dst_fmt.u..].as_mut_ptr();
                    let dst_v = dst[dst_fmt.v..].as_mut_ptr();
                    let res = unsafe {
                        crate::ARGBToI420(
                            bgra.as_ptr(),
                            (width * 4) as _,
                            dst_y,
                            dst_stride_y as _,
                            dst_u,
                            dst_stride_uv as _,
                            dst_v,
                            dst_stride_uv as _,
                            width as _,
                            height as _,
                        )
                    };
                    if res != 0 {
                        bail!("ARGBToI420 failed: {}", res);
                    }
                    Ok(dst)
                };
            let Ok(mut av1) = AomEncoder::new(
                EncoderCfg::AOM(AomEncoderConfig {
                    width,
                    height,
                    quality,
                    keyframe_interval,
                }),
                i444,
            ) else {
                return false;
            };
            let mut key_frame_time = Duration::ZERO;
            let mut non_key_frame_time_sum = Duration::ZERO;
            let pts = Instant::now();
            let yuvfmt = av1.yuvfmt();
            for i in 0..frame_count {
                let Ok(yuv) = generate_fake_data(i, yuvfmt.clone()) else {
                    return false;
                };
                let start = Instant::now();
                if av1
                    .encode(pts.elapsed().as_millis() as _, &yuv, super::STRIDE_ALIGN)
                    .is_err()
                {
                    log::debug!("av1 encode failed");
                    if i == 0 {
                        return false;
                    }
                }
                if i == 0 {
                    key_frame_time = start.elapsed();
                } else {
                    non_key_frame_time_sum += start.elapsed();
                }
            }
            let non_key_frame_time = non_key_frame_time_sum / (frame_count - 1);
            log::info!(
                "av1 time: key: {:?}, non-key: {:?}, consume: {:?}",
                key_frame_time,
                non_key_frame_time,
                pts.elapsed()
            );
            key_frame_time < Duration::from_millis(90)
                && non_key_frame_time < Duration::from_millis(30)
        };
        std::thread::spawn(move || {
            let v = f();
            Config::set_option(
                OPTION_AV1_TEST.to_string(),
                if v { "Y" } else { "N" }.to_string(),
            );
        });
    });
}

#[cfg(all(test, windows, feature = "hwcodec", feature = "vram"))]
#[test]
#[ignore = "requires an NVIDIA HEVC texture decoder"]
fn gpu_backlog_recovers_at_the_last_queued_keyframe() {
    let ctx = ::hwcodec::vram::decode::available()
        .into_iter()
        .find(|c| c.hevc_i444)
        .unwrap();
    let mut decoder = Decoder::new(CodecFormat::H265, None);
    decoder.h265_vram = Some(VRamDecoder::open(ctx).unwrap());
    let mut rgb = ImageRgb::new(crate::ImageFormat::ABGR, 64);
    let mut texture = ImageTexture::default();
    let (mut pixelbuffer, mut chroma) = (false, None);
    let mut batch = EncodedVideoFrames::new();
    // An invalid prediction with no clean restart must still reach normal error recovery.
    batch.frames.push(EncodedVideoFrame::new());
    let mut draw = |decoder: &mut Decoder, batch| {
        decoder.handle_video_frame(
            &video_frame::Union::H265s(batch),
            &mut rgb,
            &mut texture,
            &mut pixelbuffer,
            &mut chroma,
        )
    };
    assert!(draw(&mut decoder, batch.clone()).is_err());
    assert!(decoder.h265_vram.is_some());
    // An earlier unusable key must not prevent the later self-contained key from recovering.
    batch.frames.push(EncodedVideoFrame { key: true, ..Default::default() });
    batch.frames.push(EncodedVideoFrame {
        key: true,
        data: include_bytes!("../../../hwcodec/src/res/full-chroma-96x64.h265")
            .as_slice()
            .into(),
        ..Default::default()
    });
    assert!(draw(&mut decoder, batch).unwrap());
    assert!(decoder.h265_vram.is_none() && pixelbuffer);
    assert_eq!(chroma, Some(Chroma::I444));
    assert_eq!((rgb.w, rgb.h), (96, 64));
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;
    use base::message_proto::supported_decoding;

    #[test]
    fn office_probe_rejects_a_fast_encoder_that_drops_cbr_pictures() {
        let fast = (true, Duration::from_millis(8), Duration::from_millis(2));
        let dropped = (false, Duration::from_millis(12), Duration::ZERO);
        let mut sampled = Vec::new();
        let result = check_office_rate_modes(|quality| {
            sampled.push(quality);
            if quality == BR_BEST { fast } else { dropped }
        });
        assert_eq!(result, dropped);
        assert_eq!(sampled, [BR_BEST, BR_SPEED]);

        let result = check_office_rate_modes(|quality| {
            assert_eq!(quality, BR_BEST, "extra work after the timing budget already failed");
            dropped
        });
        assert_eq!(result, dropped);

        let slower_key = (true, Duration::from_millis(12), Duration::from_millis(1));
        let result = check_office_rate_modes(|quality| if quality == BR_BEST { fast } else { slower_key });
        assert_eq!(result, (true, slower_key.1, fast.2));
    }

    #[test]
    fn office_probe_times_complete_pictures() {
        let mut encoder = VpxEncoder::new(EncoderCfg::VPX(VpxEncoderConfig {
            width: 320, height: 180, codec: VpxVideoCodecId::VP9,
            quality: BR_BEST, keyframe_interval: None,
        }), true).unwrap();
        let fmt = encoder.yuvfmt();
        let mut pixels = vec![128; fmt.v + fmt.stride[2] * fmt.h];
        for pts in [0, 17, 34] {
            pixels[0] = pts as u8;
            assert!(encode_office_probe_frame(&mut encoder, &pixels, pts));
            assert_eq!(encoder.flush().unwrap().count(), 0, "picture still buffered after probe timed it");
        }
    }

    #[test]
    #[ignore = "hardware-dependent 1080p60 office encoder timing"]
    fn report_office_probe_1080p60() {
        let fps = std::env::var("NEARDESK_TEST_OFFICE_FPS").map_or(60, |value| value.parse().unwrap());
        let (pass, key, predicted) = run_vp9_i444_probe((1920, 1080, fps));
        println!("1920x1080@{fps} pass={pass} key_ms={:.3} predicted_ms={:.3}",
            key.as_secs_f64() * 1000.0, predicted.as_secs_f64() * 1000.0);
        assert!(!key.is_zero() && (!pass || !predicted.is_zero()));
    }

    fn decoding(h264: i32, h265: i32, prefer: supported_decoding::PreferCodec) -> SupportedDecoding {
        SupportedDecoding {
            ability_vp9: 1,
            ability_vp8: 1,
            ability_av1: 0,
            ability_h264: h264,
            ability_h265: h265,
            prefer: prefer.into(),
            prefer_chroma: Chroma::I444.into(),
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        }
    }

    /// Same as [`decoding`] but the viewer can also decode HEVC 4:4:4
    /// (task 07 A5 hardware-chroma path).
    fn decoding_h265_i444(
        h264: i32,
        h265: i32,
        prefer: supported_decoding::PreferCodec,
    ) -> SupportedDecoding {
        SupportedDecoding {
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                h265: true,
                ..Default::default()
            })
            .into(),
            ..decoding(h264, h265, prefer)
        }
    }

    /// 硬件优先、软件兜底、画质门三者合成（分发版要求 + 需求05 优先级
    /// 栈）：硬件在场时默认硬编（4:2:0）；观看者的显式编码器选择仍然
    /// 优先于自动协商；软编 VP9 4:4:4 仅在「人人偏好 4:4:4 且本机探针
    /// 通过」时胜过硬编；硬件缺失时软编 VP9（含 4:4:4）兜底。单个测试
    /// 串行覆盖全部场景，避免并行测试共享全局协商状态。
    #[test]
    fn hardware_first_with_software_fallback() {
        if !cfg!(any(feature = "hwcodec", feature = "vram")) {
            // hardware paths are not compiled in; nothing to order
            return;
        }
        // --- 1. hardware present + everyone prefers i444: hardware wins ---
        TEST_HW_MODE.store(1, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H265);

        // A 4:4:4-capable viewer on a QSV-only host must retain HEVC 4:2:0.
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding_h265_i444(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H265);
        assert!(!Encoder::hw_hevc_i444_intent());
        #[cfg(feature = "vram")]
        let texture = |driver: ::hwcodec::common::Driver| {
            EncoderCfg::VRAM(VRamEncoderConfig {
                device: Default::default(),
                width: 3200,
                height: 2000,
                quality: BR_BEST,
                feature: ::hwcodec::vram::FeatureContext {
                    vendor: if driver == ::hwcodec::common::Driver::NV {
                        driver.clone()
                    } else {
                        ::hwcodec::common::Driver::MFX
                    },
                    driver,
                    luid: 1,
                    data_format: ::hwcodec::common::DataFormat::H265,
                },
                keyframe_interval: None,
            })
        };
        #[cfg(feature = "vram")]
        assert!(!Encoder::use_i444(&texture(
            ::hwcodec::common::Driver::FFMPEG
        )));

        // h264-only devices
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 0, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);

        // A software-only viewer must still be able to join a shared stream.
        Encoder::update(EncodingUpdate::Update(
            2,
            decoding(0, 0, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);
        Encoder::update(EncodingUpdate::Remove(2));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);

        // --- 2. hardware absent: software VP9 fallback (i444 stays on it) ---
        TEST_HW_MODE.store(2, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);

        // --- 3. explicit viewer choice still beats auto ---
        TEST_HW_MODE.store(1, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 1, supported_decoding::PreferCodec::VP9),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);

        // --- 4. quality gate: probe-passed VP9 i444 beats 4:2:0 hardware ---
        TEST_VP9_I444_PROBE.store(1, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);
        // re-negotiation alone (Check) re-evaluates the cached probe result
        TEST_VP9_I444_PROBE.store(2, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Check);
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H265);
        TEST_VP9_I444_PROBE.store(0, std::sync::atomic::Ordering::SeqCst);

        // --- 5. hardware HEVC 4:4:4 beats even probe-passed VP9 4:4:4 ---
        TEST_NV_NATIVE_H265.store(true, std::sync::atomic::Ordering::SeqCst);
        TEST_VP9_I444_PROBE.store(1, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding_h265_i444(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::H265);
        #[cfg(feature = "vram")]
        {
            assert!(Encoder::hw_hevc_i444_intent());
            assert!(Encoder::use_i444(&texture(::hwcodec::common::Driver::NV)));
        }
        // ...but not when the viewer cannot decode HEVC 4:4:4
        Encoder::update(EncodingUpdate::Update(
            1,
            decoding(1, 1, supported_decoding::PreferCodec::Auto),
        ));
        assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);
        assert!(!Encoder::hw_hevc_i444_intent());
        TEST_VP9_I444_PROBE.store(0, std::sync::atomic::Ordering::SeqCst);
        TEST_NV_NATIVE_H265.store(false, std::sync::atomic::Ordering::SeqCst);

        // restore real probing and clear the test peer
        TEST_HW_MODE.store(0, std::sync::atomic::Ordering::SeqCst);
        Encoder::update(EncodingUpdate::Remove(1));
    }
}
