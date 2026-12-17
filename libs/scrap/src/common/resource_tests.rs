use super::*;
use crate::{
    aom::{AomDecoder, AomEncoderConfig},
    codec::{Encoder, EncoderCfg, BR_BEST},
    EncodeInput, GoogleImage, VpxDecoder, VpxDecoderConfig, VpxEncoderConfig, VpxVideoCodecId,
};
use base::message_proto::video_frame;

#[test]
fn refinement_quantization_is_gradual_with_unchanged_endpoints() {
    assert_eq!(refinement_quantizer(BR_BEST), 18);
    assert_eq!(refinement_quantizer(STATIC_QUALITY), 0);
    let mut previous = 19;
    for step in 0..=10 {
        let q = refinement_quantizer(BR_BEST + step as f32 * 0.05);
        assert!(q < previous);
        previous = q;
    }
    assert_eq!(refinement_quantizer(4.0), 0);
}

fn make_encoder(av1: bool, quality: f32, width: usize, height: usize) -> Encoder {
    let config = if av1 {
        EncoderCfg::AOM(AomEncoderConfig {
            width: width as _,
            height: height as _,
            quality,
            keyframe_interval: None,
        })
    } else {
        EncoderCfg::VPX(VpxEncoderConfig {
            width: width as _,
            height: height as _,
            quality,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        })
    };
    Encoder::new(config, true).unwrap()
}

fn fill_source(encoder: &Encoder, width: usize, height: usize, frame: usize) -> Vec<u8> {
    let fmt = encoder.yuvfmt();
    let mut source = vec![128; fmt.v + fmt.stride[2] * height];
    for (plane, offset) in [0, fmt.u, fmt.v].iter().copied().enumerate() {
        for y in 0..height {
            for x in 0..width {
                source[offset + y * fmt.stride[plane] + x] =
                    ((x * 41 + y * 17 + frame * 23 + plane * 67) % 220 + 16) as u8;
            }
        }
    }
    source
}

#[test]
fn software_refresh_emits_an_independently_decodable_picture() {
    for av1 in [false, true] {
        let mut encoder = make_encoder(av1, BR_BEST, 160, 90);
        let pixels = fill_source(&encoder, 160, 90, 0);
        for frame in 0..4 {
            if frame == 2 {
                assert!(encoder.request_keyframe());
            }
            let ms = frame * 17;
            let vf = encoder.encode_to_message(EncodeInput::YUV(&pixels), ms).unwrap();
            let packets = match vf.union.unwrap() {
                video_frame::Union::Av1s(p) | video_frame::Union::Vp9s(p) => p.frames,
                _ => panic!("unexpected software codec"),
            };
            let packet = &packets[0];
            assert_eq!(packet.key, frame == 0 || frame == 2);
            assert_eq!(packet.pts, ms);
            if frame == 2 {
                let count = if av1 {
                    AomDecoder::new().unwrap().decode(&packet.data).unwrap().count()
                } else {
                    VpxDecoder::new(VpxDecoderConfig { codec: VpxVideoCodecId::VP9 })
                        .unwrap().decode(&packet.data).unwrap().count()
                };
                assert_eq!(count, 1);
            }
        }
    }
}

fn error(
    image: &impl GoogleImage,
    source: &[u8],
    encoder: &Encoder,
    width: usize,
    height: usize,
) -> u64 {
    assert_eq!((image.width(), image.height()), (width, height));
    let fmt = encoder.yuvfmt();
    let mut sum = 0;
    for (plane, offset) in [0, fmt.u, fmt.v].iter().copied().enumerate() {
        for y in 0..height {
            let row = unsafe {
                std::slice::from_raw_parts(
                    image.planes()[plane].add(y * image.stride()[plane] as usize),
                    width,
                )
            };
            for (x, &value) in row.iter().enumerate() {
                let delta =
                    i64::from(value) - i64::from(source[offset + y * fmt.stride[plane] + x]);
                sum += (delta * delta) as u64;
            }
        }
    }
    sum
}

fn quality_trace(av1: bool, qualities: &[f32], moving: bool) -> Vec<u64> {
    let (width, height) = (160, 90);
    let mut encoder = make_encoder(av1, BR_BEST, width, height);
    if !av1 {
        assert!(encoder.set_speed(5));
    }
    let mut vp9 = VpxDecoder::new(VpxDecoderConfig {
        codec: VpxVideoCodecId::VP9,
    })
    .unwrap();
    let mut aom = AomDecoder::new().unwrap();
    let mut errors = Vec::new();
    for (frame, quality) in qualities.iter().copied().enumerate() {
        encoder.set_quality(quality).unwrap();
        let source = fill_source(&encoder, width, height, if moving { frame } else { 0 });
        let vf = encoder
            .encode_to_message(EncodeInput::YUV(&source), (frame * 3) as i64)
            .unwrap();
        let mut count = 0;
        let mut sum = 0;
        match vf.union.unwrap() {
            video_frame::Union::Vp9s(packets) => {
                for packet in packets.frames {
                    for image in vp9.decode(&packet.data).unwrap() {
                        sum += error(&image, &source, &encoder, width, height);
                        count += 1;
                    }
                }
            }
            video_frame::Union::Av1s(packets) => {
                for packet in packets.frames {
                    for image in aom.decode(&packet.data).unwrap() {
                        sum += error(&image, &source, &encoder, width, height);
                        count += 1;
                    }
                }
            }
            _ => panic!("unexpected software codec"),
        }
        assert_eq!(
            count, 1,
            "each update must be decodable, codec av1={av1} quality={quality}"
        );
        if quality == 2.0 {
            assert_eq!(sum, 0, "lossless endpoint after update/rollback");
        }
        errors.push(sum);
    }
    errors
}

#[test]
fn software_codecs_improve_real_pixels_and_survive_quality_rollback() {
    let qualities = [1.5, 1.55, 1.65, 1.75, 1.9, 2.0, 1.5, 2.0];
    for av1 in [false, true] {
        let baseline = quality_trace(av1, &[1.5; 8], true);
        let improved = quality_trace(av1, &qualities, true);
        for frame in [3, 4] {
            assert!(
                improved[frame] < baseline[frame],
                "same moving frame must improve, av1={}: baseline={:?} improved={:?}",
                av1,
                baseline,
                improved
            );
        }
        // Inter frames may keep already coded static pixels at intermediate
        // QPs. The final zero-quantization refinement must still repair them.
        let still = quality_trace(av1, &qualities, false);
        assert_eq!((still[5], still[7]), (0, 0));
    }
}

#[test]
#[ignore = "explicit local compression benchmark; not an end-to-end result"]
fn vp9_resource_compression_benchmark() {
    let (width, height) = (640, 360);
    for speed in [5, 6, 7, 8] {
        let mut encoder = make_encoder(false, BR_BEST, width, height);
        assert!(encoder.set_speed(speed));
        let mut samples = Vec::new();
        let mut bytes = 0usize;
        let mut decoder = VpxDecoder::new(VpxDecoderConfig {
            codec: VpxVideoCodecId::VP9,
        })
        .unwrap();
        let mut squared_error = 0u64;
        for frame in 0..36 {
            let source = fill_source(&encoder, width, height, frame);
            let start = Instant::now();
            let vf = encoder
                .encode_to_message(EncodeInput::YUV(&source), (frame * 16) as i64)
                .unwrap();
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            let video_frame::Union::Vp9s(packets) = vf.union.unwrap() else {
                panic!("VP9 expected");
            };
            for packet in &packets.frames {
                for image in decoder.decode(&packet.data).unwrap() {
                    if frame >= 4 {
                        squared_error += error(&image, &source, &encoder, width, height);
                    }
                }
            }
            if frame >= 4 {
                samples.push(elapsed);
                bytes += packets.frames.iter().map(|p| p.data.len()).sum::<usize>();
            }
        }
        samples.sort_by(f64::total_cmp);
        let mse = squared_error as f64 / (samples.len() * width * height * 3) as f64;
        let psnr = 10.0 * (255.0 * 255.0 / mse).log10();
        println!(
            "resource_compression speed={speed} samples={} bytes={bytes} p50_ms={:.3} p95_ms={:.3} psnr={:.3}",
            samples.len(),
            samples[16],
            samples[30],
            psnr
        );
    }
}
