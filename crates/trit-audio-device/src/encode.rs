//! Sample encoding, sanitizing and backend availability helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Encodes interleaved `f32` samples into the device byte layout expected by
/// `IAudioRenderClient::GetBuffer` / WAV files. Out-of-range values are clamped
/// and non-finite values become silence.
pub fn encode_device_samples(
    samples: &[f32],
    format: SampleFormat,
    bits_per_sample: u16,
    out: &mut Vec<u8>,
) -> Result<(), DeviceError> {
    out.clear();
    match (format, bits_per_sample) {
        (SampleFormat::F32, 32) => {
            out.reserve(samples.len() * 4);
            for &sample in samples {
                out.extend_from_slice(&sanitize(sample).to_le_bytes());
            }
            Ok(())
        }
        (SampleFormat::Pcm, 16) => {
            out.reserve(samples.len() * 2);
            for &sample in samples {
                let quantized = (sanitize(sample) * 32_767.0).round() as i16;
                out.extend_from_slice(&quantized.to_le_bytes());
            }
            Ok(())
        }
        (SampleFormat::Pcm, 32) => {
            out.reserve(samples.len() * 4);
            for &sample in samples {
                let quantized = (f64::from(sanitize(sample)) * 2_147_483_647.0).round() as i32;
                out.extend_from_slice(&quantized.to_le_bytes());
            }
            Ok(())
        }
        (format, bits) => Err(DeviceError::UnsupportedFormat(format!(
            "{format:?} {bits}-bit device mix format is not supported"
        ))),
    }
}

pub(super) fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Whether this build includes a real device backend (Windows WASAPI).
pub fn backend_available() -> bool {
    cfg!(windows)
}
