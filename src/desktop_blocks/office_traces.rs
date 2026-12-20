use super::*;
use std::time::Instant;

// Repeatable captured-pixel workloads for the existing block codec. End-to-end
// IME, display scheduling and input-to-photon timings require the interactive trace.
#[test]
#[ignore = "4K CPU comparison, run separately on the development host"]
fn office_trace_cpu_baseline() {
    let (width, height) = (3840, 2160);
    for scene in ["typing", "fixed-header-scroll", "selection-overlay"] {
        let mut source = vec![255; width * height * 4];
        let mut encoder = Encoder::new(width, height).unwrap();
        let mut decoder = Decoder::default();
        let mut regions = scrap::CaptureRegions { sequence: 0, rects: None };
        let initial = encoder.encode_pixels(&source, width * 4, false, Some(&regions), 0).unwrap().unwrap();
        assert!(decoder.apply(&initial).unwrap());
        let mut timings = Vec::new();
        for frame in 1..=120 {
            let x = (frame * 12) % 1500 + 200;
            let (left, top, w, h) = match scene {
                "typing" => (x, 140, 14, 20),
                "fixed-header-scroll" => (32, 128, 1100, 360),
                _ => (x, 160, 192, 96),
            };
            for row in top..top + h {
                for col in left..left + w {
                    let offset = (row * width + col) * 4;
                    let ink = ((row + frame + col / 8) % 11) as u8 * 12;
                    source[offset..offset + 4].copy_from_slice(&[ink, 111, 207, 255]);
                }
            }
            let started = Instant::now();
            regions.sequence += 1;
            regions.rects = Some(vec![[left, top, left + w, top + h]]);
            let update = encoder.encode_pixels(&source, width * 4, false, Some(&regions), frame as i64).unwrap().unwrap();
            assert!(decoder.apply(&update).unwrap());
            timings.push(started.elapsed().as_micros());
            assert_eq!(decoder.image().raw, source);
        }
        timings.sort_unstable();
        println!("{} component_us n={} p50={} p95={} p99={} max={}", scene, timings.len(),
            timings[59], timings[113], timings[118], timings[119]);
    }
}

#[test]
fn missed_capture_recovers_pixels_outside_the_latest_damage_and_ignores_pitch_padding() {
    let (w, h, pitch) = (260, 2, 1056);
    let mut bgra = vec![0; pitch * h];
    let mut enc = Encoder::new(w, h).unwrap();
    let mut dec = Decoder::default();
    let changed = |sequence, left| scrap::CaptureRegions { sequence, rects: Some(vec![[left, 0, left+1, 1]]) };
    dec.apply(&enc.encode_pixels(&bgra, pitch, true, Some(&changed(1, 0)), 1).unwrap().unwrap()).unwrap();
    bgra[..4].copy_from_slice(&[1,2,3,255]);
    bgra[256*4..256*4+4].copy_from_slice(&[4,5,6,255]);
    let update = enc.encode_pixels(&bgra, pitch, true, Some(&changed(3, 256)), 3).unwrap().unwrap();
    assert_eq!(update.blocks.len(), 2);
    dec.apply(&update).unwrap();
    assert_eq!(&dec.image().raw[..4], &[3,2,1,255]);
    assert_eq!(&dec.image().raw[256*4..256*4+4], &[6,5,4,255]);
    bgra[w*4] = 42;
    assert!(enc.encode_pixels(&bgra, pitch, true, Some(&changed(4, 0)), 4).unwrap().unwrap().blocks.is_empty());
}

#[cfg(all(windows, feature = "vram"))]
#[test]
#[ignore = "4K still repair timing with byte-for-byte comparison"]
fn still_4k_repair() {
    let (w, h) = (3840, 2160);
    let pitch = w * 4 + 64;
    let mut bgra = vec![0x5a; h * pitch];
    let mut expected = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = match (x + y / 16) % 16 {
                0 => [240, 12, 50],
                1 => [11, 57, 247],
                _ if y % 20 < 2 => [91, 123, 145],
                _ => [251, 252, 253],
            };
            expected.extend_from_slice(&[r, g, b, 255]);
            let i = y * pitch + x * 4;
            bgra[i..i+4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    let (mut encode, mut decode) = (Vec::new(), Vec::new());
    for pts in 0..15 {
        let start = Instant::now();
        let update = Encoder::new(w, h).unwrap().snapshot_bgra(&bgra, pitch, pts, MAX_BATCH_BYTES).unwrap().unwrap();
        encode.push(start.elapsed().as_micros());
        let mut viewer = Decoder::default();
        let start = Instant::now();
        assert!(viewer.apply(&update).unwrap());
        decode.push(start.elapsed().as_micros());
        assert!(viewer.image().raw == expected);
        if pts == 0 { println!("still_bytes={} blocks={}", bytes(&update), update.blocks.len()); }
    }
    encode.sort_unstable();
    decode.sort_unstable();
    println!("still_us encode_p50={} decode_p50={}", encode[7], decode[7]);
}
