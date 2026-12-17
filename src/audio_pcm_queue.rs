use crossbeam_queue::ArrayQueue;

/// A capture or playback stream has one producer and one consumer. Both may
/// remove a ready packet: the producer evicts the oldest when the pool fills.
pub(crate) struct PcmPackets {
    free: ArrayQueue<Vec<f32>>,
    pub(crate) ready: ArrayQueue<(usize, Vec<f32>)>,
    pub(crate) packet_samples: usize,
}

impl PcmPackets {
    pub(crate) fn new(capacity: usize, packet_samples: usize) -> Self {
        let free = ArrayQueue::new(capacity);
        for _ in 0..capacity {
            let _ = free.push(Vec::with_capacity(packet_samples));
        }
        Self { free, ready: ArrayQueue::new(capacity), packet_samples }
    }

    /// Returns true when a packet was lost. A buffer held by the consumer is
    /// never overwritten, even if the producer overtakes the entire queue.
    pub(crate) fn push(&self, position: usize, input: &[f32]) -> bool {
        if input.len() > self.packet_samples {
            return true;
        }
        let (mut buffer, dropped) = if let Some(buffer) = self.free.pop() {
            (buffer, false)
        } else if let Some((_, buffer)) = self.ready.pop() {
            (buffer, true)
        } else {
            return true;
        };
        buffer.clear();
        buffer.extend_from_slice(input);
        // Removing a pool buffer reserved a slot; the reader can only empty ready.
        debug_assert!(self.ready.len() < self.ready.capacity());
        let published = self.ready.push((position, buffer)).is_ok();
        dropped || !published
    }

    pub(crate) fn recycle(&self, buffer: Vec<f32>) -> bool {
        self.free.push(buffer).is_ok()
    }

    #[cfg(test)]
    pub(crate) fn free_count(&self) -> usize {
        self.free.len()
    }
}
