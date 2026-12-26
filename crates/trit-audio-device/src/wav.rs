//! `WavSink` and `StreamResampler`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Device-free WAV render target with the same callback shape as
/// [`DeviceStream`]. Useful for offline verification and headless tests.
#[derive(Clone, Debug)]
pub struct WavSink {
    pub(super) info: DeviceInfo,
    pub(super) pcm: Vec<u8>,
    pub(super) frames: u64,
}

impl WavSink {
    /// Creates a 48 kHz stereo `f32` sink (or any mix format).
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, DeviceError> {
        if sample_rate == 0 || channels == 0 || channels > 8 {
            return Err(DeviceError::UnsupportedFormat(format!(
                "invalid sink format {sample_rate} Hz / {channels} channels"
            )));
        }
        Ok(Self {
            info: DeviceInfo {
                sample_rate,
                channels,
                bits_per_sample: 32,
                format: SampleFormat::F32,
                buffer_frames: 0,
            },
            pcm: Vec::new(),
            frames: 0,
        })
    }

    /// Renders `frames` of audio through `fill` and appends them.
    pub fn render<F>(&mut self, frames: u32, fill: &mut F) -> Result<(), DeviceError>
    where
        F: FnMut(&mut [f32], u32, u16),
    {
        let mut samples = vec![0.0_f32; frames as usize * usize::from(self.info.channels)];
        fill(&mut samples, self.info.sample_rate, self.info.channels);
        let mut bytes = Vec::new();
        encode_device_samples(
            &samples,
            self.info.format,
            self.info.bits_per_sample,
            &mut bytes,
        )?;
        self.pcm.extend_from_slice(&bytes);
        self.frames += u64::from(frames);
        Ok(())
    }

    /// Total rendered frames.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Raw little-endian `f32` interleaved payload.
    pub fn pcm_bytes(&self) -> &[u8] {
        &self.pcm
    }

    /// Encodes the rendered audio as a 32-bit IEEE float WAV file.
    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = self.pcm.len() as u32;
        let channels = self.info.channels;
        let rate = self.info.sample_rate;
        let block_align = u32::from(channels) * 4;
        let byte_rate = rate * block_align;
        let mut out = Vec::with_capacity(44 + self.pcm.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(block_align as u16).to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&self.pcm);
        out
    }
}

/// Streaming linear resampler that converts interleaved `from_rate`/`from_ch`
/// stereo/mono `f32` blocks into a target `to_rate`/`to_ch` layout on the
/// audio thread (used by the game window to feed 48 kHz stereo mixers into
/// any device rate up to 8 channels).
#[derive(Clone, Debug)]
pub struct StreamResampler {
    pub(super) from_rate: u32,
    pub(super) to_rate: u32,
    pub(super) from_channels: u16,
    pub(super) to_channels: u16,
    pub(super) position: f64,
    pub(super) carry: Vec<f32>,
    pub(super) source: Vec<f32>,
}

impl StreamResampler {
    /// Creates a resampler from `from_rate`/`from_channels` to `to_rate`/`to_channels`.
    pub fn new(
        from_rate: u32,
        from_channels: u16,
        to_rate: u32,
        to_channels: u16,
    ) -> Result<Self, DeviceError> {
        if from_rate == 0 || to_rate == 0 || from_channels == 0 || to_channels == 0 {
            return Err(DeviceError::UnsupportedFormat(
                "resampler formats must be non-zero".to_owned(),
            ));
        }
        Ok(Self {
            from_rate,
            to_rate,
            from_channels,
            to_channels,
            position: 0.0,
            carry: Vec::new(),
            source: Vec::new(),
        })
    }

    /// Resamples `input` (interleaved `from_channels` frames) into `out`
    /// (interleaved `to_channels` frames). Extra device channels beyond the
    /// source layout are filled with silence; mono→stereo duplicates the
    /// sample and stereo→mono folds `(L + R) * 0.5`.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) {
        let from_ch = usize::from(self.from_channels);
        let to_ch = usize::from(self.to_channels);
        let in_frames = input.len() / from_ch;
        let out_frames = out.len() / to_ch;
        out.fill(0.0);
        if in_frames == 0 || out_frames == 0 {
            return;
        }
        self.source.clear();
        self.source.extend_from_slice(&self.carry);
        self.source.extend_from_slice(&input[..in_frames * from_ch]);
        let frames = self.source.len() / from_ch;
        let ratio = f64::from(self.from_rate) / f64::from(self.to_rate);
        for frame in 0..out_frames {
            let index = (self.position.floor().max(0.0) as usize).min(frames - 1);
            let frac = (self.position - index as f64).clamp(0.0, 1.0) as f32;
            let next = (index + 1).min(frames - 1);
            let mut mixed = [0.0_f32; 2];
            for (ch, slot) in mixed.iter_mut().enumerate().take(from_ch.min(2)) {
                let a = self.source[index * from_ch + ch];
                let b = self.source[next * from_ch + ch];
                *slot = a + (b - a) * frac;
            }
            let (left, right) = match from_ch {
                1 => (mixed[0], mixed[0]),
                _ => (mixed[0], mixed[1]),
            };
            match to_ch {
                1 => out[frame] = (left + right) * 0.5,
                _ => {
                    out[frame * to_ch] = left;
                    out[frame * to_ch + 1] = right;
                }
            }
            self.position += ratio;
        }
        // Drop fully consumed source frames and carry the remainder (with the
        // fractional offset) into the next block.
        let drop_frames = (self.position.floor().max(0.0) as usize).min(frames);
        self.carry.clear();
        if drop_frames < frames {
            self.carry
                .extend_from_slice(&self.source[drop_frames * from_ch..]);
            self.position -= drop_frames as f64;
        } else {
            self.position -= frames as f64;
        }
    }
}
