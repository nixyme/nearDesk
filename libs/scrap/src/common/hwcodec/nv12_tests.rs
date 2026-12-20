use super::super::{CodecInfo, DecodeContext, DecodeFrame, Decoder, HwRamDecoder};
use super::*;
use hwcodec::ffmpeg::AVHWDeviceType;
use std::hint::black_box;

fn frame(w: usize, h: usize, padding: usize) -> DecodeFrame {
    let sy = w + padding;
    let suv = w.div_ceil(2) * 2 + padding;
    DecodeFrame {
        pixfmt: AVPixelFormat::AV_PIX_FMT_NV12,
        width: w as _,
        height: h as _,
        key: true,
        data: vec![
            (0..sy * h)
                .map(|i| (i.wrapping_mul(37).wrapping_add(i / 97)) as u8)
                .collect(),
            (0..suv * h.div_ceil(2))
                .map(|i| (i.wrapping_mul(73).wrapping_add(i / 17)) as u8)
                .collect(),
        ],
        linesize: vec![sy as _, suv as _],
    }
}

fn sample_layout() -> Layout {
    Layout {
        width: 1920,
        height: 1080,
        y_stride: 1920,
        uv_stride: 1920,
        rgb_stride: 7680,
        format: ImageFormat::ARGB as _,
    }
}

fn calibrate(selection: &mut Selection, layout: Layout, planar: u64, direct: u64) {
    for _ in 0..CALIBRATION_FRAMES {
        let cost = match selection.path(layout) {
            Path::Planar => planar,
            Path::Direct => direct,
        };
        selection.observe(Duration::from_nanos(cost));
    }
}

#[test]
fn faster_direct_path_is_selected_without_a_permanent_probe_loop() {
    let mut selection = Selection::default();
    let layout = sample_layout();
    calibrate(&mut selection, layout, 1000, 700);
    assert_eq!(selection.selected, Some(Path::Direct));
    for _ in 0..100 {
        assert_eq!(selection.path(layout), Path::Direct);
    }
    assert_eq!(selection.step, CALIBRATION_FRAMES);
    assert!(!selection.observe(Duration::from_secs(10)));
}

#[test]
fn slower_or_marginal_direct_path_keeps_the_existing_conversion() {
    for direct in [1600, 1000, 960, 950] {
        let mut selection = Selection::default();
        calibrate(&mut selection, sample_layout(), 1000, direct);
        assert_eq!(selection.selected, Some(Path::Planar));
    }
}

#[test]
fn warmup_and_one_outlier_do_not_choose_the_slower_path() {
    let mut selection = Selection::default();
    let layout = sample_layout();
    for step in 0..CALIBRATION_FRAMES {
        let path = selection.path(layout);
        let cost = if step < WARMUP_PAIRS * 2 {
            1000000
        } else if step == WARMUP_PAIRS * 2 + 1 {
            999999
        } else if path == Path::Direct {
            600
        } else {
            1000
        };
        selection.observe(Duration::from_nanos(cost));
    }
    assert_eq!(selection.selected, Some(Path::Direct));
}

#[test]
fn layout_changes_recalibrate_and_decoder_instances_do_not_share_policy() {
    let layout = sample_layout();
    let mut selection = Selection::default();
    calibrate(&mut selection, layout, 1000, 500);
    let mut changed = layout;
    changed.rgb_stride += 64;
    assert_eq!(selection.path(changed), Path::Planar);
    assert_eq!(selection.step, 0);
    assert_eq!(selection.selected, None);
    calibrate(&mut selection, changed, 1000, 2000);
    assert_eq!(selection.selected, Some(Path::Planar));
    assert_eq!(Selection::default().selected, None);
}

#[test]
fn a_failed_direct_path_stays_on_planar_until_the_layout_changes() {
    let layout = sample_layout();
    let mut selection = Selection::default();
    calibrate(&mut selection, layout, 1000, 500);
    selection.reject_direct();
    for _ in 0..20 {
        assert_eq!(selection.path(layout), Path::Planar);
    }
    let mut changed = layout;
    changed.format = ImageFormat::ABGR as _;
    selection.path(changed);
    assert_eq!(selection.selected, None);
}

#[test]
fn direct_matches_planar_pixels_for_color_formats_odd_sizes_and_strides() {
    for (w, h) in [
        (1, 1),
        (2, 2),
        (15, 7),
        (16, 8),
        (17, 9),
        (31, 15),
        (32, 16),
        (33, 17),
        (65, 33),
        (1919, 1079),
    ] {
        for padding in [0, 13] {
            let source = frame(w, h, padding);
            let image = HwRamDecoderImage { frame: &source };
            for format in [ImageFormat::ARGB, ImageFormat::ABGR] {
                for align in [1usize, 16, 64] {
                    let mut fast = ImageRgb::new(format, align);
                    let mut old = fast.clone();
                    let mut borrowed = planes(&image).unwrap();
                    let layout = validate(&borrowed, &fast).unwrap();
                    borrowed.planes[0] = &source.data[0][..(h - 1) * layout.y_stride + w];
                    borrowed.planes[1] = &source.data[1][..(h.div_ceil(2) - 1) * layout.uv_stride + w.div_ceil(2) * 2];
                    fast.raw = vec![0xa5; layout.rgb_stride * h];
                    old.raw = fast.raw.clone();
                    let mut split = fast.clone();
                    let mut scratch = Vec::new();
                    direct(&borrowed, &mut fast, layout).unwrap();
                    planar(&borrowed, &mut split, layout, &mut scratch).unwrap();
                    image.to_fmt(&mut old, &mut Vec::new()).unwrap();
                    assert_eq!(scratch.len(), 2 * w.div_ceil(2) * h.div_ceil(2));
                    assert!(split.raw == old.raw, "split chroma differs at {}x{}", w, h);
                    assert_eq!((fast.w, fast.h), (w, h));
                    assert!(
                        fast.raw == old.raw,
                        "pixels differ: {}x{}, padding={}, {:?}, align={}, first differing byte={:?}",
                        w, h, padding, format, align,
                        fast.raw.iter().zip(&old.raw).position(|(a,b)| a != b)
                    );
                    for y in 0..h {
                        assert!(fast.raw
                            [y * layout.rgb_stride + w * 4..(y + 1) * layout.rgb_stride]
                            .iter()
                            .all(|p| *p == 0xa5));
                    }
                }
            }
        }
    }
}

#[test]
fn planar_chroma_regions_include_the_entire_last_row_without_overlap() {
    let (offsets, len) = super::super::i420_layout(&[96, 64, 64], 33).unwrap();
    assert_eq!(offsets, [96 * 33, 96 * 33 + 64 * 17]);
    assert_eq!(len, 96 * 33 + 2 * 64 * 17);
    assert!(super::super::i420_layout(&[96, 64, 64], -1).is_err());
    assert!(super::super::i420_layout(&[96, -64, 64], 33).is_err());
    assert!(super::super::i420_layout(&[96, 64], 33).is_err());
}

#[test]
fn truncated_planes_invalid_strides_and_formats_are_rejected_before_conversion() {
    let assert_bad = |source: DecodeFrame, rgb: ImageRgb| {
        let mut converter = Converter::default();
        let mut rgb = rgb;
        let before = rgb.raw.clone();
        assert!(converter
            .convert(
                &HwRamDecoderImage { frame: &source },
                &mut rgb,
                &mut Vec::new()
            )
            .is_err());
        assert_eq!(rgb.raw, before);
        assert_eq!(converter.selection.step, 0);
    };
    let rgb = || {
        let mut rgb = ImageRgb::new(ImageFormat::ARGB, 1);
        rgb.raw = vec![42; 32];
        rgb
    };
    let mut source = frame(17, 9, 0);
    source.data[0].pop();
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.data[1].pop();
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.linesize[1] = 17;
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.linesize[0] = -17;
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.linesize.pop();
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.data.pop();
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.width = 0;
    assert_bad(source, rgb());
    let mut source = frame(17, 9, 0);
    source.height = -9;
    assert_bad(source, rgb());
    for align in [0, 3, usize::MAX, usize::MAX / 2 + 1] {
        let mut rgb = rgb();
        rgb.align = align;
        assert_bad(frame(17, 9, 0), rgb);
    }
    let mut unsupported = rgb();
    unsupported.fmt = ImageFormat::Raw;
    assert_bad(frame(17, 9, 0), unsupported);
}

#[test]
fn every_calibration_frame_is_presented_with_unchanged_pixels() {
    let source = frame(319, 179, 13);
    let image = HwRamDecoderImage { frame: &source };
    let mut old = ImageRgb::new(ImageFormat::ARGB, 64);
    image.to_fmt(&mut old, &mut Vec::new()).unwrap();
    let mut converter = Converter::default();
    let mut rgb = ImageRgb::new(ImageFormat::ARGB, 64);
    let mut scratch = Vec::new();
    for index in 0..CALIBRATION_FRAMES + 4 {
        converter.convert(&image, &mut rgb, &mut scratch).unwrap();
        assert!(rgb.raw == old.raw, "pixels changed during calibration");
        assert_eq!(
            converter.selection.step,
            (index + 1).min(CALIBRATION_FRAMES)
        );
    }
    assert!(converter.selection.selected.is_some());
}

#[test]
fn selecting_direct_releases_the_unused_intermediate_image() {
    let source = frame(320, 180, 0);
    let image = HwRamDecoderImage { frame: &source };
    let mut rgb = ImageRgb::new(ImageFormat::ARGB, 1);
    let mut scratch = Vec::new();
    image.to_fmt(&mut rgb, &mut scratch).unwrap();
    assert!(!scratch.is_empty());
    let mut converter = Converter::default();
    converter.selection.layout = Some(validate(&planes(&image).unwrap(), &rgb).unwrap());
    converter.selection.selected = Some(Path::Direct);
    converter.convert(&image, &mut rgb, &mut scratch).unwrap();
    assert_eq!(scratch.capacity(), 0);
}

#[test]
fn h264_and_hevc_software_fallback_keep_their_decoded_pixels() {
    for (name, data) in [
        (
            "h264",
            &include_bytes!("fixtures/software-fallback.h264")[..],
        ),
        (
            "hevc",
            &include_bytes!("fixtures/software-fallback.h265")[..],
        ),
    ] {
        let context = DecodeContext {
            name: name.into(),
            device_type: AVHWDeviceType::AV_HWDEVICE_TYPE_NONE,
            thread_count: 1,
        };
        let mut old = HwRamDecoder {
            decoder: Decoder::new(context.clone()).unwrap(),
            info: CodecInfo::default(),
            nv12: Converter::default(),
        };
        let mut updated = HwRamDecoder {
            decoder: Decoder::new(context).unwrap(),
            info: CodecInfo::default(),
            nv12: Converter::default(),
        };
        let mut expected = ImageRgb::new(ImageFormat::ARGB, 1);
        let mut actual = expected.clone();
        for image in old.decode(data).unwrap() {
            image.to_fmt(&mut expected, &mut Vec::new()).unwrap();
        }
        assert!(!expected.raw.is_empty());
        let mut chroma = None;
        assert!(updated
            .decode_to_rgb(data, &mut actual, &mut Vec::new(), &mut chroma)
            .unwrap());
        assert_eq!(chroma, Some(base::message_proto::Chroma::I420));
        assert_eq!((actual.w, actual.h), (expected.w, expected.h));
        assert!(
            actual.raw == expected.raw,
            "decoded pixels differ for {}",
            name
        );
        assert_eq!(updated.nv12.selection.layout, None);
    }
}

#[test]
#[ignore = "explicit conversion benchmark; not an end-to-end or competitor measurement"]
fn conversion_benchmark() {
    extern "C" {
        fn MaskCpuFlags(mask: i32) -> i32;
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe {
                MaskCpuFlags(-1);
            }
        }
    }
    let mask = std::env::var("RUSTDESK_NV12_CPU_MASK").unwrap_or_else(|_| "native".into());
    let cpu = match mask.as_str() {
        "native" => -1,
        "ssse3" => 0x71,
        "scalar" => 1,
        _ => panic!("unknown CPU mask"),
    };
    let flags = unsafe { MaskCpuFlags(cpu) };
    let _restore = Restore;
    println!("mask,flags,width,height,path,p50_ms,p95_ms,equal,selected");
    for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
        let source = frame(w, h, 0);
        let image = HwRamDecoderImage { frame: &source };
        let mut rgb = ImageRgb::new(ImageFormat::ARGB, 1);
        let mut scratch = Vec::new();
        let borrowed = planes(&image).unwrap();
        let layout = validate(&borrowed, &rgb).unwrap();
        let mut converter = Converter::default();
        let mut adaptive_scratch = Vec::new();
        for _ in 0..CALIBRATION_FRAMES {
            converter
                .convert(&image, &mut rgb, &mut adaptive_scratch)
                .unwrap();
        }
        let mut samples = [Vec::new(), Vec::new(), Vec::new()];
        let mut expected = ImageRgb::new(ImageFormat::ARGB, 1);
        image.to_fmt(&mut expected, &mut Vec::new()).unwrap();
        for round in 0..36 {
            for offset in 0..3 {
                let path = (round + offset) % 3;
                let at = Instant::now();
                match path {
                    0 => planar(&borrowed, &mut rgb, layout, &mut scratch).unwrap(),
                    1 => direct(&borrowed, &mut rgb, layout).unwrap(),
                    _ => converter
                        .convert(&image, &mut rgb, &mut adaptive_scratch)
                        .unwrap(),
                }
                let elapsed = at.elapsed().as_secs_f64() * 1000.0;
                if round >= 4 {
                    samples[path].push(elapsed);
                }
                black_box(&rgb.raw);
                assert_eq!(rgb.raw, expected.raw);
            }
        }
        for (index, label) in ["planar", "direct", "adaptive"].iter().enumerate() {
            samples[index].sort_by(f64::total_cmp);
            println!(
                "{mask},{flags},{w},{h},{label},{:.5},{:.5},true,{:?}",
                samples[index][16], samples[index][30], converter.selection.selected
            );
        }
    }
}
