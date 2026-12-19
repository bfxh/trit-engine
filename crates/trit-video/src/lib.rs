//! Headless video import and decoding for TRIT editor tools.
//!
//! Decodes real animation/video files into memory-bounded RGBA8 frame sequences
//! with deterministic timing, so the editor timeline, exhibition hall and AI
//! bridge can scrub, loop and thumbnail clips without external tools:
//!
//! * animated GIF (`GIF87a`/`GIF89a`, including frame disposal and transparency)
//! * animated PNG (`APNG`, full subframe blend/dispose compositing)
//! * AVI (`RIFF`/`AVI `) with Motion-JPEG (`MJPG`/`JPEG`) or uncompressed
//!   24/32-bit RGB frames, parsed by a built-in RIFF reader
//! * YUV4MPEG2 (`YUV4MPEG2`, I420/I422/I444/mono) raw video
//!
//! Every decode is validated against hard caps ([`MAX_VIDEO_DIMENSION`],
//! [`MAX_VIDEO_FRAMES`], [`MAX_VIDEO_DECODED_BYTES`]) so hostile or oversized
//! files fail with [`VideoError::TooLarge`] instead of exhausting memory.
//!
//! This crate is headless and renderer-agnostic: it has no engine dependencies
//! and only produces plain frame buffers plus [`VideoThumb`] downscales.

mod apng;
mod avi;
mod gif_video;
mod y4m;

use std::fmt;
use std::path::Path;

/// Largest accepted video width or height in pixels.
pub const MAX_VIDEO_DIMENSION: u32 = 1920;
/// Largest accepted number of decoded frames per video.
pub const MAX_VIDEO_FRAMES: usize = 480;
/// Largest accepted input file size in bytes.
pub const MAX_VIDEO_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Largest accepted RGBA size of a single frame in bytes.
pub const MAX_VIDEO_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Largest accepted total decoded RGBA memory for one video in bytes.
pub const MAX_VIDEO_DECODED_BYTES: usize = 192 * 1024 * 1024;

/// Video decoding failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoError {
    /// Input byte slice was empty.
    Empty,
    /// Container or codec is not supported.
    Unsupported(String),
    /// Input is malformed or truncated.
    Invalid(String),
    /// Input exceeds a size/dimension/frame/memory bound.
    TooLarge(String),
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("video input is empty"),
            Self::Unsupported(message) => write!(f, "unsupported video: {message}"),
            Self::Invalid(message) => write!(f, "invalid video: {message}"),
            Self::TooLarge(message) => write!(f, "video too large: {message}"),
        }
    }
}

impl std::error::Error for VideoError {}

/// Codec used to compress the decoded frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    /// GIF raster frames (LZW indexed colour).
    Gif,
    /// APNG raster frames (PNG deflate).
    Apng,
    /// Motion-JPEG frames inside AVI.
    Mjpeg,
    /// Uncompressed 24/32-bit RGB frames inside AVI.
    RawRgb,
    /// Raw YUV 4:2:0 / 4:2:2 / 4:4:4 / mono frames in Y4M.
    Y4m,
}

impl VideoCodec {
    /// Short stable label used by the editor and AI bridge.
    pub fn label(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Apng => "apng",
            Self::Mjpeg => "mjpeg",
            Self::RawRgb => "raw_rgb",
            Self::Y4m => "y4m",
        }
    }
}

/// Container format the video was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoContainer {
    /// GIF87a / GIF89a file.
    Gif,
    /// PNG/APNG file.
    Png,
    /// RIFF AVI file.
    Avi,
    /// YUV4MPEG2 stream.
    Y4m,
}

impl VideoContainer {
    /// Short stable label used by the editor and AI bridge.
    pub fn label(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Png => "png",
            Self::Avi => "avi",
            Self::Y4m => "y4m",
        }
    }
}

/// Metadata of a decoded video.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Number of decoded frames.
    pub frame_count: usize,
    /// Average frames per second (`frame_count / duration_s`).
    pub fps: f32,
    /// Total duration in seconds.
    pub duration_s: f32,
    /// Frame codec.
    pub codec: VideoCodec,
    /// Source container.
    pub container: VideoContainer,
    /// True when any frame carries alpha below 255.
    pub has_alpha: bool,
    /// True when the source loops indefinitely (GIF/APNG loop flags).
    pub looped: bool,
}

/// One decoded RGBA8 frame and its display duration.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoFrame {
    /// Display duration in seconds.
    pub duration_s: f32,
    /// Row-major RGBA8 pixels (`width * height * 4` bytes).
    pub rgba8: Vec<u8>,
}

/// Downscaled RGBA8 preview of a decoded frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoThumb {
    /// Thumbnail width in pixels.
    pub width: u32,
    /// Thumbnail height in pixels.
    pub height: u32,
    /// Row-major RGBA8 pixels (`width * height * 4` bytes).
    pub rgba8: Vec<u8>,
}

impl VideoThumb {
    /// Re-encodes the thumbnail as RGBA8 bytes for UI image uploads.
    pub fn into_rgba8(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.rgba8)
    }
}

/// Fully decoded, randomly accessible video.
#[derive(Clone, Debug)]
pub struct DecodedVideo {
    info: VideoInfo,
    frames: Vec<VideoFrame>,
    starts: Vec<f32>,
}

impl DecodedVideo {
    /// Sniffs the container/codec from `bytes` and decodes every frame.
    ///
    /// Supported inputs: animated GIF, APNG, AVI (MJPEG or uncompressed RGB),
    /// and YUV4MPEG2 raw video. All limits are enforced before allocating frame
    /// buffers; failures return [`VideoError`].
    pub fn decode(bytes: &[u8]) -> Result<Self, VideoError> {
        if bytes.is_empty() {
            return Err(VideoError::Empty);
        }
        if bytes.len() > MAX_VIDEO_INPUT_BYTES {
            return Err(VideoError::TooLarge(format!(
                "input is {} bytes (limit {} bytes)",
                bytes.len(),
                MAX_VIDEO_INPUT_BYTES
            )));
        }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            gif_video::decode(bytes)
        } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"AVI " {
            avi::decode(bytes)
        } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            apng::decode(bytes)
        } else if bytes.starts_with(b"YUV4MPEG2") {
            y4m::decode(bytes)
        } else {
            Err(VideoError::Unsupported(
                "unrecognised signature (supported: animated GIF, APNG, MJPEG/RGB AVI, Y4M)"
                    .to_owned(),
            ))
        }
    }

    /// Reads and decodes a video file from disk.
    pub fn decode_file(path: &Path) -> Result<Self, VideoError> {
        let meta = std::fs::metadata(path).map_err(|error| {
            VideoError::Invalid(format!("cannot read {}: {error}", path.display()))
        })?;
        if meta.len() as usize > MAX_VIDEO_INPUT_BYTES {
            return Err(VideoError::TooLarge(format!(
                "file is {} bytes (limit {} bytes)",
                meta.len(),
                MAX_VIDEO_INPUT_BYTES
            )));
        }
        let bytes = std::fs::read(path).map_err(|error| {
            VideoError::Invalid(format!("cannot read {}: {error}", path.display()))
        })?;
        Self::decode(&bytes)
    }

    /// Decoded metadata.
    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// Decoded frames in presentation order.
    pub fn frames(&self) -> &[VideoFrame] {
        &self.frames
    }

    /// Start time of each frame in seconds (`starts[0] == 0`).
    pub fn frame_starts(&self) -> &[f32] {
        &self.starts
    }

    /// Index of the frame displayed at `time_s` (clamped to the first/last
    /// frame; negative times select the first frame and times at/after the end
    /// hold the last frame).
    pub fn frame_index_at(&self, time_s: f32) -> usize {
        if self.frames.is_empty() || !time_s.is_finite() || time_s <= 0.0 {
            return 0;
        }
        let index = self.starts.partition_point(|start| *start <= time_s);
        index.saturating_sub(1).min(self.frames.len() - 1)
    }

    /// Frame displayed at `time_s` (clamped, see [`Self::frame_index_at`]).
    pub fn frame_at(&self, time_s: f32) -> Option<&VideoFrame> {
        self.frames.get(self.frame_index_at(time_s))
    }

    /// RGBA8 pixels of the frame displayed at `time_s`.
    pub fn sample_rgba(&self, time_s: f32) -> Option<&[u8]> {
        self.frame_at(time_s).map(|frame| frame.rgba8.as_slice())
    }

    /// Produces a nearest-neighbour downscale that fits inside `max_w` x
    /// `max_h` while preserving the source aspect ratio. Returns `None` for an
    /// invalid frame index or zero target size.
    pub fn thumbnail_fit(&self, frame_index: usize, max_w: u32, max_h: u32) -> Option<VideoThumb> {
        let frame = self.frames.get(frame_index)?;
        if max_w == 0 || max_h == 0 {
            return None;
        }
        let width = self.info.width;
        let height = self.info.height;
        let scale = (max_w as f32 / width as f32)
            .min(max_h as f32 / height as f32)
            .min(1.0);
        let target_w = ((width as f32 * scale).round() as u32).clamp(1, width);
        let target_h = ((height as f32 * scale).round() as u32).clamp(1, height);
        Some(downscale_nearest(
            &frame.rgba8,
            width,
            height,
            target_w,
            target_h,
            0,
            0,
            width,
            height,
        ))
    }

    /// Produces a centre-cropped nearest-neighbour thumbnail with exactly
    /// `target_w` x `target_h` pixels (aspect-filling crop), useful for
    /// filmstrip cells.
    pub fn thumbnail_fill(
        &self,
        frame_index: usize,
        target_w: u32,
        target_h: u32,
    ) -> Option<VideoThumb> {
        let frame = self.frames.get(frame_index)?;
        if target_w == 0 || target_h == 0 {
            return None;
        }
        let width = self.info.width;
        let height = self.info.height;
        let target_aspect = target_w as f32 / target_h as f32;
        let source_aspect = width as f32 / height as f32;
        let (crop_w, crop_h) = if source_aspect > target_aspect {
            (
                ((height as f32 * target_aspect).round() as u32).clamp(1, width),
                height,
            )
        } else {
            (
                width,
                ((width as f32 / target_aspect).round() as u32).clamp(1, height),
            )
        };
        let crop_x = (width - crop_w) / 2;
        let crop_y = (height - crop_h) / 2;
        Some(downscale_nearest(
            &frame.rgba8,
            width,
            height,
            target_w,
            target_h,
            crop_x,
            crop_y,
            crop_w,
            crop_h,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn downscale_nearest(
    source: &[u8],
    source_w: u32,
    source_h: u32,
    target_w: u32,
    target_h: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
) -> VideoThumb {
    let mut out = vec![0u8; target_w as usize * target_h as usize * 4];
    for y in 0..target_h {
        let sy = crop_y
            + (((y as u64 * 2 + 1) * crop_h as u64) / (target_h as u64 * 2))
                .min(crop_h.saturating_sub(1) as u64) as u32;
        for x in 0..target_w {
            let sx = crop_x
                + (((x as u64 * 2 + 1) * crop_w as u64) / (target_w as u64 * 2))
                    .min(crop_w.saturating_sub(1) as u64) as u32;
            let src_index = (sy.min(source_h.saturating_sub(1)) * source_w
                + sx.min(source_w.saturating_sub(1))) as usize
                * 4;
            let dst_index = (y * target_w + x) as usize * 4;
            if let (Some(src), Some(dst)) = (
                source.get(src_index..src_index + 4),
                out.get_mut(dst_index..dst_index + 4),
            ) {
                dst.copy_from_slice(src);
            }
        }
    }
    VideoThumb {
        width: target_w,
        height: target_h,
        rgba8: out,
    }
}

/// Validates dimensions against the global caps.
fn check_dimensions(width: u32, height: u32) -> Result<(), VideoError> {
    if width == 0 || height == 0 {
        return Err(VideoError::Invalid("frame dimensions are zero".to_owned()));
    }
    if width > MAX_VIDEO_DIMENSION || height > MAX_VIDEO_DIMENSION {
        return Err(VideoError::TooLarge(format!(
            "dimensions {width}x{height} exceed limit {MAX_VIDEO_DIMENSION}x{MAX_VIDEO_DIMENSION}"
        )));
    }
    let frame_bytes = width as usize * height as usize * 4;
    if frame_bytes > MAX_VIDEO_FRAME_BYTES {
        return Err(VideoError::TooLarge(format!(
            "frame {width}x{height} needs {frame_bytes} bytes (limit {MAX_VIDEO_FRAME_BYTES})"
        )));
    }
    Ok(())
}

/// Validates frame count and RGBA buffers, computes timing metadata and builds
/// the final [`DecodedVideo`].
#[allow(clippy::too_many_arguments)]
fn finish_video(
    width: u32,
    height: u32,
    codec: VideoCodec,
    container: VideoContainer,
    has_alpha: bool,
    looped: bool,
    durations: Vec<f32>,
    frames: Vec<Vec<u8>>,
    default_delay_s: f32,
) -> Result<DecodedVideo, VideoError> {
    check_dimensions(width, height)?;
    if frames.is_empty() {
        return Err(VideoError::Invalid("video contains no frames".to_owned()));
    }
    if frames.len() > MAX_VIDEO_FRAMES {
        return Err(VideoError::TooLarge(format!(
            "{} frames exceed limit {}",
            frames.len(),
            MAX_VIDEO_FRAMES
        )));
    }
    let expected = width as usize * height as usize * 4;
    let mut total_bytes = 0usize;
    let mut starts = Vec::with_capacity(frames.len());
    let mut video_frames = Vec::with_capacity(frames.len());
    let mut cursor = 0.0_f32;
    let fallback_delay = if default_delay_s.is_finite() && default_delay_s > 0.0 {
        default_delay_s
    } else {
        0.1
    };
    for (index, rgba8) in frames.into_iter().enumerate() {
        if rgba8.len() != expected {
            return Err(VideoError::Invalid(format!(
                "frame {index} has {} bytes, expected {expected} ({width}x{height} RGBA)",
                rgba8.len()
            )));
        }
        total_bytes = total_bytes.saturating_add(rgba8.len());
        if total_bytes > MAX_VIDEO_DECODED_BYTES {
            return Err(VideoError::TooLarge(format!(
                "decoded frame memory exceeds limit {MAX_VIDEO_DECODED_BYTES} bytes"
            )));
        }
        let duration = durations
            .get(index)
            .copied()
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .unwrap_or(fallback_delay);
        starts.push(cursor);
        cursor += duration;
        video_frames.push(VideoFrame {
            duration_s: duration,
            rgba8,
        });
    }
    let frame_count = video_frames.len();
    let duration_s = cursor.max(1.0e-4);
    let fps = frame_count as f32 / duration_s;
    let info = VideoInfo {
        width,
        height,
        frame_count,
        fps,
        duration_s,
        codec,
        container,
        has_alpha,
        looped,
    };
    Ok(DecodedVideo {
        info,
        frames: video_frames,
        starts,
    })
}

/// Copies `src` RGBA onto `dst` RGBA at `(dx, dy)` with optional alpha-over.
#[allow(clippy::too_many_arguments)]
fn blit_rgba(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    src: &[u8],
    src_w: usize,
    src_h: usize,
    src_stride: usize,
    dx: usize,
    dy: usize,
    blend_over: bool,
    transparent_skips: bool,
) -> bool {
    let mut saw_alpha = false;
    for y in 0..src_h {
        let target_y = dy + y;
        if target_y >= dst_h {
            break;
        }
        for x in 0..src_w {
            let target_x = dx + x;
            if target_x >= dst_w {
                break;
            }
            let src_offset = y * src_stride + x * 4;
            let Some(px) = src.get(src_offset..src_offset + 4) else {
                break;
            };
            let alpha = px[3];
            if alpha < 255 {
                saw_alpha = true;
            }
            if transparent_skips && alpha == 0 {
                continue;
            }
            let dst_offset = (target_y * dst_w + target_x) * 4;
            let Some(target) = dst.get_mut(dst_offset..dst_offset + 4) else {
                continue;
            };
            if !blend_over || alpha == 255 || target[3] == 0 {
                target.copy_from_slice(px);
                continue;
            }
            let sa = u32::from(alpha);
            let inv = 255 - sa;
            let da = u32::from(target[3]);
            let out_a = sa + (da * inv + 127) / 255;
            if out_a == 0 {
                target.copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            for channel in 0..3 {
                let src_c = u32::from(px[channel]) * sa;
                let dst_c = (u32::from(target[channel]) * da * inv + 127) / 255;
                target[channel] = ((src_c + dst_c + out_a / 2) / out_a).min(255) as u8;
            }
            target[3] = out_a.min(255) as u8;
        }
    }
    saw_alpha
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_unknown_inputs_are_rejected() {
        assert_eq!(DecodedVideo::decode(&[]).unwrap_err(), VideoError::Empty);
        match DecodedVideo::decode(b"not a video at all") {
            Err(VideoError::Unsupported(message)) => assert!(message.contains("unrecognised")),
            other => panic!("expected unsupported, got {other:?}"),
        }
        assert_eq!(
            DecodedVideo::decode(b"GIF89a").unwrap_err(),
            VideoError::Invalid("gif: truncated header".to_owned())
        );
    }

    #[test]
    fn dimension_and_frame_limits_are_enforced() {
        assert!(check_dimensions(0, 10).is_err());
        assert!(check_dimensions(1921, 10).is_err());
        assert!(check_dimensions(1920, 1080).is_ok());
        let too_many = vec![vec![0u8; 4 * 4 * 4]; MAX_VIDEO_FRAMES + 1];
        let durations = vec![0.1; too_many.len()];
        match finish_video(
            4,
            4,
            VideoCodec::Gif,
            VideoContainer::Gif,
            false,
            true,
            durations,
            too_many,
            0.1,
        ) {
            Err(VideoError::TooLarge(message)) => assert!(message.contains("frames exceed")),
            other => panic!("expected too large, got {other:?}"),
        }
        let frames = vec![vec![0u8; 4 * 4 * 4], vec![0u8; 7]];
        match finish_video(
            4,
            4,
            VideoCodec::Gif,
            VideoContainer::Gif,
            false,
            true,
            vec![0.1, 0.1],
            frames,
            0.1,
        ) {
            Err(VideoError::Invalid(message)) => assert!(message.contains("expected")),
            other => panic!("expected invalid, got {other:?}"),
        }
    }

    #[test]
    fn timing_sampling_and_thumbnails_are_deterministic() {
        let mut frame_a = vec![0u8; 4 * 4 * 4];
        let mut frame_b = vec![0u8; 4 * 4 * 4];
        for pixel in frame_a.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[255, 0, 0, 255]);
        }
        for pixel in frame_b.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[0, 255, 0, 255]);
        }
        let video = finish_video(
            4,
            4,
            VideoCodec::RawRgb,
            VideoContainer::Avi,
            false,
            false,
            vec![0.25, 0.25],
            vec![frame_a, frame_b],
            0.1,
        )
        .expect("video");
        assert_eq!(video.info().frame_count, 2);
        assert!((video.info().duration_s - 0.5).abs() < 1e-6);
        assert!((video.info().fps - 4.0).abs() < 1e-6);
        assert_eq!(video.frame_index_at(-1.0), 0);
        assert_eq!(video.frame_index_at(0.0), 0);
        assert_eq!(video.frame_index_at(0.24), 0);
        assert_eq!(video.frame_index_at(0.25), 1);
        assert_eq!(video.frame_index_at(99.0), 1);
        assert_eq!(video.sample_rgba(0.3).unwrap()[0..4], [0, 255, 0, 255]);
        let fit = video.thumbnail_fit(1, 2, 2).unwrap();
        assert_eq!((fit.width, fit.height), (2, 2));
        assert_eq!(fit.rgba8[0..4], [0, 255, 0, 255]);
        let fill = video.thumbnail_fill(0, 2, 3).unwrap();
        assert_eq!((fill.width, fill.height), (2, 3));
        assert_eq!(fill.rgba8.len(), 2 * 3 * 4);
        assert_eq!(fill.rgba8[0..4], [255, 0, 0, 255]);
        assert!(video.thumbnail_fit(9, 2, 2).is_none());
        assert!(video.thumbnail_fit(0, 0, 2).is_none());
    }
}
