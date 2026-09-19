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

const MAX_PENDING_FRAMES: usize = 8;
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
    bytes: usize,
    protected: usize,
    recording: bool,
    awaiting_key: bool,
    last_refresh: Option<Instant>,
    closed: bool,
}

impl State {
    fn remove_front(&mut self) -> Option<Queued> {
        let item = self.items.pop_front()?;
        if matches!(item.data, MediaData::VideoFrame(_)) {
            self.frames -= 1;
            self.bytes -= item.bytes;
            self.protected -= usize::from(item.preserve);
        }
        Some(item)
    }

    fn discard_frames(&mut self) {
        self.items
            .retain(|q| !matches!(q.data, MediaData::VideoFrame(_)));
        self.frames = 0;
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
}

impl VideoQueue {
    pub(crate) fn new(recording: bool) -> Self {
        Self {
            state: Mutex::new(State {
                recording,
                ..Default::default()
            }),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn push_frame(&self, vf: VideoFrame) -> bool {
        self.push_at(vf, Instant::now())
    }

    fn push_at(&self, mut vf: VideoFrame, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        let bytes = payload_bytes(&vf);
        let old = state
            .items
            .iter()
            .find(|q| matches!(q.data, MediaData::VideoFrame(_)))
            .is_some_and(|q| now.duration_since(q.at) >= MAX_QUEUE_AGE);
        let preserve = state.recording || state.protected > 0;
        if !preserve
            && (state.frames >= MAX_PENDING_FRAMES
                || old
                || (state.frames > 0 && state.bytes.saturating_add(bytes) > MAX_PENDING_BYTES))
        {
            state.discard_frames();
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

    pub(crate) fn is_backpressured(&self) -> bool {
        let state = self.state.lock().unwrap();
        // Recording keeps its original lossless receive pressure, including frames queued
        // before a stop-recording command. Ordinary viewing never pauses control reads.
        (state.recording || state.protected > 0) && state.frames >= 2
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
    packets(vf).map_or(0, |f| f.frames.iter().map(|p| p.data.len()).sum())
}

fn restart_from_keyframe(vf: &mut VideoFrame) -> bool {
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
        _ => unreachable!("can_batch checked both codecs"),
    }
}

#[cfg(test)]
#[path = "video_queue_tests.rs"]
mod tests;
