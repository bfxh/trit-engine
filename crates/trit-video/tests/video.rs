use trit_video::{DecodedVideo, VideoCodec, VideoContainer, VideoError};

const GIF_FIXTURE: &[u8] = include_bytes!("fixtures/orbit.gif");
const APNG_FIXTURE: &[u8] = include_bytes!("fixtures/pulse_grid.apng");
const AVI_FIXTURE: &[u8] = include_bytes!("fixtures/sentinel_scan.avi");
const Y4M_FIXTURE: &[u8] = include_bytes!("fixtures/demo.y4m");

#[test]
fn gif_decodes_frames_timing_and_looping() {
    let video = DecodedVideo::decode(GIF_FIXTURE).expect("gif");
    let info = video.info();
    assert_eq!((info.width, info.height), (160, 90));
    assert_eq!(info.frame_count, 8);
    assert_eq!(info.codec, VideoCodec::Gif);
    assert_eq!(info.container, VideoContainer::Gif);
    assert!(info.looped, "netscape loop extension detected");
    assert!((info.fps - 10.0).abs() < 0.2, "fps={}", info.fps);
    assert!((info.duration_s - 0.8).abs() < 0.02);
    assert_eq!(video.frames().len(), 8);
    assert_eq!(video.frames()[0].rgba8.len(), 160 * 90 * 4);
    assert_ne!(
        video.frames()[0].rgba8,
        video.frames()[4].rgba8,
        "gif frames advance"
    );
    assert_eq!(video.frame_at(0.0).unwrap(), &video.frames()[0]);
    assert_eq!(video.frame_at(0.45).unwrap(), &video.frames()[4]);
    assert_eq!(video.frame_at(99.0).unwrap(), &video.frames()[7]);
    let thumb = video.thumbnail_fit(2, 80, 80).expect("thumb");
    assert_eq!((thumb.width, thumb.height), (80, 45));
    assert_eq!(thumb.rgba8.len(), 80 * 45 * 4);
}

#[test]
fn apng_decodes_frames_timing_looping_and_alpha() {
    let video = DecodedVideo::decode(APNG_FIXTURE).expect("apng");
    let info = video.info();
    assert_eq!((info.width, info.height), (160, 90));
    assert_eq!(info.frame_count, 8);
    assert_eq!(info.codec, VideoCodec::Apng);
    assert_eq!(info.container, VideoContainer::Png);
    assert!(info.looped, "num_plays=0 loops");
    assert!((info.duration_s - 0.8).abs() < 0.02);
    assert_eq!(video.frames()[0].rgba8.len(), 160 * 90 * 4);
    assert_ne!(video.frames()[0].rgba8, video.frames()[3].rgba8);
    assert_eq!(video.frame_at(0.31).unwrap(), &video.frames()[3]);
    assert!(video.frame_at(0.04).unwrap().rgba8.iter().any(|b| *b > 0));
    let fill = video.thumbnail_fill(0, 32, 32).expect("fill");
    assert_eq!((fill.width, fill.height), (32, 32));
    assert_eq!(fill.rgba8.len(), 32 * 32 * 4);
}

#[test]
fn mjpeg_avi_decodes_real_video_frames() {
    let video = DecodedVideo::decode(AVI_FIXTURE).expect("avi");
    let info = video.info();
    assert_eq!((info.width, info.height), (160, 90));
    assert_eq!(info.frame_count, 8);
    assert_eq!(info.codec, VideoCodec::Mjpeg);
    assert_eq!(info.container, VideoContainer::Avi);
    assert!(!info.looped);
    assert!((info.fps - 10.0).abs() < 0.2, "fps={}", info.fps);
    assert!((info.duration_s - 0.8).abs() < 0.03);
    assert_eq!(video.frames()[0].rgba8.len(), 160 * 90 * 4);
    assert_ne!(video.frames()[0].rgba8, video.frames()[4].rgba8);
    // The fixture's background is dark blue and the crystal is bright cyan.
    let brightest = video.frames()[0]
        .rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]))
        .max()
        .unwrap_or(0);
    assert!(
        brightest > 240,
        "decoded frame has bright pixels: {brightest}"
    );
    assert_eq!(video.frame_index_at(0.05), 0);
    assert_eq!(video.frame_index_at(0.15), 1);
    assert_eq!(video.frame_index_at(0.75), 7);
    assert_eq!(video.frame_index_at(10.0), 7);
}

#[test]
fn y4m_raw_video_decodes_and_scales() {
    let video = DecodedVideo::decode(Y4M_FIXTURE).expect("y4m");
    let info = video.info();
    assert_eq!((info.width, info.height), (64, 36));
    assert_eq!(info.frame_count, 6);
    assert_eq!(info.codec, VideoCodec::Y4m);
    assert_eq!(info.container, VideoContainer::Y4m);
    assert!((info.fps - 12.0).abs() < 0.01);
    assert!((info.duration_s - 0.5).abs() < 0.01);
    assert_ne!(video.frames()[0].rgba8, video.frames()[2].rgba8);
    assert!(video.frames()[0].rgba8.iter().any(|channel| *channel > 120));
    let thumb = video.thumbnail_fit(0, 32, 32).expect("thumb");
    assert_eq!((thumb.width, thumb.height), (32, 18));
}

#[test]
fn static_png_and_truncated_inputs_are_rejected() {
    // Real PNG but not animated: no acTL chunk.
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer
            .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255])
            .expect("png data");
        writer.finish().expect("png finish");
    }
    match DecodedVideo::decode(&png_bytes) {
        Err(VideoError::Unsupported(message)) => assert!(message.contains("acTL")),
        other => panic!("expected unsupported PNG, got {other:?}"),
    }
    assert!(DecodedVideo::decode(&AVI_FIXTURE[..AVI_FIXTURE.len() / 2]).is_err());
    assert!(DecodedVideo::decode(&GIF_FIXTURE[..40]).is_err());
    assert!(DecodedVideo::decode(&APNG_FIXTURE[..80]).is_err());
    assert!(DecodedVideo::decode(&Y4M_FIXTURE[..60]).is_err());
    let mut unknown_avi = AVI_FIXTURE.to_vec();
    // Corrupt the JPEG signature of the first frame.
    let jpeg_start = unknown_avi
        .windows(4)
        .position(|window| window == b"00dc")
        .expect("movi chunk");
    unknown_avi[jpeg_start + 8..jpeg_start + 10].copy_from_slice(&[0, 0]);
    assert!(DecodedVideo::decode(&unknown_avi).is_err());
    assert!(matches!(
        DecodedVideo::decode(&vec![0u8; trit_video::MAX_VIDEO_INPUT_BYTES + 1]),
        Err(VideoError::TooLarge(_))
    ));
}

#[test]
fn raw_rgb_avi_frames_decode_bottom_up_and_top_down() {
    fn chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }
    fn list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut payload = list_type.to_vec();
        payload.extend_from_slice(body);
        chunk(b"LIST", &payload)
    }
    fn raw_avi(width: i32, height: i32, frames: &[Vec<u8>]) -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&100_000u32.to_le_bytes()); // 10 fps
        avih[16..20].copy_from_slice(&(frames.len() as u32).to_le_bytes());
        avih[24..28].copy_from_slice(&1u32.to_le_bytes());
        avih[32..36].copy_from_slice(&(width.unsigned_abs()).to_le_bytes());
        avih[36..40].copy_from_slice(&(height.unsigned_abs()).to_le_bytes());
        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(&[0; 4]);
        strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        strh[24..28].copy_from_slice(&10u32.to_le_bytes());
        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&width.to_le_bytes());
        strf[8..12].copy_from_slice(&height.to_le_bytes());
        strf[12..14].copy_from_slice(&1u16.to_le_bytes());
        strf[14..16].copy_from_slice(&24u16.to_le_bytes());
        strf[16..20].copy_from_slice(&[0; 4]);
        let strl_body = [chunk(b"strh", &strh), chunk(b"strf", &strf)].concat();
        let hdrl_body = [chunk(b"avih", &avih), list(b"strl", &strl_body)].concat();
        let movi_body: Vec<u8> = frames
            .iter()
            .map(|frame| chunk(b"00db", frame))
            .collect::<Vec<_>>()
            .concat();
        let body = [
            b"AVI ".to_vec(),
            list(b"hdrl", &hdrl_body),
            list(b"movi", &movi_body),
        ]
        .concat();
        let mut riff = b"RIFF".to_vec();
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }
    // 2x2 image, 24-bit BGR, stride 8 (2 pixels * 3 bytes padded to 4).
    let top_down = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let row_a = [b, g, r, b, g, r, 0, 0];
        let row_b = [255, 0, 0, 0, 255, 0, 0, 0];
        [row_a, row_b].concat()
    };
    let frame0 = top_down(255, 0, 0);
    let frame1 = top_down(0, 0, 255);
    // Bottom-up (positive height): the bottom row comes first in the file.
    let bottom_up_0 = [frame0[8..16].to_vec(), frame0[0..8].to_vec()].concat();
    let bottom_up_1 = [frame1[8..16].to_vec(), frame1[0..8].to_vec()].concat();
    let avi = raw_avi(2, 2, &[bottom_up_0, bottom_up_1]);
    let video = DecodedVideo::decode(&avi).expect("raw avi");
    assert_eq!(video.info().codec, VideoCodec::RawRgb);
    assert_eq!((video.info().width, video.info().height), (2, 2));
    assert_eq!(video.info().frame_count, 2);
    assert!((video.info().fps - 10.0).abs() < 0.01);
    // Top row is red, bottom row is blue for both row orders.
    assert_eq!(&video.frames()[0].rgba8[0..4], &[255, 0, 0, 255]);
    assert_eq!(&video.frames()[0].rgba8[8..12], &[0, 0, 255, 255]);
    assert_eq!(&video.frames()[1].rgba8[0..4], &[0, 0, 255, 255]);
    // Top-down (negative height): rows are stored top-first.
    let top_down_avi = raw_avi(2, -2, &[frame0, frame1]);
    let video = DecodedVideo::decode(&top_down_avi).expect("top-down avi");
    assert_eq!(&video.frames()[0].rgba8[0..4], &[255, 0, 0, 255]);
    assert_eq!(&video.frames()[0].rgba8[8..12], &[0, 0, 255, 255]);
    assert_eq!(&video.frames()[1].rgba8[0..4], &[0, 0, 255, 255]);
}
