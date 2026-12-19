//! Immutable, shareable PCM clip storage.

use std::fmt;
use std::sync::Arc;

use crate::error::{check_channels, check_sample_rate, AudioError};
use crate::wav;

/// An immutable block of linear PCM audio held in `f32` samples.
///
/// Samples are interleaved: for stereo, `[left, right, left, right, ...]`.
/// Storage is an `Arc<[f32]>`, so cloning a `Clip` or adding it to several
/// voices is cheap and never copies the sample data. A clip always contains at
/// least one frame, and its channel count is 1 (mono) or 2 (stereo).
#[derive(Clone)]
pub struct Clip {
    sample_rate: u32,
    channels: u16,
    samples: Arc<[f32]>,
}

impl Clip {
    /// Creates a clip from interleaved samples.
    ///
    /// `samples` may be an `Arc<[f32]>`, a `Vec<f32>`, or a slice; the result
    /// stores it in an `Arc<[f32]>`.
    ///
    /// # Errors
    ///
    /// - [`AudioError::InvalidSampleRate`] if `sample_rate` is 0 or above
    ///   [`MAX_SAMPLE_RATE`](crate::MAX_SAMPLE_RATE).
    /// - [`AudioError::UnsupportedChannels`] if `channels` is not 1 or 2.
    /// - [`AudioError::EmptyClip`] if there are no samples.
    /// - [`AudioError::MisalignedSamples`] if the sample count is not a whole
    ///   number of interleaved frames.
    /// - [`AudioError::NonFiniteSample`] if any sample is NaN or infinite.
    ///
    /// Finite samples outside `[-1.0, 1.0]` are accepted; output clipping is
    /// the mixer's job.
    pub fn new(
        sample_rate: u32,
        channels: u16,
        samples: impl Into<Arc<[f32]>>,
    ) -> Result<Self, AudioError> {
        check_sample_rate(sample_rate)?;
        check_channels(channels)?;
        let samples = samples.into();
        if samples.is_empty() {
            return Err(AudioError::EmptyClip);
        }
        let channel_count = usize::from(channels);
        if samples.len() % channel_count != 0 {
            return Err(AudioError::MisalignedSamples {
                len: samples.len(),
                channels,
            });
        }
        if let Some(index) = samples.iter().position(|sample| !sample.is_finite()) {
            return Err(AudioError::NonFiniteSample { index });
        }
        Ok(Self {
            sample_rate,
            channels,
            samples,
        })
    }

    /// Decodes a WAV byte slice directly into a clip.
    ///
    /// This is a convenience wrapper around [`decode_wav`](crate::decode_wav);
    /// see that function and [`WavError`](crate::WavError) for the accepted
    /// format and failure cases.
    pub fn from_wav(bytes: &[u8]) -> Result<Self, AudioError> {
        wav::decode_wav(bytes).map_err(AudioError::from)
    }

    /// Builds a clip from parts that the WAV decoder has already validated.
    pub(crate) fn from_validated(sample_rate: u32, channels: u16, samples: Arc<[f32]>) -> Self {
        Self {
            sample_rate,
            channels,
            samples,
        }
    }

    /// Returns the clip's sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the clip's channel count: 1 for mono, 2 for stereo.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Returns the number of interleaved frames (samples per channel).
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }

    /// Returns the interleaved samples.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }
}

impl fmt::Debug for Clip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Clip")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("frames", &self.frames())
            .finish()
    }
}
