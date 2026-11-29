//! One block may wait for the network; file size cannot grow the IPC queue.
#[derive(Default)]
pub(super) struct ReadFlight {
    pending: Option<(i32, Option<String>)>,
}

impl ReadFlight {
    pub fn is_idle(&self) -> bool { self.pending.is_none() }

    pub fn start(&mut self, id: i32, terminal: Option<String>) -> std::io::Result<()> {
        if !self.is_idle() {
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock,
                "A file block is still waiting for network completion"));
        }
        self.pending = Some((id, terminal));
        Ok(())
    }

    pub fn acknowledge(&mut self, id: i32) -> Option<Option<String>> {
        if self.pending.as_ref().is_some_and(|p| p.0 == id) {
            self.pending.take().map(|p| p.1)
        } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_network_holds_one_block_and_rejects_stale_credits() {
        let mut flight = ReadFlight::default();
        flight.start(7, None).unwrap();
        for _ in 0..10_000 {
            assert!(!flight.is_idle());
            assert!(flight.start(8, None).is_err());
        }
        assert_eq!(flight.acknowledge(8), None);
        assert!(!flight.is_idle());
        assert_eq!(flight.acknowledge(7), Some(None));
        assert!(flight.is_idle());
    }
    #[test]
    fn completion_waits_for_its_network_ack() {
        let mut flight = ReadFlight::default();
        flight.start(7, Some("done".into())).unwrap();
        assert_eq!(flight.acknowledge(8), None);
        assert_eq!(flight.acknowledge(7), Some(Some("done".into())));
        assert_eq!(flight.acknowledge(7), None);
    }
}
