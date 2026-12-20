use super::HwRamDecoder;
use crate::{
    convert::{I420ToABGR, I420ToARGB, I444ToABGR, I444ToARGB},
    ImageFormat, ImageRgb,
};
use base::message_proto::Chroma;
use hbb_common::{anyhow::anyhow, bail, ResultType};
use hwcodec::ffmpeg_ram::decode::{DecodedFrameRef, I444Frame as YuvPlanes};

pub(super) fn decode(
    decoder: &mut HwRamDecoder,
    data: &[u8],
    rgb: &mut ImageRgb,
    i420: &mut Vec<u8>,
    chroma: &mut Option<Chroma>,
) -> ResultType<bool> {
    let mut converted = false;
    let native = &mut decoder.decoder;
    let converter = &mut decoder.nv12;
    native
        .decode_with_i444(data, |frame| {
            let (result, current_chroma) = match frame {
                DecodedFrameRef::I444(frame) => (convert(&frame, rgb, Chroma::I444), Chroma::I444),
                DecodedFrameRef::I420(frame) => (convert(&frame, rgb, Chroma::I420), Chroma::I420),
                DecodedFrameRef::Nv12(frame) => (converter.convert_nv12(&frame, rgb, i420), Chroma::I420),
            };
            match result {
                Ok(()) => {
                    converted = true;
                    *chroma = Some(current_chroma);
                }
                Err(error) => hbb_common::log::debug!("Decoded image conversion failed: {error}"),
            }
        })
        .map_err(|e| anyhow!(e))?;
    Ok(converted)
}

fn convert(frame: &YuvPlanes<'_>, rgb: &mut ImageRgb, chroma: Chroma) -> ResultType<()> {
    if frame.width <= 0 || frame.height <= 0 || !rgb.align().is_power_of_two() {
        bail!("Invalid planar YUV layout");
    }
    let (w, h) = (frame.width as usize, frame.height as usize);
    for i in 0..3 {
        let (cols, rows) = if i != 0 && chroma == Chroma::I420 {
            (w.div_ceil(2), h.div_ceil(2))
        } else {
            (w, h)
        };
        let length = (rows - 1)
            .checked_mul(frame.strides[i].max(0) as usize)
            .and_then(|n| n.checked_add(cols));
        if frame.strides[i] < cols as i32 || length.is_none_or(|n| frame.planes[i].len() < n) {
            bail!("Truncated YUV plane");
        }
    }
    let stride = w
        .checked_mul(4)
        .and_then(|n| n.checked_add(rgb.align() - 1))
        .map(|n| n & !(rgb.align() - 1))
        .filter(|n| *n <= i32::MAX as usize)
        .ok_or_else(|| anyhow!("YUV output stride overflow"))?;
    let length = stride
        .checked_mul(h)
        .filter(|n| *n <= isize::MAX as usize)
        .ok_or_else(|| anyhow!("YUV output size overflow"))?;
    let convert = match (chroma, rgb.fmt()) {
        (Chroma::I444, ImageFormat::ARGB) => I444ToARGB,
        (Chroma::I444, ImageFormat::ABGR) => I444ToABGR,
        (Chroma::I420, ImageFormat::ARGB) => I420ToARGB,
        (Chroma::I420, ImageFormat::ABGR) => I420ToABGR,
        _ => bail!("Unsupported planar YUV conversion"),
    };
    rgb.raw.resize(length, 0);
    let ret = unsafe {
        convert(
            frame.planes[0].as_ptr(),
            frame.strides[0],
            frame.planes[1].as_ptr(),
            frame.strides[1],
            frame.planes[2].as_ptr(),
            frame.strides[2],
            rgb.raw.as_mut_ptr(),
            stride as _,
            frame.width,
            frame.height,
        )
    };
    if ret != 0 {
        bail!("YUV conversion failed: {ret}");
    }
    rgb.w = w;
    rgb.h = h;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::HwRamDecoderImage;
    use hwcodec::{
        ffmpeg::{AVHWDeviceType, AVPixelFormat},
        ffmpeg_ram::decode::{DecodeContext, DecodeFrame, Decoder},
    };

    #[test]
    fn borrowed_conversion_matches_owned_for_both_channels_and_odd_padded_rows() {
        let planes: Vec<Vec<u8>> = (0..3)
            .map(|p| (0..15).map(|i| (p * 51 + i * 13) as u8).collect())
            .collect();
        let mut owned = DecodeFrame {
            pixfmt: AVPixelFormat::AV_PIX_FMT_YUV444P,
            width: 3,
            height: 3,
            data: planes.clone(),
            linesize: vec![5; 3],
            key: false,
        };
        let mut borrowed = YuvPlanes {
            width: 3,
            height: 3,
            strides: [5; 3],
            planes: [&planes[0][..13], &planes[1][..13], &planes[2][..13]],
        };
        for chroma in [Chroma::I444, Chroma::I420] {
            if chroma == Chroma::I420 {
                owned.pixfmt = AVPixelFormat::AV_PIX_FMT_YUV420P;
                borrowed.planes[1] = &planes[1][..7];
                borrowed.planes[2] = &planes[2][..7];
            }
            for format in [ImageFormat::ARGB, ImageFormat::ABGR] {
                let mut expected = ImageRgb::new(format, 64);
                let mut actual = ImageRgb::new(format, 64);
                HwRamDecoderImage { frame: &owned }
                    .to_fmt(&mut expected, &mut Vec::new())
                    .unwrap();
                convert(&borrowed, &mut actual, chroma).unwrap();
                assert_eq!(actual.raw, expected.raw);
                assert_eq!((actual.w, actual.h), (3, 3));
            }
        }
    }

    #[test]
    fn rejects_truncation_without_replacing_the_previous_image() {
        let planes = [17u8; 13];
        let mut frame = YuvPlanes {
            width: 3,
            height: 3,
            strides: [5; 3],
            planes: [&planes; 3],
        };
        let mut rgb = ImageRgb::new(ImageFormat::ABGR, 64);
        rgb.raw = vec![19; 64];
        frame.planes[1] = &planes[..12];
        assert!(convert(&frame, &mut rgb, Chroma::I444).is_err());
        frame.planes[1] = &planes[..6];
        assert!(convert(&frame, &mut rgb, Chroma::I420).is_err());
        assert_eq!(rgb.raw, vec![19; 64]);
    }

    #[test]
    fn native_subsampled_output_preserves_owned_fallback_pixels() {
        let create = || {
            Decoder::new(DecodeContext {
                name: "hevc".into(),
                device_type: AVHWDeviceType::AV_HWDEVICE_TYPE_NONE,
                thread_count: 1,
            })
            .unwrap()
        };
        for data in [
            include_bytes!("fixtures/software-fallback.h265").as_slice(),
            include_bytes!("../../../../hwcodec/src/res/720p.h265").as_slice(),
        ] {
            let mut owned = create();
            let mut borrowed = create();
            let mut expected = ImageRgb::new(ImageFormat::ABGR, 64);
            let mut actual = ImageRgb::new(ImageFormat::ABGR, 64);
            for _ in 0..4 {
                let images = owned.decode(data).unwrap();
                for frame in images.iter() {
                    HwRamDecoderImage { frame }
                        .to_fmt(&mut expected, &mut Vec::new())
                        .unwrap();
                }
                let mut visited = 0;
                borrowed
                    .decode_with_i444(data, |frame| {
                        let DecodedFrameRef::I420(frame) = frame else {
                            panic!("fixture is subsampled");
                        };
                        convert(&frame, &mut actual, Chroma::I420).unwrap();
                        visited += 1;
                    })
                    .unwrap();
                assert_eq!(visited, images.len());
                assert_eq!(actual.raw, expected.raw);
            }
        }
    }
}
