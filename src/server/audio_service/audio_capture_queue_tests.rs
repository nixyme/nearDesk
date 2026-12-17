use super::*;
use crate::audio_resampler::allocation_tests::assert_no_allocations;
use std::{sync::mpsc, time::Duration};

const PACKET_SAMPLES: usize = 4;
const TEST_TIMEOUT: Duration = Duration::from_secs(2);
const CONCURRENT_PACKETS: usize = 10_000;

#[test]
fn paused_consumer_keeps_its_packet_and_the_producer_keeps_recent_samples() {
    let (mut sender, receiver) = new_pcm_handoff(3, PACKET_SAMPLES).unwrap();
    for value in 0..3 {
        sender.submit(&[value as f32; PACKET_SAMPLES]);
    }
    let held = receiver.pop_packet().unwrap().1;
    let (done, completed) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        assert_no_allocations(|| sender.submit(&[3.0; PACKET_SAMPLES]));
        done.send(()).unwrap();
    });
    completed.recv_timeout(TEST_TIMEOUT).unwrap();
    worker.join().unwrap();
    assert_eq!(held, [0.0; PACKET_SAMPLES]);
    receiver.recycle(held);
    for expected in [2, 3] {
        let (sequence, packet) = receiver.pop_packet().unwrap();
        assert_eq!(sequence, expected);
        assert_eq!(packet, [expected as f32; PACKET_SAMPLES]);
        receiver.recycle(packet);
    }
    assert_eq!(receiver.take_loss().dropped, 1);
    assert_pool_restored(&receiver, 3);
}

fn assert_pool_restored(receiver: &CapturePcmReceiver, capacity: usize) {
    assert_eq!(receiver.handoff.packets.free_count(), capacity);
}

fn consume_concurrently(
    receiver: CapturePcmReceiver,
    finished: Arc<AtomicBool>,
    first_sequence: usize,
) -> (CapturePcmReceiver, usize) {
    let mut received = 0;
    let mut next_ordinal = 0;
    loop {
        if let Some((sequence, packet)) = receiver.pop_packet() {
            let ordinal = sequence.wrapping_sub(first_sequence);
            assert!(ordinal >= next_ordinal && ordinal < CONCURRENT_PACKETS);
            assert_eq!(packet, [ordinal as f32; PACKET_SAMPLES]);
            next_ordinal = ordinal + 1;
            received += 1;
            receiver.recycle(packet);
        } else if finished.load(Ordering::Acquire) && receiver.is_empty() {
            return (receiver, received);
        } else {
            std::thread::yield_now();
        }
    }
}

#[test]
fn concurrent_handoff_preserves_order_buffers_and_loss_counts_across_sequence_wrap() {
    const FIRST_SEQUENCE: usize = usize::MAX - CONCURRENT_PACKETS / 2;
    for capacity in [1, 2, CAPTURE_PCM_QUEUE_PACKETS] {
        let (mut sender, receiver) = new_pcm_handoff(capacity, PACKET_SAMPLES).unwrap();
        sender.sequence = FIRST_SEQUENCE;
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let worker = std::thread::spawn(move || {
            consume_concurrently(receiver, worker_finished, FIRST_SEQUENCE)
        });
        assert_no_allocations(|| {
            for ordinal in 0..CONCURRENT_PACKETS {
                sender.submit(&[ordinal as f32; PACKET_SAMPLES]);
            }
        });
        finished.store(true, Ordering::Release);
        let (receiver, received) = worker.join().unwrap();
        let stats = receiver.take_stats();
        assert_eq!(received + stats.loss.dropped, CONCURRENT_PACKETS);
        assert_eq!(stats.loss.oversized, 0);
        assert_eq!(stats.loss.recycle_failures, 0);
        assert!(stats.max_queued_packets <= capacity);
        assert_pool_restored(&receiver, capacity);
    }
}
