use super::super::Decoder;
use super::*;
use hbb_common::protobuf::Message as _;

fn capture(generation: u64, version: u64, tiles: &[u32]) -> DesktopBlocks {
    DesktopBlocks {
        generation,
        width: 4 * EDGE as u32,
        height: EDGE as u32,
        region_stream: true,
        blocks: tiles
            .iter()
            .map(|&index| DesktopBlock {
                index,
                version,
                data: vec![(generation + version + index as u64) as u8; EDGE * EDGE * 4].into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn ack(batch: &DesktopBlocks) -> DesktopRegionReceipt {
    DesktopRegionReceipt {
        generation: batch.generation,
        transaction: batch.transaction,
        ..Default::default()
    }
}

#[test]
fn cached_tab_switches_are_pixel_exact_with_lost_receipts_and_unmodified_legacy_peers() {
    let now = Instant::now();
    let mut senders = [
        Sender::default(),
        Sender {
            allow_cache: true,
            ..Default::default()
        },
    ];
    let mut decoders = [Decoder::default(), Decoder::default()];
    let mut volume = [0; 2];
    let mut encoder = super::super::Encoder::new(4 * EDGE, EDGE).unwrap();
    encoder.region_stream = true;
    let mut source = vec![255; 4 * EDGE * EDGE * 4];
    for frame in 0..=61 {
        // Revisit two sheets with different column contents and one repeated column.
        for (i, px) in source.chunks_exact_mut(4).enumerate() {
            let x = i % (4 * EDGE);
            let y = i / (4 * EDGE);
            let column = (x / EDGE).min(2);
            let ink = (x % EDGE * 7 + (y * 37) + column * 19 + frame % 2 * 83) % 251;
            px.copy_from_slice(&[ink as u8, 27, 170, 255]);
        }
        let update = encoder
            .encode_pixels(&source, 4 * EDGE * 4, false, None, frame as _)
            .unwrap()
            .unwrap();
        for (i, sender) in senders.iter_mut().enumerate() {
            assert!(sender.push(0, &update, MAX_CREDIT).unwrap());
            while let Some(batch) = sender.take(0, update.generation, now) {
                assert!(batch.compute_size() <= MAX_CREDIT as u64);
                assert_eq!(batch.cache_tiles, i == 1);
                if frame > 1 {
                    volume[i] += batch.compute_size();
                    assert!(batch.blocks.iter().all(|t| (t.cache_ref != 0) == (i == 1)));
                } else if i == 1 {
                    assert_eq!(batch.blocks.iter().filter(|t| t.cache_ref != 0).count(), 1);
                }
                let wire = batch.write_to_bytes().unwrap();
                let receive = DesktopBlocks::parse_from_bytes(&wire).unwrap();
                assert!(decoders[i].apply(&receive).unwrap());
                assert_eq!(sender.retry_due(now + RETRY), vec![(0, update.generation)]);
                let retry = sender.take(0, update.generation, now + RETRY).unwrap();
                assert_eq!(retry, batch);
                assert!(!decoders[i].apply(&retry).unwrap());
                assert!(!sender.acknowledge(&ack(&retry)));
                assert!(!sender.acknowledge(&ack(&batch)));
            }
            assert_eq!(decoders[i].image().raw, source);
        }
    }
    println!(
        "60 tab switches, absolute={} bytes, cached={} bytes, differing pixels=0",
        volume[0], volume[1]
    );
    assert!(volume[1] * 4 < volume[0]);
}

#[test]
fn cache_miss_is_atomic_and_repairs_with_absolute_payloads() {
    let mut sender = Sender {
        allow_cache: true,
        ..Default::default()
    };
    let mut decoder = Decoder::default();
    let now = Instant::now();
    let base = capture(5, 1, &[0, 1, 2, 3]);
    sender.push(0, &base, MAX_CREDIT).unwrap();
    let first = sender.take(0, 5, now).unwrap();
    assert!(!decoder.apply(&first).unwrap()); // no incomplete surface on screen
    assert!(decoder.initialized_for(5)); // eligible for ACK
    assert!(sender.acknowledge(&ack(&first)));
    let last = sender.take(0, 5, now).unwrap();
    assert!(decoder.apply(&last).unwrap());
    #[cfg(all(windows, feature = "vram", feature = "flutter"))]
    assert_eq!(decoder.canvas_update().1, &[[0, 0, 4 * EDGE, EDGE]]);
    assert!(!sender.acknowledge(&ack(&last)));
    let mut mixed = capture(5, 9, &[0, 1]);
    mixed.blocks[1].data = base.blocks[3].data.clone();
    sender.push(0, &mixed, MAX_CREDIT).unwrap();
    let batch = sender.take(0, 5, now).unwrap();
    assert_eq!(batch.blocks[0].cache_ref, 0);
    assert_ne!(batch.blocks[1].cache_ref, 0);
    let old = decoder.image().raw.clone();
    decoder.history = History::default(); // independent eviction on the receiving side
    assert!(decoder.apply(&batch).is_err());
    assert_eq!(decoder.image().raw, old);
    let mut miss = ack(&batch);
    miss.repair = true;
    assert!(sender.acknowledge(&miss));
    let repair = sender.take(0, 5, now).unwrap();
    assert_eq!(repair.blocks, mixed.blocks);
    assert!(decoder.apply(&repair).unwrap());
    assert_eq!(decoder.image().raw[0], mixed.blocks[0].data[0]);
    assert_eq!(decoder.image().raw[EDGE * 4], mixed.blocks[1].data[0]);
    assert!(!decoder.apply(&batch).unwrap());
    let mut stale = batch.clone();
    stale.generation += 1;
    assert!(decoder.apply(&stale).is_err());
    assert!(decoder.initialized_for(5));
}

#[test]
fn references_require_literal_sources_of_the_same_shape_and_generation() {
    let mut decoder = Decoder::default();
    let mut batch = capture(1, 1, &[0, 1, 2, 3]);
    batch.transaction = 1;
    batch.cache_tiles = true;
    batch.blocks[1].data = Default::default();
    batch.blocks[1].cache_ref = 1024 + 2; // forward reference
    assert!(decoder.apply(&batch).is_err());
    batch.blocks[1].cache_ref = 1024;
    batch.blocks[2].data = Default::default();
    batch.blocks[2].cache_ref = 1024 + 1; // recursive reference
    assert!(decoder.apply(&batch).is_err());
    batch.blocks[2].cache_ref = 1024;
    batch.blocks[3].data = Default::default();
    batch.blocks[3].cache_ref = 1024;
    batch.width -= 1;
    assert!(decoder.apply(&batch).is_err());
    batch.width += 1;
    batch.cache_tiles = false;
    assert!(decoder.apply(&batch).is_err());
    batch.cache_tiles = true;
    batch.region_stream = false;
    assert!(decoder.apply(&batch).is_err());
    batch.region_stream = true;
    assert!(decoder.image().raw.is_empty());
    assert!(decoder.apply(&batch).unwrap());
    assert!(decoder
        .image()
        .raw
        .iter()
        .all(|&b| b == batch.blocks[0].data[0]));
    decoder.clear();
    batch.blocks[1].cache_ref = 1024;
    batch.transaction = 2;
    assert!(decoder.apply(&batch).is_err());
}

#[test]
fn cache_eviction_respects_both_credit_and_history_limits() {
    let mut sender = Sender {
        allow_cache: true,
        ..Default::default()
    };
    let mut decoder = Decoder::default();
    let credit = MIN_CREDIT + 64;
    for version in 1..=42 {
        let update = if version == 1 {
            capture(1, version, &[0, 1, 2, 3])
        } else {
            capture(1, version, &[0])
        };
        sender.push(0, &update, credit).unwrap();
        while let Some(batch) = sender.take(0, 1, Instant::now()) {
            assert!(batch.compute_size() <= credit as u64);
            decoder.apply(&batch).unwrap();
            sender.acknowledge(&ack(&batch));
        }
    }
    let mut revisited = capture(1, 43, &[0, 1]);
    revisited.blocks[0].data = capture(1, 1, &[0]).blocks[0].data.clone();
    revisited.blocks[1].data = capture(1, 41, &[0]).blocks[0].data.clone();
    sender.push(0, &revisited, credit).unwrap();
    let batch = sender.take(0, 1, Instant::now()).unwrap();
    assert_eq!(batch.blocks[0].cache_ref, 0);
    assert_ne!(batch.blocks[1].cache_ref, 0);
    assert!(decoder.apply(&batch).unwrap());
}

#[test]
fn negotiated_first_frame_uses_one_credit_or_yields_to_video_without_a_partial_baseline() {
    let width = EDGE * 4;
    let mut encoder = super::super::Encoder::new(width, EDGE).unwrap();
    encoder.first_region_credit = Some(MIN_CREDIT);
    let frame = encoder
        .encode(vec![234; width * EDGE * 4], 1)
        .unwrap()
        .unwrap();
    assert!(frame.region_stream);
    let mut sender = Sender {
        allow_cache: true,
        ..Default::default()
    };
    sender.push(0, &frame, MIN_CREDIT).unwrap();
    let single = sender.take(0, frame.generation, Instant::now()).unwrap();
    assert!(single.compute_size() < MIN_CREDIT as u64);
    assert!(!sender.acknowledge(&ack(&single)));

    let mut encoder = super::super::Encoder::new(width, EDGE).unwrap();
    encoder.first_region_credit = Some(MIN_CREDIT);
    let mut rng = 41u32;
    let input = (0..width * EDGE * 4)
        .map(|_| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng as u8
        })
        .collect::<Vec<_>>();
    assert!(encoder.encode(input.clone(), 1).unwrap().is_none());
    assert!(!encoder.has_baseline());
    assert_eq!(encoder.first_region_credit, Some(MIN_CREDIT));
    let retry = encoder.encode(vec![234; width * EDGE * 4], 2).unwrap().unwrap();
    assert!(retry.region_stream && encoder.has_baseline());
    assert_eq!(retry.blocks.len(), 4);
    assert_eq!(encoder.first_region_credit, None);

    // An older viewer that did not negotiate regions keeps the original wire format.
    let mut encoder = super::super::Encoder::new(width, EDGE).unwrap();
    let frame = encoder.encode(input.clone(), 1).unwrap().unwrap();
    assert!(!frame.region_stream);
    assert!(!encoder.region_stream);
    let mut decoder = Decoder::default();
    assert!(decoder.apply(&frame).unwrap());
    assert_eq!(decoder.image().raw, input);
}

#[test]
fn new_input_pauses_idle_repair_and_real_motion_cancels_pending_retries() {
    let mut sender = Sender {
        allow_cache: true,
        ..Default::default()
    };
    let base = capture(5, 1, &[0, 1, 2, 3]);
    let now = Instant::now();
    sender.push(0, &base, MAX_CREDIT).unwrap();
    sender.limit_idle(0, MIN_CREDIT);
    assert!(sender.take_ready(0, 5, now, 0).is_none());
    assert_eq!(sender.retry_due(now + RETRY), [(0, 5)]);
    let batch = sender.take_ready(0, 5, now + RETRY, MIN_CREDIT).unwrap();
    assert_eq!(batch.blocks.len(), 1);
    assert!(sender.acknowledge(&ack(&batch)));
    assert!(sender.take_ready(0, 5, now + RETRY, 0).is_none());
    sender.forget(0);
    assert!(sender.retry_due(now + RETRY * 3).is_empty());
    assert!(sender
        .take_ready(0, 5, now + RETRY * 3, MIN_CREDIT)
        .is_none());
    sender
        .push(0, &capture(6, 1, &[0, 1, 2, 3]), MAX_CREDIT)
        .unwrap();
    assert!(sender.take_ready(0, 6, now + RETRY * 3, 0).is_some());
}

#[test]
fn partial_initialization_is_bounded_and_last_loss_recovers_while_idle() {
    let mut sender = Sender::default();
    let mut decoder = Decoder::default();
    let now = Instant::now();
    assert_eq!(negotiated_credit(65536), 0);
    assert!(sender
        .push(0, &capture(1, 1, &[0, 1, 2, 3]), MIN_CREDIT)
        .unwrap());
    for index in 0..4 {
        let batch = sender.take(0, 1, now).unwrap();
        assert_eq!(batch.blocks.len(), 1);
        assert!(batch.compute_size() <= MIN_CREDIT as u64);
        assert!(sender.take(0, 1, now).is_none());
        if index == 3 {
            assert_eq!(sender.retry_due(now + RETRY), vec![(0, 1)]);
            assert_eq!(sender.take(0, 1, now + RETRY).unwrap(), batch);
        }
        assert!(decoder.apply(&batch).unwrap());
        let pixels = &decoder.image().raw;
        if index == 0 {
            assert_eq!(pixels[EDGE * 4], 0);
        }
        assert_eq!(pixels[index * EDGE * 4], (index + 2) as u8);
        if index == 3 {
            assert_eq!(sender.retry_due(now + 3 * RETRY), vec![(0, 1)]);
            assert!(!decoder
                .apply(&sender.take(0, 1, now + 3 * RETRY).unwrap())
                .unwrap());
        }
        assert_eq!(sender.acknowledge(&ack(&batch)), index < 3);
    }
    assert!(sender.deadline().is_none());
    assert!(sender.retry_due(now + Duration::from_secs(60)).is_empty());
}

#[test]
fn newer_pixels_survive_late_receipts_and_geometry_change_erases_stale_pixels() {
    let mut sender = Sender::default();
    let mut decoder = Decoder::default();
    let now = Instant::now();
    assert!(sender
        .push(0, &capture(1, 1, &[0, 1, 2, 3]), MIN_CREDIT)
        .unwrap());
    let first = sender.take(0, 1, now).unwrap();
    assert!(decoder.apply(&first).unwrap());
    assert!(!sender.push(0, &capture(1, 2, &[0]), MIN_CREDIT).unwrap());
    assert!(sender.acknowledge(&ack(&first)));
    for _ in 0..4 {
        let batch = sender.take(0, 1, now).unwrap();
        decoder.apply(&batch).unwrap();
        sender.acknowledge(&ack(&batch));
    }
    assert_eq!(decoder.image().raw[0], 3);
    let mut next = capture(2, 1, &[0, 1]);
    next.width = 2 * EDGE as u32;
    assert!(sender.push(0, &next, MIN_CREDIT).unwrap());
    let second = sender.take(0, 2, now).unwrap();
    assert!(!sender.acknowledge(&ack(&first)));
    decoder.apply(&second).unwrap();
    assert_eq!(decoder.image().raw[EDGE * 4], 0);
    assert!(!decoder.apply(&first).unwrap());
    assert!(sender.acknowledge(&ack(&second)));
    let mut legacy = second;
    legacy.region_stream = false;
    legacy.transaction = 0;
    assert!(Decoder::default().apply(&legacy).is_err());
}

#[test]
fn copy_transaction_uses_acknowledged_pre_move_pixels_and_repairs_only_its_targets() {
    let mut sender = Sender {
        allow_copy: true,
        ..Default::default()
    };
    let mut decoder = Decoder::default();
    let now = Instant::now();
    let base = capture(3, 10, &[0, 1, 2, 3]);
    sender.push(0, &base, MAX_CREDIT).unwrap();
    while let Some(batch) = sender.take(0, 3, now) {
        decoder.apply(&batch).unwrap();
        sender.acknowledge(&ack(&batch));
    }
    let mut changed = capture(3, 11, &[1, 2]);
    changed.blocks[0].data = base.blocks[2].data.clone();
    changed.blocks[1].data = base.blocks[1].data.clone();
    sender.push(0, &changed, MAX_CREDIT).unwrap();
    let copy = sender.take(0, 3, now).unwrap();
    assert_eq!(copy.copies.len(), 2);
    assert!(copy.blocks.is_empty());
    assert!(copy.compute_size() < 100);
    let old = decoder.image().raw.clone();
    decoder.versions[1] += 1;
    assert!(decoder.apply(&copy).is_err());
    assert_eq!(decoder.image().raw, old);
    decoder.versions[1] -= 1;
    decoder.apply(&copy).unwrap();
    assert_eq!(decoder.image().raw[EDGE * 4], base.blocks[2].data[0]);
    assert_eq!(decoder.image().raw[EDGE * 8], base.blocks[1].data[0]);
    assert!(!decoder.apply(&copy).unwrap());
    let mut rejected = ack(&copy);
    rejected.repair = true;
    assert!(sender.acknowledge(&rejected));
    let repair = sender.take(0, 3, now).unwrap();
    assert!(repair.copies.is_empty());
    assert_eq!(repair.blocks, changed.blocks);
    let mut lost = ack(&repair);
    lost.reset_surface = true;
    sender.acknowledge(&lost);
    let mut reset_decoder = Decoder::default();
    while let Some(batch) = sender.take(0, 3, now) {
        reset_decoder.apply(&batch).unwrap();
        sender.acknowledge(&ack(&batch));
    }
    assert_eq!(reset_decoder.image().raw, decoder.image().raw);
}

#[test]
fn superseded_move_is_replaced_before_sending_and_credit_is_respected() {
    let now = Instant::now();
    let mut sender = Sender {
        allow_copy: true,
        ..Default::default()
    };
    let base = capture(1, 1, &[0, 1, 2, 3]);
    sender.push(0, &base, MAX_CREDIT).unwrap();
    while let Some(batch) = sender.take(0, 1, now) {
        sender.acknowledge(&ack(&batch));
    }
    let mut moved = capture(1, 2, &[1, 2]);
    moved.blocks[0].data = base.blocks[2].data.clone();
    moved.blocks[1].data = base.blocks[1].data.clone();
    assert!(sender.push(0, &moved, MAX_CREDIT).unwrap());
    let newer = capture(1, 3, &[1]);
    assert!(!sender.push(0, &newer, MAX_CREDIT).unwrap());
    let next = sender.take(0, 1, now).unwrap();
    assert!(next.copies.is_empty());
    assert_eq!(next.blocks[0], newer.blocks[0]);
    assert_eq!(next.blocks[1], moved.blocks[1]);
    assert!(next.compute_size() <= MAX_CREDIT as u64);
}

#[test]
fn scrolling_two_text_tiles_keeps_the_fixed_gutter_and_matches_the_absolute_path() {
    use super::super::Encoder;
    let width = 2 * EDGE;
    let height = 2 * EDGE;
    let mut pixels = vec![255u8; width * height * 4];
    for y in 0..height {
        for x in EDGE..width {
            let offset = (y * width + x) * 4;
            let glyph = x % 9 < 6 && y % 16 < 10 && (x * 421 + y * 31 + y / EDGE * 83) % 17 < 8;
            if glyph {
                pixels[offset..offset + 3].copy_from_slice(&[17, 24, 83]);
            }
        }
    }
    let mut encoder = Encoder::new(width, height).unwrap();
    encoder.region_stream = true;
    let mut senders = [
        Sender::default(),
        Sender {
            allow_copy: true,
            ..Default::default()
        },
    ];
    let mut decoders = [Decoder::default(), Decoder::default()];
    let mut volume = [0u64; 2];
    let mut copies = 0;
    for frame in 0..=120 {
        if frame > 0 {
            let (top, bottom) = pixels.split_at_mut(EDGE * width * 4);
            for y in 0..EDGE {
                let start = (y * width + EDGE) * 4;
                top[start..start + EDGE * 4].swap_with_slice(&mut bottom[start..start + EDGE * 4]);
            }
        }
        let update = encoder
            .encode_pixels(&pixels, width * 4, false, None, frame)
            .unwrap()
            .unwrap();
        for (i, state) in senders.iter_mut().enumerate() {
            state.push(0, &update, MAX_CREDIT).unwrap();
            while let Some(batch) = state.take(0, update.generation, Instant::now()) {
                if frame > 0 {
                    volume[i] += batch.compute_size();
                    copies += usize::from(!batch.copies.is_empty());
                }
                decoders[i].apply(&batch).unwrap();
                state.acknowledge(&ack(&batch));
            }
            assert_eq!(decoders[i].image().raw, pixels);
        }
    }
    println!(
        "aligned scroll: 120 updates, absolute={} bytes, copy={} bytes",
        volume[0], volume[1]
    );
    assert_eq!(copies, 120);
    assert!(volume[1] * 4 < volume[0]);
}
