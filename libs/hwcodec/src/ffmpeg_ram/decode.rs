#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use super::Priority;
use crate::common::TEST_TIMEOUT_MS;
use crate::ffmpeg::{init_av_log, AVHWDeviceType::*};

use crate::{
    common::DataFormat::*,
    ffmpeg::{AVHWDeviceType, AVPixelFormat},
    ffmpeg_ram::{
        ffmpeg_ram_decode, ffmpeg_ram_free_decoder, ffmpeg_ram_new_decoder, CodecInfo,
        AV_NUM_DATA_POINTERS,
    },
};
use log::error;
use std::{
    ffi::{c_void, CString},
    os::raw::c_int,
    slice::from_raw_parts,
    time::Instant,
    vec,
};

#[derive(Debug, Clone)]
pub struct DecodeContext {
    pub name: String,
    pub device_type: AVHWDeviceType,
    pub thread_count: i32,
}

pub struct DecodeFrame {
    pub pixfmt: AVPixelFormat,
    pub width: i32,
    pub height: i32,
    pub data: Vec<Vec<u8>>,
    pub linesize: Vec<i32>,
    pub key: bool,
}

impl std::fmt::Display for DecodeFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = String::from("data:");
        for data in self.data.iter() {
            s.push_str(format!("{} ", data.len()).as_str());
        }
        s.push_str(", linesize:");
        for linesize in self.linesize.iter() {
            s.push_str(format!("{} ", linesize).as_str());
        }

        write!(
            f,
            "fixfmt:{}, width:{}, height:{},key:{}, {}",
            self.pixfmt as i32, self.width, self.height, self.key, s,
        )
    }
}

struct DecodeCallback<'a> {
    frames: &'a mut Vec<DecodeFrame>,
    reusable_i444: &'a mut Option<DecodeFrame>,
}

pub struct Decoder {
    codec: *mut c_void,
    frames: *mut Vec<DecodeFrame>,
    reusable_i444: Option<DecodeFrame>,
    pub ctx: DecodeContext,
}

unsafe impl Send for Decoder {}
unsafe impl Sync for Decoder {}

enum OpenMode {
    Probe,
    Playback(bool),
    #[cfg(windows)]
    Adapter(i64),
}

impl Decoder {
    pub fn new(ctx: DecodeContext) -> Result<Self, ()> {
        Self::open(ctx, OpenMode::Probe)
    }

    pub fn new_for_playback(ctx: DecodeContext, cuda_i444: bool) -> Result<Self, ()> {
        Self::open(ctx, OpenMode::Playback(cuda_i444))
    }

    /// Prepare only the device. The first real picture still selects its
    /// chroma format, hardware backend and frame pool through get_format.
    #[cfg(windows)]
    pub fn new_prepared_playback(ctx: DecodeContext, cuda_i444: bool) -> Result<Self, ()> {
        if ctx.device_type != AV_HWDEVICE_TYPE_D3D11VA {
            return Err(());
        }
        Self::new_for_playback(ctx, cuda_i444)?.prepare_device()
    }

    /// Use the exact probed device or, for recovery without a probe, a different vendor.
    #[cfg(windows)]
    pub fn new_adapter_playback(ctx: DecodeContext, luid: Option<i64>) -> Result<Self, ()> {
        Self::open(ctx, OpenMode::Adapter(luid.unwrap_or_default()))?.prepare_device()
    }

    #[cfg(windows)]
    fn prepare_device(self) -> Result<Self, ()> {
        // The decoder is exclusively owned here and has never accepted input.
        let status = unsafe { super::ffmpeg_ram_prepare_playback_device(self.codec) };
        (status == 0).then_some(self).ok_or(())
    }

    fn open(ctx: DecodeContext, _mode: OpenMode) -> Result<Self, ()> {
        init_av_log();
        let name = CString::new(ctx.name.as_str()).map_err(|_| ())?;
        let device = ctx.device_type as _;
        let threads = ctx.thread_count;
        unsafe {
            let codec = match _mode {
                #[cfg(windows)]
                OpenMode::Adapter(luid) => super::ffmpeg_ram_new_adapter_decoder(
                    name.as_ptr(), device, threads, Some(Decoder::callback), luid,
                ),
                #[cfg(windows)]
                OpenMode::Playback(cuda_i444) => super::ffmpeg_ram_new_playback_decoder(
                    name.as_ptr(), device, threads, Some(Decoder::callback), cuda_i444 as i32,
                ),
                _ => ffmpeg_ram_new_decoder(name.as_ptr(), device, threads, Some(Decoder::callback)),
            };

            if codec.is_null() {
                return Err(());
            }

            Ok(Decoder {
                codec,
                frames: Box::into_raw(Box::new(Vec::<DecodeFrame>::new())),
                reusable_i444: None,
                ctx,
            })
        }
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<&mut Vec<DecodeFrame>, i32> {
        unsafe {
            let frames = &mut *self.frames;
            // Keep one full-chroma image allocated: freeing three 4K planes on
            // every packet makes the next copy fault fresh pages back into RAM.
            if frames.last().is_some_and(|f| f.pixfmt == AVPixelFormat::AV_PIX_FMT_YUV444P) {
                self.reusable_i444 = frames.pop();
            }
            frames.clear();
            let mut output = DecodeCallback { frames, reusable_i444: &mut self.reusable_i444 };
            let ret = ffmpeg_ram_decode(
                self.codec,
                packet.as_ptr(),
                packet.len() as c_int,
                &mut output as *mut _ as *const c_void,
            );

            if ret < 0 {
                Err(ret)
            } else {
                Ok(&mut *self.frames)
            }
        }
    }

    #[cfg(windows)]
    pub fn decode_no_output(&mut self, packet: &[u8]) -> Result<(), i32> {
        let ret = unsafe {
            crate::ffmpeg_ram::ffmpeg_ram_decode_no_output(
                self.codec,
                packet.as_ptr(),
                packet.len() as c_int,
            )
        };
        if ret < 0 { Err(ret) } else { Ok(()) }
    }

    unsafe extern "C" fn callback(
        obj: *const c_void,
        width: c_int,
        height: c_int,
        pixfmt: c_int,
        linesizes: *mut c_int,
        datas: *mut *mut u8,
        key: c_int,
    ) {
        let format = match pixfmt {
            0 => AVPixelFormat::AV_PIX_FMT_YUV420P,
            5 => AVPixelFormat::AV_PIX_FMT_YUV444P,
            23 => AVPixelFormat::AV_PIX_FMT_NV12,
            _ => {
                error!("unsupported pixfmt {pixfmt}");
                return;
            }
        };
        let output = &mut *(obj as *mut DecodeCallback<'_>);
        let frames = &mut output.frames;
        let datas = from_raw_parts(datas, AV_NUM_DATA_POINTERS as _);
        let linesizes = from_raw_parts(linesizes, AV_NUM_DATA_POINTERS as _);

        let mut frame = DecodeFrame {
            pixfmt: format,
            width,
            height,
            data: vec![],
            linesize: vec![],
            key: key != 0,
        };

        if pixfmt == AVPixelFormat::AV_PIX_FMT_YUV420P as c_int {
            let y = from_raw_parts(datas[0], (linesizes[0] * height) as usize).to_vec();
            let u = from_raw_parts(datas[1], (linesizes[1] * height / 2) as usize).to_vec();
            let v = from_raw_parts(datas[2], (linesizes[2] * height / 2) as usize).to_vec();

            frame.data.push(y);
            frame.data.push(u);
            frame.data.push(v);

            frame.linesize.push(linesizes[0]);
            frame.linesize.push(linesizes[1]);
            frame.linesize.push(linesizes[2]);

            frames.push(frame);
        } else if format == AVPixelFormat::AV_PIX_FMT_YUV444P {
            let mut frame = output.reusable_i444.take().unwrap_or(frame);
            frame.width = width;
            frame.height = height;
            frame.key = key != 0;
            frame.linesize.clear();
            frame.data.resize_with(3, Vec::new);
            for plane in 0..3 {
                let length = (linesizes[plane].max(0) as usize)
                    .checked_mul(height.max(0) as usize)
                    .filter(|length| *length <= isize::MAX as usize);
                if width <= 0 || height <= 0 || linesizes[plane] < width
                    || datas[plane].is_null()
                {
                    error!("invalid YUV444P plane layout");
                    return;
                }
                let Some(length) = length else {
                    error!("YUV444P plane size overflow");
                    return;
                };
                frame.data[plane].resize(length, 0);
                frame.data[plane].copy_from_slice(from_raw_parts(datas[plane], length));
                frame.linesize.push(linesizes[plane]);
            }
            frames.push(frame);
        } else if pixfmt == AVPixelFormat::AV_PIX_FMT_NV12 as c_int {
            let y = from_raw_parts(datas[0], (linesizes[0] * height) as usize).to_vec();
            let uv = from_raw_parts(datas[1], (linesizes[1] * height / 2) as usize).to_vec();

            frame.data.push(y);
            frame.data.push(uv);

            frame.linesize.push(linesizes[0]);
            frame.linesize.push(linesizes[1]);

            frames.push(frame);
        } else {
            error!("unsupported pixfmt {}", pixfmt as i32);
        }
    }

    pub fn available_decoders() -> Vec<CodecInfo> {
        use log::debug;

        #[allow(unused_mut)]
        let mut codecs: Vec<CodecInfo> = vec![];
        // windows disable nvdec to avoid gpu stuck
        #[cfg(target_os = "linux")]
        {
            let (nv, _, _) = crate::common::supported_gpu(false);
            debug!("Linux GPU support detected - NV: {}", nv);
            if nv {
                codecs.push(CodecInfo {
                    name: "h264".to_owned(),
                    format: H264,
                    hwdevice: AV_HWDEVICE_TYPE_CUDA,
                    priority: Priority::Good as _,
                    ..Default::default()
                });
                codecs.push(CodecInfo {
                    name: "hevc".to_owned(),
                    format: H265,
                    hwdevice: AV_HWDEVICE_TYPE_CUDA,
                    priority: Priority::Good as _,
                    ..Default::default()
                });
            }
        }

        #[cfg(target_os = "windows")]
        {
            codecs.append(&mut vec![
                CodecInfo {
                    name: "h264".to_owned(),
                    format: H264,
                    hwdevice: AV_HWDEVICE_TYPE_D3D11VA,
                    priority: Priority::Best as _,
                    ..Default::default()
                },
                CodecInfo {
                    name: "hevc".to_owned(),
                    format: H265,
                    hwdevice: AV_HWDEVICE_TYPE_D3D11VA,
                    priority: Priority::Best as _,
                    ..Default::default()
                },
            ]);
        }

        #[cfg(target_os = "linux")]
        {
            codecs.append(&mut vec![
                CodecInfo {
                    name: "h264".to_owned(),
                    format: H264,
                    hwdevice: AV_HWDEVICE_TYPE_VAAPI,
                    priority: Priority::Good as _,
                    ..Default::default()
                },
                CodecInfo {
                    name: "hevc".to_owned(),
                    format: H265,
                    hwdevice: AV_HWDEVICE_TYPE_VAAPI,
                    priority: Priority::Good as _,
                    ..Default::default()
                },
            ]);
        }

        #[cfg(target_os = "macos")]
        {
            let (_, _, h264, h265) = crate::common::get_video_toolbox_codec_support();
            debug!(
                "VideoToolbox decode support - H264: {}, H265: {}",
                h264, h265
            );
            if h264 {
                codecs.push(CodecInfo {
                    name: "h264".to_owned(),
                    format: H264,
                    hwdevice: AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                    priority: Priority::Best as _,
                    ..Default::default()
                });
            }
            if h265 {
                codecs.push(CodecInfo {
                    name: "hevc".to_owned(),
                    format: H265,
                    hwdevice: AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                    priority: Priority::Best as _,
                    ..Default::default()
                });
            }
        }

        let mut res = Vec::<CodecInfo>::new();
        let buf264 = &crate::common::DATA_H264_720P[..];
        let buf265 = &crate::common::DATA_H265_720P[..];

        for codec in codecs {
            // Skip if this format already exists in results
            if res
                .iter()
                .any(|existing: &CodecInfo| existing.format == codec.format)
            {
                continue;
            }

            debug!(
                "Testing decoder: {} (hwdevice: {:?})",
                codec.name, codec.hwdevice
            );

            let c = DecodeContext {
                name: codec.name.clone(),
                device_type: codec.hwdevice,
                thread_count: 4,
            };

            match Decoder::new(c) {
                Ok(mut decoder) => {
                    debug!("Decoder {} created successfully", codec.name);
                    let data = match codec.format {
                        H264 => buf264,
                        H265 => buf265,
                        _ => {
                            log::error!("Unsupported format: {:?}, skipping", codec.format);
                            continue;
                        }
                    };

                    let start = Instant::now();

                    match decoder.decode(data) {
                        Ok(_) => {
                            let elapsed = start.elapsed().as_millis();

                            if elapsed < TEST_TIMEOUT_MS as _ {
                                debug!("Decoder {} test passed", codec.name);
                                res.push(codec);
                            } else {
                                debug!(
                                    "Decoder {} test failed - timeout: {}ms",
                                    codec.name, elapsed
                                );
                            }
                        }
                        Err(err) => {
                            debug!("Decoder {} test failed with error: {}", codec.name, err);
                        }
                    }
                }
                Err(_) => {
                    debug!("Failed to create decoder {}", codec.name);
                }
            }
        }

        let soft = CodecInfo::soft();
        if let Some(c) = soft.h264 {
            res.push(c);
        }
        if let Some(c) = soft.h265 {
            res.push(c);
        }

        res
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            ffmpeg_ram_free_decoder(self.codec);
            self.codec = std::ptr::null_mut();
            let _ = Box::from_raw(self.frames);
        }
    }
}

#[cfg(test)]
mod full_chroma_tests {
    use super::*;

    #[test]
    fn callback_copies_all_chroma_rows_including_odd_height_and_padding() {
        let mut planes = [vec![17u8; 15], vec![43; 15], vec![211; 15]];
        let mut data = [std::ptr::null_mut(); AV_NUM_DATA_POINTERS as usize];
        let mut strides = [0; AV_NUM_DATA_POINTERS as usize];
        for i in 0..3 { data[i] = planes[i].as_mut_ptr(); strides[i] = 5; }
        let mut frames = Vec::<DecodeFrame>::new();
        let mut reusable = None;
        let mut output = DecodeCallback { frames: &mut frames, reusable_i444: &mut reusable };
        unsafe { Decoder::callback(&mut output as *mut _ as _, 3, 3, 5,
            strides.as_mut_ptr(), data.as_mut_ptr(), 1); }
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, planes);
        assert_eq!(frames[0].pixfmt, AVPixelFormat::AV_PIX_FMT_YUV444P);
        let pointers: Vec<_> = frames[0].data.iter().map(|plane| plane.as_ptr()).collect();
        let mut reusable = frames.pop();
        planes[2].fill(7);
        let mut output = DecodeCallback { frames: &mut frames, reusable_i444: &mut reusable };
        unsafe { Decoder::callback(&mut output as *mut _ as _, 3, 3, 5,
            strides.as_mut_ptr(), data.as_mut_ptr(), 0); }
        assert_eq!(frames[0].data, planes);
        assert!(!frames[0].key);
        assert_eq!(frames[0].data.iter().map(|plane| plane.as_ptr()).collect::<Vec<_>>(), pointers);
    }

    #[test]
    fn unknown_pixel_format_is_rejected_without_constructing_an_invalid_enum() {
        let mut frames = Vec::<DecodeFrame>::new();
        let mut reusable = None;
        let mut output = DecodeCallback { frames: &mut frames, reusable_i444: &mut reusable };
        unsafe { Decoder::callback(&mut output as *mut _ as _, 3, 3, 999,
            std::ptr::null_mut(), std::ptr::null_mut(), 1); }
        assert!(frames.is_empty());
    }
}

#[cfg(all(test, windows))]
mod reference_decode_tests {
    use super::*;
    use crate::ffmpeg_ram::ffmpeg_ram_decode_no_output;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static OUTPUTS: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn playback_preserves_pixels_across_hevc_chroma_and_size_changes() {
        let context = |device_type| DecodeContext {
            name: "hevc".into(), device_type, thread_count: 1,
        };
        let mut software = Decoder::new(context(AV_HWDEVICE_TYPE_NONE)).unwrap();
        let mut playback = Decoder::new_for_playback(context(AV_HWDEVICE_TYPE_D3D11VA), false).unwrap();
        let full = include_bytes!("../res/full-chroma-96x64.h265").as_slice();
        let main = include_bytes!("../res/720p.h265").as_slice();
        for (packet, full_chroma) in [(full, true), (main, false), (full, true)] {
            let expected = software.decode(packet).unwrap().last().unwrap();
            let got = playback.decode(packet).unwrap().last().unwrap();
            assert_eq!((got.width, got.height), (expected.width, expected.height));
            if full_chroma {
                assert_eq!(got.pixfmt, AVPixelFormat::AV_PIX_FMT_YUV444P);
            }
            // NV12 and planar 4:2:0 share the luma layout. In 4:4:4 all
            // three planes must match the software decoder through every row.
            for plane in 0..if full_chroma { 3 } else { 1 } {
                let width = expected.width as usize;
                for y in 0..expected.height as usize {
                    let a = y * got.linesize[plane] as usize;
                    let b = y * expected.linesize[plane] as usize;
                    assert_eq!(&got.data[plane][a..a + width], &expected.data[plane][b..b + width]);
                }
            }
        }
    }

    unsafe extern "C" fn count_output(
        _: *const c_void, _: c_int, _: c_int, _: c_int,
        _: *mut c_int, _: *mut *mut u8, _: c_int,
    ) {
        OUTPUTS.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn no_output_drains_frames_and_normal_output_resumes() {
        let data = crate::common::DATA_H265_720P;
        unsafe {
            let decoder = ffmpeg_ram_new_decoder(
                b"hevc\0".as_ptr() as _,
                AVHWDeviceType::AV_HWDEVICE_TYPE_NONE as _,
                1,
                Some(count_output),
            );
            assert!(!decoder.is_null());
            assert_eq!(ffmpeg_ram_decode(decoder, data.as_ptr(), data.len() as _, std::ptr::null()), 0);
            let first = OUTPUTS.load(Ordering::Relaxed);
            assert!(first > 0);
            for _ in 0..4 {
                assert_eq!(ffmpeg_ram_decode_no_output(decoder, data.as_ptr(), data.len() as _), 0);
            }
            assert_eq!(OUTPUTS.load(Ordering::Relaxed), first);
            assert!(ffmpeg_ram_decode_no_output(decoder, std::ptr::null(), 0) < 0);
            assert_eq!(OUTPUTS.load(Ordering::Relaxed), first);
            assert_eq!(ffmpeg_ram_decode(decoder, data.as_ptr(), data.len() as _, std::ptr::null()), 0);
            assert_eq!(OUTPUTS.load(Ordering::Relaxed), 2 * first);
            ffmpeg_ram_free_decoder(decoder);
        }
    }
}

#[cfg(windows)]
#[path = "decode/i444.rs"]
mod i444;
#[cfg(windows)]
pub use i444::{DecodedFrameRef, I444Frame};
