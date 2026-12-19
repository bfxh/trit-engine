use std::io::Cursor;

use png::{BitDepth, ColorType, Decoder, DisposeOp, Transformations};

use crate::{
    check_dimensions, finish_video, VideoCodec, VideoContainer, VideoError, MAX_VIDEO_DIMENSION,
    MAX_VIDEO_FRAMES,
};

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::DecodedVideo, VideoError> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|error| VideoError::Invalid(format!("apng: {error}")))?;
    let (width, height) = reader.info().size();
    if width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return Err(VideoError::TooLarge(format!(
            "apng dimensions {width}x{height} exceed limit {MAX_VIDEO_DIMENSION}"
        )));
    }
    check_dimensions(width, height)?;
    let Some(animation) = reader.info().animation_control else {
        return Err(VideoError::Unsupported(
            "PNG is not animated (missing acTL chunk)".to_owned(),
        ));
    };
    let total_frames = animation.num_frames as usize;
    if total_frames == 0 {
        return Err(VideoError::Invalid(
            "apng: acTL declares zero frames".to_owned(),
        ));
    }
    if total_frames > MAX_VIDEO_FRAMES {
        return Err(VideoError::TooLarge(format!(
            "apng declares {total_frames} frames (limit {MAX_VIDEO_FRAMES})"
        )));
    }
    let looped = animation.num_plays != 1;
    let canvas_w = width as usize;
    let canvas_h = height as usize;
    let mut canvas = vec![0u8; canvas_w * canvas_h * 4];
    let mut backup: Option<Vec<u8>> = None;
    let mut pending_dispose: Option<(DisposeOp, usize, usize, usize, usize)> = None;
    // The APNG spec allows the default IDAT image to be excluded from the
    // animation when the first fcTL comes after IDAT; consume and ignore it.
    let mut control = if let Some(control) = reader.info().frame_control {
        control
    } else {
        let needed = reader
            .output_buffer_size()
            .ok_or_else(|| VideoError::TooLarge("apng frame buffer size overflow".to_owned()))?;
        let mut skip = vec![0u8; needed];
        skip.resize(skip.len().max(canvas_w * canvas_h * 4), 0);
        reader
            .next_frame(&mut skip)
            .map_err(|error| VideoError::Invalid(format!("apng default image: {error}")))?;
        *reader
            .next_frame_info()
            .map_err(|error| VideoError::Invalid(format!("apng first frame: {error}")))?
    };
    let mut buffer = vec![0u8; canvas_w * canvas_h * 4];
    let mut durations = Vec::with_capacity(total_frames);
    let mut frames = Vec::with_capacity(total_frames);
    let mut has_alpha = false;
    for index in 0..total_frames {
        if let Some((dispose, x, y, w, h)) = pending_dispose.take() {
            match dispose {
                DisposeOp::Background => {
                    for row in y..(y + h).min(canvas_h) {
                        let start = (row * canvas_w + x) * 4;
                        let end = (row * canvas_w + (x + w).min(canvas_w)) * 4;
                        if let Some(slice) = canvas.get_mut(start..end) {
                            slice.fill(0);
                        }
                    }
                }
                DisposeOp::Previous => {
                    if let Some(saved) = backup.take() {
                        canvas = saved;
                    }
                }
                DisposeOp::None => {}
            }
        }
        let frame_w = control.width as usize;
        let frame_h = control.height as usize;
        let offset_x = control.x_offset as usize;
        let offset_y = control.y_offset as usize;
        if frame_w == 0
            || frame_h == 0
            || offset_x + frame_w > canvas_w
            || offset_y + frame_h > canvas_h
        {
            return Err(VideoError::Invalid(format!(
                "apng frame {index} rect {}x{}+{}+{} is outside {width}x{height}",
                control.width, control.height, control.x_offset, control.y_offset
            )));
        }
        let output = reader
            .next_frame(&mut buffer)
            .map_err(|error| VideoError::Invalid(format!("apng frame {index}: {error}")))?;
        if output.bit_depth != BitDepth::Eight {
            return Err(VideoError::Unsupported(format!(
                "apng frame {index} uses unsupported bit depth {:?}",
                output.bit_depth
            )));
        }
        let channels = output.color_type.samples();
        let line_size = output.line_size;
        if line_size < frame_w * channels
            || output.width as usize != frame_w
            || output.height as usize != frame_h
        {
            return Err(VideoError::Invalid(format!(
                "apng frame {index} decoded size {}x{} (line {line_size}) does not match fcTL {frame_w}x{frame_h}",
                output.width, output.height
            )));
        }
        if control.dispose_op == DisposeOp::Previous {
            backup = Some(canvas.clone());
        }
        let blend_over = control.blend_op == png::BlendOp::Over;
        let mut frame_alpha = false;
        for sy in 0..frame_h {
            let row_offset = sy * line_size;
            let dest_y = offset_y + sy;
            for sx in 0..frame_w {
                let src_offset = row_offset + sx * channels;
                let Some(px) = buffer.get(src_offset..src_offset + channels) else {
                    return Err(VideoError::Invalid(format!(
                        "apng frame {index}: pixel data truncated"
                    )));
                };
                let (r, g, b, a) = match output.color_type {
                    ColorType::Grayscale => (px[0], px[0], px[0], 255),
                    ColorType::GrayscaleAlpha => (px[0], px[0], px[0], px[1]),
                    ColorType::Rgb => (px[0], px[1], px[2], 255),
                    ColorType::Rgba => (px[0], px[1], px[2], px[3]),
                    ColorType::Indexed => {
                        return Err(VideoError::Unsupported(
                            "apng indexed output was not expanded".to_owned(),
                        ));
                    }
                };
                if a < 255 {
                    frame_alpha = true;
                }
                let dest_offset = ((dest_y * canvas_w + offset_x + sx) * 4) as usize;
                let Some(dest) = canvas.get_mut(dest_offset..dest_offset + 4) else {
                    continue;
                };
                if blend_over {
                    blend_pixel_over(dest, [r, g, b, a]);
                } else {
                    dest.copy_from_slice(&[r, g, b, a]);
                }
            }
        }
        has_alpha |= frame_alpha;
        let delay = if control.delay_den == 0 {
            f32::from(control.delay_num) / 100.0
        } else {
            f32::from(control.delay_num) / f32::from(control.delay_den)
        };
        durations.push(delay);
        frames.push(canvas.clone());
        pending_dispose = Some((control.dispose_op, offset_x, offset_y, frame_w, frame_h));
        if index + 1 < total_frames {
            control = *reader.next_frame_info().map_err(|error| {
                VideoError::Invalid(format!("apng frame {}: {error}", index + 1))
            })?;
        }
    }
    finish_video(
        width,
        height,
        VideoCodec::Apng,
        VideoContainer::Png,
        has_alpha,
        looped,
        durations,
        frames,
        0.1,
    )
}

fn blend_pixel_over(dst: &mut [u8], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 255 || dst[3] == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    if sa == 0 {
        return;
    }
    let inv = 255 - sa;
    let da = u32::from(dst[3]);
    let out_a = sa + (da * inv + 127) / 255;
    if out_a == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let src_c = u32::from(src[channel]) * sa;
        let dst_c = (u32::from(dst[channel]) * da * inv + 127) / 255;
        dst[channel] = ((src_c + dst_c + out_a / 2) / out_a).min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}
