use super::{AudioBuffer, AudioPlaybackConfig, AudioPlaybackError, AudioPlaybackRecovery, AudioPlaybackWriter};
use std::sync::atomic::Ordering;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const ACTIVE_FRAME: [f32; CHANNELS] = [0.8, -0.8];
const OPPOSITE_ACTIVE_FRAME: [f32; CHANNELS] = [-0.8, 0.8];
const ACTIVE_FRAMES: usize = 300;
const SILENT_FRAMES: usize = 300;
const TRANSITION_FRAMES: usize =
    SAMPLE_RATE as usize * super::UNDERRUN_DECLICK_MS / super::MILLISECONDS_PER_SECOND;
const MAX_SAMPLE_STEP: f32 = 0.01;

fn maximum_sample_step(samples: &[f32]) -> f32 {
    samples
        .windows(CHANNELS + 1)
        .map(|window| (window[CHANNELS] - window[0]).abs())
        .fold(0.0, f32::max)
}

#[test]
fn smooths_underflow_and_explicit_audio_discontinuities() {
    for explicit_discontinuity in [false, true] {
        let config = AudioPlaybackConfig {
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
        };
        let mut recovery = AudioPlaybackRecovery::new(config).unwrap();
        let mut output = Vec::new();
        for _ in 0..ACTIVE_FRAMES {
            output.extend_from_slice(recovery.process_frame(Some(&ACTIVE_FRAME)).unwrap());
        }
        let transition_end = TRANSITION_FRAMES * CHANNELS;
        assert_eq!(
            &output[transition_end - CHANNELS..transition_end],
            ACTIVE_FRAME.as_slice(),
            "explicit_discontinuity={explicit_discontinuity}"
        );
        let resumed_frame = if explicit_discontinuity {
            recovery.begin_discontinuity();
            &OPPOSITE_ACTIVE_FRAME
        } else {
            for _ in 0..SILENT_FRAMES {
                output.extend_from_slice(recovery.process_frame(None).unwrap());
            }
            &ACTIVE_FRAME
        };
        for _ in 0..ACTIVE_FRAMES {
            output.extend_from_slice(recovery.process_frame(Some(resumed_frame)).unwrap());
        }
        let maximum = maximum_sample_step(&output);
        assert!(
            maximum <= MAX_SAMPLE_STEP,
            "step {maximum} exceeded {MAX_SAMPLE_STEP}, explicit={explicit_discontinuity}"
        );
        assert_eq!(
            &output[output.len() - CHANNELS..],
            resumed_frame,
            "explicit_discontinuity={explicit_discontinuity}"
        );
    }
}

#[test]
fn validates_configuration_and_frame_size() {
    let invalid_config = AudioPlaybackConfig {
        sample_rate: 0,
        channels: CHANNELS,
    };
    assert_eq!(
        AudioPlaybackRecovery::new(invalid_config).err(),
        Some(AudioPlaybackError::InvalidConfig(invalid_config))
    );

    let config = AudioPlaybackConfig {
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
    };
    let mut recovery = AudioPlaybackRecovery::new(config).unwrap();
    assert_eq!(
        recovery.process_frame(Some(&[0.5])).err(),
        Some(AudioPlaybackError::IncompleteFrame {
            samples: 1,
            channels: CHANNELS,
        })
    );
}

#[test]
fn half_second_burst_converges_to_fifty_ms_in_one_callback() {
    let config = AudioPlaybackConfig { sample_rate: SAMPLE_RATE, channels: CHANNELS };
    let audio = AudioBuffer::new(config).unwrap();
    let mut writer = AudioPlaybackWriter::new(config, audio.clone()).unwrap();
    let packet_samples = audio.packets.packet_samples;
    let mut packet = vec![0.0; packet_samples];
    let mut output = [0f32; 64 * CHANNELS];
    crate::audio_resampler::allocation_tests::assert_no_allocations(|| {
        for packet_index in 0..50 {
            packet.fill(packet_index as f32 / 50.0);
            audio.append_pcm(&packet);
        }
        writer.write_output(&mut output);
    });
    assert_eq!(writer.next_sample, 45 * packet_samples + output.len());
    assert!(audio.packets.ready.len() < 8);
    assert!(maximum_sample_step(&output) <= MAX_SAMPLE_STEP);
    assert!(output[0] < *output.last().unwrap());
    assert!(writer.status.ready.load(Ordering::Acquire));
}

#[test]
fn stalled_producer_and_other_session_cannot_interrupt_playback() {
    let config = AudioPlaybackConfig { sample_rate: SAMPLE_RATE, channels: CHANNELS };
    let audio = AudioBuffer::new(config).unwrap();
    let other = AudioBuffer::new(config).unwrap();
    let mut writer = AudioPlaybackWriter::new(config, audio.clone()).unwrap();
    audio.append_pcm(&ACTIVE_FRAME.repeat(ACTIVE_FRAMES));
    for _ in 0..50 {
        other.append_pcm(&OPPOSITE_ACTIVE_FRAME.repeat(ACTIVE_FRAMES));
    }
    let mut output = vec![0.0; ACTIVE_FRAMES * CHANNELS];
    crate::audio_resampler::allocation_tests::assert_no_allocations(|| writer.write_output(&mut output));
    assert_eq!(&output[output.len() - CHANNELS..], &ACTIVE_FRAME);
    assert_eq!(writer.next_sample, output.len());
    assert!(audio.packets.ready.is_empty());
}

#[test]
fn playback_advances_on_empty_trim_and_never_rewinds_for_a_late_tail() {
    let config = AudioPlaybackConfig { sample_rate: SAMPLE_RATE, channels: CHANNELS };
    let audio = AudioBuffer::new(config).unwrap();
    let mut writer = AudioPlaybackWriter::new(config, audio.clone()).unwrap();
    let packet = audio.packets.packet_samples;
    let mut output = [0f32; 16 * CHANNELS];
    audio.tail.store(packet * 12, Ordering::Release);
    writer.write_output(&mut output);
    assert_eq!(writer.next_sample, 7 * packet);
    audio.tail.store(7 * packet - CHANNELS, Ordering::Release);
    writer.write_output(&mut output);
    assert_eq!(writer.next_sample, 7 * packet);
}
