use crate::audio_pcm_queue::PcmPackets;
use hbb_common::thiserror;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

pub(super) const UNDERRUN_DECLICK_MS: usize = 5;
const MILLISECONDS_PER_SECOND: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AudioPlaybackConfig {
    pub sample_rate: u32,
    pub channels: usize,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(super) enum AudioPlaybackError {
    #[error(
        "invalid audio playback configuration: sample_rate={}, channels={}",
        .0.sample_rate, .0.channels
    )]
    InvalidConfig(AudioPlaybackConfig),
    #[error("audio playback frame has {samples} samples for {channels} channels")]
    IncompleteFrame { samples: usize, channels: usize },
    #[error("audio playback transition frame count overflow")]
    FrameCountOverflow,
}

pub(super) struct AudioPlaybackRecovery {
    channels: usize,
    transition_frames: usize,
    transition_frame: usize,
    had_input: bool,
    transition_start: Vec<f32>,
    output_frame: Vec<f32>,
}

#[derive(Default)]
pub(super) struct AudioPlaybackStatus {
    pub(super) ready: AtomicBool,
}

pub(super) struct AudioBuffer {
    pub(super) packets: PcmPackets,
    tail: AtomicUsize,
}

impl AudioBuffer {
    pub(super) fn new(config: AudioPlaybackConfig) -> Result<Arc<Self>, AudioPlaybackError> {
        let packet_samples = (config.sample_rate as usize / 100)
            .checked_mul(config.channels)
            .filter(|n| *n > 0)
            .ok_or(AudioPlaybackError::InvalidConfig(config))?;
        Ok(Arc::new(Self {
            packets: PcmPackets::new(super::AUDIO_BUFFER_MS / 10, packet_samples),
            tail: AtomicUsize::new(0),
        }))
    }

    pub(super) fn append_pcm(&self, input: &[f32]) {
        let mut next = self.tail.load(Ordering::Relaxed);
        for packet in input.chunks(self.packets.packet_samples) {
            let start = next;
            next = start.wrapping_add(packet.len());
            self.packets.push(start, packet);
            self.tail.store(next, Ordering::Release);
        }
    }
}

pub(super) struct AudioPlaybackWriter {
    audio_buffer: Arc<AudioBuffer>,
    current: Option<(usize, Vec<f32>)>,
    offset: usize,
    next_sample: usize,
    target: usize,
    high_water: usize,
    recovery: AudioPlaybackRecovery,
    pub(super) status: Arc<AudioPlaybackStatus>,
}

impl AudioPlaybackWriter {
    pub(super) fn new(
        config: AudioPlaybackConfig,
        audio_buffer: Arc<AudioBuffer>,
    ) -> Result<Self, AudioPlaybackError> {
        let recovery = AudioPlaybackRecovery::new(config)?;
        let ten_ms = audio_buffer.packets.packet_samples;
        Ok(Self {
            audio_buffer,
            current: None,
            offset: 0,
            next_sample: 0,
            target: ten_ms * 5,
            high_water: ten_ms * 9,
            recovery,
            status: Default::default(),
        })
    }

    pub(super) fn write_output<T>(&mut self, output: &mut [T])
    where
        T: cpal::Sample + cpal::FromSample<f32>,
    {
        self.status.ready.store(true, Ordering::Release);
        let channels = self.recovery.channels;
        let mut output = output.chunks_mut(channels);
        let tail = self.audio_buffer.tail.load(Ordering::Acquire);
        let backlog = tail.wrapping_sub(self.next_sample);
        // A packet can be consumed just before its producer publishes the tail.
        // In that case a modular negative distance is not a full queue.
        if backlog > self.high_water && backlog <= isize::MAX as usize {
            self.next_sample = tail.wrapping_sub(self.target);
            self.recovery.begin_discontinuity();
        }
        let resume_at = self.next_sample;

        while output.len() > 0 {
            if self.current.is_none() {
                self.current = self.audio_buffer.packets.ready.pop();
                self.offset = 0;
            }
            let Some((start, packet)) = self.current.as_ref() else { break };
            // Modular positions keep comparisons valid across a 32-bit counter wrap.
            let skip = resume_at.wrapping_sub(*start);
            if skip <= isize::MAX as usize {
                self.offset = self.offset.max(skip.min(packet.len()));
            }
            let frames = output.len().min((packet.len() - self.offset) / channels);
            if frames > 0 {
                let position = start.wrapping_add(self.offset);
                if position != self.next_sample {
                    self.recovery.begin_discontinuity();
                }
                let end = self.offset + frames * channels;
                for (frame, dst) in packet[self.offset..end].chunks_exact(channels).zip(output.by_ref()) {
                    self.recovery.write_frame(Some(frame), dst);
                }
                self.offset = end;
                self.next_sample = start.wrapping_add(end);
            }
            if packet.len() - self.offset < channels {
                if let Some((_, finished)) = self.current.take() {
                    self.audio_buffer.packets.recycle(finished);
                }
            }
        }
        for dst in output {
            self.recovery.write_frame(None, dst);
        }
    }
}

impl AudioPlaybackRecovery {
    fn write_frame<T: cpal::Sample + cpal::FromSample<f32>>(&mut self, frame: Option<&[f32]>, dst: &mut [T]) {
        if let Ok(samples) = self.process_frame(frame) {
            for (out, &sample) in dst.iter_mut().zip(samples) {
                *out = T::from_sample(sample);
            }
        } else {
            dst.fill(T::from_sample(0.0));
        }
    }

    pub(super) fn new(config: AudioPlaybackConfig) -> Result<Self, AudioPlaybackError> {
        if config.sample_rate == 0 || config.channels == 0 {
            return Err(AudioPlaybackError::InvalidConfig(config));
        }
        let transition_frames = (config.sample_rate as usize)
            .checked_mul(UNDERRUN_DECLICK_MS)
            .ok_or(AudioPlaybackError::FrameCountOverflow)?
            / MILLISECONDS_PER_SECOND;
        if transition_frames == 0 {
            return Err(AudioPlaybackError::InvalidConfig(config));
        }
        Ok(Self {
            channels: config.channels,
            transition_frames,
            transition_frame: transition_frames,
            had_input: false,
            transition_start: vec![0.0; config.channels],
            output_frame: vec![0.0; config.channels],
        })
    }

    pub(super) fn process_frame(
        &mut self,
        input: Option<&[f32]>,
    ) -> Result<&[f32], AudioPlaybackError> {
        if input.is_some_and(|frame| frame.len() != self.channels) {
            return Err(AudioPlaybackError::IncompleteFrame {
                samples: input.map_or(0, <[f32]>::len),
                channels: self.channels,
            });
        }
        self.begin_transition(input.is_some());
        let target_weight = self.advance_transition();
        for channel in 0..self.channels {
            let target = input.map_or(0.0, |frame| frame[channel]);
            self.output_frame[channel] =
                self.transition_start[channel] * (1.0 - target_weight) + target * target_weight;
        }
        Ok(&self.output_frame)
    }

    pub(super) fn begin_discontinuity(&mut self) {
        self.transition_start.copy_from_slice(&self.output_frame);
        self.transition_frame = 0;
    }

    fn begin_transition(&mut self, has_input: bool) {
        if has_input == self.had_input {
            return;
        }
        self.transition_start.copy_from_slice(&self.output_frame);
        self.transition_frame = 0;
        self.had_input = has_input;
    }

    fn advance_transition(&mut self) -> f32 {
        if self.transition_frame >= self.transition_frames {
            return 1.0;
        }
        self.transition_frame += 1;
        self.transition_frame as f32 / self.transition_frames as f32
    }
}

#[cfg(test)]
#[path = "audio_playback_tests.rs"]
mod tests;
