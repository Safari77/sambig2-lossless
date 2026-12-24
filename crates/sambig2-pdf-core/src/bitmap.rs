//! Packed MSB-first 1-bit bi-level image representation and PBM (P4) I/O.
//!
//! Pixel polarity follows ITU-T T.88 (JBIG2) and Netpbm PBM conventions:
//! - `1` (`true`) represents foreground (black).
//! - `0` (`false`) represents background (white).
//!
//! Padding bits beyond `width` in the final byte of each row are always kept
//! cleared to `0` so byte-wise comparisons, pixel counts, and XOR/OR/AND
//! operations are exact without extra tail masking.

use std::fmt;

/// Errors returned when constructing or parsing a [`BitImage`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BitmapError {
    /// Image dimensions overflow buffer size arithmetic.
    DimensionsOverflow {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
    },
    /// Supplied packed byte buffer has an unexpected length.
    InvalidBufferLength {
        /// Expected byte length (`stride * height`).
        expected: usize,
        /// Actual byte length supplied.
        actual: usize,
    },
    /// Input does not begin with the binary PBM (`P4`) magic header.
    InvalidPbmMagic,
    /// PBM header is malformed or truncated.
    InvalidPbmHeader,
    /// PBM pixel payload is shorter than required by its declared dimensions.
    TruncatedPbmData {
        /// Minimum bytes required.
        expected: usize,
        /// Bytes available after the header.
        actual: usize,
    },
}

impl fmt::Display for BitmapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionsOverflow { width, height } => {
                write!(f, "bitmap dimensions {width}x{height} overflow memory size")
            }
            Self::InvalidBufferLength { expected, actual } => {
                write!(f, "invalid packed bitmap length: expected {expected} bytes, got {actual}")
            }
            Self::InvalidPbmMagic => f.write_str("invalid PBM magic: expected binary P4 header"),
            Self::InvalidPbmHeader => f.write_str("malformed or truncated PBM header"),
            Self::TruncatedPbmData { expected, actual } => {
                write!(f, "truncated PBM data: expected {expected} bytes, got {actual}")
            }
        }
    }
}

impl std::error::Error for BitmapError {}

/// Axis-aligned pixel bounding box inside a [`BitImage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    /// Leftmost column (`x >= 0`).
    pub x: u32,
    /// Topmost row (`y >= 0`).
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Rect {
    /// Creates a new rectangle.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    /// Returns the exclusive right coordinate, saturating on overflow.
    #[must_use]
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Returns the exclusive bottom coordinate, saturating on overflow.
    #[must_use]
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }
}

/// Bitwise combination operator used when blitting one [`BitImage`] onto another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlitOp {
    /// Logical OR (`dst |= src`).
    Or,
    /// Logical XOR (`dst ^= src`).
    Xor,
    /// Logical AND (`dst &= src`).
    And,
    /// Logical AND-NOT (`dst &= !src`), clearing foreground pixels covered by `src`.
    AndNot,
}

/// Packed MSB-first 1-bit bi-level image (`1` = black/foreground, `0` = white/background).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BitImage {
    width: u32,
    height: u32,
    stride: usize,
    data: Vec<u8>,
}

impl BitImage {
    /// Computes the row stride in bytes for `width` pixels (`ceil(width / 8)`).
    #[inline]
    #[must_use]
    pub fn stride_for_width(width: u32) -> usize {
        (width as usize).div_ceil(8)
    }

    /// Returns the mask of valid MSB bits in the final byte of each row.
    #[inline]
    #[must_use]
    const fn tail_mask(width: u32) -> u8 {
        let rem = width % 8;
        if rem == 0 { 0xFF } else { 0xFFu8.wrapping_shl(8 - rem) }
    }

    /// Creates a blank (all-white, bit `0`) bitmap of size `width x height`.
    ///
    /// # Errors
    ///
    /// Returns [`BitmapError::DimensionsOverflow`] if `stride * height` overflows `usize`.
    pub fn try_new(width: u32, height: u32) -> Result<Self, BitmapError> {
        let stride = Self::stride_for_width(width);
        let len = stride
            .checked_mul(height as usize)
            .ok_or(BitmapError::DimensionsOverflow { width, height })?;
        Ok(Self { width, height, stride, data: vec![0u8; len] })
    }

    /// Creates a blank (all-white, bit `0`) bitmap of size `width x height`.
    ///
    /// Prefer [`Self::try_new`] when dimensions come from untrusted input.
    ///
    /// # Errors
    ///
    /// Returns [`BitmapError::DimensionsOverflow`] on allocation size overflow.
    pub fn new(width: u32, height: u32) -> Result<Self, BitmapError> {
        Self::try_new(width, height)
    }

    /// Creates a solid foreground (all-black, bit `1`) bitmap with cleared tail padding bits.
    ///
    /// # Errors
    ///
    /// Returns [`BitmapError::DimensionsOverflow`] if `stride * height` overflows `usize`.
    pub fn new_filled(width: u32, height: u32) -> Result<Self, BitmapError> {
        let stride = Self::stride_for_width(width);
        let len = stride
            .checked_mul(height as usize)
            .ok_or(BitmapError::DimensionsOverflow { width, height })?;
        let mut img = Self { width, height, stride, data: vec![0xFFu8; len] };
        img.clear_padding_bits();
        Ok(img)
    }

    /// Wraps an owned packed MSB-first byte buffer, clearing unused tail padding bits.
    ///
    /// # Errors
    ///
    /// Returns [`BitmapError::DimensionsOverflow`] if `stride * height` overflows `usize`,
    /// or [`BitmapError::InvalidBufferLength`] if `data.len() != stride * height`.
    pub fn from_packed_bytes(
        width: u32,
        height: u32,
        mut data: Vec<u8>,
    ) -> Result<Self, BitmapError> {
        let stride = Self::stride_for_width(width);
        let expected = stride
            .checked_mul(height as usize)
            .ok_or(BitmapError::DimensionsOverflow { width, height })?;
        if data.len() != expected {
            return Err(BitmapError::InvalidBufferLength { expected, actual: data.len() });
        }
        let mut img = Self { width, height, stride, data: Vec::new() };
        std::mem::swap(&mut img.data, &mut data);
        img.clear_padding_bits();
        Ok(img)
    }

    /// Clears unused trailing bits in the last byte of every row.
    #[inline]
    pub fn clear_padding_bits(&mut self) {
        if self.stride == 0 || self.width.is_multiple_of(8) {
            return;
        }
        let mask = Self::tail_mask(self.width);
        for row in self.data.chunks_exact_mut(self.stride) {
            if let Some(last) = row.last_mut() {
                *last &= mask;
            }
        }
    }

    /// Returns the image width in pixels.
    #[inline]
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the image height in pixels.
    #[inline]
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns the row stride in bytes (`ceil(width / 8)`).
    #[inline]
    #[must_use]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Returns `true` if either dimension is zero.
    #[inline]
    #[must_use]
    pub const fn is_empty_dimensions(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the underlying packed MSB-first bytes.
    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Returns the packed byte slice for row `y`, or `None` if `y >= height`.
    #[inline]
    #[must_use]
    pub fn row(&self, y: u32) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        let start = (y as usize) * self.stride;
        self.data.get(start..start + self.stride)
    }

    /// Returns the mutable packed byte slice for row `y`, or `None` if `y >= height`.
    ///
    /// Callers inside this crate must preserve zeroed trailing padding bits beyond `width`.
    #[inline]
    pub(crate) fn row_mut(&mut self, y: u32) -> Option<&mut [u8]> {
        if y >= self.height {
            return None;
        }
        let start = (y as usize) * self.stride;
        self.data.get_mut(start..start + self.stride)
    }

    /// Invokes `f` with the mutable packed byte slice for row `y` and clears any unused
    /// trailing padding bits in that row's final byte before returning.
    ///
    /// Returns `None` if `y >= height`.
    #[inline]
    pub fn with_row_mut<R>(&mut self, y: u32, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        if y >= self.height {
            return None;
        }
        let start = (y as usize) * self.stride;
        let row = self.data.get_mut(start..start + self.stride)?;
        let result = f(row);
        if self.stride > 0
            && !self.width.is_multiple_of(8)
            && let Some(last) = row.last_mut()
        {
            *last &= Self::tail_mask(self.width);
        }
        Some(result)
    }

    /// Returns the pixel at `(x, y)` as `0` or `1`.
    ///
    /// Coordinates outside `[0, width) x [0, height)` return `0` per ITU-T T.88.
    #[inline]
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        let idx = (y as usize) * self.stride + ((x as usize) >> 3);
        let shift = 7 - (x & 7);
        self.data.get(idx).map_or(0, |&b| (b >> shift) & 1)
    }

    /// Returns the pixel at signed coordinates `(x, y)` as `0` or `1`.
    ///
    /// Out-of-bounds or negative coordinates return `0` per ITU-T T.88.
    #[inline]
    #[must_use]
    pub fn pixel_signed(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 {
            return 0;
        }
        self.pixel(x.cast_unsigned(), y.cast_unsigned())
    }

    /// Sets the pixel at `(x, y)` to foreground (`value != 0`) or background (`0`).
    ///
    /// Out-of-bounds writes are ignored.
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, value: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize) * self.stride + ((x as usize) >> 3);
        let bit = 0x80u8 >> (x & 7);
        if let Some(byte) = self.data.get_mut(idx) {
            if value != 0 {
                *byte |= bit;
            } else {
                *byte &= !bit;
            }
        }
    }

    /// Counts the total number of foreground (`1`) pixels in the bitmap.
    #[must_use]
    pub fn count_ones(&self) -> u64 {
        let (chunks, rem) = self.data.as_chunks::<8>();
        let mut total = 0u64;
        for &arr in chunks {
            total += u64::from(u64::from_ne_bytes(arr).count_ones());
        }
        for &b in rem {
            total += u64::from(b.count_ones());
        }
        total
    }

    /// Returns `true` if every pixel in the bitmap is `0` (background/white).
    #[must_use]
    pub fn is_all_zero(&self) -> bool {
        let (chunks, rem) = self.data.as_chunks::<8>();
        for &arr in chunks {
            if u64::from_ne_bytes(arr) != 0 {
                return false;
            }
        }
        rem.iter().all(|&b| b == 0)
    }

    /// Returns `true` if this image has identical dimensions and zero differing pixels.
    #[must_use]
    pub fn is_identical(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.data == other.data
    }

    /// Counts differing pixels against `other` when dimensions match, or returns `None`.
    #[must_use]
    pub fn hamming_distance(&self, other: &Self) -> Option<u64> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        Some(
            self.data
                .iter()
                .zip(other.data.iter())
                .map(|(&a, &b)| u64::from((a ^ b).count_ones()))
                .sum(),
        )
    }

    /// Returns a new bitmap holding `self ^ other` when dimensions match.
    #[must_use]
    pub fn xor_with(&self, other: &Self) -> Option<Self> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let data = self.data.iter().zip(other.data.iter()).map(|(&a, &b)| a ^ b).collect();
        Some(Self { width: self.width, height: self.height, stride: self.stride, data })
    }

    /// Returns a new bitmap holding `self & !other` when dimensions match.
    #[must_use]
    pub fn subtract(&self, other: &Self) -> Option<Self> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let data = self.data.iter().zip(other.data.iter()).map(|(&a, &b)| a & !b).collect();
        Some(Self { width: self.width, height: self.height, stride: self.stride, data })
    }

    /// Returns `true` if `self` is a subset of `other` (every `1` in `self` is `1` in `other`).
    #[must_use]
    pub fn is_subset_of(&self, other: &Self) -> bool {
        if self.width != other.width || self.height != other.height {
            return false;
        }
        let (a_chunks, a_rem) = self.data.as_chunks::<8>();
        let (b_chunks, b_rem) = other.data.as_chunks::<8>();
        for (&aa, &ba) in a_chunks.iter().zip(b_chunks.iter()) {
            if (u64::from_ne_bytes(aa) & !u64::from_ne_bytes(ba)) != 0 {
                return false;
            }
        }
        a_rem.iter().zip(b_rem.iter()).all(|(&a, &b)| (a & !b) == 0)
    }

    /// Inverts all pixels in place (`0 <-> 1`), preserving cleared row-padding bits.
    pub fn invert(&mut self) {
        for byte in &mut self.data {
            *byte = !*byte;
        }
        self.clear_padding_bits();
    }

    /// Computes the tightest bounding box enclosing all foreground (`1`) pixels.
    ///
    /// Returns `None` if the bitmap is completely blank.
    #[must_use]
    pub fn bounding_box(&self) -> Option<Rect> {
        if self.stride == 0 || self.height == 0 {
            return None;
        }
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        let mut min_x = u32::MAX;
        let mut max_x = 0u32;

        for (row_idx, row) in self.data.chunks_exact(self.stride).enumerate() {
            let mut row_has_ink = false;
            let mut base_x = 0u32;
            let (chunks, rem) = row.as_chunks::<8>();
            for &arr in chunks {
                let word = u64::from_be_bytes(arr);
                if word != 0 {
                    let first_bit = base_x + word.leading_zeros();
                    let last_bit = base_x + 63 - word.trailing_zeros();
                    if first_bit < min_x {
                        min_x = first_bit;
                    }
                    if last_bit > max_x {
                        max_x = last_bit;
                    }
                    row_has_ink = true;
                }
                base_x += 64;
            }
            for &byte in rem {
                if byte != 0 {
                    let first_bit = base_x + byte.leading_zeros();
                    let last_bit = base_x + 7 - byte.trailing_zeros();
                    if first_bit < min_x {
                        min_x = first_bit;
                    }
                    if last_bit > max_x {
                        max_x = last_bit;
                    }
                    row_has_ink = true;
                }
                base_x += 8;
            }
            if row_has_ink {
                let y = row_idx as u32;
                if min_y == u32::MAX {
                    min_y = y;
                }
                max_y = y;
            }
        }

        if min_y == u32::MAX {
            None
        } else {
            Some(Rect::new(min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
        }
    }

    /// Extracts the sub-rectangle `rect` into a tightly packed [`BitImage`].
    ///
    /// Pixels of `rect` falling outside `self` are filled with `0`.
    #[must_use]
    pub fn crop(&self, rect: Rect) -> Self {
        let Ok(mut out) = Self::try_new(rect.width, rect.height) else {
            return Self { width: 0, height: 0, stride: 0, data: Vec::new() };
        };
        if rect.width == 0 || rect.height == 0 || self.width == 0 || self.height == 0 {
            return out;
        }
        let bit_shift = (rect.x & 7) as u8;
        let src_byte_start = (rect.x >> 3) as usize;
        let max_y = rect.height.min(self.height.saturating_sub(rect.y));
        let copy_cols = rect.width.min(self.width.saturating_sub(rect.x));
        if copy_cols == 0 || max_y == 0 {
            return out;
        }
        let copy_bytes = Self::stride_for_width(copy_cols);

        for dy in 0..max_y {
            let Some(src_row) = self.row(rect.y + dy) else {
                continue;
            };
            let Some(dst_row) = out.row_mut(dy) else {
                continue;
            };
            if bit_shift == 0 {
                if let (Some(src_slice), Some(dst_slice)) = (
                    src_row.get(src_byte_start..src_byte_start + copy_bytes),
                    dst_row.get_mut(..copy_bytes),
                ) {
                    dst_slice.copy_from_slice(src_slice);
                }
            } else {
                let inv_shift = 8 - bit_shift;
                for (bx, dst_byte) in dst_row.iter_mut().take(copy_bytes).enumerate() {
                    let si = src_byte_start + bx;
                    let hi = src_row.get(si).copied().unwrap_or(0) << bit_shift;
                    let lo = src_row.get(si + 1).copied().unwrap_or(0) >> inv_shift;
                    *dst_byte = hi | lo;
                }
            }
            if !copy_cols.is_multiple_of(8)
                && let Some(last) = dst_row.get_mut(copy_bytes - 1)
            {
                *last &= Self::tail_mask(copy_cols);
            }
        }
        out.clear_padding_bits();
        out
    }

    /// Trims surrounding background borders and returns `(origin_x, origin_y, trimmed)`.
    ///
    /// Returns `None` if the image has no foreground pixels.
    #[must_use]
    pub fn trim(&self) -> Option<(u32, u32, Self)> {
        let bbox = self.bounding_box()?;
        Some((bbox.x, bbox.y, self.crop(bbox)))
    }

    /// Blits `src` onto `self` at signed top-left offset `(dx, dy)` using `op`.
    ///
    /// Pixels falling outside `self` are clipped cleanly.
    pub fn blit(&mut self, src: &Self, dx: i32, dy: i32, op: BlitOp) {
        if src.width == 0 || src.height == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let dst_w = i64::from(self.width);
        let dst_h = i64::from(self.height);
        let src_w = i64::from(src.width);
        let src_h = i64::from(src.height);
        let dx64 = i64::from(dx);
        let dy64 = i64::from(dy);

        let x0 = dx64.max(0);
        let y0 = dy64.max(0);
        let x1 = (dx64 + src_w).min(dst_w);
        let y1 = (dy64 + src_h).min(dst_h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let start_dx = x0 as u32;
        let start_dy = y0 as u32;
        let start_sx = (x0 - dx64) as u32;
        let start_sy = (y0 - dy64) as u32;
        let span_w = (x1 - x0) as u32;
        let span_h = (y1 - y0) as u32;

        // Fast path for unclipped OR blits (the hot path in simulate_text_region):
        // src padding bits are already 0 and start_dx + src.width <= self.width guarantees
        // destination padding bits are never modified.
        if matches!(op, BlitOp::Or) && start_sx == 0 && span_w == src.width {
            let d_off = (start_dx >> 3) as usize;
            let shift = start_dx & 7;
            let src_stride = src.stride;
            let dst_stride = self.stride;
            let src_start = (start_sy as usize) * src_stride;
            let dst_start = (start_dy as usize) * dst_stride;
            let rows = span_h as usize;
            if let (Some(src_slice), Some(dst_slice)) = (
                src.data.get(src_start..src_start + rows * src_stride),
                self.data.get_mut(dst_start..dst_start + rows * dst_stride),
            ) {
                if shift == 0 {
                    for (src_row, dst_row) in src_slice
                        .chunks_exact(src_stride)
                        .zip(dst_slice.chunks_exact_mut(dst_stride))
                    {
                        if let Some(d_bytes) = dst_row.get_mut(d_off..d_off + src_stride) {
                            for (d, &s) in d_bytes.iter_mut().zip(src_row.iter()) {
                                *d |= s;
                            }
                        }
                    }
                } else {
                    let inv = 8 - shift;
                    for (src_row, dst_row) in src_slice
                        .chunks_exact(src_stride)
                        .zip(dst_slice.chunks_exact_mut(dst_stride))
                    {
                        for (bi, &s) in src_row.iter().enumerate() {
                            if s != 0 {
                                let di = d_off + bi;
                                if let Some(d) = dst_row.get_mut(di) {
                                    *d |= s >> shift;
                                }
                                let lo = s << inv;
                                if lo != 0
                                    && let Some(d) = dst_row.get_mut(di + 1)
                                {
                                    *d |= lo;
                                }
                            }
                        }
                    }
                }
            }
            return;
        }

        // Fast byte-aligned path when source and destination bit offsets match and full span aligns.
        if (start_dx & 7) == 0 && (start_sx & 7) == 0 {
            let full_bytes = (span_w >> 3) as usize;
            let tail_bits = span_w & 7;
            let tail_mask = if tail_bits == 0 { 0 } else { 0xFFu8.wrapping_shl(8 - tail_bits) };
            let d_off = (start_dx >> 3) as usize;
            let s_off = (start_sx >> 3) as usize;
            for row in 0..span_h {
                let Some(src_row) = src.row(start_sy + row) else {
                    continue;
                };
                let Some(dst_row) = self.row_mut(start_dy + row) else {
                    continue;
                };
                if let (Some(s_bytes), Some(d_bytes)) = (
                    src_row.get(s_off..s_off + full_bytes),
                    dst_row.get_mut(d_off..d_off + full_bytes),
                ) {
                    for (d, &s) in d_bytes.iter_mut().zip(s_bytes.iter()) {
                        *d = apply_blit_byte(*d, s, op);
                    }
                }
                if tail_mask != 0
                    && let (Some(&s), Some(d)) =
                        (src_row.get(s_off + full_bytes), dst_row.get_mut(d_off + full_bytes))
                {
                    let combined = apply_blit_byte(*d, s, op);
                    *d = (*d & !tail_mask) | (combined & tail_mask);
                }
            }
            self.clear_padding_bits();
            return;
        }

        // General shifted-byte path for arbitrary sub-byte alignments.
        let src_bit_off = (start_sx & 7) as u8;
        let src_byte_base = (start_sx >> 3) as usize;
        let dst_bit_off = (start_dx & 7) as u8;
        let dst_byte_base = (start_dx >> 3) as usize;
        let total_src_bytes = Self::stride_for_width(span_w);

        for row in 0..span_h {
            let Some(src_row) = src.row(start_sy + row) else {
                continue;
            };
            let Some(dst_row) = self.row_mut(start_dy + row) else {
                continue;
            };
            for bi in 0..total_src_bytes {
                let remaining = span_w - (bi as u32) * 8;
                let valid_mask =
                    if remaining >= 8 { 0xFF } else { 0xFFu8.wrapping_shl(8 - remaining) };
                let si = src_byte_base + bi;
                let aligned_s = if src_bit_off == 0 {
                    src_row.get(si).copied().unwrap_or(0)
                } else {
                    let hi = src_row.get(si).copied().unwrap_or(0) << src_bit_off;
                    let lo = src_row.get(si + 1).copied().unwrap_or(0) >> (8 - src_bit_off);
                    hi | lo
                };

                let di = dst_byte_base + bi;
                if dst_bit_off == 0 {
                    if let Some(d) = dst_row.get_mut(di) {
                        let combined = apply_blit_byte(*d, aligned_s, op);
                        *d = (*d & !valid_mask) | (combined & valid_mask);
                    }
                } else {
                    let hi_mask = valid_mask >> dst_bit_off;
                    let hi_val = aligned_s >> dst_bit_off;
                    if hi_mask != 0
                        && let Some(d) = dst_row.get_mut(di)
                    {
                        let combined = apply_blit_byte(*d, hi_val, op);
                        *d = (*d & !hi_mask) | (combined & hi_mask);
                    }
                    let lo_shift = 8 - dst_bit_off;
                    let lo_mask = valid_mask.wrapping_shl(u32::from(lo_shift));
                    let lo_val = aligned_s.wrapping_shl(u32::from(lo_shift));
                    if lo_mask != 0
                        && let Some(d) = dst_row.get_mut(di + 1)
                    {
                        let combined = apply_blit_byte(*d, lo_val, op);
                        *d = (*d & !lo_mask) | (combined & lo_mask);
                    }
                }
            }
        }
        self.clear_padding_bits();
    }

    /// Computes shifted XOR Hamming distance when placing `other` over `self` with offset `(dx, dy)`.
    ///
    /// Pixels outside either bitmap are treated as `0`, so non-overlapping foreground
    /// pixels from both images count as mismatches. Stops early once `distance > limit`.
    #[must_use]
    pub fn shifted_xor_distance_bounded(&self, other: &Self, dx: i32, dy: i32, limit: u64) -> u64 {
        if self.stride > 0 && other.stride > 0 {
            if self.stride <= 4 && other.stride <= 4 && (-16..=16).contains(&dx) {
                return self.shifted_xor_small_u64(other, dx, dy, limit);
            }
            if self.stride <= 8 && other.stride <= 8 && (-32..=32).contains(&dx) {
                return self.shifted_xor_medium_u128(other, dx, dy, limit);
            }
        }

        let min_y = 0.min(dy);
        let max_y = (self.height as i32).max(dy.saturating_add(other.height as i32));
        let mut dist = 0u64;

        for y in min_y..max_y {
            let sy_valid = y >= 0 && (y as u32) < self.height;
            let oy = y - dy;
            let oy_valid = oy >= 0 && (oy as u32) < other.height;

            if !sy_valid && oy_valid {
                if let Some(orow) = other.row(oy as u32) {
                    for &b in orow {
                        dist += u64::from(b.count_ones());
                    }
                }
            } else if sy_valid && !oy_valid {
                if let Some(srow) = self.row(y as u32) {
                    for &b in srow {
                        dist += u64::from(b.count_ones());
                    }
                }
            } else if sy_valid
                && oy_valid
                && let (Some(srow), Some(orow)) = (self.row(y as u32), other.row(oy as u32))
            {
                if dx == 0 && self.stride == other.stride {
                    for (&a, &b) in srow.iter().zip(orow.iter()) {
                        dist += u64::from((a ^ b).count_ones());
                    }
                } else {
                    dist += shifted_row_xor(srow, orow, dx);
                }
            }
            if dist > limit {
                return dist;
            }
        }
        dist
    }

    #[inline]
    fn shifted_xor_small_u64(&self, other: &Self, dx: i32, dy: i32, limit: u64) -> u64 {
        let sh = self.height as i32;
        let oh = other.height as i32;
        let s_stride = self.stride;
        let o_stride = other.stride;
        let shift = (16 - dx) as u32;
        let mut dist = 0u64;

        // Top non-overlapping rows.
        if dy < 0 {
            let top_end = (-dy).min(oh) as usize;
            let mut off = 0usize;
            for _ in 0..top_end {
                dist += u64::from(load_row_u32_at(&other.data, off, o_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += o_stride;
            }
        } else if dy > 0 {
            let top_end = dy.min(sh) as usize;
            let mut off = 0usize;
            for _ in 0..top_end {
                dist += u64::from(load_row_u32_at(&self.data, off, s_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += s_stride;
            }
        }

        // Overlapping rows.
        let y_start = 0.max(dy);
        let y_end = sh.min(dy.saturating_add(oh));
        if y_start < y_end {
            let count = (y_end - y_start) as usize;
            let mut s_off = (y_start as usize) * s_stride;
            let mut o_off = ((y_start - dy) as usize) * o_stride;
            match (s_stride, o_stride) {
                (1, 1) => {
                    for _ in 0..count {
                        let a = u64::from(self.data.get(s_off).copied().unwrap_or(0)) << 40;
                        let b =
                            u64::from(other.data.get(o_off).copied().unwrap_or(0)) << (shift + 24);
                        dist += u64::from((a ^ b).count_ones());
                        if dist > limit {
                            return dist;
                        }
                        s_off += 1;
                        o_off += 1;
                    }
                }
                (2, 2) => {
                    for _ in 0..count {
                        let a = u64::from(load_u16_be(&self.data, s_off)) << 32;
                        let b = u64::from(load_u16_be(&other.data, o_off)) << (shift + 16);
                        dist += u64::from((a ^ b).count_ones());
                        if dist > limit {
                            return dist;
                        }
                        s_off += 2;
                        o_off += 2;
                    }
                }
                _ => {
                    for _ in 0..count {
                        let a = u64::from(load_row_u32_at(&self.data, s_off, s_stride)) << 16;
                        let b = u64::from(load_row_u32_at(&other.data, o_off, o_stride)) << shift;
                        dist += u64::from((a ^ b).count_ones());
                        if dist > limit {
                            return dist;
                        }
                        s_off += s_stride;
                        o_off += o_stride;
                    }
                }
            }
        }

        // Bottom non-overlapping rows.
        let o_end_y = dy.saturating_add(oh);
        if o_end_y > sh {
            let bot_o_start = 0.max(sh - dy) as usize;
            let bot_rows = (oh as usize).saturating_sub(bot_o_start);
            let mut off = bot_o_start * o_stride;
            for _ in 0..bot_rows {
                dist += u64::from(load_row_u32_at(&other.data, off, o_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += o_stride;
            }
        } else if sh > o_end_y {
            let bot_s_start = 0.max(o_end_y) as usize;
            let bot_rows = (sh as usize).saturating_sub(bot_s_start);
            let mut off = bot_s_start * s_stride;
            for _ in 0..bot_rows {
                dist += u64::from(load_row_u32_at(&self.data, off, s_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += s_stride;
            }
        }

        dist
    }

    #[inline]
    fn shifted_xor_medium_u128(&self, other: &Self, dx: i32, dy: i32, limit: u64) -> u64 {
        let sh = self.height as i32;
        let oh = other.height as i32;
        let s_stride = self.stride;
        let o_stride = other.stride;
        let shift = (32 - dx) as u32;
        let mut dist = 0u64;

        if dy < 0 {
            let top_end = (-dy).min(oh) as usize;
            let mut off = 0usize;
            for _ in 0..top_end {
                dist += u64::from(load_row_u64_at(&other.data, off, o_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += o_stride;
            }
        } else if dy > 0 {
            let top_end = dy.min(sh) as usize;
            let mut off = 0usize;
            for _ in 0..top_end {
                dist += u64::from(load_row_u64_at(&self.data, off, s_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += s_stride;
            }
        }

        let y_start = 0.max(dy);
        let y_end = sh.min(dy.saturating_add(oh));
        if y_start < y_end {
            let count = (y_end - y_start) as usize;
            let mut s_off = (y_start as usize) * s_stride;
            let mut o_off = ((y_start - dy) as usize) * o_stride;
            for _ in 0..count {
                let a = u128::from(load_row_u64_at(&self.data, s_off, s_stride)) << 32;
                let b = u128::from(load_row_u64_at(&other.data, o_off, o_stride)) << shift;
                dist += u64::from((a ^ b).count_ones());
                if dist > limit {
                    return dist;
                }
                s_off += s_stride;
                o_off += o_stride;
            }
        }

        let o_end_y = dy.saturating_add(oh);
        if o_end_y > sh {
            let bot_o_start = 0.max(sh - dy) as usize;
            let bot_rows = (oh as usize).saturating_sub(bot_o_start);
            let mut off = bot_o_start * o_stride;
            for _ in 0..bot_rows {
                dist += u64::from(load_row_u64_at(&other.data, off, o_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += o_stride;
            }
        } else if sh > o_end_y {
            let bot_s_start = 0.max(o_end_y) as usize;
            let bot_rows = (sh as usize).saturating_sub(bot_s_start);
            let mut off = bot_s_start * s_stride;
            for _ in 0..bot_rows {
                dist += u64::from(load_row_u64_at(&self.data, off, s_stride).count_ones());
                if dist > limit {
                    return dist;
                }
                off += s_stride;
            }
        }

        dist
    }

    /// Parses a binary Netpbm PBM (`P4`) image (`1` = black, `0` = white).
    ///
    /// # Errors
    ///
    /// Returns [`BitmapError::InvalidPbmMagic`], [`BitmapError::InvalidPbmHeader`],
    /// [`BitmapError::DimensionsOverflow`], or [`BitmapError::TruncatedPbmData`].
    pub fn from_pbm(input: &[u8]) -> Result<Self, BitmapError> {
        let mut cursor = 0usize;
        let magic = read_pbm_token(input, &mut cursor).ok_or(BitmapError::InvalidPbmMagic)?;
        if magic != b"P4" {
            return Err(BitmapError::InvalidPbmMagic);
        }
        let w_tok = read_pbm_token(input, &mut cursor).ok_or(BitmapError::InvalidPbmHeader)?;
        let h_tok = read_pbm_token(input, &mut cursor).ok_or(BitmapError::InvalidPbmHeader)?;
        let width = parse_ascii_u32(w_tok).ok_or(BitmapError::InvalidPbmHeader)?;
        let height = parse_ascii_u32(h_tok).ok_or(BitmapError::InvalidPbmHeader)?;

        // Exactly one whitespace byte separates the height token from raw pixel bytes.
        let sep = *input.get(cursor).ok_or(BitmapError::InvalidPbmHeader)?;
        if !sep.is_ascii_whitespace() {
            return Err(BitmapError::InvalidPbmHeader);
        }
        cursor += 1;

        let stride = Self::stride_for_width(width);
        let expected = stride
            .checked_mul(height as usize)
            .ok_or(BitmapError::DimensionsOverflow { width, height })?;
        let payload = input.get(cursor..).unwrap_or(&[]);
        if payload.len() < expected {
            return Err(BitmapError::TruncatedPbmData { expected, actual: payload.len() });
        }
        let pixels = payload
            .get(..expected)
            .ok_or(BitmapError::TruncatedPbmData { expected, actual: payload.len() })?;
        Self::from_packed_bytes(width, height, pixels.to_vec())
    }

    /// Serializes this bitmap as a binary Netpbm PBM (`P4`) byte vector.
    #[must_use]
    pub fn to_pbm(&self) -> Vec<u8> {
        let header = format!("P4\n{} {}\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + self.data.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.data);
        out
    }
}

#[inline]
fn load_u16_be(data: &[u8], off: usize) -> u16 {
    match data.get(off..off + 2) {
        Some(&[a, b]) => u16::from_be_bytes([a, b]),
        _ => 0,
    }
}

#[inline]
fn load_row_u32_at(data: &[u8], off: usize, stride: usize) -> u32 {
    match data.get(off..off + stride) {
        Some(&[a]) => u32::from(a) << 24,
        Some(&[a, b]) => u32::from(u16::from_be_bytes([a, b])) << 16,
        Some(&[a, b, c]) => (u32::from(a) << 24) | (u32::from(b) << 16) | (u32::from(c) << 8),
        Some(&[a, b, c, d]) => u32::from_be_bytes([a, b, c, d]),
        _ => 0,
    }
}

#[inline]
fn load_row_u64_at(data: &[u8], off: usize, stride: usize) -> u64 {
    match data.get(off..off + stride) {
        Some(&[a]) => u64::from(a) << 56,
        Some(&[a, b]) => u64::from(u16::from_be_bytes([a, b])) << 48,
        Some(&[a, b, c]) => (u64::from(a) << 56) | (u64::from(b) << 48) | (u64::from(c) << 40),
        Some(&[a, b, c, d]) => u64::from(u32::from_be_bytes([a, b, c, d])) << 32,
        Some(&[a, b, c, d, e]) => {
            (u64::from(u32::from_be_bytes([a, b, c, d])) << 32) | (u64::from(e) << 24)
        }
        Some(&[a, b, c, d, e, f]) => {
            (u64::from(u32::from_be_bytes([a, b, c, d])) << 32)
                | (u64::from(u16::from_be_bytes([e, f])) << 16)
        }
        Some(&[a, b, c, d, e, f, g]) => {
            (u64::from(u32::from_be_bytes([a, b, c, d])) << 32)
                | (u64::from(u16::from_be_bytes([e, f])) << 16)
                | (u64::from(g) << 8)
        }
        Some(&[a, b, c, d, e, f, g, h]) => u64::from_be_bytes([a, b, c, d, e, f, g, h]),
        _ => 0,
    }
}

#[inline]
const fn apply_blit_byte(dst: u8, src: u8, op: BlitOp) -> u8 {
    match op {
        BlitOp::Or => dst | src,
        BlitOp::Xor => dst ^ src,
        BlitOp::And => dst & src,
        BlitOp::AndNot => dst & !src,
    }
}

/// Computes XOR popcount of MSB-first packed `srow` against `orow` shifted right by `dx` pixels.
///
/// Unused tail bits in both rows must already be zero (a [`BitImage`] invariant).
#[inline]
fn shifted_row_xor(srow: &[u8], orow: &[u8], dx: i32) -> u64 {
    // By symmetry, shifting `orow` left by `-dx` equals shifting `srow` right by `-dx`.
    if dx < 0 {
        return shifted_row_xor(orow, srow, -dx);
    }
    let shift = dx as usize;
    let byte_off = shift >> 3;
    let bit_off = (shift & 7) as u32;
    let total_bytes = srow.len().max(byte_off + orow.len() + usize::from(bit_off != 0));
    let mut dist = 0u64;

    if bit_off == 0 {
        for i in 0..total_bytes {
            let a = srow.get(i).copied().unwrap_or(0);
            let b = if i >= byte_off { orow.get(i - byte_off).copied().unwrap_or(0) } else { 0 };
            dist += u64::from((a ^ b).count_ones());
        }
    } else {
        let inv = 8 - bit_off;
        for i in 0..total_bytes {
            let a = srow.get(i).copied().unwrap_or(0);
            let b = if i >= byte_off {
                let oi = i - byte_off;
                let hi = orow.get(oi).copied().unwrap_or(0) >> bit_off;
                let lo = if oi > 0 { orow.get(oi - 1).copied().unwrap_or(0) << inv } else { 0 };
                hi | lo
            } else {
                0
            };
            dist += u64::from((a ^ b).count_ones());
        }
    }
    dist
}

fn read_pbm_token<'a>(input: &'a [u8], cursor: &mut usize) -> Option<&'a [u8]> {
    loop {
        while let Some(&b) = input.get(*cursor) {
            if b.is_ascii_whitespace() {
                *cursor += 1;
            } else {
                break;
            }
        }
        if input.get(*cursor) == Some(&b'#') {
            while let Some(&b) = input.get(*cursor) {
                *cursor += 1;
                if b == b'\n' || b == b'\r' {
                    break;
                }
            }
        } else {
            break;
        }
    }
    let start = *cursor;
    while let Some(&b) = input.get(*cursor) {
        if b.is_ascii_whitespace() || b == b'#' {
            break;
        }
        *cursor += 1;
    }
    if *cursor == start { None } else { input.get(start..*cursor) }
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

#[cfg(test)]
mod tests {
    use super::{BitImage, BitmapError, BlitOp, Rect};

    #[test]
    fn pixel_set_get_and_polarity() -> Result<(), BitmapError> {
        let mut img = BitImage::new(13, 5)?;
        assert_eq!(img.stride(), 2);
        assert!(img.is_all_zero());
        img.set_pixel(0, 0, 1);
        img.set_pixel(12, 4, 1);
        assert_eq!(img.pixel(0, 0), 1);
        assert_eq!(img.pixel(12, 4), 1);
        assert_eq!(img.pixel(1, 0), 0);
        // Out of bounds must read as 0.
        assert_eq!(img.pixel(13, 0), 0);
        assert_eq!(img.pixel_signed(-1, 0), 0);
        assert_eq!(img.count_ones(), 2);
        // MSB-first verification.
        assert_eq!(img.row(0), Some([0x80, 0x00].as_slice()));
        assert_eq!(img.row(4), Some([0x00, 0x08].as_slice()));
        Ok(())
    }

    #[test]
    fn padding_bits_always_cleared() -> Result<(), BitmapError> {
        let filled = BitImage::new_filled(11, 3)?;
        assert_eq!(filled.count_ones(), 33);
        assert_eq!(filled.row(0), Some([0xFF, 0xE0].as_slice()));

        let dirty = BitImage::from_packed_bytes(11, 1, vec![0xFF, 0xFF])?;
        assert_eq!(dirty.row(0), Some([0xFF, 0xE0].as_slice()));
        Ok(())
    }

    #[test]
    fn crop_trim_and_bbox() -> Result<(), BitmapError> {
        let mut img = BitImage::new(25, 19)?;
        img.set_pixel(5, 3, 1);
        img.set_pixel(17, 11, 1);
        img.set_pixel(9, 7, 1);

        let bbox = img.bounding_box();
        assert_eq!(bbox, Some(Rect::new(5, 3, 13, 9)));
        let Some((ox, oy, trimmed)) = img.trim() else {
            return Err(BitmapError::InvalidPbmHeader);
        };
        assert_eq!((ox, oy), (5, 3));
        assert_eq!((trimmed.width(), trimmed.height()), (13, 9));
        assert_eq!(trimmed.count_ones(), 3);
        assert_eq!(trimmed.pixel(0, 0), 1);
        assert_eq!(trimmed.pixel(12, 8), 1);
        assert_eq!(trimmed.pixel(4, 4), 1);
        Ok(())
    }

    #[test]
    fn blit_all_alignments_and_ops() -> Result<(), BitmapError> {
        let mut src = BitImage::new(11, 7)?;
        for y in 0..7 {
            for x in 0..11 {
                if (x + y * 3) % 2 == 0 {
                    src.set_pixel(x, y, 1);
                }
            }
        }

        let dys: &[i32] = if cfg!(miri) { &[-2, 0, 5] } else { &[-3, 0, 5, 14] };
        let dxs: &[i32] = if cfg!(miri) { &[-3, 0, 5, 8] } else { &[-4, 0, 1, 5, 8, 13, 22] };
        for op in [BlitOp::Or, BlitOp::Xor, BlitOp::And, BlitOp::AndNot] {
            for &dy in dys {
                for &dx in dxs {
                    let mut fast = BitImage::new(27, 18)?;
                    let mut naive = BitImage::new(27, 18)?;
                    for y in 0..18 {
                        for x in 0..27 {
                            if (x * 5 + y * 7) % 3 == 0 {
                                fast.set_pixel(x, y, 1);
                                naive.set_pixel(x, y, 1);
                            }
                        }
                    }

                    fast.blit(&src, dx, dy, op);
                    for sy in 0..src.height() {
                        for sx in 0..src.width() {
                            let tx = sx as i32 + dx;
                            let ty = sy as i32 + dy;
                            if tx >= 0 && ty >= 0 && (tx as u32) < 27 && (ty as u32) < 18 {
                                let d = naive.pixel(tx as u32, ty as u32);
                                let s = src.pixel(sx, sy);
                                let r = match op {
                                    BlitOp::Or => d | s,
                                    BlitOp::Xor => d ^ s,
                                    BlitOp::And => d & s,
                                    BlitOp::AndNot => d & !s,
                                };
                                naive.set_pixel(tx as u32, ty as u32, r);
                            }
                        }
                    }
                    assert_eq!(fast, naive, "mismatch for op={op:?} dx={dx} dy={dy}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn pbm_roundtrip_with_comments() -> Result<(), BitmapError> {
        let mut img = BitImage::new(17, 9)?;
        for y in 0..9 {
            img.set_pixel(y * 2 % 17, y, 1);
        }
        let encoded = img.to_pbm();
        let decoded = BitImage::from_pbm(&encoded)?;
        assert_eq!(img, decoded);

        let mut commented = b"P4\n# test comment\n17 # inline width comment\n9\n".to_vec();
        commented.extend_from_slice(img.as_bytes());
        let decoded_commented = BitImage::from_pbm(&commented)?;
        assert_eq!(img, decoded_commented);
        Ok(())
    }

    #[test]
    fn with_row_mut_clears_trailing_padding_bits() -> Result<(), BitmapError> {
        let mut img = BitImage::try_new(11, 2)?;
        let ret = img.with_row_mut(0, |row| {
            row.fill(0xFF);
            42
        });
        assert_eq!(ret, Some(42));
        assert_eq!(img.row(0), Some(&[0xFF, 0xE0][..]));
        assert_eq!(img.count_ones(), 11);
        assert!(img.with_row_mut(2, |_| ()).is_none());
        Ok(())
    }

    #[test]
    fn shifted_xor_distance_matches_naive() -> Result<(), BitmapError> {
        let mut a = BitImage::new(9, 6)?;
        let mut b = BitImage::new(8, 7)?;
        for y in 0..6 {
            for x in 0..9 {
                if (x + y) % 2 == 0 {
                    a.set_pixel(x, y, 1);
                }
            }
        }
        for y in 0..7 {
            for x in 0..8 {
                if (x * 2 + y) % 3 == 0 {
                    b.set_pixel(x, y, 1);
                }
            }
        }
        for dy in -2..=2 {
            for dx in -2..=2 {
                let mut expected = 0u64;
                for y in -3..12 {
                    for x in -3..12 {
                        expected +=
                            u64::from(a.pixel_signed(x, y) ^ b.pixel_signed(x - dx, y - dy));
                    }
                }
                assert_eq!(a.shifted_xor_distance_bounded(&b, dx, dy, u64::MAX), expected);
            }
        }
        Ok(())
    }
}
