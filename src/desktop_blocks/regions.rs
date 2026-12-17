use super::{geometry, validate_batch, DesktopBlock, DesktopBlocks, EDGE, MAX_DISPLAYS};
use base::message_proto::{DesktopRegionReceipt, Message, Misc, VideoFrame};
use hbb_common::{bail, ResultType};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};
mod copies;
pub(crate) use copies::{apply_copies, validate_copies};

pub(crate) const MAX_SURFACE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_CREDIT: usize = 256 * 1024;
const MIN_CREDIT: usize = EDGE * EDGE * 4 + 128;
const RETRY: Duration = Duration::from_millis(250);

pub(crate) fn negotiated_credit(advertised: u32) -> usize {
    let credit = (advertised as usize).min(MAX_CREDIT);
    if credit >= MIN_CREDIT {
        credit
    } else {
        0
    }
}

#[cfg(test)]
mod tests;

pub(crate) fn is_frame(frame: &VideoFrame) -> bool {
    super::blocks(frame).is_some_and(|update| update.region_stream)
}

pub(crate) fn token(display: i32, generation: u64) -> Message {
    let mut frame = VideoFrame::new();
    frame.display = display;
    frame.set_desktop_blocks(DesktopBlocks {
        generation,
        region_stream: true,
        ..Default::default()
    });
    let mut message = Message::new();
    message.set_video_frame(frame);
    message
}

pub(crate) fn receipt(
    display: i32,
    generation: u64,
    transaction: u64,
    repair: bool,
    reset_surface: bool,
) -> Message {
    let mut misc = Misc::new();
    misc.set_desktop_region_receipt(DesktopRegionReceipt {
        display,
        generation,
        transaction,
        repair,
        reset_surface,
        ..Default::default()
    });
    let mut message = Message::new();
    message.set_misc(misc);
    message
}

struct Surface {
    generation: u64,
    width: u32,
    height: u32,
    pts: i64,
    latest: Vec<DesktopBlock>,
    encoded_bytes: usize,
    due: VecDeque<usize>,
    dirty: Vec<bool>,
    queued: bool,
    credit: usize,
    next_id: u64,
    flight: Option<DesktopBlocks>,
    deadline: Option<Instant>,
    retry_delay: Duration,
    planned_copy: Vec<base::message_proto::DesktopRegionCopy>,
}

impl Surface {
    fn mark(&mut self, index: usize) {
        if !self.dirty[index] {
            self.due.push_back(index);
            self.dirty[index] = true;
        }
    }

    fn arm(&mut self) -> bool {
        if self.queued || self.flight.is_some() || self.due.is_empty() {
            return false;
        }
        self.queued = true;
        true
    }

    fn take(&mut self, now: Instant) -> Option<DesktopBlocks> {
        if !std::mem::take(&mut self.queued) {
            return None;
        }
        if let Some(flight) = self.flight.as_ref() {
            self.deadline = Some(now + self.retry_delay);
            return Some(flight.clone());
        }
        // Allow for the outer frame, protobuf lengths and each tile's metadata.
        let mut budget = self.credit - 64;
        let mut batch = DesktopBlocks {
            generation: self.generation,
            width: self.width,
            height: self.height,
            pts: self.pts,
            region_stream: true,
            transaction: self.next_id,
            ..Default::default()
        };
        batch.copies = std::mem::take(&mut self.planned_copy);
        if !batch.copies.is_empty() {
            for index in self.due.drain(..) {
                self.dirty[index] = false;
            }
        }
        while let Some(&index) = self.due.front() {
            let tile = &self.latest[index];
            let cost = tile.data.len() + 48;
            if cost > budget {
                break;
            }
            budget -= cost;
            self.due.pop_front();
            self.dirty[index] = false;
            batch.blocks.push(tile.clone());
        }
        if batch.blocks.is_empty() && batch.copies.is_empty() {
            return None;
        }
        self.next_id = self.next_id.checked_add(1)?;
        self.retry_delay = RETRY;
        self.deadline = Some(now + RETRY);
        self.flight = Some(batch.clone());
        Some(batch)
    }
}

/// cbindgen:ignore
#[derive(Default)]
pub(crate) struct Sender {
    surfaces: HashMap<i32, Surface>,
    pub(crate) allow_copy: bool,
}

impl Sender {
    pub(crate) fn push(
        &mut self,
        display: i32,
        update: &DesktopBlocks,
        credit: usize,
    ) -> ResultType<bool> {
        if !(0..MAX_DISPLAYS as i32).contains(&display)
            || !(MIN_CREDIT..=MAX_CREDIT).contains(&credit)
            || !update.region_stream
            || update.transaction != 0
            || !update.copies.is_empty()
        {
            bail!("desktop region capture was not negotiated");
        }
        validate_batch(update, MAX_SURFACE_BYTES)?;
        if self
            .surfaces
            .get(&display)
            .is_some_and(|s| s.generation > update.generation)
        {
            return Ok(false);
        }
        if self
            .surfaces
            .get(&display)
            .is_none_or(|s| s.generation != update.generation)
        {
            let (cols, rows) = geometry(update.width as usize, update.height as usize)?;
            if update.blocks.len() != cols * rows {
                bail!("missing capture baseline");
            }
            let mut latest = update.blocks.clone();
            latest.sort_unstable_by_key(|tile| tile.index);
            self.surfaces.insert(
                display,
                Surface {
                    generation: update.generation,
                    width: update.width,
                    height: update.height,
                    pts: update.pts,
                    encoded_bytes: super::bytes(update),
                    due: (0..latest.len()).collect(),
                    dirty: vec![true; latest.len()],
                    latest,
                    queued: true,
                    credit,
                    next_id: 1,
                    flight: None,
                    deadline: None,
                    retry_delay: RETRY,
                    planned_copy: Vec::new(),
                },
            );
            return Ok(true);
        }
        let Some(surface) = self.surfaces.get_mut(&display) else {
            bail!("missing capture baseline");
        };
        if (surface.width, surface.height) != (update.width, update.height) {
            bail!("desktop region geometry changed within generation");
        }
        let mut bytes = surface.encoded_bytes;
        for tile in &update.blocks {
            let prior = &surface.latest[tile.index as usize];
            if tile.version > prior.version {
                bytes = bytes - prior.data.len() + tile.data.len();
            }
        }
        if bytes > MAX_SURFACE_BYTES {
            bail!("desktop region storage limit");
        }
        surface.planned_copy = if self.allow_copy {
            copies::plan(surface, update)
        } else {
            Vec::new()
        };
        for tile in &update.blocks {
            let index = tile.index as usize;
            if tile.version > surface.latest[index].version {
                surface.latest[index] = tile.clone();
                surface.mark(index);
            }
        }
        surface.encoded_bytes = bytes;
        surface.pts = surface.pts.max(update.pts);
        Ok(surface.arm())
    }

    pub(crate) fn forget(&mut self, display: i32) {
        self.surfaces.remove(&display);
    }

    pub(crate) fn take(
        &mut self,
        display: i32,
        generation: u64,
        now: Instant,
    ) -> Option<DesktopBlocks> {
        self.surfaces
            .get_mut(&display)
            .filter(|s| s.generation == generation)?
            .take(now)
    }

    pub(crate) fn acknowledge(&mut self, ack: &DesktopRegionReceipt) -> bool {
        let Some(surface) = self.surfaces.get_mut(&ack.display) else {
            return false;
        };
        if surface.generation != ack.generation
            || !surface
                .flight
                .as_ref()
                .is_some_and(|f| f.transaction == ack.transaction)
        {
            return false;
        }
        let Some(flight) = surface.flight.take() else {
            return false;
        };
        surface.deadline = None;
        if ack.reset_surface {
            for index in 0..surface.latest.len() {
                surface.mark(index);
            }
        } else if ack.repair {
            for tile in flight.blocks {
                surface.mark(tile.index as usize);
            }
            for copy in flight.copies {
                surface.mark(copy.target as usize);
            }
        }
        surface.arm()
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.surfaces.values().filter_map(|s| s.deadline).min()
    }

    pub(crate) fn retry_due(&mut self, now: Instant) -> Vec<(i32, u64)> {
        let mut wake = Vec::new();
        for (&display, surface) in &mut self.surfaces {
            if surface.deadline.is_some_and(|d| now >= d) {
                surface.deadline = None;
                surface.retry_delay = (surface.retry_delay * 2).min(Duration::from_secs(2));
                surface.queued = true;
                wake.push((display, surface.generation));
            }
        }
        wake
    }
}
