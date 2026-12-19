use std::io::Cursor;
use std::num::NonZeroU64;

use gif::{ColorOutput, DecodeOptions, DisposalMethod, MemoryLimit};

use crate::{
    blit_rgba, check_dimensions, finish_video, VideoCodec, VideoContainer, VideoError,
    MAX_VIDEO_DIMENSION, MAX_VIDEO_FRAMES,
};

pub(crate) fn decode(bytes: &[u8]) -> Result<crate::DecodedVideo, VideoError> {
    if bytes.len() < 13 {
        return Err(VideoError::Invalid("gif: truncated header".to_owned()));
    }
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::RGBA);
    options.set_memory_limit(MemoryLimit::Bytes(
        NonZeroU64::new(64 * 1024 * 1024).expect("non-zero limit"),
    ));
    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|error| VideoError::Invalid(format!("gif: {error}")))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    if width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return Err(VideoError::TooLarge(format!(
            "gif dimensions {width}x{height} exceed limit {MAX_VIDEO_DIMENSION}"
        )));
    }
    check_dimensions(width, height)?;
    let canvas_w = width as usize;
    let canvas_h = height as usize;
    let mut canvas = vec![0u8; canvas_w * canvas_h * 4];
    let mut backup: Option<Vec<u8>> = None;
    let mut pending_dispose: Option<(DisposalMethod, usize, usize, usize, usize)> = None;
    let mut durations: Vec<f32> = Vec::new();
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut has_alpha = false;
    while let Some(frame) = decoder
        .read_next_frame()
        .map_err(|error| VideoError::Invalid(format!("gif frame: {error}")))?
    {
        if frames.len() >= MAX_VIDEO_FRAMES {
            return Err(VideoError::TooLarge(format!(
                "gif has more than {MAX_VIDEO_FRAMES} frames"
            )));
        }
        // Apply the previous frame's disposal before compositing this frame.
        if let Some((dispose, x, y, w, h)) = pending_dispose.take() {
            match dispose {
                DisposalMethod::Background => {
                    for row in y..(y + h).min(canvas_h) {
                        let start = (row * canvas_w + x) * 4;
                        let end = (row * canvas_w + (x + w).min(canvas_w)) * 4;
                        if let Some(slice) = canvas.get_mut(start..end) {
                            slice.fill(0);
                        }
                    }
                }
                DisposalMethod::Previous => {
                    if let Some(saved) = backup.take() {
                        canvas = saved;
                    }
                }
                DisposalMethod::Any | DisposalMethod::Keep => {}
            }
        }
        let frame_w = usize::from(frame.width);
        let frame_h = usize::from(frame.height);
        let left = usize::from(frame.left);
        let top = usize::from(frame.top);
        if frame_w == 0 || frame_h == 0 {
            return Err(VideoError::Invalid("gif: zero-sized frame".to_owned()));
        }
        if frame.buffer.len() < frame_w * frame_h * 4 {
            return Err(VideoError::Invalid(
                "gif: frame buffer shorter than its dimensions".to_owned(),
            ));
        }
        let dispose = frame.dispose;
        if dispose == DisposalMethod::Previous {
            backup = Some(canvas.clone());
        }
        let alpha = blit_rgba(
            &mut canvas,
            canvas_w,
            canvas_h,
            &frame.buffer,
            frame_w,
            frame_h,
            frame_w * 4,
            left,
            top,
            false,
            true,
        );
        has_alpha |= alpha;
        let delay = if frame.delay == 0 {
            0.05
        } else {
            f32::from(frame.delay) * 0.01
        };
        durations.push(delay);
        frames.push(canvas.clone());
        pending_dispose = Some((dispose, left, top, frame_w, frame_h));
    }
    let looped = has_netscape_loop(bytes);
    finish_video(
        width,
        height,
        VideoCodec::Gif,
        VideoContainer::Gif,
        has_alpha,
        looped,
        durations,
        frames,
        0.05,
    )
}

fn has_netscape_loop(bytes: &[u8]) -> bool {
    bytes
        .windows(11)
        .any(|window| window == b"NETSCAPE2.0" || window == b"ANIMEXTS1.0")
}
