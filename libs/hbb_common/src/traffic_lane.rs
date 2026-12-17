/// Per-class ordering on transports that negotiate independent delivery. Untyped stream
/// writes and unknown messages use control, preserving the byte-stream contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TrafficLane { Control, Audio, Video, Bulk }

impl TrafficLane {
    pub(crate) fn message<M: protobuf::Message>(_: &M, serialized: &[u8]) -> Self {
        if M::NAME != "Message" { return Self::Control; }
        // The product Message is a protobuf oneof. Its generated serializer writes its
        // selected field first. These length-delimited tags are fixed by base/message.proto.
        match serialized {
            [0x32, ..] => Self::Video,
            [0x5a, ..] => Self::Audio,
            [0x82 | 0x8a | 0x92 | 0xa2 | 0xe2, 0x01, ..] => Self::Bulk,
            _ => Self::Control,
        }
    }
}
