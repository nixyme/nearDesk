use crate::{
    common::{DataFormat::*, Driver::*},
    ffmpeg::init_av_log,
    vram::{amf, ffmpeg, inner::DecodeCalls, mfx, nv, DecodeContext},
};
use log::trace;
use std::ffi::c_void;

pub struct Decoder {
    calls: DecodeCalls,
    codec: *mut c_void,
    frames: *mut Vec<DecodeFrame>,
    pub ctx: DecodeContext,
}

unsafe impl Send for Decoder {}
unsafe impl Sync for Decoder {}

extern "C" {
    fn hwcodec_get_d3d11_texture_width_height(
        texture: *mut c_void,
        width: *mut i32,
        height: *mut i32,
    );
}

impl Decoder {
    pub fn new(ctx: DecodeContext) -> Result<Self, ()> {
        init_av_log();
        let calls = match ctx.driver {
            NV => nv::decode_calls(),
            AMF => amf::decode_calls(),
            MFX => mfx::decode_calls(),
            FFMPEG => ffmpeg::decode_calls(),
        };
        unsafe {
            let codec = (calls.new)(
                ctx.device.unwrap_or(std::ptr::null_mut()),
                ctx.luid,
                ctx.data_format as i32,
            );
            if codec.is_null() {
                return Err(());
            }
            Ok(Self {
                calls,
                codec,
                frames: Box::into_raw(Box::new(Vec::<DecodeFrame>::new())),
                ctx,
            })
        }
    }

    pub fn output_i444(&self) -> bool {
        self.ctx.driver == NV && unsafe { nv::nv_decoder_output_i444(self.codec) }
    }

    /// Output of the most recent submit, valid until the next submit or drop.
    pub fn frames(&self) -> &[DecodeFrame] {
        unsafe { (&*self.frames).as_slice() }
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<&mut Vec<DecodeFrame>, i32> {
        self.decode_packet(packet, true)
    }

    /// Decode every packet in order. Backends with reference-only submission can
    /// leave the output empty until the caller needs a presentable texture.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        output: bool,
    ) -> Result<&mut Vec<DecodeFrame>, i32> {
        let len = i32::try_from(packet.len()).map_err(|_| -1)?;
        let data = packet.as_ptr() as *mut u8;
        unsafe {
            (&mut *self.frames).clear();
            let ret = match (&self.ctx.driver, output) {
                (NV, false) => nv::nv_decode_no_output(self.codec, data, len),
                (MFX, false) => mfx::mfx_decode_no_output(self.codec, data, len),
                (FFMPEG, false) => ffmpeg::ffmpeg_vram_decode_no_output(self.codec, data, len),
                _ => (self.calls.decode)(
                    self.codec,
                    data,
                    len,
                    Some(Self::callback),
                    self.frames as *mut c_void,
                ),
            };

            if ret != 0 {
                Err(ret)
            } else {
                Ok(&mut *self.frames)
            }
        }
    }

    unsafe extern "C" fn callback(texture: *mut c_void, obj: *const c_void) {
        let frames = &mut *(obj as *mut Vec<DecodeFrame>);
        let mut width = 0;
        let mut height = 0;
        hwcodec_get_d3d11_texture_width_height(texture, &mut width, &mut height);

        let frame = DecodeFrame {
            texture,
            width,
            height,
        };
        frames.push(frame);
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            (self.calls.destroy)(self.codec);
            self.codec = std::ptr::null_mut();
            let _ = Box::from_raw(self.frames);
            trace!("Decoder dropped");
        }
    }
}

pub struct DecodeFrame {
    pub texture: *mut c_void,
    pub width: i32,
    pub height: i32,
}

pub fn available() -> Vec<DecodeContext> {
    use log::debug;

    let mut codecs: Vec<_> = vec![];
    codecs.extend(
        nv::possible_support_decoders()
            .into_iter()
            .filter(|n| n.data_format == H265)
            .map(|n| (NV, n)),
    );
    codecs.append(
        &mut ffmpeg::possible_support_decoders()
            .drain(..)
            .map(|n| (FFMPEG, n))
            .collect(),
    );
    codecs.append(
        &mut amf::possible_support_decoders()
            .drain(..)
            .map(|n| (AMF, n))
            .collect(),
    );
    codecs.append(
        &mut mfx::possible_support_decoders()
            .drain(..)
            .map(|n| (MFX, n))
            .collect(),
    );

    let inputs: Vec<DecodeContext> = codecs
        .drain(..)
        .map(|(driver, n)| DecodeContext {
            hevc_i444: false,
            device: None,
            driver: driver.clone(),
            vendor: driver, // Initially set vendor same as driver, will be updated by test results
            data_format: n.data_format,
            luid: 0,
        })
        .collect();

    let mut outputs = Vec::<DecodeContext>::new();
    let mut exclude_luid_formats = Vec::<(i64, i32)>::new();
    let buf264 = &crate::common::DATA_H264_720P[..];
    let buf265 = &crate::common::DATA_H265_720P[..];

    for input in inputs {
        debug!(
            "Testing vram decoder: driver={:?}, format={:?}",
            input.driver, input.data_format
        );

        let test = match input.driver {
            NV => nv::decode_calls().test,
            AMF => amf::decode_calls().test,
            MFX => mfx::decode_calls().test,
            FFMPEG => ffmpeg::decode_calls().test,
        };

        let mut luids: Vec<i64> = vec![0; crate::vram::MAX_ADATERS];
        let mut vendors: Vec<i32> = vec![0; crate::vram::MAX_ADATERS];
        let mut desc_count: i32 = 0;

        let data = match input.data_format {
            H264 => buf264,
            H265 if input.driver == NV => &include_bytes!("../res/full-chroma-256x192.h265")[..],
            H265 => buf265,
            _ => {
                debug!("Unsupported data format: {:?}, skipping", input.data_format);
                continue;
            }
        };

        let (excluded_luids, exclude_formats): (Vec<i64>, Vec<i32>) = exclude_luid_formats
            .iter()
            .map(|(luid, format)| (*luid, *format))
            .unzip();

        let result = unsafe {
            test(
                luids.as_mut_ptr(),
                vendors.as_mut_ptr(),
                luids.len() as _,
                &mut desc_count,
                input.data_format as i32,
                data.as_ptr() as *mut u8,
                data.len() as _,
                excluded_luids.as_ptr(),
                exclude_formats.as_ptr(),
                exclude_luid_formats.len() as i32,
            )
        };

        if result == 0 {
            if desc_count as usize <= luids.len() {
                debug!(
                    "vram decoder test passed: driver={:?}, adapters={}",
                    input.driver, desc_count
                );
                for i in 0..desc_count as usize {
                    let mut input = input.clone();
                    input.luid = luids[i];
                    input.vendor = match vendors[i] {
                        0 => NV,
                        1 => AMF,
                        2 => MFX,
                        _ => {
                            log::error!(
                                "Unexpected vendor value encountered: {}. Skipping.",
                                vendors[i]
                            );
                            continue;
                        }
                    };
                    if input.driver == NV {
                        // The same decoder also receives ordinary HEVC after a stream change.
                        let Ok(mut decoder) = Decoder::new(input.clone()) else {
                            continue;
                        };
                        if !decoder.decode(buf265).is_ok_and(|frames| !frames.is_empty()) {
                            continue;
                        }
                        input.hevc_i444 = true;
                    } else if !(input.driver == FFMPEG && input.vendor == MFX && input.data_format == H265) {
                        // Keep both proven Intel HEVC paths available for recovery.
                        // The preferred decoder remains D3D11VA.
                        exclude_luid_formats.push((luids[i], input.data_format as i32));
                    }
                    outputs.push(input);
                }
            }
        } else {
            debug!(
                "vram decoder test failed: driver={:?}, error={}",
                input.driver, result
            );
        }
    }

    outputs
}
