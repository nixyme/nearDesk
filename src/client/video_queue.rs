use super::MediaData;
use base::message_proto::{video_frame, EncodedVideoFrames, VideoFrame};
use std::{
    collections::VecDeque,
    sync::{
        mpsc::{RecvError, SendError},
        Condvar, Mutex,
    },
    time::{Duration, Instant},
};

// TCP can deliver an intact burst faster than the decoder thread is scheduled.
// The previous eight-frame cap discarded a measured 11-frame/1-ms burst even
// though decode took 5 ms, forcing a much slower keyframe restart. Count bounds
// metadata; the independent age and byte limits still handle sustained overload.
const MAX_PENDING_FRAMES: usize = 32;
const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;
const MAX_QUEUE_AGE: Duration = Duration::from_millis(100);
const REFRESH_RETRY: Duration = Duration::from_secs(1);
const MAX_DECODE_BATCH: usize = 4;

struct Queued {
    data: MediaData,
    at: Instant,
    bytes: usize,
    preserve: bool,
}

#[derive(Default)]
struct State {
    items: VecDeque<Queued>,
    frames: usize,
    ordered_enqueued: u64,
    ordered_retired: u64,
    bytes: usize,
    protected: usize,
    recording: bool,
    recording_failed: bool,
    awaiting_key: bool,
    last_refresh: Option<Instant>,
    closed: bool,
}

impl State {
    fn remove_front(&mut self) -> Option<Queued> {
        let item = self.items.pop_front()?;
        if let MediaData::VideoFrame(vf) = &item.data {
            self.frames -= 1;
            self.bytes -= item.bytes;
            self.protected -= usize::from(item.preserve);
            self.ordered_retired += u64::from(!vf.latest_desktop);
        }
        Some(item)
    }

    fn discard_frames(&mut self) {
        self.items
            .retain(|q| !matches!(q.data, MediaData::VideoFrame(_)));
        self.frames = 0;
        self.ordered_retired = self.ordered_enqueued;
        self.bytes = 0;
        self.protected = 0;
        self.awaiting_key = true;
    }

    fn refresh_due(&mut self, now: Instant) -> bool {
        if self.closed
            || !self.awaiting_key
            || self
                .last_refresh
                .is_some_and(|when| now.duration_since(when) < REFRESH_RETRY)
        {
            return false;
        }
        self.last_refresh = Some(now);
        true
    }
}

// Frames and decoder commands share one FIFO. Keyframes must not overtake a reset or
// earlier predictive frames, even when a refresh discards part of the pending work.
#[derive(Default)]
pub(crate) struct VideoQueue {
    state: Mutex<State>,
    ready: Condvar,
    capacity: Mutex<crate::video_capacity::WorkWindow>,
    capacity_reading: Mutex<crate::video_capacity::CapacityReading>,
    transit: Mutex<crate::video_capacity::TransitWindow>,
}

impl VideoQueue {
    pub(crate) fn new(recording: bool) -> Self {
        Self {
            state: Mutex::new(State {
                recording,
                ..Default::default()
            }),
            ready: Condvar::new(),
            capacity: Default::default(),
            capacity_reading: Default::default(),
            transit: Default::default(),
        }
    }

    pub(crate) fn push_frame(&self, vf: VideoFrame) -> bool {
        let now = Instant::now();
        if let Some(pts) = packets(&vf).and_then(|p| p.frames.last()).map(|p| p.pts) {
            self.transit.lock().unwrap().observe(now, pts);
        }
        self.push_at(vf, now)
    }

    fn push_at(&self, mut vf: VideoFrame, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        let preserve_blocks = state.recording;
        if let Some(update) = crate::desktop_blocks::blocks(&vf) {
            if crate::desktop_blocks::validate(update).is_err() { return true; }
            if let Some(Queued { data: MediaData::VideoFrame(previous), preserve: false, .. }) =
                state.items.back_mut().filter(|_| !preserve_blocks) {
                if let Some(video_frame::Union::DesktopBlocks(pending)) = &mut previous.union {
                    let old_bytes = crate::desktop_blocks::bytes(pending);
                    if previous.latest_desktop == vf.latest_desktop
                        && crate::desktop_blocks::merge(pending, update).is_ok() {
                        let new_bytes = crate::desktop_blocks::bytes(pending);
                        if let Some(last) = state.items.back_mut() { last.bytes = new_bytes; last.at = now; }
                        state.bytes = state.bytes - old_bytes + new_bytes;
                        self.ready.notify_one();
                        return false;
                    }
                }
            }
        }
        // A live coded picture starts at a random-access point. Replace work that the
        // decoder hasn't taken yet, within the same display, codec and command boundary.
        if vf.latest_desktop && crate::latest_desktop::independent_picture(&vf) && !state.recording {
            if let Some(last) = state.items.back_mut() {
                if matches!(&last.data, MediaData::VideoFrame(old)
                    if !last.preserve && old.latest_desktop && old.display == vf.display
                        && crate::latest_desktop::same_picture_codec(old, &vf))
                {
                    let bytes = payload_bytes(&vf);
                    let old_bytes = last.bytes;
                    last.data = MediaData::VideoFrame(Box::new(vf));
                    last.at = now;
                    last.bytes = bytes;
                    state.bytes = state.bytes - old_bytes + bytes;
                    self.ready.notify_one();
                    return false;
                }
            }
        }
        let bytes = payload_bytes(&vf);
        let old = state
            .items
            .iter()
            .find(|q| matches!(q.data, MediaData::VideoFrame(_)))
            .is_some_and(|q| now.duration_since(q.at) >= MAX_QUEUE_AGE);
        let preserve = state.recording || state.protected > 0;
        if state.frames >= MAX_PENDING_FRAMES
            || old
            || (state.frames > 0 && state.bytes.saturating_add(bytes) > MAX_PENDING_BYTES)
        {
            state.discard_frames();
            if preserve {
                state.recording = false;
                state.recording_failed = true;
                state.items.push_back(Queued {
                    data: MediaData::RecordScreen(false), at: now, bytes: 0, preserve: false,
                });
                self.ready.notify_one();
            }
        }
        if state.awaiting_key {
            if !restart_from_keyframe(&mut vf) {
                return state.refresh_due(now);
            }
            state.awaiting_key = false;
            state.last_refresh = None;
        }
        // One large native-resolution frame is allowed; it cannot accumulate behind others.
        let bytes = payload_bytes(&vf);
        let preserve = state.recording;
        state.ordered_enqueued += u64::from(!vf.latest_desktop);
        state.frames += 1;
        state.bytes += bytes;
        state.protected += usize::from(preserve);
        state.items.push_back(Queued {
            data: MediaData::VideoFrame(Box::new(vf)),
            at: now,
            bytes,
            preserve,
        });
        self.ready.notify_one();
        false
    }

    pub(crate) fn send(&self, data: MediaData) -> Result<(), SendError<MediaData>> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(SendError(data));
        }
        // Frame admission must go through push_frame so every encoded payload is accounted for.
        if matches!(data, MediaData::VideoFrame(_)) {
            return Err(SendError(data));
        }
        if matches!(data, MediaData::Reset) {
            *self.capacity.lock().unwrap() = Default::default();
            *self.capacity_reading.lock().unwrap() = Default::default();
        }
        if let MediaData::RecordScreen(on) = &data {
            state.recording = *on;
        }
        state.items.push_back(Queued {
            data,
            at: Instant::now(),
            bytes: 0,
            preserve: false,
        });
        self.ready.notify_one();
        Ok(())
    }

    pub(crate) fn recv(&self) -> Result<MediaData, RecvError> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(mut item) = state.remove_front() {
                if let MediaData::VideoFrame(vf) = &mut item.data {
                    if !item.preserve {
                        for _ in 1..MAX_DECODE_BATCH {
                            let merge = state.items.front().is_some_and(|next| {
                                matches!(&next.data, MediaData::VideoFrame(other)
                                    if !next.preserve && can_batch(vf, other))
                            });
                            if !merge {
                                break;
                            }
                            if let Some(next) = state.remove_front() {
                                if let MediaData::VideoFrame(other) = next.data {
                                    append_batch(vf, *other);
                                }
                            }
                        }
                    }
                }
                return Ok(item.data);
            }
            if state.closed {
                return Err(RecvError);
            }
            state = self.ready.wait(state).unwrap();
        }
    }

    pub(crate) fn record_capacity(&self, busy: Duration, reset: bool) {
        let mut work = self.capacity.lock().unwrap();
        if reset {
            *work = Default::default();
            *self.capacity_reading.lock().unwrap() = Default::default();
        }
        work.observe(Instant::now(), busy);
    }

    pub(crate) fn estimated_capacity(
        &self,
        host: Option<u32>,
        delivered: u32,
        capture: Option<crate::video_capacity::CaptureState>,
    ) -> crate::video_capacity::Reading {
        let now = Instant::now();
        let state = self.state.lock().unwrap();
        let awaiting_key = state.awaiting_key || state.closed;
        let queued = state.items.front().is_some_and(|q| now.saturating_duration_since(q.at) > Duration::from_millis(50));
        drop(state);
        let congested = queued || self.transit.lock().unwrap().congested(now);
        let measured = if awaiting_key { None } else {
            crate::video_capacity::estimate(host, self.capacity.lock().unwrap().fps(now), delivered, congested)
        };
        self.capacity_reading.lock().unwrap().update(now, measured, capture, awaiting_key || congested)
    }

    pub(crate) fn take_recording_failure(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().recording_failed)
    }

    pub(super) fn ordered_position(&self) -> u64 {
        self.state.lock().unwrap().ordered_enqueued
    }

    pub(super) fn receipt_ready(&self, position: u64) -> bool {
        let state = self.state.lock().unwrap();
        // Close can remove live frames from between protected recording frames.
        // Let the decoder drain the retained frames before releasing that display.
        if state.closed {
            return !state.items.iter().any(|q|
                matches!(&q.data, MediaData::VideoFrame(vf) if !vf.latest_desktop));
        }
        state.ordered_retired >= position
    }

    pub(crate) fn len(&self) -> usize {
        self.state.lock().unwrap().frames
    }
    pub(crate) fn capacity(&self) -> usize {
        super::VIDEO_QUEUE_SIZE
    }

    pub(crate) fn discard(&self) {
        let mut state = self.state.lock().unwrap();
        state.discard_frames();
        state.last_refresh = Some(Instant::now());
    }

    pub(crate) fn refresh_due(&self) -> bool {
        self.state.lock().unwrap().refresh_due(Instant::now())
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        // Drain recording work and commands, but stop presenting queued live pictures on exit.
        state
            .items
            .retain(|q| q.preserve || !matches!(q.data, MediaData::VideoFrame(_)));
        state.frames = state.protected;
        state.bytes = state.items.iter().map(|q| q.bytes).sum();
        self.ready.notify_one();
    }
}

fn packets(vf: &VideoFrame) -> Option<&EncodedVideoFrames> {
    use video_frame::Union::*;
    match &vf.union {
        Some(Vp8s(f) | Vp9s(f) | Av1s(f) | H264s(f) | H265s(f)) => Some(f),
        _ => None,
    }
}

fn payload_bytes(vf: &VideoFrame) -> usize {
    if let Some(blocks) = crate::desktop_blocks::blocks(vf) { return crate::desktop_blocks::bytes(blocks); }
    packets(vf).map_or(0, |f| f.frames.iter().map(|p| p.data.len()).sum())
}

fn restart_from_keyframe(vf: &mut VideoFrame) -> bool {
    if let Some(update) = crate::desktop_blocks::blocks(vf) {
        // A delta for one tile cannot restore changes to other discarded tiles.
        return crate::desktop_blocks::covers_surface(update);
    }
    use video_frame::Union::*;
    let Some(Vp8s(f) | Vp9s(f) | Av1s(f) | H264s(f) | H265s(f)) = &mut vf.union else {
        return false;
    };
    let Some(first_key) = f.frames.iter().position(|p| p.key) else {
        return false;
    };
    f.frames.drain(..first_key);
    true
}

fn can_batch(a: &VideoFrame, b: &VideoFrame) -> bool {
    use video_frame::Union::*;
    if a.latest_desktop || b.latest_desktop { return false; }
    // Android's MediaCodec path consumes only the first packet in a message.
    // Keep this extension on the Windows native path, which decodes them all.
    #[cfg(all(windows, feature = "hwcodec"))]
    if matches!(
        (&a.union, &b.union),
        (Some(H264s(_)), Some(H264s(_))) | (Some(H265s(_)), Some(H265s(_)))
    ) {
        return a.display == b.display;
    }
    a.display == b.display
        && matches!(
            (&a.union, &b.union),
            (Some(Vp8s(_)), Some(Vp8s(_)))
                | (Some(Vp9s(_)), Some(Vp9s(_)))
                | (Some(Av1s(_)), Some(Av1s(_)))
        )
}

fn append_batch(a: &mut VideoFrame, b: VideoFrame) {
    use video_frame::Union::*;
    match (&mut a.union, b.union) {
        (Some(Vp8s(a)), Some(Vp8s(mut b)))
        | (Some(Vp9s(a)), Some(Vp9s(mut b)))
        | (Some(Av1s(a)), Some(Av1s(mut b))) => a.frames.append(&mut b.frames),
        #[cfg(all(windows, feature = "hwcodec"))]
        (Some(H264s(a)), Some(H264s(mut b))) | (Some(H265s(a)), Some(H265s(mut b))) => {
            a.frames.append(&mut b.frames)
        }
        _ => unreachable!("can_batch checked both codecs"),
    }
}

#[cfg(test)]
#[path = "video_queue_tests.rs"]
mod tests;
