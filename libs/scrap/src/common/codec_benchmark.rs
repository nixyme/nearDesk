//! Deterministic local microbenchmark; never captures the desktop or connects to a peer.
use super::{
    aom::{AomDecoder, AomEncoder, AomEncoderConfig},
    codec::{EncoderApi, EncoderCfg, BR_BEST},
    *,
};
use std::{cell::Cell, time::Instant};

thread_local! {
    static THREADS: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn thread_override() -> Option<usize> {
    THREADS.with(Cell::get)
}

fn env<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key)
        .ok()
        .map(|s| s.parse().ok().expect(key))
        .unwrap_or(default)
}

fn desktop(bgra: &mut [u8], w: usize, h: usize, frame: usize, scrolling: bool) {
    for y in 0..h {
        for x in 0..w {
            let yy = y + if scrolling { frame * 5 } else { 0 };
            let text = x % 480 > 30
                && x % 480 < 440
                && yy % 24 < 12
                && x % 9 < 6
                && ((x / 9 * 13 + yy / 24 * 7) % 17 < 13);
            let window = x >= (frame * 17) % (w - w / 4)
                && x < (frame * 17) % (w - w / 4) + w / 4
                && y >= h / 3
                && y < h / 3 + h / 4;
            let p = &mut bgra[(y * w + x) * 4..][..4];
            if window {
                p.copy_from_slice(&[
                    (x % 220 + 16) as u8,
                    (yy % 220 + 16) as u8,
                    ((x + yy) % 220 + 16) as u8,
                    255,
                ]);
            } else if text {
                p.copy_from_slice(&[30, (x / 480 % 3 * 30 + 20) as u8, 40, 255]);
            } else {
                p.copy_from_slice(&[246, 244, 240, 255]);
            }
        }
    }
}

fn convert(bgra: &[u8], w: usize, h: usize, fmt: &EncodeYuvFormat, yuv: &mut Vec<u8>) {
    yuv.resize(fmt.v + fmt.stride[2] * fmt.h, 0);
    let p = yuv.as_mut_ptr();
    let rc = unsafe {
        ARGBToI444(
            bgra.as_ptr(),
            (w * 4) as _,
            p,
            fmt.stride[0] as _,
            p.add(fmt.u),
            fmt.stride[1] as _,
            p.add(fmt.v),
            fmt.stride[2] as _,
            w as _,
            h as _,
        )
    };
    assert_eq!(rc, 0);
}

fn compare(
    image: &impl GoogleImage,
    source: &[u8],
    fmt: &EncodeYuvFormat,
    w: usize,
    h: usize,
) -> (u64, u64) {
    assert_eq!((image.width(), image.height()), (w, h));
    assert_eq!(image.chroma(), Chroma::I444);
    let planes = image.planes();
    let strides = image.stride();
    let mut error = 0u64;
    let mut hash = 0xcbf29ce484222325u64;
    for (plane, offset) in [0, fmt.u, fmt.v].iter().enumerate() {
        for y in 0..h {
            let row = unsafe {
                std::slice::from_raw_parts(planes[plane].add(y * strides[plane] as usize), w)
            };
            for (x, pixel) in row.iter().enumerate() {
                let d = i64::from(*pixel) - i64::from(source[offset + y * fmt.stride[plane] + x]);
                error += (d * d) as u64;
                hash = (hash ^ u64::from(*pixel)).wrapping_mul(0x100000001b3);
            }
        }
    }
    (error, hash)
}

fn mean(samples: &[f64]) -> f64 {
    samples.iter().sum::<f64>() / samples.len() as f64
}

fn percentile(samples: &[f64], fraction: f64) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    sorted[((sorted.len() - 1) as f64 * fraction).ceil() as usize]
}

// Run with --release --ignored --exact common::codec_benchmark::software_pipeline --nocapture
// RUSTDESK_BENCH_{WIDTH,HEIGHT,FRAMES,REPEATS,THREADS,CODEC,SCROLL,QUALITY} controls the workload.
#[test]
#[ignore = "explicit performance benchmark; timings are not correctness assertions"]
fn software_pipeline() {
    let w = env("RUSTDESK_BENCH_WIDTH", 1920usize);
    let h = env("RUSTDESK_BENCH_HEIGHT", 1080usize);
    let count = env("RUSTDESK_BENCH_FRAMES", 48usize);
    let repeats = env("RUSTDESK_BENCH_REPEATS", 3usize);
    let scrolling = env("RUSTDESK_BENCH_SCROLL", false);
    let quality = env("RUSTDESK_BENCH_QUALITY", BR_BEST);
    let codec = std::env::var("RUSTDESK_BENCH_CODEC").unwrap_or_else(|_| "vp9".into());
    let threads =
        std::env::var("RUSTDESK_BENCH_THREADS").unwrap_or_else(|_| "auto,1,4,8,16".into());
    assert!(w >= 64 && h >= 64 && count > 0 && repeats > 0);
    assert!(codec == "vp9" || codec == "av1");
    println!("codec,width,height,scroll,quality,threads,repeat,frames,convert_ms,encode_ms,encode_p95_ms,decode_ms,rgb_ms,bytes_per_frame,yuv_psnr,decoded_hash");
    for repeat in 0..repeats {
        let mut order: Vec<_> = threads.split(',').collect();
        if repeat % 2 != 0 {
            order.reverse();
        }
        for label in order {
            THREADS.with(|s| {
                s.set(if label == "auto" {
                    None
                } else {
                    Some(label.parse().unwrap())
                })
            });
            let mut encoder: Box<dyn EncoderApi> = if codec == "vp9" {
                Box::new(
                    VpxEncoder::new(
                        EncoderCfg::VPX(VpxEncoderConfig {
                            width: w as _,
                            height: h as _,
                            quality,
                            codec: VpxVideoCodecId::VP9,
                            keyframe_interval: None,
                        }),
                        true,
                    )
                    .unwrap(),
                )
            } else {
                Box::new(
                    AomEncoder::new(
                        EncoderCfg::AOM(AomEncoderConfig {
                            width: w as _,
                            height: h as _,
                            quality,
                            keyframe_interval: None,
                        }),
                        true,
                    )
                    .unwrap(),
                )
            };
            let mut vpx = (codec == "vp9").then(|| {
                VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP9,
                })
                .unwrap()
            });
            let mut aom = (codec == "av1").then(|| AomDecoder::new().unwrap());
            let fmt = encoder.yuvfmt();
            let mut bgra = vec![0; w * h * 4];
            let mut source = Vec::new();
            let mut rgb = ImageRgb::new(ImageFormat::ARGB, 64);
            let (mut convert_ms, mut encode_ms, mut decode_ms, mut rgb_ms) =
                (vec![], vec![], vec![], vec![]);
            let (mut size, mut error, mut hash, mut decoded) = (0usize, 0u64, 0u64, 0usize);
            for frame in 0..count + 4 {
                desktop(&mut bgra, w, h, frame, scrolling);
                let start = Instant::now();
                convert(&bgra, w, h, &fmt, &mut source);
                let conversion = start.elapsed().as_secs_f64() * 1000.0;
                let start = Instant::now();
                let message = encoder
                    .encode_to_message(EncodeInput::YUV(&source), (frame * 3) as _)
                    .unwrap();
                let encoding = start.elapsed().as_secs_f64() * 1000.0;
                let packets = match message.union.unwrap() {
                    video_frame::Union::Vp9s(packets) | video_frame::Union::Av1s(packets) => {
                        packets
                    }
                    _ => panic!("unexpected codec"),
                };
                assert_eq!(packets.frames.len(), 1, "every input must emit one frame");
                let packet = &packets.frames[0];
                // Keep the two concrete image types inside their owning decoder's borrow.
                macro_rules! decode {
                    ($decoder:expr) => {{
                        let start = Instant::now();
                        let mut images = $decoder.decode(&packet.data).unwrap();
                        let image = images.next().expect("decoded frame");
                        assert!(images.next().is_none());
                        let decoding = start.elapsed().as_secs_f64() * 1000.0;
                        let start = Instant::now();
                        image.to(&mut rgb);
                        let conversion_rgb = start.elapsed().as_secs_f64() * 1000.0;
                        let (sse, digest) = compare(&image, &source, &fmt, w, h);
                        if frame >= 4 {
                            decode_ms.push(decoding);
                            rgb_ms.push(conversion_rgb);
                            error += sse;
                            hash = hash.rotate_left(1) ^ digest;
                            decoded += 1;
                        }
                    }};
                }
                if let Some(decoder) = vpx.as_mut() {
                    decode!(decoder);
                }
                if let Some(decoder) = aom.as_mut() {
                    decode!(decoder);
                }
                if frame >= 4 {
                    convert_ms.push(conversion);
                    encode_ms.push(encoding);
                    size += packet.data.len();
                }
            }
            assert_eq!(decoded, count);
            let mse = error as f64 / (count * w * h * 3) as f64;
            let psnr = 10.0 * (255.0f64.powi(2) / mse).log10();
            println!("{codec},{w},{h},{scrolling},{quality},{label},{repeat},{count},{:.4},{:.4},{:.4},{:.4},{:.4},{:.0},{psnr:.4},{hash:016x}",
                mean(&convert_ms), mean(&encode_ms), percentile(&encode_ms, 0.95), mean(&decode_ms), mean(&rgb_ms), size as f64 / count as f64);
        }
    }
    THREADS.with(|s| s.set(None));
}

#[test]
fn parallel_decoders_match_serial_pixels_including_lossless_refresh() {
    for codec in ["vp9", "av1"] {
        for (w, h) in [(641, 359), (1920, 1080), (3840, 2160)] {
            THREADS.with(|s| s.set(Some(8)));
            let mut encoder: Box<dyn EncoderApi> = if codec == "vp9" {
                Box::new(
                    VpxEncoder::new(
                        EncoderCfg::VPX(VpxEncoderConfig {
                            width: w as _,
                            height: h as _,
                            quality: BR_BEST,
                            codec: VpxVideoCodecId::VP9,
                            keyframe_interval: None,
                        }),
                        true,
                    )
                    .unwrap(),
                )
            } else {
                Box::new(
                    AomEncoder::new(
                        EncoderCfg::AOM(AomEncoderConfig {
                            width: w as _,
                            height: h as _,
                            quality: BR_BEST,
                            keyframe_interval: None,
                        }),
                        true,
                    )
                    .unwrap(),
                )
            };
            let mut vpx_parallel = (codec == "vp9").then(|| {
                VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP9,
                })
                .unwrap()
            });
            let mut aom_parallel = (codec == "av1").then(|| AomDecoder::new().unwrap());
            THREADS.with(|s| s.set(Some(1)));
            let mut vpx_serial = (codec == "vp9").then(|| {
                VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP9,
                })
                .unwrap()
            });
            let mut aom_serial = (codec == "av1").then(|| AomDecoder::new().unwrap());
            THREADS.with(|s| s.set(None));
            let fmt = encoder.yuvfmt();
            let mut bgra = vec![0; w * h * 4];
            let mut source = Vec::new();
            for frame in 0..4 {
                desktop(&mut bgra, w, h, frame, true);
                convert(&bgra, w, h, &fmt, &mut source);
                if frame == 2 {
                    encoder.set_quality(performance::STATIC_QUALITY).unwrap();
                }
                let message = encoder
                    .encode_to_message(EncodeInput::YUV(&source), (frame * 3) as _)
                    .unwrap();
                let packets = match message.union.unwrap() {
                    video_frame::Union::Vp9s(packets) | video_frame::Union::Av1s(packets) => {
                        packets
                    }
                    _ => panic!("unexpected codec"),
                };
                assert_eq!(packets.frames.len(), 1);
                for packet in packets.frames {
                    macro_rules! check {
                        ($serial:expr, $parallel:expr) => {{
                            let serial = $serial.decode(&packet.data).unwrap().next().unwrap();
                            let parallel = $parallel.decode(&packet.data).unwrap().next().unwrap();
                            assert_eq!((parallel.width(), parallel.height()), (w, h));
                            assert_eq!(parallel.chroma(), Chroma::I444);
                            for plane in 0..3 {
                                for y in 0..h {
                                    let a = unsafe {
                                        std::slice::from_raw_parts(
                                            serial.planes()[plane]
                                                .add(y * serial.stride()[plane] as usize),
                                            w,
                                        )
                                    };
                                    let b = unsafe {
                                        std::slice::from_raw_parts(
                                            parallel.planes()[plane]
                                                .add(y * parallel.stride()[plane] as usize),
                                            w,
                                        )
                                    };
                                    assert_eq!(
                                        a, b,
                                        "{codec} {w}x{h} frame={frame} plane={plane} row={y}"
                                    );
                                    if frame >= 2 {
                                        let offset =
                                            [0, fmt.u, fmt.v][plane] + y * fmt.stride[plane];
                                        assert_eq!(
                                            b,
                                            &source[offset..offset + w],
                                            "lossless refresh"
                                        );
                                    }
                                }
                            }
                        }};
                    }
                    if let (Some(serial), Some(parallel)) =
                        (vpx_serial.as_mut(), vpx_parallel.as_mut())
                    {
                        check!(serial, parallel);
                    }
                    if let (Some(serial), Some(parallel)) =
                        (aom_serial.as_mut(), aom_parallel.as_mut())
                    {
                        check!(serial, parallel);
                    }
                }
            }
        }
    }
}
