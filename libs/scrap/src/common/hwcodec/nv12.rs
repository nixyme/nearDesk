use super::{AVPixelFormat, HwRamDecoderImage};
use crate::{
    convert::{I420ToABGR, I420ToARGB, NV12ToABGR, NV12ToARGB, SplitUVPlane},
    ImageFormat, ImageRgb,
};
use hbb_common::{anyhow::Context, bail, log, ResultType};
use hwcodec::ffmpeg_ram::decode::I444Frame as YuvPlanes;
use std::time::{Duration, Instant};

const WARMUP_PAIRS: usize = 2;
const SAMPLE_PAIRS: usize = 5;
const CALIBRATION_FRAMES: usize = 2 * (WARMUP_PAIRS + SAMPLE_PAIRS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Planar,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
    rgb_stride: usize,
    format: usize,
}

#[derive(Default)]
struct Selection {
    layout: Option<Layout>,
    step: usize,
    samples: [[u128; SAMPLE_PAIRS]; 2],
    selected: Option<Path>,
}

impl Selection {
    fn path(&mut self, layout: Layout) -> Path {
        if self.layout != Some(layout) {
            *self = Self {
                layout: Some(layout),
                ..Default::default()
            };
        }
        self.selected.unwrap_or_else(|| {
            // ABBA order avoids giving the same path every first/cold frame.
            if (self.step / 2 + self.step % 2) % 2 == 0 {
                Path::Planar
            } else {
                Path::Direct
            }
        })
    }

    fn observe(&mut self, elapsed: Duration) -> bool {
        if self.selected.is_some() {
            return false;
        }
        let step = self.step;
        if step >= WARMUP_PAIRS * 2 {
            let path = (step / 2 + step % 2) % 2;
            self.samples[path][step / 2 - WARMUP_PAIRS] = elapsed.as_nanos();
        }
        self.step += 1;
        if self.step != CALIBRATION_FRAMES {
            return false;
        }
        for samples in &mut self.samples {
            samples.sort_unstable();
        }
        let planar = self.samples[0][SAMPLE_PAIRS / 2];
        let direct = self.samples[1][SAMPLE_PAIRS / 2];
        self.selected = Some(if direct.saturating_mul(100) < planar.saturating_mul(95) {
            Path::Direct
        } else {
            Path::Planar
        });
        true
    }

    fn reject_direct(&mut self) {
        self.selected = Some(Path::Planar);
    }
}

#[derive(Default)]
pub(super) struct Converter {
    selection: Selection,
}

impl Converter {
    pub(super) fn convert(
        &mut self,
        image: &HwRamDecoderImage<'_>,
        rgb: &mut ImageRgb,
        i420: &mut Vec<u8>,
    ) -> ResultType<()> {
        if image.frame.pixfmt != AVPixelFormat::AV_PIX_FMT_NV12 {
            return image.to_fmt(rgb, i420);
        }
        self.convert_nv12(&planes(image)?, rgb, i420)
    }

    pub(super) fn convert_nv12(
        &mut self,
        frame: &YuvPlanes<'_>,
        rgb: &mut ImageRgb,
        i420: &mut Vec<u8>,
    ) -> ResultType<()> {
        let layout = validate(frame, rgb)?;
        let path = self.selection.path(layout);
        // Only the initial normal frames are timed; no frame is converted twice to benchmark it.
        let start = self.selection.selected.is_none().then(Instant::now);
        match path {
            Path::Planar => planar(frame, rgb, layout, i420)?,
            Path::Direct => {
                if let Err(error) = direct(frame, rgb, layout) {
                    self.selection.reject_direct();
                    log::warn!("Direct NV12 conversion failed; using planar conversion: {error}");
                    return planar(frame, rgb, layout, i420);
                }
            }
        }
        if let Some(start) = start {
            if self.selection.observe(start.elapsed()) {
                log::info!(
                    "NV12 conversion selected {:?} for {}x{}, median planar/direct: {}/{} ns",
                    self.selection.selected,
                    layout.width,
                    layout.height,
                    self.selection.samples[0][SAMPLE_PAIRS / 2],
                    self.selection.samples[1][SAMPLE_PAIRS / 2]
                );
            }
        }
        if self.selection.selected == Some(Path::Direct) && i420.capacity() > 0 {
            *i420 = Vec::new();
        }
        Ok(())
    }
}

fn planes<'a>(image: &HwRamDecoderImage<'a>) -> ResultType<YuvPlanes<'a>> {
    let frame = image.frame;
    if frame.data.len() < 2 || frame.linesize.len() < 2 {
        bail!("Missing NV12 planes");
    }
    Ok(YuvPlanes {
        width: frame.width,
        height: frame.height,
        planes: [&frame.data[0], &frame.data[1], &[]],
        strides: [frame.linesize[0], frame.linesize[1], 0],
    })
}

fn validate(frame: &YuvPlanes<'_>, rgb: &ImageRgb) -> ResultType<Layout> {
    if frame.width <= 0
        || frame.height <= 0
        || !rgb.align().is_power_of_two()
        || !matches!(rgb.fmt(), ImageFormat::ARGB | ImageFormat::ABGR)
    {
        bail!("Invalid NV12 conversion layout");
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let sy = frame.strides[0];
    let suv = frame.strides[1];
    let uv_width = w.div_ceil(2) * 2;
    let uv_height = h.div_ceil(2);
    if sy <= 0 || suv <= 0 || (sy as usize) < w || (suv as usize) < uv_width {
        bail!("Invalid NV12 source stride");
    }
    let plane_fits = |bytes: usize, stride: usize, width: usize, height: usize| {
        (height - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(width))
            .is_some_and(|needed| bytes >= needed)
    };
    if !plane_fits(frame.planes[0].len(), sy as _, w, h)
        || !plane_fits(frame.planes[1].len(), suv as _, uv_width, uv_height)
    {
        bail!("Truncated NV12 source plane");
    }
    let stride = w
        .checked_mul(4)
        .and_then(|n| n.checked_add(rgb.align() - 1))
        .map(|n| n & !(rgb.align() - 1));
    let Some(stride) = stride.filter(|n| *n <= i32::MAX as usize) else {
        bail!("NV12 output stride overflow");
    };
    if stride.checked_mul(h).is_none_or(|len| len > isize::MAX as usize) {
        bail!("NV12 output size overflow");
    }
    Ok(Layout {
        width: w,
        height: h,
        y_stride: sy as _,
        uv_stride: suv as _,
        rgb_stride: stride,
        format: rgb.fmt() as usize,
    })
}

fn planar(
    frame: &YuvPlanes<'_>,
    rgb: &mut ImageRgb,
    layout: Layout,
    scratch: &mut Vec<u8>,
) -> ResultType<()> {
    // The luma plane already has the required layout. Only split interleaved chroma.
    let w = layout.width.div_ceil(2);
    let h = layout.height.div_ceil(2);
    let size = w.checked_mul(h).context("NV12 chroma size overflow")?;
    scratch.resize(size * 2, 0);
    let (u, v) = scratch.split_at_mut(size);
    let convert = match rgb.fmt() {
        ImageFormat::ARGB => I420ToARGB,
        ImageFormat::ABGR => I420ToABGR,
        _ => bail!("Unsupported NV12 destination format"),
    };
    rgb.raw.resize(layout.rgb_stride * layout.height, 0);
    let rc = unsafe {
        SplitUVPlane(
            frame.planes[1].as_ptr(), frame.strides[1],
            u.as_mut_ptr(), w as _, v.as_mut_ptr(), w as _, w as _, h as _,
        );
        convert(
            frame.planes[0].as_ptr(), frame.strides[0],
            u.as_ptr(), w as _, v.as_ptr(), w as _,
            rgb.raw.as_mut_ptr(), layout.rgb_stride as _, frame.width, frame.height,
        )
    };
    if rc != 0 {
        bail!("NV12 planar conversion failed: {rc}");
    }
    rgb.w = layout.width;
    rgb.h = layout.height;
    Ok(())
}

fn direct(frame: &YuvPlanes<'_>, rgb: &mut ImageRgb, layout: Layout) -> ResultType<()> {
    rgb.raw.resize(layout.rgb_stride * layout.height, 0);
    let convert = match rgb.fmt() {
        ImageFormat::ARGB => NV12ToARGB,
        ImageFormat::ABGR => NV12ToABGR,
        _ => bail!("Unsupported NV12 destination format"),
    };
    // validate checked visible row lengths, strides, destination alignment and arithmetic.
    let rc = unsafe {
        convert(
            frame.planes[0].as_ptr(),
            frame.strides[0],
            frame.planes[1].as_ptr(),
            frame.strides[1],
            rgb.raw.as_mut_ptr(),
            layout.rgb_stride as _,
            frame.width,
            frame.height,
        )
    };
    if rc != 0 {
        bail!("NV12 conversion failed: {rc}");
    }
    rgb.w = layout.width;
    rgb.h = layout.height;
    Ok(())
}

#[cfg(test)]
#[path = "nv12_tests.rs"]
mod tests;
