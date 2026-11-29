//! Recording owns its disk and muxer work. Live video never waits for either.
use super::{Recorder, RecorderContext};
use base::message_proto::{message, video_frame, Message};
use hbb_common::{anyhow::anyhow, bail, log, ResultType};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{sync_channel, SyncSender},
    Arc,
};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FRAMES: usize = 120;
const MAX_WORKERS: usize = 8;
static WORKERS: AtomicUsize = AtomicUsize::new(0);
type ErrorHandler = Arc<dyn Fn(String) + Send + Sync>;

struct State {
    bytes: AtomicUsize,
    failed: AtomicBool,
    notify_errors: AtomicBool,
    on_error: ErrorHandler,
}
impl State {
    fn fail(&self, reason: String) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            log::error!("Recording stopped: {reason}");
            if self.notify_errors.load(Ordering::Acquire) {
                (self.on_error)(reason);
            }
        }
    }
}
struct Job {
    frame: video_frame::Union,
    width: usize,
    height: usize,
    bytes: usize,
    state: Arc<State>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.state.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
struct Worker;
impl Drop for Worker {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct AsyncRecorder {
    sender: Option<SyncSender<Job>>,
    state: Arc<State>,
}
impl Drop for AsyncRecorder {
    fn drop(&mut self) {
        self.state.notify_errors.store(false, Ordering::Release);
    }
}
impl AsyncRecorder {
    pub fn new(ctx: RecorderContext) -> ResultType<Self> {
        Self::with_error_handler(ctx, Arc::new(|_| {}))
    }

    pub fn with_error_handler(ctx: RecorderContext, on_error: ErrorHandler) -> ResultType<Self> {
        let mut recorder = Recorder::new(ctx)?;
        let mut started = false;
        Self::start(on_error, move |job| {
            // Starting mid-stream must wait for a decodable recording prefix.
            if !started {
                if !is_key(&job.frame) {
                    return Ok(());
                }
                started = true;
            }
            recorder.write_frame(&job.frame, job.width, job.height)
        })
    }

    fn start<F>(on_error: ErrorHandler, mut write: F) -> ResultType<Self>
    where
        F: FnMut(&Job) -> ResultType<()> + Send + 'static,
    {
        if WORKERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_WORKERS).then_some(n + 1)
            })
            .is_err()
        {
            bail!("recording worker limit reached; an earlier writer may still be closing");
        }
        let worker = Worker;
        let state = Arc::new(State {
            bytes: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            notify_errors: AtomicBool::new(true),
            on_error,
        });
        let (sender, receiver) = sync_channel::<Job>(MAX_FRAMES);
        let status = state.clone();
        std::thread::Builder::new()
            .name("video-recorder".into())
            .spawn(move || {
                let _worker = worker;
                // Draining accepted jobs preserves a valid prefix on queue overflow or stop.
                // Muxer finalization also happens here, never in AsyncRecorder::drop.
                while let Ok(job) = receiver.recv() {
                    if let Err(error) = write(&job) {
                        status.fail(error.to_string());
                        break;
                    }
                }
                // Muxer finalization can block too; keep it inside the worker limit.
                drop(write);
            })?;
        Ok(Self {
            sender: Some(sender),
            state,
        })
    }

    pub fn write_frame(
        &mut self,
        frame: &video_frame::Union,
        width: usize,
        height: usize,
    ) -> ResultType<()> {
        if self.state.failed.load(Ordering::Acquire) {
            self.sender.take();
            bail!("recording has stopped");
        }
        let bytes = payload_bytes(frame);
        if self
            .state
            .bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= MAX_BYTES)
            })
            .is_err()
        {
            self.sender.take();
            self.state.fail(
                "recording writer cannot keep up (byte limit); live viewing continues".into(),
            );
            bail!("recording queue byte limit");
        }
        let job = Job {
            frame: frame.clone(),
            width,
            height,
            bytes,
            state: self.state.clone(),
        };
        let Some(sender) = &self.sender else {
            bail!("recording has stopped");
        };
        if sender.try_send(job).is_err() {
            self.sender.take();
            self.state.fail(
                "recording writer cannot keep up or has failed; live viewing continues".into(),
            );
            return Err(anyhow!("recording queue unavailable"));
        }
        Ok(())
    }

    pub fn write_message(&mut self, msg: &Message, width: usize, height: usize) {
        if let Some(message::Union::VideoFrame(vf)) = &msg.union {
            if let Some(frame) = &vf.union {
                // The error callback already reports the reason once.
                let _ = self.write_frame(frame, width, height);
            }
        }
    }
}
fn packets(frame: &video_frame::Union) -> Option<&base::message_proto::EncodedVideoFrames> {
    use video_frame::Union::*;
    match frame {
        Vp8s(f) | Vp9s(f) | Av1s(f) | H264s(f) | H265s(f) => Some(f),
        _ => None,
    }
}
fn payload_bytes(frame: &video_frame::Union) -> usize {
    packets(frame).map_or(0, |p| p.frames.iter().map(|f| f.data.len()).sum())
}
fn is_key(frame: &video_frame::Union) -> bool {
    packets(frame).is_some_and(|p| p.frames.first().is_some_and(|f| f.key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};
    use std::{sync::mpsc::channel, time::Duration};

    fn frame() -> video_frame::Union {
        video_frame::Union::Vp9s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                data: vec![1].into(),
                key: true,
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    #[test]
    fn stalled_disk_is_bounded_and_stop_does_not_wait_for_it() {
        let (entered, started) = channel();
        let (release, gate) = channel();
        let (error, errors) = channel();
        let (done, drained) = channel();
        let mut first = true;
        let mut writer = AsyncRecorder::start(
            Arc::new(move |e| {
                error.send(e).unwrap();
            }),
            move |_| {
                if first {
                    first = false;
                    entered.send(()).unwrap();
                    gate.recv().unwrap();
                }
                Ok(())
            },
        )
        .unwrap();
        writer.write_frame(&frame(), 1, 1).unwrap();
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        std::thread::spawn(move || {
            for _ in 0..MAX_FRAMES {
                writer.write_frame(&frame(), 1, 1).unwrap();
            }
            assert!(writer.write_frame(&frame(), 1, 1).is_err());
            assert!(writer.state.bytes.load(Ordering::Acquire) <= MAX_BYTES);
            drop(writer);
            done.send(()).unwrap();
        });
        let stopped = drained.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        stopped.unwrap();
        assert!(errors
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .contains("cannot keep up"));
        assert!(
            errors.try_recv().is_err(),
            "one visible failure per recording"
        );
    }

    #[test]
    fn accepted_frames_are_written_in_order_before_finalization() {
        let (out, received) = channel();
        let mut writer = AsyncRecorder::start(Arc::new(|_| {}), move |job| {
            out.send(job.width).unwrap();
            Ok(())
        })
        .unwrap();
        for n in 1..=3 {
            writer.write_frame(&frame(), n, 1).unwrap();
        }
        drop(writer);
        assert_eq!(received.into_iter().collect::<Vec<_>>(), [1, 2, 3]);
    }
    #[test]
    fn disk_error_is_reported_without_waiting_for_another_video_frame() {
        let (error, errors) = channel();
        let mut writer = AsyncRecorder::start(
            Arc::new(move |e| {
                error.send(e).unwrap();
            }),
            |_| {
                bail!("disk full");
            },
        )
        .unwrap();
        writer.write_frame(&frame(), 1, 1).unwrap();
        assert!(errors
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .contains("disk full"));
        assert!(writer.write_frame(&frame(), 1, 1).is_err());
    }

    #[test]
    fn stopped_writer_does_not_report_failure_into_a_new_recording() {
        let (entered, started) = channel();
        let (release, gate) = channel();
        let (error, errors) = channel();
        let (done, finished) = channel();
        let mut writer = AsyncRecorder::start(
            Arc::new(move |e| {
                error.send(e).unwrap();
            }),
            move |_| {
                entered.send(()).unwrap();
                gate.recv().unwrap();
                done.send(()).unwrap();
                bail!("late disk error");
            },
        )
        .unwrap();
        writer.write_frame(&frame(), 1, 1).unwrap();
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(writer);
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(errors.recv_timeout(Duration::from_secs(2)).is_err());
    }
}
