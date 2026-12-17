//! Pictures awaiting a local transport opportunity on a negotiated live desktop.
use base::message_proto::{message, video_frame, Message, VideoFrame};
use hbb_common::tokio::time::Instant;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

/// A complete coded picture can supersede an earlier unsent picture only when the
/// decoder can start at its first packet. DesktopBlocks have separate merge semantics.
pub(crate) fn independent_picture(vf: &VideoFrame) -> bool {
    use video_frame::Union::*;
    match &vf.union {
        Some(Vp8s(f) | Vp9s(f) | Av1s(f) | H264s(f) | H265s(f)) => {
            f.frames.first().is_some_and(|packet| packet.key)
        }
        _ => false,
    }
}

pub(crate) fn same_picture_codec(previous: &VideoFrame, next: &VideoFrame) -> bool {
    matches!((&previous.union, &next.union), (Some(a), Some(b))
        if std::mem::discriminant(a) == std::mem::discriminant(b))
}

/// Some hardware encoders send H.26x parameter sets only at stream startup.
/// Keep them with the encoder so a viewer can start on any retained random-access picture.
#[derive(Default)]
pub(crate) struct CodecHeaders {
    parameters: Vec<u8>,
}

#[derive(PartialEq)]
enum Headers {
    Complete,
    Absent,
    Invalid,
}

/// Inspect a queued picture without allocating or borrowing the active decoder's cache.
pub(crate) fn standalone_picture(vf: &VideoFrame) -> bool {
    if !independent_picture(vf) {
        return false;
    }
    let (packet, hevc) = match &vf.union {
        Some(video_frame::Union::H264s(f)) => (&f.frames[0], false),
        Some(video_frame::Union::H265s(f)) => (&f.frames[0], true),
        _ => return true,
    };
    CodecHeaders::inspect(&packet.data, hevc, None) == Headers::Complete
}

impl CodecHeaders {
    pub(crate) fn prepare(&mut self, vf: &mut VideoFrame) -> bool {
        if !independent_picture(vf) {
            return false;
        }
        let (packet, hevc) = match vf.union.as_mut() {
            Some(video_frame::Union::H264s(f)) => (&mut f.frames[0], false),
            Some(video_frame::Union::H265s(f)) => (&mut f.frames[0], true),
            _ => return true,
        };
        let mut sets = Vec::new();
        match Self::inspect(&packet.data, hevc, Some(&mut sets)) {
            Headers::Complete => self.parameters = sets,
            Headers::Absent if !self.parameters.is_empty() => {
                let mut data = Vec::with_capacity(self.parameters.len() + packet.data.len());
                data.extend_from_slice(&self.parameters);
                data.extend_from_slice(&packet.data);
                packet.data = data.into();
            }
            _ => return false,
        }
        true
    }

    // These encoders emit Annex B. Stop scanning as soon as the first slice starts.
    fn inspect(mut rest: &[u8], hevc: bool, mut sets: Option<&mut Vec<u8>>) -> Headers {
        let start = [0, 0, 1];
        let mut mask = 0;
        while let Some(pos) = rest.windows(3).position(|s| s == start) {
            rest = &rest[pos + 3..];
            let Some(&header) = rest.first() else {
                return Headers::Invalid;
            };
            let header_len = if hevc { 2 } else { 1 };
            if header & 0x80 != 0 || rest.len() <= header_len || (hevc && rest[1] & 7 == 0) {
                return Headers::Invalid;
            }
            let kind = if hevc {
                (header >> 1) & 63
            } else {
                header & 31
            };
            if (hevc && kind < 32) || (!hevc && (1..=5).contains(&kind)) {
                let random_access = if hevc {
                    (16..=21).contains(&kind)
                } else {
                    kind == 5
                };
                if !random_access {
                    return Headers::Invalid;
                }
                let required_sets = if hevc { 7 } else { 3 };
                return match mask {
                    0 => Headers::Absent,
                    m if m == required_sets => Headers::Complete,
                    _ => Headers::Invalid,
                };
            }
            let end = rest
                .windows(3)
                .position(|s| s == start)
                .unwrap_or(rest.len());
            let bit = match (hevc, kind) {
                (true, 32) => 4,              // VPS
                (true, 33) | (false, 7) => 1, // SPS
                (true, 34) | (false, 8) => 2, // PPS
                _ => 0,
            };
            if bit != 0 {
                if end <= header_len || rest[header_len..end].iter().all(|&b| b == 0) {
                    return Headers::Invalid;
                }
                mask |= bit;
                if let Some(sets) = sets.as_deref_mut() {
                    sets.extend_from_slice(&start);
                    sets.extend_from_slice(&rest[..end]);
                }
            }
            rest = &rest[end..];
        }
        Headers::Invalid
    }
}

type Picture = (Instant, Arc<Message>);
type Slot = Mutex<Option<Picture>>;

pub(crate) enum VideoItem {
    Ordered(Instant, Arc<Message>),
    Latest(Arc<Slot>),
}

impl VideoItem {
    pub(crate) fn needs_receipt(&self) -> bool {
        matches!(self, Self::Ordered(_, message)
            if matches!(&message.union, Some(message::Union::VideoFrame(vf))
                if !vf.latest_desktop && !crate::desktop_blocks::regions::is_frame(vf)))
    }

    pub(crate) fn take(self) -> Picture {
        match self {
            Self::Ordered(at, message) => (at, message),
            Self::Latest(slot) => slot.lock().unwrap().take().expect("one wake per slot"),
        }
    }
}

#[derive(Default)]
pub(crate) struct Mailbox {
    tails: HashMap<i32, Weak<Slot>>,
}

impl Mailbox {
    /// Enqueue a wake once. Replacing its payload does not extend the queue.
    /// An ordered message seals the preceding slots while they are still readable.
    pub(crate) fn offer(&mut self, at: Instant, message: Arc<Message>) -> Option<VideoItem> {
        match &message.union {
            Some(message::Union::VideoFrame(vf))
                if vf.latest_desktop && independent_picture(vf) =>
            {
                if let Some(slot) = self.tails.get(&vf.display).and_then(Weak::upgrade) {
                    let mut pending = slot.lock().unwrap();
                    if let Some((_, old)) = pending.as_ref() {
                        if matches!(&old.union, Some(message::Union::VideoFrame(previous))
                            if same_picture_codec(previous, vf))
                        {
                            *pending = Some((at, message));
                            return None;
                        }
                    }
                }
                let display = vf.display;
                let slot = Arc::new(Mutex::new(Some((at, message))));
                self.tails.insert(display, Arc::downgrade(&slot));
                Some(VideoItem::Latest(slot))
            }
            Some(message::Union::VideoFrame(vf)) => {
                self.tails.remove(&vf.display);
                Some(VideoItem::Ordered(at, message))
            }
            _ => {
                self.tails.clear();
                Some(VideoItem::Ordered(at, message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

    fn coded(hevc: bool, data: &[u8]) -> VideoFrame {
        let packets = EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                key: true,
                data: data.to_vec().into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut vf = VideoFrame::new();
        if hevc {
            vf.set_h265s(packets);
        } else {
            vf.set_h264s(packets);
        }
        vf
    }

    #[test]
    fn latest_desktop_requires_random_access_and_complete_decoder_headers() {
        for hevc in [false, true] {
            let sample = if hevc {
                &include_bytes!("../libs/hwcodec/src/res/720p.h265")[..]
            } else {
                &include_bytes!("../libs/hwcodec/src/res/720p.h264")[..]
            };
            let idr = sample
                .windows(4)
                .position(|s| {
                    s[..3] == [0, 0, 1]
                        && if hevc {
                            (s[3] >> 1) & 63 == 19
                        } else {
                            s[3] & 31 == 5
                        }
                })
                .unwrap();
            let mut headers = CodecHeaders::default();
            assert!(standalone_picture(&coded(hevc, sample)));
            assert!(!standalone_picture(&coded(hevc, &sample[idr..])));
            assert!(!headers.prepare(&mut coded(hevc, &sample[idr..])));
            assert!(headers.prepare(&mut coded(hevc, sample)));
            let mut retained = coded(hevc, &sample[idr..]);
            assert!(headers.prepare(&mut retained));
            assert!(CodecHeaders::default().prepare(&mut retained));
            let mut prediction = sample[idr..].to_vec();
            prediction[3] = if hevc { 2 } else { 1 };
            assert!(!headers.prepare(&mut coded(hevc, &prediction)));

            #[cfg(all(windows, feature = "hwcodec"))]
            {
                let data = match &retained.union {
                    Some(video_frame::Union::H265s(f) | video_frame::Union::H264s(f)) => {
                        &f.frames[0].data
                    }
                    _ => unreachable!(),
                };
                let mut decoder =
                    scrap::hwcodec::HwRamDecoder::new(scrap::CodecFormat::from(&retained)).unwrap();
                assert_eq!(decoder.decode(data).unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn latest_desktop_mailboxes_keep_screens_separate_and_respect_switches() {
        let picture = |display, value| {
            let mut vf = coded(true, &[value]);
            vf.latest_desktop = true;
            vf.display = display;
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            Arc::new(msg)
        };
        let mut box_ = Mailbox::default();
        let at = Instant::now();
        let first = box_.offer(at, picture(0, 1)).unwrap();
        let second = box_.offer(at, picture(1, 2)).unwrap();
        let newest = picture(0, 3);
        assert!(box_.offer(at, newest.clone()).is_none());
        let mut misc = base::message_proto::Misc::new();
        misc.set_switch_display(Default::default());
        let mut switch = Message::new();
        switch.set_misc(misc);
        let switch = Arc::new(switch);
        let barrier = box_.offer(at, switch.clone()).unwrap();
        let after = picture(0, 4);
        let next = box_.offer(at, after.clone()).unwrap();
        assert_eq!(first.take().1, newest);
        assert_eq!(second.take().1, picture(1, 2));
        assert_eq!(barrier.take().1, switch);
        assert_eq!(next.take().1, after);
        assert!(box_.offer(at, picture(0, 5)).is_some());
    }
}
