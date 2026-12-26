//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

#[test]
fn encodes_float_and_pcm_with_clamping() {
    let samples = [0.0_f32, 0.5, -0.5, 1.5, -2.0, f32::NAN, f32::INFINITY];
    let mut bytes = Vec::new();
    encode_device_samples(&samples, SampleFormat::F32, 32, &mut bytes).unwrap();
    assert_eq!(bytes.len(), samples.len() * 4);
    assert_eq!(f32::from_le_bytes(bytes[0..4].try_into().unwrap()), 0.0);
    assert_eq!(f32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0.5);
    assert_eq!(f32::from_le_bytes(bytes[8..12].try_into().unwrap()), -0.5);
    assert_eq!(f32::from_le_bytes(bytes[12..16].try_into().unwrap()), 1.0);
    assert_eq!(f32::from_le_bytes(bytes[16..20].try_into().unwrap()), -1.0);
    assert_eq!(f32::from_le_bytes(bytes[20..24].try_into().unwrap()), 0.0);
    assert_eq!(f32::from_le_bytes(bytes[24..28].try_into().unwrap()), 0.0);

    encode_device_samples(&samples, SampleFormat::Pcm, 16, &mut bytes).unwrap();
    assert_eq!(bytes.len(), samples.len() * 2);
    assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), 0);
    assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), 16_384);
    assert_eq!(i16::from_le_bytes([bytes[4], bytes[5]]), -16_384);
    assert_eq!(i16::from_le_bytes([bytes[6], bytes[7]]), i16::MAX);
    assert_eq!(i16::from_le_bytes([bytes[8], bytes[9]]), -i16::MAX);
    assert_eq!(i16::from_le_bytes([bytes[10], bytes[11]]), 0);
    assert_eq!(i16::from_le_bytes([bytes[12], bytes[13]]), 0);

    encode_device_samples(&[1.0], SampleFormat::Pcm, 32, &mut bytes).unwrap();
    assert_eq!(
        i32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        i32::MAX
    );

    assert!(matches!(
        encode_device_samples(&[0.0], SampleFormat::Pcm, 8, &mut bytes),
        Err(DeviceError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        encode_device_samples(&[0.0], SampleFormat::F32, 16, &mut bytes),
        Err(DeviceError::UnsupportedFormat(_))
    ));
}

#[test]
fn wav_sink_and_resampler_work_without_a_device() {
    let mut sink = WavSink::new(48_000, 2).unwrap();
    let mut phase = 0.0_f32;
    sink.render(480, &mut |out, _rate, _channels| {
        for (index, sample) in out.iter_mut().enumerate() {
            if index % 2 == 0 {
                phase += 0.05;
            }
            *sample = phase.sin() * 0.5;
        }
    })
    .unwrap();
    assert_eq!(sink.frames(), 480);
    let wav = sink.to_wav();
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 3);
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2);
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
    assert_eq!(wav.len(), 44 + 480 * 2 * 4);
    assert!(sink
        .pcm_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|chunk| { f32::from_le_bytes(*chunk).abs() > 0.1 }));

    let mut resampler = StreamResampler::new(48_000, 2, 96_000, 2).unwrap();
    let input: Vec<f32> = (0..4).flat_map(|i| [i as f32, -(i as f32)]).collect();
    let mut out = vec![0.0_f32; 8 * 2];
    resampler.process(&input, &mut out);
    assert!((out[0] - 0.0).abs() < 1e-6);
    // 2x upsampling: output frame 2 lands on source frame 1.
    assert!((out[2 * 2] - 1.0).abs() < 1e-6, "out={out:?}");
    assert!((out[3 * 2] - 1.5).abs() < 1e-6, "out={out:?}");
    let mut mono = vec![0.0_f32; 8 * 6];
    let mut resampler = StreamResampler::new(48_000, 2, 48_000, 6).unwrap();
    resampler.process(&input, &mut mono);
    assert!((mono[0] - 0.0).abs() < 1e-6);
    assert!(mono[2..6].iter().all(|sample| *sample == 0.0));
    assert!(StreamResampler::new(0, 2, 48_000, 2).is_err());
}

#[test]
fn error_display_mentions_the_problem() {
    let text = DeviceError::UnsupportedFormat("Pcm 24-bit".to_owned()).to_string();
    assert!(text.contains("Pcm 24-bit"), "{text}");
    assert!(DeviceError::Unsupported.to_string().contains("unsupported"));
    assert_eq!(backend_available(), cfg!(windows));
}

#[test]
#[ignore = "requires a real Windows audio output endpoint"]
fn opens_default_output_when_available() {
    let stream = DeviceStream::open_default(|out, _rate, _channels| {
        for sample in out.iter_mut() {
            *sample = 0.0;
        }
    })
    .expect("default audio output device");
    let info = stream.info();
    assert!(info.sample_rate >= 8_000);
    assert!(info.channels >= 1);
    assert!(info.buffer_frames > 0);
    std::thread::sleep(std::time::Duration::from_millis(150));
    stream.stop();
}
