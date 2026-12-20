use super::Decoder;
use crate::{
    ffmpeg::AVPixelFormat,
    ffmpeg_ram::{ffmpeg_ram_decode_with_callback, AV_NUM_DATA_POINTERS},
};
use std::{
    ffi::{c_int, c_void},
    slice,
};

pub struct YuvPlanes<'a> {
    pub width: i32,
    pub height: i32,
    pub planes: [&'a [u8]; 3],
    pub strides: [i32; 3],
}

pub use YuvPlanes as I444Frame;

pub enum DecodedFrameRef<'a> {
    I444(YuvPlanes<'a>),
    I420(YuvPlanes<'a>),
    Nv12(YuvPlanes<'a>),
}

struct Output<F> {
    visit: F,
    invalid: bool,
}

impl Decoder {
    // Borrowed planes cannot escape the synchronous callback or survive the next decode.
    pub fn decode_with_i444<F>(&mut self, packet: &[u8], visit: F) -> Result<(), i32>
    where
        F: for<'a> FnMut(DecodedFrameRef<'a>),
    {
        let length = c_int::try_from(packet.len()).map_err(|_| -1)?;
        let frames = unsafe { &mut *self.frames };
        if frames
            .last()
            .is_some_and(|f| f.pixfmt == crate::ffmpeg::AVPixelFormat::AV_PIX_FMT_YUV444P)
        {
            self.reusable_i444 = frames.pop();
        }
        frames.clear();
        let mut output = Output { visit, invalid: false };
        let ret = unsafe {
            ffmpeg_ram_decode_with_callback(
                self.codec,
                packet.as_ptr(),
                length,
                &mut output as *mut _ as _,
                Some(callback::<F>),
            )
        };
        if ret < 0 {
            return Err(ret);
        }
        if output.invalid {
            return Err(-1);
        }
        Ok(())
    }
}

unsafe extern "C" fn callback<F>(
    obj: *const c_void,
    width: c_int,
    height: c_int,
    format: c_int,
    strides: *mut c_int,
    data: *mut *mut u8,
    _key: c_int,
) where
    F: for<'a> FnMut(DecodedFrameRef<'a>),
{
    let output = &mut *(obj as *mut Output<F>);
    use AVPixelFormat::*;
    let format = match format {
        0 => AV_PIX_FMT_YUV420P,
        5 => AV_PIX_FMT_YUV444P,
        23 => AV_PIX_FMT_NV12,
        _ => {
            log::error!("unsupported pixfmt {format}");
            return;
        }
    };
    let Some(frame) = borrow_frame(format, width, height, strides, data) else {
        output.invalid = true;
        return;
    };
    (output.visit)(match format {
        AV_PIX_FMT_YUV444P => DecodedFrameRef::I444(frame),
        AV_PIX_FMT_YUV420P => DecodedFrameRef::I420(frame),
        AV_PIX_FMT_NV12 => DecodedFrameRef::Nv12(frame),
    });
}

unsafe fn borrow_frame<'a>(
    format: AVPixelFormat,
    width: i32,
    height: i32,
    strides: *const i32,
    data: *const *mut u8,
) -> Option<YuvPlanes<'a>> {
    if width <= 0 || height <= 0 || strides.is_null() || data.is_null() {
        return None;
    }
    let strides = slice::from_raw_parts(strides, AV_NUM_DATA_POINTERS as usize);
    let data = slice::from_raw_parts(data, AV_NUM_DATA_POINTERS as usize);
    let mut planes = [&[][..]; 3];
    let nv12 = format == AVPixelFormat::AV_PIX_FMT_NV12;
    let mut lines = [0; 3];
    for i in 0..if nv12 { 2 } else { 3 } {
        let (mut cols, mut rows) = (width as usize, height as usize);
        if i != 0 && format != AVPixelFormat::AV_PIX_FMT_YUV444P {
            cols = cols.div_ceil(2) * if nv12 { 2 } else { 1 };
            rows = rows.div_ceil(2);
        }
        if strides[i] <= 0 || (strides[i] as usize) < cols || data[i].is_null() {
            return None;
        }
        let length = (rows - 1)
            .checked_mul(strides[i] as usize)?
            .checked_add(cols)
            .filter(|n| *n <= isize::MAX as usize)?;
        planes[i] = slice::from_raw_parts(data[i], length);
        lines[i] = strides[i];
    }
    Some(YuvPlanes {
        width,
        height,
        planes,
        strides: lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use AVPixelFormat::*;

    #[test]
    fn borrows_visible_odd_rows_without_requiring_last_row_padding() {
        let mut storage = [vec![17; 13], vec![43; 13], vec![211; 13]];
        let mut pointers = [std::ptr::null_mut(); AV_NUM_DATA_POINTERS as usize];
        let mut strides = [0; AV_NUM_DATA_POINTERS as usize];
        for i in 0..3 {
            pointers[i] = storage[i].as_mut_ptr();
            strides[i] = 5;
        }
        let frame = unsafe {
            borrow_frame(AV_PIX_FMT_YUV444P, 3, 3, strides.as_ptr(), pointers.as_ptr())
        }.unwrap();
        for i in 0..3 {
            assert_eq!(frame.planes[i].as_ptr(), storage[i].as_ptr());
            assert_eq!(frame.planes[i].len(), 13);
            assert_eq!(frame.strides[i], 5);
        }
        let planar = unsafe {
            borrow_frame(AV_PIX_FMT_YUV420P, 3, 3, strides.as_ptr(), pointers.as_ptr())
        }.unwrap();
        assert_eq!(planar.planes.map(|p| p.len()), [13, 7, 7]);
        assert_eq!(planar.planes[2].as_ptr(), storage[2].as_ptr());
        pointers[2] = std::ptr::null_mut();
        let nv12 = unsafe {
            borrow_frame(AV_PIX_FMT_NV12, 3, 3, strides.as_ptr(), pointers.as_ptr())
        }.unwrap();
        assert_eq!(nv12.planes.map(|p| p.len()), [13, 9, 0]);
        assert_eq!(nv12.planes[1].as_ptr(), storage[1].as_ptr());
    }

    #[test]
    fn rejects_invalid_plane_layouts_before_constructing_slices() {
        let mut storage = [1u8; 9];
        let mut pointers = [storage.as_mut_ptr(); AV_NUM_DATA_POINTERS as usize];
        let mut strides = [3; AV_NUM_DATA_POINTERS as usize];
        unsafe {
            let fmt = AV_PIX_FMT_YUV444P;
            assert!(borrow_frame(fmt, 0, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(fmt, 3, -1, strides.as_ptr(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(fmt, 3, 3, std::ptr::null(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(AV_PIX_FMT_NV12, 3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            strides[1] = 2;
            assert!(borrow_frame(fmt, 3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            strides[1] = 3;
            pointers[2] = std::ptr::null_mut();
            assert!(borrow_frame(fmt, 3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(AV_PIX_FMT_YUV420P, 3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
        }
    }

    #[test]
    fn mixed_formats_are_visited_in_native_output_order() {
        fn deliver<F>(
            output: &mut Output<F>,
            format: i32,
            strides: &mut [i32; 8],
            data: &mut [*mut u8; 8],
        ) where
            F: for<'a> FnMut(DecodedFrameRef<'a>),
        {
            unsafe {
                callback::<F>(
                    output as *mut _ as _,
                    2,
                    2,
                    format,
                    strides.as_mut_ptr(),
                    data.as_mut_ptr(),
                    0,
                );
            }
        }
        let mut plane = [17u8; 4];
        let mut data = [plane.as_mut_ptr(); 8];
        let mut strides = [2; 8];
        let mut seen = Vec::new();
        let mut output = Output {
            visit: |frame: DecodedFrameRef<'_>| {
                seen.push(match frame {
                    DecodedFrameRef::I444(frame) => (5, frame.planes[0][0]),
                    DecodedFrameRef::I420(frame) => (0, frame.planes[0][0]),
                    DecodedFrameRef::Nv12(frame) => (23, frame.planes[0][0]),
                })
            },
            invalid: false,
        };
        for format in [5, 0, 23, 5] {
            deliver(&mut output, format, &mut strides, &mut data);
        }
        assert!(!output.invalid);
        drop(output);
        assert_eq!(seen, [(5, 17), (0, 17), (23, 17), (5, 17)]);
    }
}
