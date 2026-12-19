use trit_audio::{
    decode_wav, AudioError, Clip, Mixer, VoiceConfig, WavError, MAX_SAMPLE_RATE, MAX_WAV_BYTES,
    MAX_WAV_FRAMES,
};

const EPS: f32 = 1e-7;

fn assert_close(actual: &[f32], expected: &[f32], tolerance: f32) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "length mismatch: actual {actual:?}, expected {expected:?}"
    );
    for (index, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a - e).abs() <= tolerance,
            "sample {index}: actual {a}, expected {e} (tolerance {tolerance})"
        );
    }
}

fn put_u16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Canonical 16-byte PCM fmt payload with consistent block_align and byte_rate.
fn pcm_fmt(channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let block_align = channels * (bits / 8);
    let byte_rate = rate * u32::from(block_align);
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    fmt
}

fn fmt_chunk(channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    chunk(b"fmt ", &pcm_fmt(channels, rate, bits))
}

/// A well-formed chunk: header, payload, and the RIFF pad byte when payload is odd.
fn chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// A chunk with an arbitrary declared size and no automatic pad byte.
fn raw_chunk(fourcc: &[u8; 4], declared: u32, actual_payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + actual_payload.len());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&declared.to_le_bytes());
    out.extend_from_slice(actual_payload);
    out
}

fn riff_from_body(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(body);
    out
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    riff_from_body(&chunks.concat())
}

fn wav_pcm(channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
    riff(&[fmt_chunk(channels, rate, bits), chunk(b"data", data)])
}

fn wav_with_fmt(fmt_payload: &[u8], data: &[u8]) -> Vec<u8> {
    riff(&[chunk(b"fmt ", fmt_payload), chunk(b"data", data)])
}

fn pcm16(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

#[test]
fn decodes_8bit_mono_and_stereo_pcm() {
    let mono_bytes = wav_pcm(1, 8_000, 8, &[0, 128, 255]);
    let clip = decode_wav(&mono_bytes).unwrap();
    assert_eq!(clip.sample_rate(), 8_000);
    assert_eq!(clip.channels(), 1);
    assert_eq!(clip.frames(), 3);
    assert_close(clip.samples(), &[-1.0, 0.0, 127.0 / 128.0], EPS);

    let via_clip = Clip::from_wav(&mono_bytes).unwrap();
    assert_eq!(via_clip.sample_rate(), 8_000);
    assert_eq!(via_clip.channels(), 1);
    assert_eq!(via_clip.samples(), clip.samples());

    // A decoded clip is directly usable by the mixer.
    let mut mixer = Mixer::new(8_000, 1).unwrap();
    mixer.add_voice(&clip, VoiceConfig::default()).unwrap();
    let mut out = [0.0_f32; 3];
    mixer.render(&mut out).unwrap();
    assert_close(&out, &[-1.0, 0.0, 127.0 / 128.0], EPS);
    assert_eq!(mixer.voice_count(), 0);

    let stereo_bytes = wav_pcm(2, 16_000, 8, &[0, 255, 128, 64]);
    let stereo = decode_wav(&stereo_bytes).unwrap();
    assert_eq!(stereo.sample_rate(), 16_000);
    assert_eq!(stereo.channels(), 2);
    assert_eq!(stereo.frames(), 2);
    assert_close(stereo.samples(), &[-1.0, 127.0 / 128.0, 0.0, -0.5], EPS);
}

#[test]
fn decodes_16bit_mono_and_stereo_pcm() {
    let mono_data = pcm16(&[-32768, 0, 16384, 32767]);
    let mono = decode_wav(&wav_pcm(1, 44_100, 16, &mono_data)).unwrap();
    assert_eq!(mono.sample_rate(), 44_100);
    assert_eq!(mono.channels(), 1);
    assert_eq!(mono.frames(), 4);
    assert_close(mono.samples(), &[-1.0, 0.0, 0.5, 32767.0 / 32768.0], EPS);

    let stereo_data = pcm16(&[-32768, 32767, 16384, -16384]);
    let stereo = decode_wav(&wav_pcm(2, 48_000, 16, &stereo_data)).unwrap();
    assert_eq!(stereo.sample_rate(), 48_000);
    assert_eq!(stereo.channels(), 2);
    assert_eq!(stereo.frames(), 2);
    assert_close(stereo.samples(), &[-1.0, 32767.0 / 32768.0, 0.5, -0.5], EPS);
}

#[test]
fn skips_unknown_chunks_with_even_padding_and_accepts_any_chunk_order() {
    let mut fmt_with_extra = pcm_fmt(1, 8_000, 16);
    fmt_with_extra.extend_from_slice(&[0, 0]); // 18-byte PCM fmt chunk (cbSize = 0)
    let data = pcm16(&[0, 16384, -16384]);

    let bytes = riff(&[
        chunk(b"JUNK", &[0xDE, 0xAD, 0xBE]), // odd payload size 3 + pad byte
        chunk(b"fmt ", &fmt_with_extra),
        chunk(b"data", &data),
        chunk(b"LIST", b"odd!!"), // odd payload size 5 + pad byte
    ]);
    let clip = decode_wav(&bytes).unwrap();
    assert_eq!(clip.sample_rate(), 8_000);
    assert_eq!(clip.channels(), 1);
    assert_eq!(clip.frames(), 3);
    assert_close(clip.samples(), &[0.0, 0.5, -0.5], EPS);

    // The data chunk may precede fmt; unknown odd chunks are still padded away.
    let reordered = riff(&[
        chunk(b"JUNK", &[1, 2, 3]),
        chunk(b"data", &data),
        chunk(b"fmt ", &fmt_with_extra),
        chunk(b"fact", &[1, 2, 3, 4, 5]),
    ]);
    let reordered_clip = decode_wav(&reordered).unwrap();
    assert_eq!(reordered_clip.sample_rate(), 8_000);
    assert_eq!(reordered_clip.samples(), clip.samples());
}

#[test]
fn accepts_odd_sized_data_chunk_padding_and_ignores_trailing_bytes() {
    let bytes = wav_pcm(1, 8_000, 8, &[0, 128, 255]); // 3-byte data + 1 pad byte
    assert_eq!(bytes.len(), 12 + 24 + 8 + 3 + 1);
    let clip = decode_wav(&bytes).unwrap();
    assert_eq!(clip.frames(), 3);
    assert_close(clip.samples(), &[-1.0, 0.0, 127.0 / 128.0], EPS);

    // Bytes beyond the declared RIFF size are ignored.
    let mut trailing = wav_pcm(1, 8_000, 8, &[128, 255]);
    trailing.extend_from_slice(b"TRAILING");
    let clip = decode_wav(&trailing).unwrap();
    assert_eq!(clip.frames(), 2);
    assert_close(clip.samples(), &[0.0, 127.0 / 128.0], EPS);
}

#[test]
fn rejects_truncated_containers_and_chunks() {
    assert_eq!(decode_wav(&[]).unwrap_err(), WavError::TooShort { len: 0 });
    assert_eq!(
        decode_wav(b"RIFF").unwrap_err(),
        WavError::TooShort { len: 4 }
    );

    let mut bad_riff = wav_pcm(1, 8_000, 8, &[128, 128]);
    bad_riff[0] = b'X';
    assert_eq!(decode_wav(&bad_riff).unwrap_err(), WavError::BadSignature);

    let mut bad_wave = wav_pcm(1, 8_000, 8, &[128, 128]);
    bad_wave[8] = b'x';
    assert_eq!(decode_wav(&bad_wave).unwrap_err(), WavError::BadSignature);

    let mut small_riff = wav_pcm(1, 8_000, 8, &[128, 128]);
    put_u32(&mut small_riff, 4, 3);
    assert_eq!(
        decode_wav(&small_riff).unwrap_err(),
        WavError::InvalidRiffSize { declared: 3 }
    );

    let full = wav_pcm(2, 8_000, 16, &pcm16(&[0, 1, 2, 3]));
    let mut cut = full.clone();
    cut.pop();
    assert_eq!(
        decode_wav(&cut).unwrap_err(),
        WavError::RiffTruncated {
            declared_total: full.len() as u64,
            actual: full.len() - 1
        }
    );

    // fmt payload cut short inside a complete RIFF container.
    let fmt_truncated = riff_from_body(&raw_chunk(b"fmt ", 16, &[0u8; 8]));
    assert_eq!(
        decode_wav(&fmt_truncated).unwrap_err(),
        WavError::TruncatedChunk {
            fourcc: *b"fmt ",
            declared: 16,
            available: 8
        }
    );

    // data payload cut short inside a complete RIFF container.
    let data_truncated = riff_from_body(
        &[
            fmt_chunk(1, 8_000, 16),
            raw_chunk(b"data", 8, &[0, 0, 0, 0]),
        ]
        .concat(),
    );
    assert_eq!(
        decode_wav(&data_truncated).unwrap_err(),
        WavError::TruncatedChunk {
            fourcc: *b"data",
            declared: 8,
            available: 4
        }
    );

    // Leftover bytes inside the RIFF body that cannot form a chunk header.
    let fmt = fmt_chunk(1, 8_000, 16);
    let mut partial_header_body = fmt.clone();
    partial_header_body.extend_from_slice(&[1, 2, 3, 4]);
    let partial_header = riff_from_body(&partial_header_body);
    assert_eq!(
        decode_wav(&partial_header).unwrap_err(),
        WavError::TruncatedChunkHeader {
            offset: 12 + fmt.len(),
            remaining: 4
        }
    );

    // Odd-sized chunk at the end of the RIFF body without its pad byte.
    let mut missing_pad_body = fmt;
    missing_pad_body.extend_from_slice(&raw_chunk(b"JUNK", 3, &[1, 2, 3]));
    let pad_offset = 12 + missing_pad_body.len();
    let missing_pad = riff_from_body(&missing_pad_body);
    assert_eq!(
        decode_wav(&missing_pad).unwrap_err(),
        WavError::MissingChunkPadding {
            fourcc: *b"JUNK",
            offset: pad_offset
        }
    );
}

#[test]
fn rejects_missing_and_duplicate_chunks() {
    let fmt = chunk(b"fmt ", &pcm_fmt(1, 8_000, 8));
    let data = chunk(b"data", &[128, 128]);

    assert_eq!(
        decode_wav(&riff(std::slice::from_ref(&data))).unwrap_err(),
        WavError::MissingFmt
    );
    assert_eq!(
        decode_wav(&riff(std::slice::from_ref(&fmt))).unwrap_err(),
        WavError::MissingData
    );
    assert_eq!(
        decode_wav(&riff_from_body(&[])).unwrap_err(),
        WavError::MissingFmt
    );
    assert_eq!(
        decode_wav(&riff(&[fmt.clone(), fmt, data.clone()])).unwrap_err(),
        WavError::DuplicateFmt
    );
    assert_eq!(
        decode_wav(&riff(&[
            chunk(b"fmt ", &pcm_fmt(1, 8_000, 8)),
            data.clone(),
            data
        ]))
        .unwrap_err(),
        WavError::DuplicateData
    );
}

#[test]
fn rejects_invalid_fmt_fields() {
    let data = [0u8; 8];

    // IEEE float (tag 3) is out of scope even with consistent 32-bit layout fields.
    let mut float_fmt = pcm_fmt(1, 8_000, 8);
    put_u16(&mut float_fmt, 0, 3);
    put_u32(&mut float_fmt, 8, 32_000);
    put_u16(&mut float_fmt, 12, 4);
    put_u16(&mut float_fmt, 14, 32);
    assert_eq!(
        decode_wav(&wav_with_fmt(&float_fmt, &data)).unwrap_err(),
        WavError::UnsupportedFormat { format_tag: 3 }
    );

    // WAVE_FORMAT_EXTENSIBLE is out of scope.
    let mut extensible = pcm_fmt(2, 48_000, 16);
    put_u16(&mut extensible, 0, 0xFFFE);
    assert_eq!(
        decode_wav(&wav_with_fmt(&extensible, &data)).unwrap_err(),
        WavError::UnsupportedFormat { format_tag: 0xFFFE }
    );

    for channels in [0u16, 3, 6] {
        let fmt = pcm_fmt(channels, 8_000, 8);
        assert_eq!(
            decode_wav(&wav_with_fmt(&fmt, &data)).unwrap_err(),
            WavError::UnsupportedChannels { channels }
        );
    }

    for bits in [24u16, 32, 0] {
        let fmt = pcm_fmt(1, 8_000, bits);
        assert_eq!(
            decode_wav(&wav_with_fmt(&fmt, &data)).unwrap_err(),
            WavError::UnsupportedBitsPerSample { bits }
        );
    }

    let zero_rate = pcm_fmt(1, 0, 8);
    assert_eq!(
        decode_wav(&wav_with_fmt(&zero_rate, &data)).unwrap_err(),
        WavError::UnsupportedSampleRate { sample_rate: 0 }
    );
    let high_rate = pcm_fmt(1, MAX_SAMPLE_RATE + 1, 8);
    assert_eq!(
        decode_wav(&wav_with_fmt(&high_rate, &data)).unwrap_err(),
        WavError::UnsupportedSampleRate {
            sample_rate: MAX_SAMPLE_RATE + 1
        }
    );
    // The maximum accepted rate still decodes.
    let max_rate = decode_wav(&wav_with_fmt(&pcm_fmt(1, MAX_SAMPLE_RATE, 8), &[128])).unwrap();
    assert_eq!(max_rate.sample_rate(), MAX_SAMPLE_RATE);

    // block_align must equal channels * bytes_per_sample.
    let mut bad_align = pcm_fmt(1, 8_000, 8);
    put_u32(&mut bad_align, 8, 16_000);
    put_u16(&mut bad_align, 12, 2);
    assert_eq!(
        decode_wav(&wav_with_fmt(&bad_align, &data)).unwrap_err(),
        WavError::InvalidBlockAlign {
            declared: 2,
            expected: 1
        }
    );

    // byte_rate must equal sample_rate * block_align.
    let mut bad_rate = pcm_fmt(1, 8_000, 16);
    put_u32(&mut bad_rate, 8, 8_001);
    assert_eq!(
        decode_wav(&wav_with_fmt(&bad_rate, &data)).unwrap_err(),
        WavError::InvalidByteRate {
            declared: 8_001,
            expected: 16_000
        }
    );

    let mut short_fmt = pcm_fmt(1, 8_000, 8);
    short_fmt.truncate(14);
    assert_eq!(
        decode_wav(&wav_with_fmt(&short_fmt, &data)).unwrap_err(),
        WavError::InvalidFmtSize { size: 14 }
    );
}

#[test]
fn rejects_empty_and_misaligned_data() {
    assert_eq!(
        decode_wav(&wav_pcm(1, 8_000, 8, &[])).unwrap_err(),
        WavError::EmptyData
    );
    assert_eq!(
        decode_wav(&wav_pcm(2, 8_000, 16, &[])).unwrap_err(),
        WavError::EmptyData
    );

    // 16-bit mono: block_align 2, but only 3 payload bytes (with pad byte present).
    assert_eq!(
        decode_wav(&wav_pcm(1, 8_000, 16, &[0, 0, 0])).unwrap_err(),
        WavError::MisalignedData {
            size: 3,
            block_align: 2
        }
    );

    // 8-bit stereo: block_align 2, but only 3 payload bytes.
    assert_eq!(
        decode_wav(&wav_pcm(2, 8_000, 8, &[128, 128, 128])).unwrap_err(),
        WavError::MisalignedData {
            size: 3,
            block_align: 2
        }
    );
}

#[test]
fn rejects_oversized_input_and_declarations() {
    // Actual input larger than the byte cap.
    let huge_slice = vec![0u8; MAX_WAV_BYTES + 1];
    assert_eq!(
        decode_wav(&huge_slice).unwrap_err(),
        WavError::Oversized {
            size: MAX_WAV_BYTES as u64 + 1,
            limit: MAX_WAV_BYTES as u64
        }
    );

    // RIFF header declares more than the byte cap inside a tiny buffer.
    let mut declared_huge = vec![0u8; 12];
    declared_huge[0..4].copy_from_slice(b"RIFF");
    put_u32(&mut declared_huge, 4, MAX_WAV_BYTES as u32);
    declared_huge[8..12].copy_from_slice(b"WAVE");
    assert_eq!(
        decode_wav(&declared_huge).unwrap_err(),
        WavError::Oversized {
            size: MAX_WAV_BYTES as u64 + 8,
            limit: MAX_WAV_BYTES as u64
        }
    );

    // A chunk header declaring more than the byte cap while the RIFF total is small.
    let body = raw_chunk(b"JUNK", MAX_WAV_BYTES as u32 + 1, &[]);
    let chunk_huge = riff_from_body(&body);
    assert_eq!(
        decode_wav(&chunk_huge).unwrap_err(),
        WavError::Oversized {
            size: MAX_WAV_BYTES as u64 + 1,
            limit: MAX_WAV_BYTES as u64
        }
    );

    // 8-bit mono data one frame above the frame cap.
    let frame_data = vec![128u8; MAX_WAV_FRAMES + 1];
    let frame_huge = wav_pcm(1, 8_000, 8, &frame_data);
    assert_eq!(
        decode_wav(&frame_huge).unwrap_err(),
        WavError::TooManyFrames {
            frames: MAX_WAV_FRAMES as u64 + 1,
            limit: MAX_WAV_FRAMES as u64
        }
    );
}

#[test]
fn every_proper_prefix_is_rejected() {
    let valid = riff(&[
        chunk(b"JUNK", &[1, 2, 3]),
        fmt_chunk(2, 8_000, 16),
        chunk(b"data", &pcm16(&[1, -1, 2, -2])),
        chunk(b"LIST", &[9, 8, 7, 6, 5]),
    ]);
    assert!(decode_wav(&valid).is_ok());
    for len in 0..valid.len() {
        assert!(
            decode_wav(&valid[..len]).is_err(),
            "prefix of {len} bytes unexpectedly decoded"
        );
    }
}

#[test]
fn clip_constructor_validates_arguments_and_from_wav_wraps_errors() {
    assert_eq!(
        Clip::new(0, 1, vec![0.0_f32]).unwrap_err(),
        AudioError::InvalidSampleRate { sample_rate: 0 }
    );
    assert_eq!(
        Clip::new(MAX_SAMPLE_RATE + 1, 1, vec![0.0_f32]).unwrap_err(),
        AudioError::InvalidSampleRate {
            sample_rate: MAX_SAMPLE_RATE + 1
        }
    );
    assert_eq!(
        Clip::new(48_000, 0, vec![0.0_f32]).unwrap_err(),
        AudioError::UnsupportedChannels { channels: 0 }
    );
    assert_eq!(
        Clip::new(48_000, 3, vec![0.0_f32; 3]).unwrap_err(),
        AudioError::UnsupportedChannels { channels: 3 }
    );
    assert_eq!(
        Clip::new(48_000, 1, Vec::<f32>::new()).unwrap_err(),
        AudioError::EmptyClip
    );
    assert_eq!(
        Clip::new(48_000, 2, vec![0.0_f32; 3]).unwrap_err(),
        AudioError::MisalignedSamples {
            len: 3,
            channels: 2
        }
    );
    assert!(matches!(
        Clip::new(48_000, 1, vec![0.0_f32, f32::NAN, 0.0]),
        Err(AudioError::NonFiniteSample { index: 1 })
    ));
    assert!(matches!(
        Clip::new(48_000, 2, vec![0.0_f32, 0.0, f32::INFINITY, 0.0]),
        Err(AudioError::NonFiniteSample { index: 2 })
    ));

    // Finite samples outside [-1, 1] are allowed; the mixer clips output.
    let clip = Clip::new(MAX_SAMPLE_RATE, 2, vec![2.0_f32, -2.0, 0.5, -0.5]).unwrap();
    assert_eq!(clip.sample_rate(), MAX_SAMPLE_RATE);
    assert_eq!(clip.channels(), 2);
    assert_eq!(clip.frames(), 2);
    assert_close(clip.samples(), &[2.0, -2.0, 0.5, -0.5], 0.0);
    let shared = clip.clone();
    assert_eq!(clip.samples().as_ptr(), shared.samples().as_ptr());

    // Slices are accepted as sample storage as well.
    let from_slice = Clip::new(8_000, 1, &[0.25_f32, 0.5][..]).unwrap();
    assert_close(from_slice.samples(), &[0.25, 0.5], 0.0);

    let wrapped = Clip::from_wav(b"short").unwrap_err();
    assert_eq!(wrapped, AudioError::Wav(WavError::TooShort { len: 5 }));
    assert!(std::error::Error::source(&wrapped).is_some());
    assert_eq!(
        wrapped.to_string(),
        "WAV decode failed: input is 5 bytes; a RIFF/WAVE header needs at least 12"
    );
}
