#[path = "../../src/video_instrument.rs"]
mod video_instrument;
#[path = "../../src/server/video_sender.rs"]
mod video_sender;

pub enum MediaData {
    VideoFrame(Box<base::message_proto::VideoFrame>),
    AudioFrame(Box<base::message_proto::AudioFrame>),
    AudioFormat(base::message_proto::AudioFormat),
    Reset,
    RecordScreen(bool),
}
pub const VIDEO_QUEUE_SIZE: usize = 120;
#[path = "../../src/client/video_queue.rs"]
mod video_queue;
