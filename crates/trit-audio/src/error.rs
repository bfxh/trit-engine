//! Error types and shared parameter validation.

use std::fmt;

use crate::VoiceId;

/// Largest sample rate accepted by [`Mixer`](crate::Mixer), [`Clip`](crate::Clip)
/// and the WAV decoder, in Hz.
///
/// The cap rejects nonsensical rates (and the huge rational phases they imply)
/// before any work is done.
pub const MAX_SAMPLE_RATE: u32 = 384_000;

/// Errors returned by mixer, voice and clip operations.
#[derive(Debug, Clone, PartialEq)]
pub enum AudioError {
    /// A sample rate outside `1..=MAX_SAMPLE_RATE` was supplied.
    InvalidSampleRate {
        /// The rejected sample rate, in Hz.
        sample_rate: u32,
    },
    /// A channel count other than 1 (mono) or 2 (stereo) was supplied.
    UnsupportedChannels {
        /// The rejected channel count.
        channels: u16,
    },
    /// A gain was not finite or was negative.
    InvalidGain {
        /// The rejected gain.
        gain: f32,
    },
    /// A pan value was not finite or was outside `[-1.0, 1.0]`.
    InvalidPan {
        /// The rejected pan value.
        pan: f32,
    },
    /// A clip was created with no frames.
    EmptyClip,
    /// A clip's sample count is not a whole number of interleaved frames.
    MisalignedSamples {
        /// Number of samples supplied.
        len: usize,
        /// Channel count the samples were meant to use.
        channels: u16,
    },
    /// A clip contains a NaN or infinite sample.
    NonFiniteSample {
        /// Index of the first non-finite sample.
        index: usize,
    },
    /// The voice id is not active (it finished, was stopped, or never existed).
    UnknownVoice(VoiceId),
    /// A seek target lies at or beyond the clip's frame count.
    SeekOutOfRange {
        /// Requested source frame index.
        position: u64,
        /// Number of source frames in the clip; valid positions are `0..frames`.
        frames: u64,
    },
    /// The output buffer length is not a multiple of the mixer's channel count.
    UnalignedOutput {
        /// Output buffer length in samples.
        len: usize,
        /// The mixer's channel count.
        channels: u16,
    },
    /// The voice id counter cannot issue another id without wrapping.
    VoiceIdExhausted,
    /// WAV decoding failed.
    Wav(WavError),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate { sample_rate } => write!(
                f,
                "sample rate {sample_rate} Hz is outside 1..={MAX_SAMPLE_RATE}"
            ),
            Self::UnsupportedChannels { channels } => write!(
                f,
                "unsupported channel count {channels}; only mono (1) and stereo (2) are supported"
            ),
            Self::InvalidGain { gain } => {
                write!(f, "gain must be finite and non-negative, got {gain}")
            }
            Self::InvalidPan { pan } => {
                write!(f, "pan must be finite and within [-1, 1], got {pan}")
            }
            Self::EmptyClip => write!(f, "clip must contain at least one frame"),
            Self::MisalignedSamples { len, channels } => write!(
                f,
                "sample count {len} is not a multiple of channel count {channels}"
            ),
            Self::NonFiniteSample { index } => {
                write!(f, "sample at index {index} is not finite")
            }
            Self::UnknownVoice(id) => {
                write!(f, "voice {id} does not exist (finished, stopped, or never created)")
            }
            Self::SeekOutOfRange { position, frames } => write!(
                f,
                "seek position {position} is out of range for a clip with {frames} frames (valid: 0..{frames})"
            ),
            Self::UnalignedOutput { len, channels } => write!(
                f,
                "output buffer length {len} is not a multiple of channel count {channels}"
            ),
            Self::VoiceIdExhausted => write!(f, "voice id space exhausted"),
            Self::Wav(error) => write!(f, "WAV decode failed: {error}"),
        }
    }
}

impl std::error::Error for AudioError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Wav(error) => Some(error),
            _ => None,
        }
    }
}

impl From<WavError> for AudioError {
    fn from(error: WavError) -> Self {
        Self::Wav(error)
    }
}

/// Errors returned by [`decode_wav`](crate::decode_wav).
///
/// Every variant is a data error; the decoder never panics on malformed input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavError {
    /// The input is shorter than the 12-byte RIFF/WAVE header.
    TooShort {
        /// Actual input length in bytes.
        len: usize,
    },
    /// The input does not start with `RIFF` and `WAVE` at bytes 0 and 8.
    BadSignature,
    /// The RIFF size field is smaller than the 4 bytes needed for the `WAVE` form.
    InvalidRiffSize {
        /// Declared RIFF payload size.
        declared: u32,
    },
    /// The RIFF size field describes more bytes than the input contains.
    RiffTruncated {
        /// Total size declared by the RIFF header (payload plus 8 bytes).
        declared_total: u64,
        /// Actual input length in bytes.
        actual: usize,
    },
    /// A RIFF size, chunk size, or the whole input exceeds [`MAX_WAV_BYTES`](crate::MAX_WAV_BYTES) bytes.
    Oversized {
        /// Rejected byte count.
        size: u64,
        /// Byte limit that was exceeded.
        limit: u64,
    },
    /// The data chunk contains more frames than [`MAX_WAV_FRAMES`](crate::MAX_WAV_FRAMES).
    TooManyFrames {
        /// Decoded frame count implied by the data chunk.
        frames: u64,
        /// Frame limit that was exceeded.
        limit: u64,
    },
    /// Fewer than 8 bytes remain inside the RIFF body for the next chunk header.
    TruncatedChunkHeader {
        /// Byte offset of the incomplete header.
        offset: usize,
        /// Bytes left before the RIFF end.
        remaining: usize,
    },
    /// A chunk's declared payload extends past the RIFF end.
    TruncatedChunk {
        /// The chunk's four-character code.
        fourcc: [u8; 4],
        /// Payload size declared in the chunk header.
        declared: u32,
        /// Payload bytes actually available before the RIFF end.
        available: usize,
    },
    /// An odd-sized chunk is missing its required even-alignment pad byte.
    MissingChunkPadding {
        /// The chunk's four-character code.
        fourcc: [u8; 4],
        /// Offset where the missing pad byte should have been.
        offset: usize,
    },
    /// The `fmt ` chunk is smaller than the 16-byte PCM format header.
    InvalidFmtSize {
        /// Declared `fmt ` payload size.
        size: u32,
    },
    /// A second `fmt ` chunk was found.
    DuplicateFmt,
    /// A second `data` chunk was found.
    DuplicateData,
    /// No `fmt ` chunk was present.
    MissingFmt,
    /// No `data` chunk was present.
    MissingData,
    /// The format tag is not plain PCM (`1`); float, extensible and compressed
    /// formats are deliberately unsupported.
    UnsupportedFormat {
        /// The rejected format tag.
        format_tag: u16,
    },
    /// The WAV channel count is not 1 (mono) or 2 (stereo).
    UnsupportedChannels {
        /// The rejected channel count.
        channels: u16,
    },
    /// The WAV bit depth is not 8 or 16 bits per sample.
    UnsupportedBitsPerSample {
        /// The rejected bit depth.
        bits: u16,
    },
    /// The WAV sample rate is zero or above [`MAX_SAMPLE_RATE`].
    UnsupportedSampleRate {
        /// The rejected sample rate.
        sample_rate: u32,
    },
    /// `block_align` does not equal `channels * bytes_per_sample`.
    InvalidBlockAlign {
        /// Value declared in the format chunk.
        declared: u16,
        /// Value required by the channel count and bit depth.
        expected: u16,
    },
    /// `byte_rate` does not equal `sample_rate * block_align`.
    InvalidByteRate {
        /// Value declared in the format chunk.
        declared: u32,
        /// Value required by the sample rate and block alignment.
        expected: u32,
    },
    /// The `data` payload length is not a multiple of `block_align`.
    MisalignedData {
        /// Declared data payload size in bytes.
        size: u32,
        /// Frame size in bytes.
        block_align: u16,
    },
    /// The `data` chunk contains zero frames.
    EmptyData,
    /// Memory for the decoded samples could not be reserved.
    AllocationFailed {
        /// Number of `f32` samples the decoder tried to reserve.
        samples: usize,
    },
}

impl fmt::Display for WavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { len } => {
                write!(
                    f,
                    "input is {len} bytes; a RIFF/WAVE header needs at least 12"
                )
            }
            Self::BadSignature => write!(f, "missing RIFF/WAVE signature"),
            Self::InvalidRiffSize { declared } => {
                write!(f, "RIFF size {declared} is smaller than the WAVE form")
            }
            Self::RiffTruncated {
                declared_total,
                actual,
            } => write!(
                f,
                "RIFF declares {declared_total} bytes but the input has only {actual}"
            ),
            Self::Oversized { size, limit } => {
                write!(f, "size {size} exceeds the limit of {limit}")
            }
            Self::TooManyFrames { frames, limit } => {
                write!(f, "frame count {frames} exceeds the limit of {limit}")
            }
            Self::TruncatedChunkHeader { offset, remaining } => write!(
                f,
                "incomplete chunk header at offset {offset} ({remaining} bytes remain)"
            ),
            Self::TruncatedChunk {
                fourcc,
                declared,
                available,
            } => write!(
                f,
                "chunk '{}' declares {declared} payload bytes but only {available} are available",
                fourcc_text(fourcc)
            ),
            Self::MissingChunkPadding { fourcc, offset } => write!(
                f,
                "chunk '{}' at offset {offset} is missing its even-alignment pad byte",
                fourcc_text(fourcc)
            ),
            Self::InvalidFmtSize { size } => {
                write!(f, "fmt chunk payload is {size} bytes; 16 are required")
            }
            Self::DuplicateFmt => write!(f, "duplicate fmt chunk"),
            Self::DuplicateData => write!(f, "duplicate data chunk"),
            Self::MissingFmt => write!(f, "missing fmt chunk"),
            Self::MissingData => write!(f, "missing data chunk"),
            Self::UnsupportedFormat { format_tag } => {
                write!(
                    f,
                    "unsupported WAV format tag {format_tag}; only PCM (1) is accepted"
                )
            }
            Self::UnsupportedChannels { channels } => {
                write!(
                    f,
                    "unsupported WAV channel count {channels}; only 1 or 2 are accepted"
                )
            }
            Self::UnsupportedBitsPerSample { bits } => {
                write!(
                    f,
                    "unsupported WAV bit depth {bits}; only 8 and 16 are accepted"
                )
            }
            Self::UnsupportedSampleRate { sample_rate } => write!(
                f,
                "WAV sample rate {sample_rate} Hz is outside 1..={MAX_SAMPLE_RATE}"
            ),
            Self::InvalidBlockAlign { declared, expected } => {
                write!(
                    f,
                    "block_align {declared} does not match expected {expected}"
                )
            }
            Self::InvalidByteRate { declared, expected } => {
                write!(f, "byte_rate {declared} does not match expected {expected}")
            }
            Self::MisalignedData { size, block_align } => write!(
                f,
                "data size {size} is not a multiple of block_align {block_align}"
            ),
            Self::EmptyData => write!(f, "data chunk contains no frames"),
            Self::AllocationFailed { samples } => {
                write!(f, "could not allocate room for {samples} decoded samples")
            }
        }
    }
}

impl std::error::Error for WavError {}

fn fourcc_text(fourcc: &[u8; 4]) -> String {
    String::from_utf8_lossy(fourcc).into_owned()
}

/// Validates a sample rate against `1..=MAX_SAMPLE_RATE`.
pub(crate) fn check_sample_rate(sample_rate: u32) -> Result<(), AudioError> {
    if sample_rate == 0 || sample_rate > MAX_SAMPLE_RATE {
        Err(AudioError::InvalidSampleRate { sample_rate })
    } else {
        Ok(())
    }
}

/// Validates that a channel count is mono or stereo.
pub(crate) fn check_channels(channels: u16) -> Result<(), AudioError> {
    if channels == 1 || channels == 2 {
        Ok(())
    } else {
        Err(AudioError::UnsupportedChannels { channels })
    }
}

/// Validates and normalizes a gain: finite and non-negative, with `-0.0` folded to `0.0`.
pub(crate) fn check_gain(gain: f32) -> Result<f32, AudioError> {
    if gain.is_finite() && gain >= 0.0 {
        Ok(if gain == 0.0 { 0.0 } else { gain })
    } else {
        Err(AudioError::InvalidGain { gain })
    }
}

/// Validates and normalizes a pan value: finite and within `[-1.0, 1.0]`, with
/// `-0.0` folded to `0.0`.
pub(crate) fn check_pan(pan: f32) -> Result<f32, AudioError> {
    if pan.is_finite() && (-1.0..=1.0).contains(&pan) {
        Ok(if pan == 0.0 { 0.0 } else { pan })
    } else {
        Err(AudioError::InvalidPan { pan })
    }
}
