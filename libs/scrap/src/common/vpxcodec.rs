// https://github.com/astraw/vpx-encode
// https://github.com/astraw/env-libvpx-sys
// https://github.com/rust-av/vpx-rs/blob/master/src/decoder.rs
// https://github.com/chromium/chromium/blob/e7b24573bc2e06fed4749dd6b6abfce67f29052f/media/video/vpx_video_encoder.cc#L522

use hbb_common::anyhow::{anyhow, Context};
use hbb_common::log;
use hbb_common::ResultType;
use base::message_proto::{Chroma, EncodedVideoFrame, EncodedVideoFrames, VideoFrame};

use crate::codec::{base_bitrate, codec_thread_num, EncoderApi};
use crate::{EncodeInput, EncodeYuvFormat, GoogleImage, Pixfmt, STRIDE_ALIGN};

use super::vpx::{vp8e_enc_control_id::*, vpx_codec_err_t::*, *};
use crate::{generate_call_macro, generate_call_ptr_macro, Error, Result};
use hbb_common::bytes::Bytes;
use std::os::raw::{c_int, c_uint};
use std::{ptr, slice};

generate_call_macro!(call_vpx, false);
generate_call_ptr_macro!(call_vpx_ptr);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VpxVideoCodecId {
    VP8,
    VP9,
}

impl Default for VpxVideoCodecId {
    fn default() -> VpxVideoCodecId {
        VpxVideoCodecId::VP9
    }
}

/// libvpx accepted an inter frame but CBR chose not to transmit it.
#[derive(Debug)]
pub struct VpxFrameDropped;

impl std::fmt::Display for VpxFrameDropped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VP9 frame dropped by rate control")
    }
}

impl std::error::Error for VpxFrameDropped {}

// Bound extended CBR silence without turning normal frame drops into a queue.
const VP9_RECOVERY_INTERVAL_MS: i64 = 80;

pub struct VpxEncoder {
    ctx: vpx_codec_ctx_t,
    width: usize,
    height: usize,
    id: VpxVideoCodecId,
    i444: bool,
    force_keyframe: bool,
    vp9_dropped: bool,
    vp9_recover_after: Option<i64>,
    yuvfmt: EncodeYuvFormat,
}

pub struct VpxDecoder {
    ctx: vpx_codec_ctx_t,
}

impl EncoderApi for VpxEncoder {
    fn new(cfg: crate::codec::EncoderCfg, i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            crate::codec::EncoderCfg::VPX(config) => {
                let i = match config.codec {
                    VpxVideoCodecId::VP8 => call_vpx_ptr!(vpx_codec_vp8_cx()),
                    VpxVideoCodecId::VP9 => call_vpx_ptr!(vpx_codec_vp9_cx()),
                };
                let mut c = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
                call_vpx!(vpx_codec_enc_config_default(i, &mut c, 0));

                // https://www.webmproject.org/docs/encoder-parameters/
                // default: c.rc_min_quantizer = 0, c.rc_max_quantizer = 63
                // try rc_resize_allowed later

                c.g_w = config.width;
                c.g_h = config.height;
                c.g_timebase.num = 1;
                c.g_timebase.den = 1000; // Output timestamp precision
                if config.codec == VpxVideoCodecId::VP9 {
                    // Realtime capture never uses the default 25-frame lookahead.
                    // Avoid allocating those surfaces, especially for 4K I444.
                    c.g_lag_in_frames = 0;
                }
                c.rc_undershoot_pct = 95;
                // When the data buffer falls below this percentage of fullness, a dropped frame is indicated. Set the threshold to zero (0) to disable this feature.
                // In dynamic scenes, low bitrate gets low fps while high bitrate gets high fps.
                c.rc_dropframe_thresh = if config.quality >= crate::codec::BR_BEST {
                    0
                } else {
                    25
                };
                c.g_threads = if config.codec == VpxVideoCodecId::VP9
                    && config.quality >= crate::codec::BR_BEST
                {
                    crate::performance::software_codec_threads(config.width, config.height, 64)
                } else {
                    codec_thread_num(64)
                } as _;
                c.g_error_resilient = VPX_ERROR_RESILIENT_DEFAULT;
                // https://developers.google.com/media/vp9/bitrate-modes/
                // Constant Bitrate mode (CBR) is recommended for live streaming with VP9.
                c.rc_end_usage = if config.quality >= crate::codec::BR_BEST {
                    vpx_rc_mode::VPX_Q
                } else {
                    vpx_rc_mode::VPX_CBR
                };
                if let Some(keyframe_interval) = config.keyframe_interval {
                    c.kf_min_dist = 0;
                    c.kf_max_dist = keyframe_interval as _;
                } else {
                    c.kf_mode = vpx_kf_mode::VPX_KF_DISABLED; // reduce bandwidth a lot
                }

                let (q_min, q_max) = Self::calc_q_values(config.quality);
                c.rc_min_quantizer = q_min;
                c.rc_max_quantizer = q_max;
                c.rc_target_bitrate =
                    Self::bitrate(config.width as _, config.height as _, config.quality);
                // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp9/common/vp9_enums.h#29
                // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp8/vp8_cx_iface.c#282
                c.g_profile = if i444 && config.codec == VpxVideoCodecId::VP9 {
                    1
                } else {
                    0
                };

                /*
                The VPX encoder supports two-pass encoding for rate control purposes.
                In two-pass encoding, the entire encoding process is performed twice.
                The first pass generates new control parameters for the second pass.

                This approach enables the best PSNR at the same bit rate.
                */

                let mut ctx = Default::default();
                call_vpx!(vpx_codec_enc_init_ver(
                    &mut ctx,
                    i,
                    &c,
                    0,
                    VPX_ENCODER_ABI_VERSION as _
                ));

                if config.quality >= crate::codec::BR_BEST {
                    call_vpx!(vpx_codec_control_(
                        &mut ctx,
                        VP8E_SET_CQ_LEVEL as _,
                        crate::performance::refinement_quantizer(config.quality)
                    ));
                }
                if config.codec == VpxVideoCodecId::VP9 {
                    // set encoder internal speed settings
                    // in ffmpeg, it is --speed option
                    /*
                    set to 0 or a positive value 1-16, the codec will try to adapt its
                    complexity depending on the time it spends encoding. Increasing this
                    number will make the speed go up and the quality go down.
                    Negative values mean strict enforcement of this
                    while positive values are adaptive
                    */
                    /* https://developers.google.com/media/vp9/live-encoding
                    Speed 5 to 8 should be used for live / real-time encoding.
                    Lower numbers (5 or 6) are higher quality but require more CPU power.
                    Higher numbers (7 or 8) will be lower quality but more manageable for lower latency
                    use cases and also for lower CPU power devices such as mobile.
                    */
                    call_vpx!(vpx_codec_control_(&mut ctx, VP8E_SET_CPUUSED as _, 7,));
                    // set row level multi-threading
                    /*
                    as some people in comments and below have already commented,
                    more recent versions of libvpx support -row-mt 1 to enable tile row
                    multi-threading. This can increase the number of tiles by up to 4x in VP9
                    (since the max number of tile rows is 4, regardless of video height).
                    To enable this, use -tile-rows N where N is the number of tile rows in
                    log2 units (so -tile-rows 1 means 2 tile rows and -tile-rows 2 means 4 tile
                    rows). The total number of active threads will then be equal to
                    $tile_rows * $tile_columns
                    */
                    call_vpx!(vpx_codec_control_(
                        &mut ctx,
                        VP9E_SET_ROW_MT as _,
                        1 as c_int
                    ));

                    call_vpx!(vpx_codec_control_(
                        &mut ctx,
                        VP9E_SET_TILE_COLUMNS as _,
                        4 as c_int
                    ));
                } else if config.codec == VpxVideoCodecId::VP8 {
                    // https://github.com/webmproject/libvpx/blob/972149cafeb71d6f08df89e91a0130d6a38c4b15/vpx/vp8cx.h#L172
                    // https://groups.google.com/a/webmproject.org/g/webm-discuss/c/DJhSrmfQ61M
                    call_vpx!(vpx_codec_control_(&mut ctx, VP8E_SET_CPUUSED as _, 12,));
                }

                Ok(Self {
                    ctx,
                    width: config.width as _,
                    height: config.height as _,
                    id: config.codec,
                    i444,
                    force_keyframe: false,
                    vp9_dropped: false,
                    vp9_recover_after: None,
                    yuvfmt: Self::get_yuvfmt(config.width, config.height, i444),
                })
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let pixels = input.yuv()?;
        let can_drop = self.id == VpxVideoCodecId::VP9
            && !self.force_keyframe
            && self.vp9_recover_after.is_some()
            && unsafe { (*self.ctx.config.enc).rc_dropframe_thresh != 0 };
        let recover = can_drop
            && self.vp9_dropped
            && self.vp9_recover_after.is_some_and(|t| ms >= t);
        let frames = if recover {
            // A large repaint can make libvpx suppress every inter frame for seconds.
            // Admit just the current picture, retaining CBR and its quantizer limits.
            let original = unsafe { *self.ctx.config.enc };
            let mut current = original;
            current.rc_dropframe_thresh = 0;
            call_vpx!(vpx_codec_enc_config_set(&mut self.ctx, &current));
            let result = self.encode_frames(ms, pixels);
            call_vpx!(vpx_codec_enc_config_set(&mut self.ctx, &original));
            result?
        } else {
            self.encode_frames(ms, pixels)?
        };
        if frames.is_empty() {
            if can_drop && !recover {
                self.vp9_dropped = true;
                return Err(VpxFrameDropped.into());
            }
            return Err(anyhow!("no valid frame"));
        }
        if self.id == VpxVideoCodecId::VP9 {
            self.vp9_dropped = false;
            // Charge a recovery picture against the next exception at the actual
            // target rate. Regular CBR output is always free to arrive earlier.
            let cost_ms = if recover {
                let bits = frames.iter().map(|f| f.data.len() as u64 * 8).sum::<u64>();
                bits.div_ceil(u64::from(self.bitrate().max(1))) as i64
            } else {
                0
            };
            let next = ms.saturating_add(VP9_RECOVERY_INTERVAL_MS.max(cost_ms));
            self.vp9_recover_after = self.vp9_recover_after.max(Some(next));
        }
        Ok(Self::create_video_frame(self.id, frames))
    }

    fn request_keyframe(&mut self) -> bool {
        self.force_keyframe = true;
        true
    }

    fn yuvfmt(&self) -> crate::EncodeYuvFormat {
        self.yuvfmt.clone()
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let mut c = unsafe { *self.ctx.config.enc.to_owned() };
        let (q_min, q_max) = Self::calc_q_values(ratio);
        c.rc_min_quantizer = q_min;
        c.rc_max_quantizer = q_max;
        c.rc_target_bitrate = Self::bitrate(self.width as _, self.height as _, ratio);
        c.rc_dropframe_thresh = if ratio >= crate::codec::BR_BEST {
            0
        } else {
            25
        };
        c.rc_end_usage = if ratio >= crate::codec::BR_BEST {
            vpx_rc_mode::VPX_Q
        } else {
            vpx_rc_mode::VPX_CBR
        };
        call_vpx!(vpx_codec_enc_config_set(&mut self.ctx, &c));
        if ratio >= crate::codec::BR_BEST {
            call_vpx!(vpx_codec_control_(
                &mut self.ctx,
                VP8E_SET_CQ_LEVEL as _,
                crate::performance::refinement_quantizer(ratio)
            ));
        }
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        let c = unsafe { *self.ctx.config.enc.to_owned() };
        c.rc_target_bitrate
    }

    fn support_changing_quality(&self) -> bool {
        true
    }

    fn latency_free(&self) -> bool {
        true
    }

    fn set_speed(&mut self, value: i32) -> bool {
        self.set_cpu_used(value).is_ok()
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn disable(&self) {}
}

impl VpxEncoder {
    fn encode_frames(&mut self, ms: i64, pixels: &[u8]) -> ResultType<Vec<EncodedVideoFrame>> {
        let mut frames = Vec::new();
        for ref frame in self
            .encode(ms, pixels, STRIDE_ALIGN)
            .with_context(|| "Failed to encode")?
        {
            frames.push(Self::create_frame(frame));
        }
        if self.id == VpxVideoCodecId::VP8 {
            for ref frame in self.flush().with_context(|| "Failed to flush")? {
                frames.push(Self::create_frame(frame));
            }
        }
        Ok(frames)
    }

    pub fn encode<'a>(&'a mut self, pts: i64, data: &[u8], stride_align: usize) -> Result<EncodeFrames<'a>> {
        let bpp = if self.i444 { 24 } else { 12 };
        if data.len() < self.width * self.height * bpp / 8 {
            return Err(Error::FailedCall("len not enough".to_string()));
        }
        let fmt = if self.i444 {
            vpx_img_fmt::VPX_IMG_FMT_I444
        } else {
            vpx_img_fmt::VPX_IMG_FMT_I420
        };

        let mut image = Default::default();
        call_vpx_ptr!(vpx_img_wrap(
            &mut image,
            fmt,
            self.width as _,
            self.height as _,
            stride_align as _,
            data.as_ptr() as _,
        ));

        call_vpx!(vpx_codec_encode(
            &mut self.ctx,
            &image,
            pts as _,
            1, // Duration
            if self.force_keyframe { VPX_EFLAG_FORCE_KF as _ } else { 0 },
            VPX_DL_REALTIME as _,
        ));
        self.force_keyframe = false;

        Ok(EncodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }

    /// Notify the encoder to return any pending packets
    /// Change the realtime speed (cpu-used) on the fly. Lower is higher
    /// quality per bit and more CPU; higher is faster. VP8/VP9 only.
    pub fn set_cpu_used(&mut self, value: i32) -> Result<()> {
        call_vpx!(vpx_codec_control_(
            &mut self.ctx,
            VP8E_SET_CPUUSED as _,
            value as c_int
        ));
        Ok(())
    }

    pub fn flush<'a>(&'a mut self) -> Result<EncodeFrames<'a>> {
        call_vpx!(vpx_codec_encode(
            &mut self.ctx,
            ptr::null(),
            -1, // PTS
            1,  // Duration
            0,  // Flags
            VPX_DL_REALTIME as _,
        ));

        Ok(EncodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }

    #[inline]
    pub fn create_video_frame(
        codec_id: VpxVideoCodecId,
        frames: Vec<EncodedVideoFrame>,
    ) -> VideoFrame {
        let mut vf = VideoFrame::new();
        let vpxs = EncodedVideoFrames {
            frames: frames.into(),
            ..Default::default()
        };
        match codec_id {
            VpxVideoCodecId::VP8 => vf.set_vp8s(vpxs),
            VpxVideoCodecId::VP9 => vf.set_vp9s(vpxs),
        }
        vf
    }

    #[inline]
    fn create_frame(frame: &EncodeFrame) -> EncodedVideoFrame {
        EncodedVideoFrame {
            data: Bytes::from(frame.data.to_vec()),
            key: frame.key,
            pts: frame.pts,
            ..Default::default()
        }
    }

    fn bitrate(width: u32, height: u32, ratio: f32) -> u32 {
        let bitrate = base_bitrate(width, height) as f32;
        (bitrate * ratio) as u32
    }

    #[inline]
    fn calc_q_values(ratio: f32) -> (u32, u32) {
        if ratio >= crate::performance::STATIC_QUALITY {
            return (0, 0);
        }
        if ratio >= crate::codec::BR_BEST {
            return (0, crate::performance::refinement_quantizer(ratio));
        }
        let b = (ratio * 100.0) as u32;
        let b = std::cmp::min(b, 200);
        let q_min1 = 36;
        let q_min2 = 0;
        let q_max1 = 56;
        let q_max2 = 37;

        let t = b as f32 / 200.0;

        let mut q_min: u32 = ((1.0 - t) * q_min1 as f32 + t * q_min2 as f32).round() as u32;
        let mut q_max = ((1.0 - t) * q_max1 as f32 + t * q_max2 as f32).round() as u32;

        q_min = q_min.clamp(q_min2, q_min1);
        q_max = q_max.clamp(q_max2, q_max1);

        (q_min, q_max)
    }

    fn get_yuvfmt(width: u32, height: u32, i444: bool) -> EncodeYuvFormat {
        let mut img = Default::default();
        let fmt = if i444 {
            vpx_img_fmt::VPX_IMG_FMT_I444
        } else {
            vpx_img_fmt::VPX_IMG_FMT_I420
        };
        unsafe {
            vpx_img_wrap(
                &mut img,
                fmt,
                width as _,
                height as _,
                crate::STRIDE_ALIGN as _,
                0x1 as _,
            );
        }
        let pixfmt = if i444 { Pixfmt::I444 } else { Pixfmt::I420 };
        EncodeYuvFormat {
            pixfmt,
            w: img.w as _,
            h: img.h as _,
            stride: img.stride.map(|s| s as usize).to_vec(),
            u: img.planes[1] as usize - img.planes[0] as usize,
            v: img.planes[2] as usize - img.planes[0] as usize,
        }
    }
}

impl Drop for VpxEncoder {
    fn drop(&mut self) {
        unsafe {
            let result = vpx_codec_destroy(&mut self.ctx);
            if result != VPX_CODEC_OK {
                panic!("failed to destroy vpx codec");
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EncodeFrame<'a> {
    /// Compressed data.
    pub data: &'a [u8],
    /// Whether the frame is a keyframe.
    pub key: bool,
    /// Presentation timestamp (in timebase units).
    pub pts: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct VpxEncoderConfig {
    /// The width (in pixels).
    pub width: c_uint,
    /// The height (in pixels).
    pub height: c_uint,
    /// The bitrate ratio
    pub quality: f32,
    /// The codec
    pub codec: VpxVideoCodecId,
    /// keyframe interval
    pub keyframe_interval: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct VpxDecoderConfig {
    pub codec: VpxVideoCodecId,
}

pub struct EncodeFrames<'a> {
    ctx: &'a mut vpx_codec_ctx_t,
    iter: vpx_codec_iter_t,
}

impl<'a> Iterator for EncodeFrames<'a> {
    type Item = EncodeFrame<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            unsafe {
                let pkt = vpx_codec_get_cx_data(self.ctx, &mut self.iter);
                if pkt.is_null() {
                    return None;
                } else if (*pkt).kind == vpx_codec_cx_pkt_kind::VPX_CODEC_CX_FRAME_PKT {
                    let f = &(*pkt).data.frame;
                    return Some(Self::Item {
                        data: slice::from_raw_parts(f.buf as _, f.sz as _),
                        key: (f.flags & VPX_FRAME_IS_KEY) != 0,
                        pts: f.pts,
                    });
                } else {
                    // Ignore the packet.
                }
            }
        }
    }
}

impl VpxDecoder {
    /// Create a new decoder
    ///
    /// # Errors
    ///
    /// The function may fail if the underlying libvpx does not provide
    /// the VP9 decoder.
    pub fn new(config: VpxDecoderConfig) -> Result<Self> {
        // This is sound because `vpx_codec_ctx` is a repr(C) struct without any field that can
        // cause UB if uninitialized.
        let i = match config.codec {
            VpxVideoCodecId::VP8 => call_vpx_ptr!(vpx_codec_vp8_dx()),
            VpxVideoCodecId::VP9 => call_vpx_ptr!(vpx_codec_vp9_dx()),
        };
        let mut ctx = Default::default();
        let cfg = vpx_codec_dec_cfg_t {
            threads: if config.codec == VpxVideoCodecId::VP9 {
                crate::performance::software_codec_threads(0, 0, 8)
            } else {
                codec_thread_num(64)
            } as _,
            w: 0,
            h: 0,
        };
        /*
        unsafe {
            println!("{}", vpx_codec_get_caps(i));
        }
        */
        call_vpx!(vpx_codec_dec_init_ver(
            &mut ctx,
            i,
            &cfg,
            0,
            VPX_DECODER_ABI_VERSION as _,
        ));
        let mut decoder = Self { ctx };
        if cfg!(windows) && config.codec == VpxVideoCodecId::VP9 {
            call_vpx!(vpx_codec_control_(
                &mut decoder.ctx,
                vp8_dec_control_id::VP9D_SET_ROW_MT as _,
                1 as c_int
            ));
        }
        Ok(decoder)
    }

    /// Feed some compressed data to the encoder
    ///
    /// The `data` slice is sent to the decoder
    ///
    /// It matches a call to `vpx_codec_decode`.
    pub fn decode<'a>(&'a mut self, data: &[u8]) -> Result<DecodeFrames<'a>> {
        call_vpx!(vpx_codec_decode(
            &mut self.ctx,
            data.as_ptr(),
            data.len() as _,
            ptr::null_mut(),
            0,
        ));

        Ok(DecodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }

    /// Notify the decoder to return any pending frame
    pub fn flush<'a>(&'a mut self) -> Result<DecodeFrames<'a>> {
        call_vpx!(vpx_codec_decode(
            &mut self.ctx,
            ptr::null(),
            0,
            ptr::null_mut(),
            0
        ));
        Ok(DecodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }
}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        unsafe {
            let result = vpx_codec_destroy(&mut self.ctx);
            if result != VPX_CODEC_OK {
                panic!("failed to destroy vpx codec");
            }
        }
    }
}

pub struct DecodeFrames<'a> {
    ctx: &'a mut vpx_codec_ctx_t,
    iter: vpx_codec_iter_t,
}

impl<'a> Iterator for DecodeFrames<'a> {
    type Item = Image;
    fn next(&mut self) -> Option<Self::Item> {
        let img = unsafe { vpx_codec_get_frame(self.ctx, &mut self.iter) };
        if img.is_null() {
            return None;
        } else {
            return Some(Image(img));
        }
    }
}

// https://chromium.googlesource.com/webm/libvpx/+/bali/vpx/src/vpx_image.c
pub struct Image(*mut vpx_image_t);
impl Image {
    #[inline]
    pub fn new() -> Self {
        Self(std::ptr::null_mut())
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }

    #[inline]
    pub fn format(&self) -> vpx_img_fmt_t {
        // VPX_IMG_FMT_I420
        self.inner().fmt
    }

    #[inline]
    pub fn inner(&self) -> &vpx_image_t {
        unsafe { &*self.0 }
    }
}

impl GoogleImage for Image {
    #[inline]
    fn width(&self) -> usize {
        self.inner().d_w as _
    }

    #[inline]
    fn height(&self) -> usize {
        self.inner().d_h as _
    }

    #[inline]
    fn stride(&self) -> Vec<i32> {
        self.inner().stride.iter().map(|x| *x as i32).collect()
    }

    #[inline]
    fn planes(&self) -> Vec<*mut u8> {
        self.inner().planes.iter().map(|p| *p as *mut u8).collect()
    }

    fn chroma(&self) -> Chroma {
        match self.inner().fmt {
            vpx_img_fmt::VPX_IMG_FMT_I444 => Chroma::I444,
            _ => Chroma::I420,
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { vpx_img_free(self.0) };
        }
    }
}

unsafe impl Send for vpx_codec_ctx_t {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{EncoderCfg, BR_BEST};
    use base::message_proto::video_frame;

    fn packet(frame: VideoFrame) -> EncodedVideoFrame {
        let Some(video_frame::Union::Vp9s(mut packets)) = frame.union else {
            panic!("expected VP9");
        };
        assert_eq!(packets.frames.len(), 1);
        packets.frames.pop().unwrap()
    }

    #[test]
    fn vp9_cbr_recovers_latest_picture_without_keyframe_or_quality_change() {
        let config = VpxEncoderConfig {
            width: 320,
            height: 180,
            quality: 0.1,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        };
        let mut encoder = VpxEncoder::new(EncoderCfg::VPX(config), true).unwrap();
        let mut decoder = VpxDecoder::new(VpxDecoderConfig { codec: config.codec }).unwrap();
        let fmt = encoder.yuvfmt();
        let mut pixels = vec![0; fmt.v + fmt.stride[2] * fmt.h];
        // A noisy first keyframe consumes much more than the initial CBR buffer.
        let mut seed = 13u32;
        for pixel in &mut pixels {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *pixel = seed as u8;
        }
        let first = packet(encoder.encode_to_message(EncodeInput::YUV(&pixels), 0).unwrap());
        assert!(first.key);
        assert_eq!(decoder.decode(&first.data).unwrap().count(), 1);
        let before = unsafe { *encoder.ctx.config.enc };
        assert_eq!(before.g_lag_in_frames, 0);
        for ms in [10, VP9_RECOVERY_INTERVAL_MS - 1] {
            let err = encoder.encode_to_message(EncodeInput::YUV(&pixels), ms).unwrap_err();
            assert!(err.is::<VpxFrameDropped>(), "{}", err);
        }
        let ms = VP9_RECOVERY_INTERVAL_MS;
        let err = encoder.encode_to_message(EncodeInput::YUV(&[]), ms).unwrap_err();
        assert!(!err.is::<VpxFrameDropped>());
        assert_eq!(unsafe { (*encoder.ctx.config.enc).rc_dropframe_thresh }, 25);
        pixels[..fmt.stride[0] * 16].fill(200);
        let current = packet(encoder.encode_to_message(EncodeInput::YUV(&pixels), ms).unwrap());
        assert_eq!(current.pts, ms);
        assert!(!current.key);
        let mut decoded = decoder.decode(&current.data).unwrap();
        let image = decoded.next().unwrap();
        assert_eq!(image.chroma(), Chroma::I444);
        assert!(unsafe { *image.planes()[0] }.abs_diff(200) < 20);
        let after = unsafe { *encoder.ctx.config.enc };
        assert_eq!(after.rc_target_bitrate, before.rc_target_bitrate);
        assert_eq!(after.rc_dropframe_thresh, before.rc_dropframe_thresh);
        assert_eq!(after.rc_min_quantizer, before.rc_min_quantizer);
        assert_eq!(after.rc_max_quantizer, before.rc_max_quantizer);
        let cost_ms = (current.data.len() as u64 * 8).div_ceil(encoder.bitrate() as u64);
        assert_eq!(encoder.vp9_recover_after, Some(ms + (cost_ms as i64).max(ms)));

        encoder.set_quality(BR_BEST).unwrap();
        for pts in [ms + 1, ms + 2] {
            let frame = packet(encoder.encode_to_message(EncodeInput::YUV(&pixels), pts).unwrap());
            assert_eq!(frame.pts, pts);
        }
    }
}
