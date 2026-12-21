//! Lossless WebP (`VP8L`) encoding for 1-bit [`BitImage`] and 8-bit grayscale buffers.
//!
//! Powered by `image-webp` behind the optional `webp` crate feature so the core
//! library retains zero image codec dependencies under `--no-default-features`.

use std::fmt;

use image_webp::{ColorType, WebPEncoder};

use crate::bitmap::BitImage;

/// Errors returned when encoding lossless WebP images.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebpError {
    /// Image width or height is zero or overflows buffer sizing.
    InvalidDimensions {
        /// Supplied width in pixels.
        width: u32,
        /// Supplied height in pixels.
        height: u32,
    },
    /// Input grayscale slice length does not equal `width * height`.
    InvalidBufferLength {
        /// Expected byte count (`width * height`).
        expected: usize,
        /// Actual slice length supplied.
        actual: usize,
    },
    /// Underlying `image-webp` VP8L encoder error.
    Encode(String),
}

impl fmt::Display for WebpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid WebP dimensions {width}x{height}")
            }
            Self::InvalidBufferLength { expected, actual } => {
                write!(
                    f,
                    "invalid grayscale WebP buffer length: expected {expected} bytes, got {actual}"
                )
            }
            Self::Encode(msg) => write!(f, "lossless WebP encoding failed: {msg}"),
        }
    }
}

impl std::error::Error for WebpError {}

/// Encodes an 8-bit grayscale (`L8`) buffer into a lossless WebP (`VP8L`) container.
///
/// # Errors
///
/// Returns [`WebpError`] if dimensions are zero/overflow, `luma.len() != width * height`,
/// or `image-webp` rejects the input dimensions.
pub fn encode_luma_lossless_webp(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<u8>, WebpError> {
    if width == 0 || height == 0 {
        return Err(WebpError::InvalidDimensions { width, height });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or(WebpError::InvalidDimensions { width, height })?;
    if luma.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: luma.len() });
    }

    let mut out = Vec::new();
    let encoder = WebPEncoder::new(&mut out);
    encoder
        .encode(luma, width, height, ColorType::L8)
        .map_err(|err| WebpError::Encode(err.to_string()))?;
    Ok(out)
}

/// Encodes a 1-bit monochrome [`BitImage`] (`1` = black, `0` = white) into a
/// lossless WebP (`VP8L`) container.
///
/// # Errors
///
/// Returns [`WebpError`] if `bitmap` has zero dimensions or `image-webp` encoding fails.
pub fn encode_bitimage_lossless_webp(bitmap: &BitImage) -> Result<Vec<u8>, WebpError> {
    let width = bitmap.width();
    let height = bitmap.height();
    if width == 0 || height == 0 {
        return Err(WebpError::InvalidDimensions { width, height });
    }
    let w_usize = width as usize;
    let h_usize = height as usize;
    let total =
        w_usize.checked_mul(h_usize).ok_or(WebpError::InvalidDimensions { width, height })?;

    let mut luma = vec![255u8; total];
    let full_bytes = w_usize >> 3;
    let tail_bits = w_usize & 7;

    for (y, dst_row) in luma.chunks_exact_mut(w_usize).enumerate() {
        let Some(src_row) = bitmap.row(y as u32) else {
            continue;
        };
        let (dst_groups, dst_tail) = dst_row.as_chunks_mut::<8>();
        for (&b, group) in src_row.iter().take(full_bytes).zip(dst_groups.iter_mut()) {
            if b == 0 {
                // Already initialized to 255 (white).
            } else if b == 0xFF {
                *group = [0u8; 8];
            } else {
                *group = [
                    if (b & 0x80) != 0 { 0 } else { 255 },
                    if (b & 0x40) != 0 { 0 } else { 255 },
                    if (b & 0x20) != 0 { 0 } else { 255 },
                    if (b & 0x10) != 0 { 0 } else { 255 },
                    if (b & 0x08) != 0 { 0 } else { 255 },
                    if (b & 0x04) != 0 { 0 } else { 255 },
                    if (b & 0x02) != 0 { 0 } else { 255 },
                    if (b & 0x01) != 0 { 0 } else { 255 },
                ];
            }
        }
        if tail_bits > 0
            && let Some(&b) = src_row.get(full_bytes)
        {
            for (bit, slot) in dst_tail.iter_mut().take(tail_bits).enumerate() {
                if (b & (0x80u8 >> bit)) != 0 {
                    *slot = 0;
                }
            }
        }
    }

    encode_luma_lossless_webp(&luma, width, height)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image_webp::WebPDecoder;

    use super::*;

    #[test]
    fn bitimage_lossless_webp_roundtrips_bit_exact() -> Result<(), Box<dyn std::error::Error>> {
        // Non-byte-aligned width (29x19) exercises tail bits and VP8L palette compression.
        let (w, h) = (29u32, 19u32);
        let mut img = BitImage::try_new(w, h)?;
        for y in 0..h {
            for x in 0..w {
                if (x + y) % 3 == 0 || (x == 28 && y == 18) {
                    img.set_pixel(x, y, 1);
                }
            }
        }

        let webp = encode_bitimage_lossless_webp(&img)?;
        assert!(webp.starts_with(b"RIFF"));
        assert_eq!(webp.get(8..16), Some(&b"WEBPVP8L"[..]));

        let mut decoder = WebPDecoder::new(Cursor::new(&webp))?;
        assert_eq!(decoder.dimensions(), (w, h));
        let bpp = if decoder.has_alpha() { 4usize } else { 3usize };
        let mut decoded = vec![0u8; (w as usize) * (h as usize) * bpp];
        decoder.read_image(&mut decoded)?;

        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) as usize) * bpp;
                let expected = if img.pixel(x, y) != 0 { 0u8 } else { 255u8 };
                assert_eq!(decoded.get(off).copied(), Some(expected));
                assert_eq!(decoded.get(off + 1).copied(), Some(expected));
                assert_eq!(decoded.get(off + 2).copied(), Some(expected));
            }
        }
        Ok(())
    }

    #[test]
    fn grayscale_lossless_webp_roundtrips_bit_exact() -> Result<(), Box<dyn std::error::Error>> {
        let (w, h) = (23u32, 17u32);
        let luma: Vec<u8> = (0..(w * h)).map(|i| ((i * 29 + 7) % 256) as u8).collect();

        let webp = encode_luma_lossless_webp(&luma, w, h)?;
        assert!(webp.starts_with(b"RIFF"));
        assert_eq!(webp.get(8..16), Some(&b"WEBPVP8L"[..]));

        let mut decoder = WebPDecoder::new(Cursor::new(&webp))?;
        assert_eq!(decoder.dimensions(), (w, h));
        let bpp = if decoder.has_alpha() { 4usize } else { 3usize };
        let mut decoded = vec![0u8; (w as usize) * (h as usize) * bpp];
        decoder.read_image(&mut decoded)?;

        for (idx, &expected) in luma.iter().enumerate() {
            let off = idx * bpp;
            assert_eq!(decoded.get(off).copied(), Some(expected));
            assert_eq!(decoded.get(off + 1).copied(), Some(expected));
            assert_eq!(decoded.get(off + 2).copied(), Some(expected));
        }
        Ok(())
    }

    #[test]
    fn validates_dimensions_and_buffer_lengths() {
        assert!(matches!(
            encode_luma_lossless_webp(&[], 0, 10),
            Err(WebpError::InvalidDimensions { width: 0, height: 10 })
        ));
        assert!(matches!(
            encode_luma_lossless_webp(&[0u8; 5], 4, 4),
            Err(WebpError::InvalidBufferLength { expected: 16, actual: 5 })
        ));
    }
}
