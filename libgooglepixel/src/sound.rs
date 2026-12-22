//! Generation and playback of the sound for the eartip seal test.

use std::f32::consts::TAU;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};


/// Generator for a steady and bass-heavy sound.
///
/// The lower frequencies are the ones affected most by a bad seal. The level is
/// kept constant, as the test is sensitive to quiet parts.
struct Generator {
    /// Sample rate, in Hz.
    rate: f32,

    /// Current position, in samples.
    pos: u64,

    /// Current phase of the fundamental frequency, in turns.
    phase: f32,

    /// Current (smoothed) fundamental frequency, in Hz.
    freq: f32,

    /// Current volume for fading out.
    volume: f32,
}

impl Generator {
    /// Fundamental frequencies of the notes, in Hz.
    const NOTES: [f32; 8] = [82.4, 123.5, 110.0, 164.8, 146.8, 98.0, 130.8, 92.5];

    /// Duration of a single note, in seconds.
    const NOTE_LEN: f32 = 0.75;

    /// Duration over which the sound is faded in, in seconds.
    const FADE_IN: f32 = 1.0;

    /// Duration over which the sound is faded out, in seconds.
    const FADE_OUT: f32 = 0.05;

    /// Relative amplitudes of the harmonics, starting with the fundamental.
    const HARMONICS: [f32; 6] = [1.0, 0.16, 0.22, 0.12, 0.1, 0.05];

    /// Amplification before and after the soft limiter.
    const DRIVE: f32 = 1.1;
    const GAIN: f32 = 0.48;

    fn new(rate: u32) -> Self {
        Self { rate: rate as f32, pos: 0, phase: 0.0, freq: Self::NOTES[0], volume: 1.0 }
    }

    /// Generate the next sample. If `stop` is set, fade out and then remain
    /// silent.
    fn next_sample(&mut self, stop: bool) -> f32 {
        if stop {
            self.volume = (self.volume - 1.0 / (Self::FADE_OUT * self.rate)).max(0.0);
        }

        // Smoothly glide between notes to avoid clicks (time constant of 5 ms).
        let note_len = (Self::NOTE_LEN * self.rate) as u64;
        let note = (self.pos / note_len) as usize % Self::NOTES.len();
        self.freq += (Self::NOTES[note] - self.freq) / (0.005 * self.rate);

        self.phase = (self.phase + self.freq / self.rate).fract();

        let value: f32 = Self::HARMONICS.iter().enumerate()
            .map(|(i, a)| a * (TAU * self.phase * (i + 1) as f32).sin())
            .sum();

        let fade = (self.pos as f32 / (Self::FADE_IN * self.rate)).min(1.0);
        self.pos += 1;

        (value * Self::DRIVE).tanh() * Self::GAIN * fade * fade * self.volume
    }
}


/// Error when playing the sound.
#[derive(Debug)]
pub struct SoundError(String);

impl fmt::Display for SoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SoundError {}

fn error(err: impl fmt::Display) -> SoundError {
    SoundError(err.to_string())
}


/// Sound being played in the background on the default audio output.
///
/// Playback is stopped when this is dropped. Use [`TestSound::stop`] to stop it
/// gracefully.
pub struct TestSound {
    stream: Stream,
    stop: Arc<AtomicBool>,
}

impl TestSound {
    /// Start playing the sound.
    pub fn play() -> Result<Self, SoundError> {
        let device = cpal::default_host().default_output_device()
            .ok_or_else(|| error("no audio output available"))?;

        let config = device.default_output_config().map_err(error)?;
        let format = config.sample_format();
        let config = config.config();

        let stop = Arc::new(AtomicBool::new(false));

        let stream = match format {
            SampleFormat::F32 => build_stream::<f32>(&device, config, stop.clone())?,
            SampleFormat::I32 => build_stream::<i32>(&device, config, stop.clone())?,
            SampleFormat::I16 => build_stream::<i16>(&device, config, stop.clone())?,
            format => return Err(error(format_args!("unsupported sample format: {format}"))),
        };

        stream.play().map_err(error)?;

        Ok(Self { stream, stop })
    }

    /// Fade out the sound and stop playback.
    pub async fn stop(self) {
        // Time for fading out, including some margin for buffered audio.
        const DELAY: Duration = Duration::from_millis(250);

        self.stop.store(true, Ordering::Relaxed);
        tokio::time::sleep(DELAY).await;

        drop(self.stream);
    }
}

fn build_stream<T>(device: &Device, config: StreamConfig, stop: Arc<AtomicBool>) -> Result<Stream, SoundError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut generator = Generator::new(config.sample_rate);

    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let stop = stop.load(Ordering::Relaxed);

            for frame in data.chunks_mut(config.channels as usize) {
                frame.fill(T::from_sample(generator.next_sample(stop)));
            }
        },
        |err| tracing::warn!("audio playback: {err}"),
        None,
    ).map_err(error)?;

    Ok(stream)
}


#[cfg(test)]
mod test {
    use super::*;

    const RATE: u32 = 48000;

    #[test]
    fn sound_has_constant_level() {
        let mut generator = Generator::new(RATE);
        let samples: Vec<f32> = (0..RATE * 10).map(|_| generator.next_sample(false)).collect();

        assert!(samples.iter().all(|x| x.abs() < 0.9));

        // Check the level in windows of 100 ms, ignoring the fade-in.
        let start = (Generator::FADE_IN * RATE as f32) as usize;
        let len = RATE as usize / 10;

        for window in samples[start..].chunks_exact(len) {
            let power = window.iter().map(|x| x * x).sum::<f32>() / window.len() as f32;
            let level = 10.0 * power.log10();

            assert!((-11.0..-9.0).contains(&level), "level: {level} dB");
        }
    }

    #[test]
    fn sound_starts_and_ends_silent() {
        let mut generator = Generator::new(RATE);

        assert!(generator.next_sample(false).abs() < 1e-3);

        for _ in 0..RATE * 2 {
            generator.next_sample(false);
        }
        for _ in 0..RATE / 10 {
            generator.next_sample(true);
        }

        assert_eq!(generator.next_sample(true), 0.0);
    }
}
