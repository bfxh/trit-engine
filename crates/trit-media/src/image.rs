//! RGBA8 image container, strict PNG codec, resizing and thumbnails.

use std::fmt;
use std::io::Cursor;
use std::path::Path;

/// Largest allowed image dimension in pixels.
pub const MAX_IMAGE_DIMENSION: u32 = 4096;
/// Largest allowed decoded RGBA8 byte size (64 MiB).
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Error returned by image decoding, encoding, editing and library IO.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaError {
    /// Width or height is zero or exceeds [`MAX_IMAGE_DIMENSION`].
    InvalidDimensions(u32, u32),
    /// Pixel byte length does not match `width * height * 4`.
    InvalidLength {
        /// Expected byte length.
        expected: usize,
        /// Actual byte length.
        actual: usize,
    },
    /// Decoded or encoded image exceeds [`MAX_IMAGE_BYTES`].
    ImageTooLarge {
        /// Required byte count.
        bytes: usize,
        /// Maximum allowed byte count.
        limit: usize,
    },
    /// PNG decoding or encoding failed.
    Png(String),
    /// Filesystem operation failed.
    Io(String),
    /// Edit/effect parameter or operation is invalid.
    InvalidEdit(String),
    /// An asset id was not found in the library.
    AssetNotFound(String),
    /// A path or name was rejected by sanitization.
    InvalidName(String),
    /// JSON contract serialization or parsing failed.
    Json(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions(width, height) => {
                write!(formatter, "invalid image dimensions {width}x{height}")
            }
            Self::InvalidLength { expected, actual } => {
                write!(
                    formatter,
                    "invalid RGBA length: expected {expected}, got {actual}"
                )
            }
            Self::ImageTooLarge { bytes, limit } => {
                write!(formatter, "image needs {bytes} bytes, limit is {limit}")
            }
            Self::Png(message) => write!(formatter, "PNG error: {message}"),
            Self::Io(message) => write!(formatter, "IO error: {message}"),
            Self::InvalidEdit(message) => write!(formatter, "invalid edit: {message}"),
            Self::AssetNotFound(id) => write!(formatter, "asset not found: {id}"),
            Self::InvalidName(name) => write!(formatter, "invalid asset name: {name}"),
            Self::Json(message) => write!(formatter, "JSON contract error: {message}"),
        }
    }
}

impl std::error::Error for MediaError {}

/// Tightly packed RGBA8 image (`width * height * 4` bytes, row-major).
#[derive(Clone, PartialEq, Eq)]
pub struct RgbaImage {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// RGBA8 pixels in row-major order.
    pub pixels: Vec<u8>,
}

impl fmt::Debug for RgbaImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RgbaImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.pixels.len())
            .finish()
    }
}

impl RgbaImage {
    /// Creates an image from existing RGBA8 bytes, validating dimensions and
    /// length.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, MediaError> {
        let expected = checked_rgba_len(width, height)?;
        if pixels.len() != expected {
            return Err(MediaError::InvalidLength {
                expected,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Creates an image filled with one RGBA colour.
    pub fn filled(width: u32, height: u32, color: [u8; 4]) -> Result<Self, MediaError> {
        let expected = checked_rgba_len(width, height)?;
        let mut pixels = vec![0u8; expected];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            *chunk = color;
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Strict PNG decode into RGBA8 (palette, grayscale, 16-bit and tRNS are
    /// normalized; dimensions and decoded size are bounded).
    pub fn from_png(bytes: &[u8]) -> Result<Self, MediaError> {
        if bytes.is_empty() {
            return Err(MediaError::Png("empty input".to_owned()));
        }
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder
            .read_info()
            .map_err(|error| MediaError::Png(error.to_string()))?;
        let (width, height) = {
            let info = reader.info();
            (info.width, info.height)
        };
        let expected = checked_rgba_len(width, height)?;
        let (color, depth) = reader.output_color_type();
        if depth != png::BitDepth::Eight {
            return Err(MediaError::Png(format!(
                "unsupported PNG bit depth after normalization: {depth:?}"
            )));
        }
        let required = reader
            .output_buffer_size()
            .ok_or_else(|| MediaError::Png("PNG output buffer size overflow".to_owned()))?;
        if required > MAX_IMAGE_BYTES {
            return Err(MediaError::ImageTooLarge {
                bytes: required,
                limit: MAX_IMAGE_BYTES,
            });
        }
        let mut buffer = vec![0u8; required];
        let frame = reader
            .next_frame(&mut buffer)
            .map_err(|error| MediaError::Png(error.to_string()))?;
        if frame.width != width || frame.height != height {
            return Err(MediaError::Png(
                "decoded PNG frame dimensions changed".to_owned(),
            ));
        }
        buffer.truncate(frame.buffer_size());
        reader
            .finish()
            .map_err(|error| MediaError::Png(error.to_string()))?;

        let pixels = match color {
            png::ColorType::Rgba => buffer,
            png::ColorType::Rgb => {
                let mut out = Vec::with_capacity(expected);
                for chunk in buffer.as_chunks::<3>().0 {
                    out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity(expected);
                for &value in &buffer {
                    out.extend_from_slice(&[value, value, value, 255]);
                }
                out
            }
            png::ColorType::GrayscaleAlpha => {
                let mut out = Vec::with_capacity(expected);
                for chunk in buffer.as_chunks::<2>().0 {
                    out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
                }
                out
            }
            png::ColorType::Indexed => {
                return Err(MediaError::Png(
                    "indexed PNG was not expanded to RGBA".to_owned(),
                ));
            }
        };
        Self::new(width, height, pixels)
    }

    /// Reads and decodes a PNG file.
    pub fn from_png_file(path: impl AsRef<Path>) -> Result<Self, MediaError> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|error| io_error(path, &error))?;
        Self::from_png(&bytes)
    }

    /// Encodes the image as an RGBA8 PNG.
    pub fn to_png(&self) -> Result<Vec<u8>, MediaError> {
        checked_rgba_len(self.width, self.height)?;
        if self.pixels.len() != (self.width as usize) * (self.height as usize) * 4 {
            return Err(MediaError::InvalidLength {
                expected: (self.width as usize) * (self.height as usize) * 4,
                actual: self.pixels.len(),
            });
        }
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|error| MediaError::Png(error.to_string()))?;
            writer
                .write_image_data(&self.pixels)
                .map_err(|error| MediaError::Png(error.to_string()))?;
            writer
                .finish()
                .map_err(|error| MediaError::Png(error.to_string()))?;
        }
        Ok(out)
    }

    /// Writes the image as a PNG file, creating parent directories.
    pub fn save_png(&self, path: impl AsRef<Path>) -> Result<(), MediaError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| io_error(parent, &error))?;
            }
        }
        let bytes = self.to_png()?;
        std::fs::write(path, bytes).map_err(|error| io_error(path, &error))
    }

    /// Pixel at `(x, y)`; returns transparent black when out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let offset = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
            self.pixels[offset + 3],
        ]
    }

    /// Stable FNV-1a digest of dimensions and pixels.
    pub fn content_hash(&self) -> u64 {
        let mut state: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in self
            .width
            .to_le_bytes()
            .into_iter()
            .chain(self.height.to_le_bytes())
            .chain(self.pixels.iter().copied())
        {
            state ^= u64::from(byte);
            state = state.wrapping_mul(0x0000_0100_0000_01b3);
        }
        state
    }

    /// Bilinear resize to an exact `width` x `height` size.
    pub fn resize_bilinear(&self, width: u32, height: u32) -> Result<Self, MediaError> {
        let expected = checked_rgba_len(width, height)?;
        if width == self.width && height == self.height {
            return Ok(self.clone());
        }
        let mut pixels = vec![0u8; expected];
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidDimensions(self.width, self.height));
        }
        let scale_x = self.width as f32 / width as f32;
        let scale_y = self.height as f32 / height as f32;
        for y in 0..height {
            let sy = ((y as f32 + 0.5) * scale_y - 0.5).max(0.0);
            let y0 = (sy.floor() as u32).min(self.height - 1);
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = (sy - y0 as f32).clamp(0.0, 1.0);
            for x in 0..width {
                let sx = ((x as f32 + 0.5) * scale_x - 0.5).max(0.0);
                let x0 = (sx.floor() as u32).min(self.width - 1);
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = (sx - x0 as f32).clamp(0.0, 1.0);
                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);
                let dst = ((y * width + x) * 4) as usize;
                for channel in 0..4 {
                    let top = f32::from(p00[channel]) * (1.0 - fx) + f32::from(p10[channel]) * fx;
                    let bottom =
                        f32::from(p01[channel]) * (1.0 - fx) + f32::from(p11[channel]) * fx;
                    let value = top * (1.0 - fy) + bottom * fy;
                    pixels[dst + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Fits the image into `max_side` x `max_side` while keeping aspect ratio.
    /// Images already smaller than the limit are returned unchanged.
    pub fn thumbnail(&self, max_side: u32) -> Result<Self, MediaError> {
        if max_side == 0 {
            return Err(MediaError::InvalidDimensions(max_side, max_side));
        }
        let longest = self.width.max(self.height);
        if longest <= max_side {
            return Ok(self.clone());
        }
        let scale = max_side as f32 / longest as f32;
        let width = ((self.width as f32 * scale).round() as u32).clamp(1, max_side);
        let height = ((self.height as f32 * scale).round() as u32).clamp(1, max_side);
        self.resize_bilinear(width, height)
    }
}

fn checked_rgba_len(width: u32, height: u32) -> Result<usize, MediaError> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(MediaError::InvalidDimensions(width, height));
    }
    let pixels =
        u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or(MediaError::ImageTooLarge {
                bytes: usize::MAX,
                limit: MAX_IMAGE_BYTES,
            })?;
    let bytes = pixels
        .checked_mul(4)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(MediaError::ImageTooLarge {
            bytes: usize::MAX,
            limit: MAX_IMAGE_BYTES,
        })?;
    if bytes > MAX_IMAGE_BYTES {
        return Err(MediaError::ImageTooLarge {
            bytes,
            limit: MAX_IMAGE_BYTES,
        });
    }
    Ok(bytes)
}

fn io_error(path: &Path, error: &std::io::Error) -> MediaError {
    MediaError::Io(format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_preserves_pixels_and_dimensions() {
        let image = RgbaImage::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 255, 0,
            ],
        )
        .expect("valid image");
        let png = image.to_png().expect("encode");
        let decoded = RgbaImage::from_png(&png).expect("decode");
        assert_eq!(decoded, image);
    }

    #[test]
    fn png_decode_rejects_corrupt_and_empty_input() {
        assert!(matches!(RgbaImage::from_png(&[]), Err(MediaError::Png(_))));
        assert!(matches!(
            RgbaImage::from_png(&[1, 2, 3, 4]),
            Err(MediaError::Png(_))
        ));
    }

    #[test]
    fn image_validation_bounds_dimensions_and_length() {
        assert!(matches!(
            RgbaImage::new(0, 4, Vec::new()),
            Err(MediaError::InvalidDimensions(0, 4))
        ));
        assert!(matches!(
            RgbaImage::new(MAX_IMAGE_DIMENSION + 1, 1, Vec::new()),
            Err(MediaError::InvalidDimensions(_, _))
        ));
        assert!(matches!(
            RgbaImage::new(2, 2, vec![0; 8]),
            Err(MediaError::InvalidLength {
                expected: 16,
                actual: 8
            })
        ));
    }

    #[test]
    fn bilinear_resize_and_thumbnail_keep_aspect() {
        let image = RgbaImage::filled(8, 4, [10, 20, 30, 255]).expect("image");
        let resized = image.resize_bilinear(4, 2).expect("resize");
        assert_eq!((resized.width, resized.height), (4, 2));
        assert!(resized
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p == &[10, 20, 30, 255]));
        let thumb = image.thumbnail(4).expect("thumb");
        assert_eq!((thumb.width, thumb.height), (4, 2));
        assert_eq!(image.thumbnail(16).expect("no upscale"), image);
        assert!(matches!(
            image.thumbnail(0),
            Err(MediaError::InvalidDimensions(0, 0))
        ));
    }
}
