//! Strict RIFF/WAVE decoder for uncompressed 8/16-bit PCM, mono or stereo.

use std::sync::Arc;

use crate::error::{WavError, MAX_SAMPLE_RATE};
use crate::Clip;

/// Largest WAV input accepted, in bytes (32 MiB).
///
/// The limit is applied to the actual input slice and to sizes declared by the
/// RIFF header and chunk headers, before any sample allocation.
pub const MAX_WAV_BYTES: usize = 32 * 1024 * 1024;

/// Largest number of PCM frames decoded from one WAV (8,388,608 frames).
pub const MAX_WAV_FRAMES: usize = 8 * 1024 * 1024;

/// Decodes a RIFF/WAVE byte slice into a [`Clip`].
///
/// # Supported input
///
/// - Little-endian `RIFF`/`WAVE` with PCM format tag `1`.
/// - 1 (mono) or 2 (stereo) channels and 8-bit unsigned or 16-bit signed samples.
/// - Any sample rate in `1..=MAX_SAMPLE_RATE`.
/// - `fmt ` chunks of at least 16 bytes (extra bytes are ignored, so an
///   18-byte PCM `fmt ` with `cbSize = 0` is accepted).
/// - Chunks in any order, with unknown chunks skipped. Odd-sized chunk payloads
///   are followed by their RIFF pad byte, which is consumed and not decoded.
/// - Bytes past the declared RIFF end are ignored; the actual input may not
///   exceed [`MAX_WAV_BYTES`].
///
/// Sample conversion: 8-bit unsigned `b` becomes `(b - 128) / 128` (range
/// `-1.0..=127/128`); 16-bit signed `v` becomes `v / 32768` (range
/// `-1.0..=32767/32768`). The returned clip is immutable, owns its `Arc<[f32]>`
/// storage and can be passed straight to [`Mixer::add_voice`](crate::Mixer::add_voice).
///
/// # Errors
///
/// Returns a [`WavError`] for malformed or unsupported input: truncation at any
/// level, a missing pad byte, missing/duplicate `fmt ` or `data` chunks, bad
/// signatures or sizes, non-PCM format tags (float, extensible, compressed),
/// channels other than 1/2, bit depths other than 8/16, invalid rates,
/// inconsistent `block_align`/`byte_rate`, empty or misaligned data, and
/// inputs above [`MAX_WAV_BYTES`] or [`MAX_WAV_FRAMES`]. Malformed input never
/// panics.
pub fn decode_wav(bytes: &[u8]) -> Result<Clip, WavError> {
    let byte_limit = MAX_WAV_BYTES as u64;
    let input_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if bytes.len() > MAX_WAV_BYTES {
        return Err(WavError::Oversized {
            size: input_len,
            limit: byte_limit,
        });
    }
    if bytes.len() < 12 {
        return Err(WavError::TooShort { len: bytes.len() });
    }

    let header = &bytes[0..12];
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err(WavError::BadSignature);
    }
    let riff_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if riff_size < 4 {
        return Err(WavError::InvalidRiffSize {
            declared: riff_size,
        });
    }
    let declared_total = 8u64 + u64::from(riff_size);
    if declared_total > byte_limit {
        return Err(WavError::Oversized {
            size: declared_total,
            limit: byte_limit,
        });
    }
    if declared_total > input_len {
        return Err(WavError::RiffTruncated {
            declared_total,
            actual: bytes.len(),
        });
    }
    let end = usize::try_from(declared_total).map_err(|_| WavError::Oversized {
        size: declared_total,
        limit: byte_limit,
    })?;

    let mut pos = 12usize;
    let mut fmt: Option<Fmt> = None;
    let mut data: Option<(usize, u32)> = None;

    while pos < end {
        let remaining = end - pos;
        if remaining < 8 {
            return Err(WavError::TruncatedChunkHeader {
                offset: pos,
                remaining,
            });
        }
        let chunk_header = &bytes[pos..pos + 8];
        let fourcc = [
            chunk_header[0],
            chunk_header[1],
            chunk_header[2],
            chunk_header[3],
        ];
        let size = u32::from_le_bytes([
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ]);
        let payload_start = pos + 8;
        if u64::from(size) > byte_limit {
            return Err(WavError::Oversized {
                size: u64::from(size),
                limit: byte_limit,
            });
        }
        let payload_len = usize::try_from(size).map_err(|_| WavError::Oversized {
            size: u64::from(size),
            limit: byte_limit,
        })?;
        let payload_end = payload_start
            .checked_add(payload_len)
            .ok_or(WavError::Oversized {
                size: u64::from(size),
                limit: byte_limit,
            })?;
        if payload_end > end {
            return Err(WavError::TruncatedChunk {
                fourcc,
                declared: size,
                available: end - payload_start,
            });
        }

        if &fourcc == b"fmt " {
            if fmt.is_some() {
                return Err(WavError::DuplicateFmt);
            }
            fmt = Some(parse_fmt(&bytes[payload_start..payload_end])?);
        } else if &fourcc == b"data" {
            if data.is_some() {
                return Err(WavError::DuplicateData);
            }
            data = Some((payload_start, size));
        }

        let mut next = payload_end;
        if size % 2 == 1 {
            if next >= end {
                return Err(WavError::MissingChunkPadding {
                    fourcc,
                    offset: next,
                });
            }
            next += 1;
        }
        pos = next;
    }

    let fmt = fmt.ok_or(WavError::MissingFmt)?;
    let (data_start, data_size) = data.ok_or(WavError::MissingData)?;

    if data_size % u32::from(fmt.block_align) != 0 {
        return Err(WavError::MisalignedData {
            size: data_size,
            block_align: fmt.block_align,
        });
    }
    let frame_count = data_size / u32::from(fmt.block_align);
    if frame_count == 0 {
        return Err(WavError::EmptyData);
    }
    let frames = usize::try_from(frame_count).map_err(|_| WavError::TooManyFrames {
        frames: u64::from(frame_count),
        limit: MAX_WAV_FRAMES as u64,
    })?;
    if frames > MAX_WAV_FRAMES {
        return Err(WavError::TooManyFrames {
            frames: u64::try_from(frames).unwrap_or(u64::MAX),
            limit: MAX_WAV_FRAMES as u64,
        });
    }

    let channels = usize::from(fmt.channels);
    let sample_count = frames
        .checked_mul(channels)
        .ok_or(WavError::TooManyFrames {
            frames: u64::try_from(frames).unwrap_or(u64::MAX),
            limit: MAX_WAV_FRAMES as u64,
        })?;
    let data_len = usize::try_from(data_size).map_err(|_| WavError::Oversized {
        size: u64::from(data_size),
        limit: byte_limit,
    })?;
    let data_end = data_start
        .checked_add(data_len)
        .ok_or(WavError::TruncatedChunk {
            fourcc: *b"data",
            declared: data_size,
            available: bytes.len().saturating_sub(data_start),
        })?;
    let data = bytes
        .get(data_start..data_end)
        .ok_or(WavError::TruncatedChunk {
            fourcc: *b"data",
            declared: data_size,
            available: bytes.len().saturating_sub(data_start),
        })?;

    let mut samples: Vec<f32> = Vec::new();
    samples
        .try_reserve_exact(sample_count)
        .map_err(|_| WavError::AllocationFailed {
            samples: sample_count,
        })?;
    match fmt.bits_per_sample {
        8 => {
            for &byte in data {
                samples.push((f32::from(byte) - 128.0) / 128.0);
            }
        }
        16 => {
            for pair in data.as_chunks::<2>().0 {
                samples.push(f32::from(i16::from_le_bytes(*pair)) / 32768.0);
            }
        }
        bits => return Err(WavError::UnsupportedBitsPerSample { bits }),
    }

    Ok(Clip::from_validated(
        fmt.sample_rate,
        fmt.channels,
        Arc::from(samples),
    ))
}

struct Fmt {
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    block_align: u16,
}

fn parse_fmt(fmt: &[u8]) -> Result<Fmt, WavError> {
    if fmt.len() < 16 {
        return Err(WavError::InvalidFmtSize {
            size: u32::try_from(fmt.len()).unwrap_or(u32::MAX),
        });
    }
    let format_tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
    let sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    let byte_rate = u32::from_le_bytes([fmt[8], fmt[9], fmt[10], fmt[11]]);
    let block_align = u16::from_le_bytes([fmt[12], fmt[13]]);
    let bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);

    if format_tag != 1 {
        return Err(WavError::UnsupportedFormat { format_tag });
    }
    if channels != 1 && channels != 2 {
        return Err(WavError::UnsupportedChannels { channels });
    }
    if bits_per_sample != 8 && bits_per_sample != 16 {
        return Err(WavError::UnsupportedBitsPerSample {
            bits: bits_per_sample,
        });
    }
    if sample_rate == 0 || sample_rate > MAX_SAMPLE_RATE {
        return Err(WavError::UnsupportedSampleRate { sample_rate });
    }

    let bytes_per_sample = bits_per_sample / 8;
    let expected_align = channels * bytes_per_sample;
    if block_align != expected_align {
        return Err(WavError::InvalidBlockAlign {
            declared: block_align,
            expected: expected_align,
        });
    }
    let expected_byte_rate = sample_rate
        .checked_mul(u32::from(expected_align))
        .ok_or(WavError::UnsupportedSampleRate { sample_rate })?;
    if byte_rate != expected_byte_rate {
        return Err(WavError::InvalidByteRate {
            declared: byte_rate,
            expected: expected_byte_rate,
        });
    }

    Ok(Fmt {
        channels,
        sample_rate,
        bits_per_sample,
        block_align: expected_align,
    })
}
