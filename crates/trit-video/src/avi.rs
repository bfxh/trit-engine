use std::io::Cursor;

use jpeg_decoder::{Decoder as JpegDecoder, PixelFormat};

use crate::{
    check_dimensions, finish_video, VideoCodec, VideoContainer, VideoError, MAX_VIDEO_DIMENSION,
    MAX_VIDEO_FRAMES,
};

#[derive(Clone, Debug, Default)]
struct MainHeader {
    us_per_frame: u32,
    total_frames: u32,
    width: u32,
    height: u32,
}

#[derive(Clone, Debug, Default)]
struct StreamHeader {
    fcc_type: [u8; 4],
    handler: [u8; 4],
    scale: u32,
    rate: u32,
}

#[derive(Clone, Debug, Default)]
struct BitmapInfo {
    width: i32,
    height: i32,
    bit_count: u16,
    compression: [u8; 4],
}

fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn le_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    le_u32(bytes, offset).map(|value| value as i32)
}

fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
}

fn fourcc(bytes: &[u8], offset: usize) -> Option<[u8; 4]> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| [slice[0], slice[1], slice[2], slice[3]])
}

fn fourcc_eq(a: &[u8; 4], b: &[u8; 4]) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::DecodedVideo, VideoError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"AVI " {
        return Err(VideoError::Invalid("avi: not a RIFF AVI file".to_owned()));
    }
    let riff_size = le_u32(bytes, 4)
        .ok_or_else(|| VideoError::Invalid("avi: missing RIFF size".to_owned()))?
        as usize;
    let riff_end = (8usize.saturating_add(riff_size)).min(bytes.len());
    let mut main = MainHeader::default();
    let mut streams: Vec<(StreamHeader, Option<BitmapInfo>)> = Vec::new();
    let mut movi: Option<(usize, usize)> = None;
    scan_top_level(bytes, 12, riff_end, &mut main, &mut streams, &mut movi)?;
    let Some((movi_start, movi_end)) = movi else {
        return Err(VideoError::Invalid("avi: missing movi list".to_owned()));
    };
    let Some(video_stream_index) = streams
        .iter()
        .position(|(header, _)| &header.fcc_type == b"vids")
    else {
        return Err(VideoError::Invalid("avi: no video stream".to_owned()));
    };
    let (stream_header, maybe_format) = &streams[video_stream_index];
    let mut frame_blobs: Vec<&[u8]> = Vec::new();
    scan_movi(
        bytes,
        movi_start,
        movi_end,
        video_stream_index,
        &mut frame_blobs,
        0,
    )?;
    if frame_blobs.is_empty() {
        return Err(VideoError::Invalid(
            "avi: video stream has no frames".to_owned(),
        ));
    }
    let us_per_frame = if main.us_per_frame > 0 {
        main.us_per_frame
    } else if stream_header.rate > 0 && stream_header.scale > 0 {
        ((u64::from(stream_header.scale) * 1_000_000) / u64::from(stream_header.rate)).max(1) as u32
    } else {
        33_333
    };
    let default_delay = us_per_frame as f32 / 1_000_000.0;
    let format = maybe_format.clone().unwrap_or_default();
    let compression = format.compression;
    let raw_rgb = compression == [0, 0, 0, 0] && matches!(format.bit_count, 24 | 32);
    let mjpeg = fourcc_eq(&compression, b"MJPG")
        || fourcc_eq(&compression, b"JPEG")
        || fourcc_eq(&compression, b"dmb1")
        || fourcc_eq(&compression, b"AVDJ")
        || (!raw_rgb
            && (fourcc_eq(&stream_header.handler, b"MJPG")
                || fourcc_eq(&stream_header.handler, b"JPEG")
                || fourcc_eq(&stream_header.handler, b"dmb1")));
    if raw_rgb {
        decode_raw_avi(bytes, &main, &format, &frame_blobs, default_delay)
    } else if mjpeg {
        decode_mjpeg_avi(bytes, &main, &frame_blobs, default_delay)
    } else {
        let compression = String::from_utf8_lossy(&compression).trim().to_owned();
        let handler = String::from_utf8_lossy(&stream_header.handler)
            .trim()
            .to_owned();
        Err(VideoError::Unsupported(format!(
            "avi codec {compression:?}/{handler:?} (supported: MJPG/JPEG and uncompressed RGB24/RGB32)"
        )))
    }
}

fn scan_top_level(
    bytes: &[u8],
    start: usize,
    end: usize,
    main: &mut MainHeader,
    streams: &mut Vec<(StreamHeader, Option<BitmapInfo>)>,
    movi: &mut Option<(usize, usize)>,
) -> Result<(), VideoError> {
    let mut pos = start;
    while pos + 8 <= end {
        let id = fourcc(bytes, pos)
            .ok_or_else(|| VideoError::Invalid("avi: truncated chunk id".to_owned()))?;
        let size = le_u32(bytes, pos + 4)
            .ok_or_else(|| VideoError::Invalid("avi: truncated chunk size".to_owned()))?
            as usize;
        let data = pos + 8;
        let chunk_end = data
            .checked_add(size)
            .filter(|chunk_end| *chunk_end <= end)
            .ok_or_else(|| VideoError::Invalid("avi: chunk overruns RIFF".to_owned()))?;
        if &id == b"LIST" {
            let list_type = fourcc(bytes, data)
                .ok_or_else(|| VideoError::Invalid("avi: truncated list type".to_owned()))?;
            if &list_type == b"hdrl" {
                scan_hdrl(bytes, data + 4, chunk_end, main, streams)?;
            } else if &list_type == b"movi" {
                *movi = Some((data + 4, chunk_end));
            }
        }
        pos = chunk_end + (size & 1);
    }
    Ok(())
}

fn scan_hdrl(
    bytes: &[u8],
    start: usize,
    end: usize,
    main: &mut MainHeader,
    streams: &mut Vec<(StreamHeader, Option<BitmapInfo>)>,
) -> Result<(), VideoError> {
    let mut pos = start;
    while pos + 8 <= end {
        let id = fourcc(bytes, pos)
            .ok_or_else(|| VideoError::Invalid("avi: truncated hdrl id".to_owned()))?;
        let size = le_u32(bytes, pos + 4)
            .ok_or_else(|| VideoError::Invalid("avi: truncated hdrl size".to_owned()))?
            as usize;
        let data = pos + 8;
        let chunk_end = data
            .checked_add(size)
            .filter(|chunk_end| *chunk_end <= end)
            .ok_or_else(|| VideoError::Invalid("avi: hdrl chunk overruns".to_owned()))?;
        if &id == b"avih" && size >= 40 {
            main.us_per_frame = le_u32(bytes, data).unwrap_or(0);
            main.total_frames = le_u32(bytes, data + 16).unwrap_or(0);
            main.width = le_u32(bytes, data + 32).unwrap_or(0);
            main.height = le_u32(bytes, data + 36).unwrap_or(0);
        } else if &id == b"LIST" {
            let list_type = fourcc(bytes, data)
                .ok_or_else(|| VideoError::Invalid("avi: truncated strl type".to_owned()))?;
            if &list_type == b"strl" {
                streams.push(scan_strl(bytes, data + 4, chunk_end)?);
            }
        }
        pos = chunk_end + (size & 1);
    }
    Ok(())
}

fn scan_strl(
    bytes: &[u8],
    start: usize,
    end: usize,
) -> Result<(StreamHeader, Option<BitmapInfo>), VideoError> {
    let mut header = StreamHeader::default();
    let mut format: Option<BitmapInfo> = None;
    let mut pos = start;
    while pos + 8 <= end {
        let id = fourcc(bytes, pos)
            .ok_or_else(|| VideoError::Invalid("avi: truncated strl id".to_owned()))?;
        let size = le_u32(bytes, pos + 4)
            .ok_or_else(|| VideoError::Invalid("avi: truncated strl size".to_owned()))?
            as usize;
        let data = pos + 8;
        let chunk_end = data
            .checked_add(size)
            .filter(|chunk_end| *chunk_end <= end)
            .ok_or_else(|| VideoError::Invalid("avi: strl chunk overruns".to_owned()))?;
        if &id == b"strh" && size >= 48 {
            header.fcc_type = fourcc(bytes, data).unwrap_or([0; 4]);
            header.handler = fourcc(bytes, data + 4).unwrap_or([0; 4]);
            header.scale = le_u32(bytes, data + 20).unwrap_or(0);
            header.rate = le_u32(bytes, data + 24).unwrap_or(0);
        } else if &id == b"strf" && size >= 40 {
            format = Some(BitmapInfo {
                width: le_i32(bytes, data + 4).unwrap_or(0),
                height: le_i32(bytes, data + 8).unwrap_or(0),
                bit_count: le_u16(bytes, data + 14).unwrap_or(0),
                compression: fourcc(bytes, data + 16).unwrap_or([0; 4]),
            });
        }
        pos = chunk_end + (size & 1);
    }
    Ok((header, format))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn scan_movi<'a>(
    bytes: &'a [u8],
    start: usize,
    end: usize,
    video_stream: usize,
    frames: &mut Vec<&'a [u8]>,
    depth: usize,
) -> Result<(), VideoError> {
    if depth > 4 {
        return Err(VideoError::Invalid("avi: movi nesting too deep".to_owned()));
    }
    let mut pos = start;
    while pos + 8 <= end {
        let id = fourcc(bytes, pos)
            .ok_or_else(|| VideoError::Invalid("avi: truncated movi id".to_owned()))?;
        let size = le_u32(bytes, pos + 4)
            .ok_or_else(|| VideoError::Invalid("avi: truncated movi size".to_owned()))?
            as usize;
        let data = pos + 8;
        let chunk_end = data
            .checked_add(size)
            .filter(|chunk_end| *chunk_end <= end)
            .ok_or_else(|| VideoError::Invalid("avi: movi chunk overruns".to_owned()))?;
        if &id == b"LIST" {
            let list_type = fourcc(bytes, data)
                .ok_or_else(|| VideoError::Invalid("avi: truncated rec list".to_owned()))?;
            if &list_type == b"rec " {
                scan_movi(bytes, data + 4, chunk_end, video_stream, frames, depth + 1)?;
            }
        } else if &id[2..4] == b"dc" || &id[2..4] == b"db" {
            let stream_index = match (hex_digit(id[0]), hex_digit(id[1])) {
                (Some(high), Some(low)) => high as usize * 16 + low as usize,
                _ => 0,
            };
            if stream_index == video_stream {
                if frames.len() >= MAX_VIDEO_FRAMES {
                    return Err(VideoError::TooLarge(format!(
                        "avi has more than {MAX_VIDEO_FRAMES} video frames"
                    )));
                }
                frames.push(&bytes[data..chunk_end]);
            }
        }
        pos = chunk_end + (size & 1);
    }
    Ok(())
}

fn decode_mjpeg_avi(
    bytes: &[u8],
    main: &MainHeader,
    frame_blobs: &[&[u8]],
    default_delay: f32,
) -> Result<crate::DecodedVideo, VideoError> {
    let mut width = main.width;
    let mut height = main.height;
    if width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return Err(VideoError::TooLarge(format!(
            "avi dimensions {width}x{height} exceed limit {MAX_VIDEO_DIMENSION}"
        )));
    }
    let mut frames = Vec::with_capacity(frame_blobs.len());
    let mut first = true;
    for (index, blob) in frame_blobs.iter().enumerate() {
        let mut decoder = JpegDecoder::new(Cursor::new(blob));
        let pixels = decoder
            .decode()
            .map_err(|error| VideoError::Invalid(format!("avi mjpeg frame {index}: {error}")))?;
        let info = decoder
            .info()
            .ok_or_else(|| VideoError::Invalid(format!("avi mjpeg frame {index}: missing info")))?;
        let frame_w = u32::from(info.width);
        let frame_h = u32::from(info.height);
        if first {
            first = false;
            if width == 0 || height == 0 {
                width = frame_w;
                height = frame_h;
            }
            check_dimensions(width, height)?;
        }
        if frame_w != width || frame_h != height {
            return Err(VideoError::Invalid(format!(
                "avi mjpeg frame {index} is {frame_w}x{frame_h}, expected {width}x{height}"
            )));
        }
        let expected = width as usize * height as usize;
        let rgba = match info.pixel_format {
            PixelFormat::RGB24 => {
                if pixels.len() < expected * 3 {
                    return Err(VideoError::Invalid(format!(
                        "avi mjpeg frame {index}: RGB buffer truncated"
                    )));
                }
                let mut rgba = Vec::with_capacity(expected * 4);
                for chunk in pixels.as_chunks::<3>().0.iter().take(expected) {
                    rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
                }
                rgba
            }
            PixelFormat::L8 => {
                if pixels.len() < expected {
                    return Err(VideoError::Invalid(format!(
                        "avi mjpeg frame {index}: grayscale buffer truncated"
                    )));
                }
                let mut rgba = Vec::with_capacity(expected * 4);
                for &luma in pixels.iter().take(expected) {
                    rgba.extend_from_slice(&[luma, luma, luma, 255]);
                }
                rgba
            }
            PixelFormat::L16 => {
                if pixels.len() < expected * 2 {
                    return Err(VideoError::Invalid(format!(
                        "avi mjpeg frame {index}: grayscale16 buffer truncated"
                    )));
                }
                let mut rgba = Vec::with_capacity(expected * 4);
                for chunk in pixels.as_chunks::<2>().0.iter().take(expected) {
                    let luma = chunk[0];
                    rgba.extend_from_slice(&[luma, luma, luma, 255]);
                }
                rgba
            }
            PixelFormat::CMYK32 => {
                return Err(VideoError::Unsupported(format!(
                    "avi mjpeg frame {index}: CMYK JPEG is not supported"
                )));
            }
        };
        if rgba.len() != expected * 4 {
            return Err(VideoError::Invalid(format!(
                "avi mjpeg frame {index}: decoded {} bytes, expected {}",
                rgba.len(),
                expected * 4
            )));
        }
        frames.push(rgba);
    }
    let _ = bytes;
    let durations = vec![default_delay; frames.len()];
    finish_video(
        width,
        height,
        VideoCodec::Mjpeg,
        VideoContainer::Avi,
        false,
        false,
        durations,
        frames,
        default_delay,
    )
}

fn decode_raw_avi(
    _bytes: &[u8],
    main: &MainHeader,
    format: &BitmapInfo,
    frame_blobs: &[&[u8]],
    default_delay: f32,
) -> Result<crate::DecodedVideo, VideoError> {
    let width = format.width.unsigned_abs().max(main.width);
    let raw_height = if format.height != 0 {
        format.height
    } else {
        main.height as i32
    };
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs().max(main.height);
    check_dimensions(width, height)?;
    let (bytes_per_pixel, stride) = match format.bit_count {
        24 => (3usize, (width as usize * 3).div_ceil(4) * 4),
        32 => (4usize, width as usize * 4),
        other => {
            return Err(VideoError::Unsupported(format!(
                "avi raw RGB bit depth {other} (supported: 24/32)"
            )));
        }
    };
    let row_bytes = width as usize * bytes_per_pixel;
    let expected = stride * height as usize;
    let mut frames = Vec::with_capacity(frame_blobs.len());
    for (index, blob) in frame_blobs.iter().enumerate() {
        if blob.len() < expected {
            return Err(VideoError::Invalid(format!(
                "avi raw frame {index} is {} bytes, expected {expected}",
                blob.len()
            )));
        }
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height as usize {
            let source_y = if top_down { y } else { height as usize - 1 - y };
            let src_row = &blob[source_y * stride..source_y * stride + row_bytes];
            let dst_row = &mut rgba[y * width as usize * 4..(y + 1) * width as usize * 4];
            for x in 0..width as usize {
                let src = &src_row[x * bytes_per_pixel..x * bytes_per_pixel + bytes_per_pixel];
                let dst = &mut dst_row[x * 4..x * 4 + 4];
                dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
            }
        }
        frames.push(rgba);
    }
    let durations = vec![default_delay; frames.len()];
    finish_video(
        width,
        height,
        VideoCodec::RawRgb,
        VideoContainer::Avi,
        false,
        false,
        durations,
        frames,
        default_delay,
    )
}
