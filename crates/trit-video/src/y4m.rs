use crate::{
    check_dimensions, finish_video, VideoCodec, VideoContainer, VideoError, MAX_VIDEO_DIMENSION,
    MAX_VIDEO_FRAMES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chroma {
    Mono,
    C420,
    C422,
    C444,
}

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::DecodedVideo, VideoError> {
    let header_end = find_newline(bytes, 0)?;
    let header = std::str::from_utf8(&bytes[..header_end])
        .map_err(|_| VideoError::Invalid("y4m: header is not UTF-8".to_owned()))?;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut fps = 25.0_f32;
    let mut chroma = Chroma::C420;
    let mut fields = header.split_whitespace();
    if fields.next() != Some("YUV4MPEG2") {
        return Err(VideoError::Invalid(
            "y4m: missing YUV4MPEG2 magic".to_owned(),
        ));
    }
    for field in fields {
        let mut chars = field.chars();
        let tag = chars.next();
        let rest = chars.as_str();
        match tag {
            Some('W') => {
                width = rest.parse::<u32>().ok();
            }
            Some('H') => {
                height = rest.parse::<u32>().ok();
            }
            Some('F') => {
                if let Some((num, den)) = rest.split_once(':') {
                    if let (Ok(num), Ok(den)) = (num.parse::<f32>(), den.parse::<f32>()) {
                        if num.is_finite() && den.is_finite() && num > 0.0 && den > 0.0 {
                            fps = (num / den).clamp(0.1, 240.0);
                        }
                    }
                }
            }
            Some('C') => {
                chroma = match rest {
                    "420" | "420jpeg" | "420mpeg2" | "420paldv" => Chroma::C420,
                    "422" => Chroma::C422,
                    "444" => Chroma::C444,
                    "mono" => Chroma::Mono,
                    other => {
                        return Err(VideoError::Unsupported(format!(
                            "y4m chroma {other:?} (supported: 420/422/444/mono)"
                        )));
                    }
                };
            }
            _ => {}
        }
    }
    let (Some(width), Some(height)) = (width, height) else {
        return Err(VideoError::Invalid(
            "y4m: header is missing W or H".to_owned(),
        ));
    };
    if width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return Err(VideoError::TooLarge(format!(
            "y4m dimensions {width}x{height} exceed limit {MAX_VIDEO_DIMENSION}"
        )));
    }
    check_dimensions(width, height)?;
    let (cw, ch) = match chroma {
        Chroma::Mono => (0usize, 0usize),
        Chroma::C420 => ((width as usize).div_ceil(2), (height as usize).div_ceil(2)),
        Chroma::C422 => ((width as usize).div_ceil(2), height as usize),
        Chroma::C444 => (width as usize, height as usize),
    };
    let y_len = width as usize * height as usize;
    let uv_len = cw * ch;
    let payload_len = y_len + uv_len * 2;
    let mut position = header_end + 1;
    let mut frames = Vec::new();
    let mut durations = Vec::new();
    while position < bytes.len() {
        if frames.len() >= MAX_VIDEO_FRAMES {
            return Err(VideoError::TooLarge(format!(
                "y4m has more than {MAX_VIDEO_FRAMES} frames"
            )));
        }
        let line_end = find_newline(bytes, position)?;
        let line = &bytes[position..line_end];
        if !line.starts_with(b"FRAME") || (line.len() > 5 && line[5] != b' ') {
            return Err(VideoError::Invalid(format!(
                "y4m: expected FRAME marker at byte {position}"
            )));
        }
        let data_start = line_end + 1;
        let data_end = data_start + payload_len;
        if data_end > bytes.len() {
            return Err(VideoError::Invalid(
                "y4m: truncated frame payload".to_owned(),
            ));
        }
        let y_plane = &bytes[data_start..data_start + y_len];
        let (u_plane, v_plane) = if uv_len > 0 {
            (
                &bytes[data_start + y_len..data_start + y_len + uv_len],
                &bytes[data_start + y_len + uv_len..data_end],
            )
        } else {
            (&bytes[0..0], &bytes[0..0])
        };
        let rgba = yuv_to_rgba(width, height, y_plane, u_plane, v_plane, cw, chroma);
        frames.push(rgba);
        durations.push(1.0 / fps);
        position = data_end;
    }
    finish_video(
        width,
        height,
        VideoCodec::Y4m,
        VideoContainer::Y4m,
        false,
        false,
        durations,
        frames,
        0.1,
    )
}

fn find_newline(bytes: &[u8], start: usize) -> Result<usize, VideoError> {
    bytes
        .get(start..)
        .and_then(|rest| rest.iter().position(|byte| *byte == b'\n'))
        .map(|offset| start + offset)
        .ok_or_else(|| VideoError::Invalid("y4m: missing newline".to_owned()))
}

fn yuv_to_rgba(
    width: u32,
    height: u32,
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    cw: usize,
    chroma: Chroma,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    let (shift_x, shift_y) = match chroma {
        Chroma::Mono | Chroma::C444 => (false, false),
        Chroma::C420 => (true, true),
        Chroma::C422 => (true, false),
    };
    for y in 0..h {
        for x in 0..w {
            let luma = i32::from(y_plane[y * w + x]) - 16;
            let (u, v) = if matches!(chroma, Chroma::Mono) || cw == 0 {
                (0i32, 0i32)
            } else {
                let cx = if shift_x { x / 2 } else { x };
                let cy = if shift_y { y / 2 } else { y };
                let index = cy * cw + cx;
                (
                    i32::from(u_plane.get(index).copied().unwrap_or(128)) - 128,
                    i32::from(v_plane.get(index).copied().unwrap_or(128)) - 128,
                )
            };
            let luma = luma.max(0);
            let r = clamp_u8((298 * luma + 409 * v + 128) >> 8);
            let g = clamp_u8((298 * luma - 100 * u - 208 * v + 128) >> 8);
            let b = clamp_u8((298 * luma + 516 * u + 128) >> 8);
            let offset = (y * w + x) * 4;
            out[offset] = r;
            out[offset + 1] = g;
            out[offset + 2] = b;
            out[offset + 3] = 255;
        }
    }
    out
}

fn clamp_u8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}
