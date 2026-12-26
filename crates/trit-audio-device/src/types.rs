//! `SampleFormat`, `DeviceInfo` and `DeviceError`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

/// Sample encoding used by the device mix format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    /// 32-bit IEEE float (`WAVE_FORMAT_IEEE_FLOAT`).
    F32,
    /// Signed 16-bit or 32-bit little-endian PCM (`WAVE_FORMAT_PCM`).
    Pcm,
}

/// Negotiated device mix format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Mix sample rate in Hz (for example 48 000).
    pub sample_rate: u32,
    /// Interleaved channel count (1 = mono, 2 = stereo, ...).
    pub channels: u16,
    /// Container bits per sample (8, 16, 24 or 32).
    pub bits_per_sample: u16,
    /// Sample encoding.
    pub format: SampleFormat,
    /// Device buffer length in frames (from `IAudioClient::GetBufferSize`).
    pub buffer_frames: u32,
}

/// Errors returned when opening or driving an output device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// The platform has no output backend in this build.
    Unsupported,
    /// No default render endpoint exists or it could not be opened.
    NoDevice(String),
    /// The device mix format is not supported by the converter.
    UnsupportedFormat(String),
    /// A WASAPI / COM call failed after the stream was opened.
    Backend(String),
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("audio output device backend is unsupported on this platform")
            }
            Self::NoDevice(message) => write!(f, "no audio output device: {message}"),
            Self::UnsupportedFormat(message) => {
                write!(f, "unsupported audio device format: {message}")
            }
            Self::Backend(message) => write!(f, "audio device backend error: {message}"),
        }
    }
}

impl std::error::Error for DeviceError {}
