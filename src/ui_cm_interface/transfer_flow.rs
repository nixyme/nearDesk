//! Each credit reserves one 128 KiB file block. CM and connection IPC preserve order.
use std::collections::VecDeque;

const MAX_PENDING: usize = 16;

#[derive(Default)]
pub(crate) struct Flight {
    pending: VecDeque<(i32, Option<String>)>,
}

impl Flight {
    pub fn has_room(&self) -> bool {
        self.pending.len() < MAX_PENDING
    }

    pub fn start(&mut self, id: i32, terminal: Option<String>) -> std::io::Result<()> {
        if !self.has_room() {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock,
                "File transfer window is full"));
        }
        self.pending.push_back((id, terminal));
        Ok(())
    }

    pub fn acknowledge(&mut self, id: i32) -> Option<Option<String>> {
        if self.pending.front().is_some_and(|p| p.0 == id) {
            self.pending.pop_front().map(|p| p.1)
        } else { None }
    }

    pub fn take_terminal(&mut self, id: i32) -> Option<String> {
        self.pending.iter_mut().find_map(|(job, log)| {
            if *job == id { log.take() } else { None }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_network_bounds_queued_bytes_and_rejects_stale_credits() {
        let mut flight = Flight::default();
        for _ in 0..MAX_PENDING { flight.start(7, None).unwrap(); }
        for _ in 0..10_000 {
            assert!(!flight.has_room());
            assert!(flight.start(8, None).is_err());
        }
        assert_eq!(flight.pending.len() * base::fs::FILE_BLOCK_BYTES, 2 * 1024 * 1024);
        assert_eq!(flight.acknowledge(8), None);
        assert_eq!(flight.acknowledge(7), Some(None));
        assert!(flight.has_room());
    }
    #[test]
    fn completion_waits_for_its_network_ack() {
        let mut flight = Flight::default();
        flight.start(7, None).unwrap();
        flight.start(7, Some("done".into())).unwrap();
        assert_eq!(flight.acknowledge(8), None);
        assert_eq!(flight.acknowledge(7), Some(None));
        assert_eq!(flight.acknowledge(7), Some(Some("done".into())));
        assert_eq!(flight.acknowledge(7), None);
    }
}
