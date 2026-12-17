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
