use super::{DecodeCallback, DecodeFrame, Decoder};
use crate::ffmpeg_ram::{ffmpeg_ram_decode_with_callback, AV_NUM_DATA_POINTERS};
use std::{
    ffi::{c_int, c_void},
    slice,
};

pub struct I444Frame<'a> {
    pub width: i32,
    pub height: i32,
    pub planes: [&'a [u8]; 3],
    pub strides: [i32; 3],
}

pub enum DecodedFrameRef<'a> {
    I444(I444Frame<'a>),
    Other(&'a DecodeFrame),
}

struct Output<'a, F> {
    fallback: DecodeCallback<'a>,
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
        let mut output = Output {
            fallback: DecodeCallback {
                frames,
                reusable_i444: &mut self.reusable_i444,
            },
            visit,
            invalid: false,
        };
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
    key: c_int,
) where
    F: for<'a> FnMut(DecodedFrameRef<'a>),
{
    let output = &mut *(obj as *mut Output<'_, F>);
    if format != 5 {
        output.fallback.frames.clear();
        Decoder::callback(
            &mut output.fallback as *mut _ as _,
            width,
            height,
            format,
            strides,
            data,
            key,
        );
        for frame in output.fallback.frames.iter() {
            (output.visit)(DecodedFrameRef::Other(frame));
        }
        return;
    }
    let Some(frame) = borrow_frame(width, height, strides, data) else {
        output.invalid = true;
        return;
    };
    (output.visit)(DecodedFrameRef::I444(frame));
}

unsafe fn borrow_frame<'a>(
    width: i32,
    height: i32,
    strides: *const i32,
    data: *const *mut u8,
) -> Option<I444Frame<'a>> {
    if width <= 0 || height <= 0 || strides.is_null() || data.is_null() {
        return None;
    }
    let strides = slice::from_raw_parts(strides, AV_NUM_DATA_POINTERS as usize);
    let data = slice::from_raw_parts(data, AV_NUM_DATA_POINTERS as usize);
    let mut planes = [&[][..]; 3];
    for i in 0..3 {
        if strides[i] < width || data[i].is_null() {
            return None;
        }
        let length = (height as usize - 1)
            .checked_mul(strides[i] as usize)?
            .checked_add(width as usize)
            .filter(|n| *n <= isize::MAX as usize)?;
        planes[i] = slice::from_raw_parts(data[i], length);
    }
    Some(I444Frame {
        width,
        height,
        planes,
        strides: [strides[0], strides[1], strides[2]],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrows_visible_odd_rows_without_requiring_last_row_padding() {
        let mut storage = [vec![17; 13], vec![43; 13], vec![211; 13]];
        let mut pointers = [std::ptr::null_mut(); AV_NUM_DATA_POINTERS as usize];
        let mut strides = [0; AV_NUM_DATA_POINTERS as usize];
        for i in 0..3 {
            pointers[i] = storage[i].as_mut_ptr();
            strides[i] = 5;
        }
        let frame = unsafe { borrow_frame(3, 3, strides.as_ptr(), pointers.as_ptr()) }.unwrap();
        for i in 0..3 {
            assert_eq!(frame.planes[i].as_ptr(), storage[i].as_ptr());
            assert_eq!(frame.planes[i].len(), 13);
            assert_eq!(frame.strides[i], 5);
        }
    }

    #[test]
    fn rejects_invalid_plane_layouts_before_constructing_slices() {
        let mut storage = [1u8; 9];
        let mut pointers = [storage.as_mut_ptr(); AV_NUM_DATA_POINTERS as usize];
        let mut strides = [3; AV_NUM_DATA_POINTERS as usize];
        unsafe {
            assert!(borrow_frame(0, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(3, -1, strides.as_ptr(), pointers.as_ptr()).is_none());
            assert!(borrow_frame(3, 3, std::ptr::null(), pointers.as_ptr()).is_none());
            strides[1] = 2;
            assert!(borrow_frame(3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
            strides[1] = 3;
            pointers[2] = std::ptr::null_mut();
            assert!(borrow_frame(3, 3, strides.as_ptr(), pointers.as_ptr()).is_none());
        }
    }

    #[test]
    fn mixed_formats_are_visited_in_native_output_order() {
        fn deliver<F>(
            output: &mut Output<'_, F>,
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
        let mut frames = Vec::new();
        let mut reusable = None;
        let mut seen = Vec::new();
        let mut output = Output {
            fallback: DecodeCallback {
                frames: &mut frames,
                reusable_i444: &mut reusable,
            },
            visit: |frame: DecodedFrameRef<'_>| {
                seen.push(match frame {
                    DecodedFrameRef::I444(frame) => (5, frame.planes[0][0]),
                    DecodedFrameRef::Other(frame) => (frame.pixfmt as i32, frame.data[0][0]),
                })
            },
            invalid: false,
        };
        for format in [5, 0, 5] {
            deliver(&mut output, format, &mut strides, &mut data);
        }
        assert!(!output.invalid);
        drop(output);
        assert_eq!(seen, [(5, 17), (0, 17), (5, 17)]);
    }
}
