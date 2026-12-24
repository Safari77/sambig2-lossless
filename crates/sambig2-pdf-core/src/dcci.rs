//! Fast, dependency-free 2x Directional Cubic Convolution Interpolation (DCCI)
//! grayscale upscaler for WebAssembly and native pipelines prior to Wolf-Jolion
//! binarization.
//!
//! Operates directly on 8-bit grayscale (`u8`) luminance buffers using integer
//! fixed-point edge detection and reciprocal-free directional blending without
//! calling `libm` transcendental helpers.

use std::{cell::Cell, fmt, str::FromStr};

/// Errors returned when validating [`DcciParams`] or running DCCI upscaling.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DcciError {
    /// Failed to parse a DCCI CLI parameter string.
    InvalidArgument(String),
    /// Edge-dominance ratio threshold `T` must be finite and `>= 1.0`.
    InvalidThreshold,
    /// Requested zoom ratio is unsupported (currently only `2` is supported).
    UnsupportedZoomRatio(u32),
    /// Image dimensions overflow output buffer sizing.
    DimensionOverflow {
        /// Source image width in pixels.
        width: usize,
        /// Source image height in pixels.
        height: usize,
    },
    /// Source grayscale buffer is smaller than `width * height`.
    SourceTooSmall {
        /// Required minimum source length in bytes.
        expected: usize,
        /// Actual source slice length.
        actual: usize,
    },
    /// Destination buffer is smaller than `(2 * width) * (2 * height)`.
    DestinationTooSmall {
        /// Required minimum destination length in bytes.
        expected: usize,
        /// Actual destination slice length.
        actual: usize,
    },
}

impl fmt::Display for DcciError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => f.write_str(msg),
            Self::InvalidThreshold => {
                f.write_str("invalid dcci threshold: must be a finite float >= 1.0")
            }
            Self::UnsupportedZoomRatio(zoom) => {
                write!(f, "unsupported dcci zoom ratio {zoom}: only zoom ratio 2 is supported")
            }
            Self::DimensionOverflow { width, height } => {
                write!(f, "dcci output dimensions overflow for {width}x{height} input")
            }
            Self::SourceTooSmall { expected, actual } => {
                write!(
                    f,
                    "dcci source buffer too small: expected at least {expected}, got {actual}"
                )
            }
            Self::DestinationTooSmall { expected, actual } => write!(
                f,
                "dcci destination buffer too small: expected at least {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for DcciError {}

/// Tuning parameters for Directional Cubic Convolution Interpolation (DCCI).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DcciParams {
    /// Edge-dominance ratio threshold `T` (paper default: `1.15`; must be finite and `>= 1.0`).
    ///
    /// Higher values (for example `1.25..=1.35`) blend more often on noisy camera scans.
    pub threshold: f32,
    /// Gradient weighting exponent `k` for smooth/ambiguous areas (paper default: `5`).
    pub exponent: u32,
    /// Upscaling zoom factor (currently only `2` is supported).
    pub zoom_ratio: u32,
}

impl Default for DcciParams {
    fn default() -> Self {
        Self { threshold: 1.15, exponent: 5, zoom_ratio: Self::SUPPORTED_ZOOM_RATIO }
    }
}

impl DcciParams {
    /// Only upscaling zoom factor currently implemented.
    pub const SUPPORTED_ZOOM_RATIO: u32 = 2;

    /// Creates validated [`DcciParams`].
    ///
    /// # Errors
    ///
    /// Returns [`DcciError::InvalidThreshold`] if `threshold` is non-finite or `< 1.0`,
    /// or [`DcciError::UnsupportedZoomRatio`] if `zoom_ratio != 2`.
    pub fn new(threshold: f32, exponent: u32, zoom_ratio: u32) -> Result<Self, DcciError> {
        let params = Self { threshold, exponent, zoom_ratio };
        params.validate()?;
        Ok(params)
    }

    /// Validates parameter bounds and zoom ratio support.
    ///
    /// # Errors
    ///
    /// Returns [`DcciError::InvalidThreshold`] if `threshold` is non-finite or `< 1.0`,
    /// or [`DcciError::UnsupportedZoomRatio`] if `zoom_ratio != 2`.
    pub fn validate(&self) -> Result<(), DcciError> {
        if !self.threshold.is_finite() || self.threshold < 1.0 {
            return Err(DcciError::InvalidThreshold);
        }
        if self.zoom_ratio != Self::SUPPORTED_ZOOM_RATIO {
            return Err(DcciError::UnsupportedZoomRatio(self.zoom_ratio));
        }
        Ok(())
    }

    /// Scales a 1x Wolf-Jolion window size to match the upscaled stroke width
    /// (for example `15` -> `31` at 2x, moving from radius `7` to radius `15`).
    #[must_use]
    pub const fn scaled_wolf_window_size(&self, base_window_size: u32) -> u32 {
        base_window_size.saturating_mul(self.zoom_ratio) | 1
    }

    /// Parses a CLI parameter specification for DCCI.
    ///
    /// Accepted forms:
    /// - `"default"` -> `threshold=1.15, exponent=5, zoom=2`
    /// - `"<zoom>"` -> e.g. `"2"` (any other integer returns [`DcciError::UnsupportedZoomRatio`])
    /// - `"<threshold>,<exponent>"` -> defaults `zoom=2`
    /// - `"<threshold>,<exponent>,<zoom>"` -> explicit positional parameters
    /// - Comma-separated `key=value` pairs with keys `threshold`, `exponent`, and `zoom`
    ///   (or aliases `ratio`, `zoom_ratio`, `zoom-ratio`).
    ///
    /// # Errors
    ///
    /// Returns [`DcciError`] if the specification is malformed, contains unknown or duplicate
    /// keys, has an invalid threshold, or specifies a zoom ratio other than `2`.
    pub fn parse_arg(s: &str) -> Result<Self, DcciError> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(DcciError::InvalidArgument(
                "empty dcci specification: expected 'default', 'threshold,exponent[,zoom]', \
                 or key=value pairs (threshold, exponent, zoom)"
                    .to_owned(),
            ));
        }
        if trimmed.eq_ignore_ascii_case("default") {
            return Ok(Self::default());
        }

        if trimmed.contains('=') {
            let mut params = Self::default();
            let mut seen_threshold = false;
            let mut seen_exponent = false;
            let mut seen_zoom = false;

            for raw_part in trimmed.split(',') {
                let part = raw_part.trim();
                let Some((raw_key, raw_val)) = part.split_once('=') else {
                    return Err(DcciError::InvalidArgument(format!(
                        "invalid dcci entry '{part}': expected key=value pair"
                    )));
                };
                let key = raw_key.trim().to_ascii_lowercase();
                let val = raw_val.trim();
                match key.as_str() {
                    "threshold" | "t" => {
                        if seen_threshold {
                            return Err(DcciError::InvalidArgument(
                                "duplicate dcci parameter 'threshold'".to_owned(),
                            ));
                        }
                        seen_threshold = true;
                        params.threshold = val.parse::<f32>().map_err(|_| {
                            DcciError::InvalidArgument(format!(
                                "invalid dcci threshold '{val}': expected a finite float >= 1.0"
                            ))
                        })?;
                    }
                    "exponent" | "k" => {
                        if seen_exponent {
                            return Err(DcciError::InvalidArgument(
                                "duplicate dcci parameter 'exponent'".to_owned(),
                            ));
                        }
                        seen_exponent = true;
                        params.exponent = val.parse::<u32>().map_err(|_| {
                            DcciError::InvalidArgument(format!(
                                "invalid dcci exponent '{val}': expected a non-negative integer"
                            ))
                        })?;
                    }
                    "zoom" | "ratio" | "zoom_ratio" | "zoom-ratio" => {
                        if seen_zoom {
                            return Err(DcciError::InvalidArgument(
                                "duplicate dcci parameter 'zoom'".to_owned(),
                            ));
                        }
                        seen_zoom = true;
                        params.zoom_ratio = parse_zoom_ratio_str(val)?;
                    }
                    other => {
                        return Err(DcciError::InvalidArgument(format!(
                            "unknown dcci parameter '{other}': expected threshold, exponent, or zoom"
                        )));
                    }
                }
            }

            params.validate()?;
            return Ok(params);
        }

        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        match parts.as_slice() {
            [zoom_str] => {
                let zoom_ratio = parse_zoom_ratio_str(zoom_str)?;
                let params = Self { zoom_ratio, ..Self::default() };
                params.validate()?;
                Ok(params)
            }
            [thresh_str, exp_str] => {
                let threshold = thresh_str.parse::<f32>().map_err(|_| {
                    DcciError::InvalidArgument(format!(
                        "invalid dcci threshold '{thresh_str}': expected a finite float >= 1.0"
                    ))
                })?;
                let exponent = exp_str.parse::<u32>().map_err(|_| {
                    DcciError::InvalidArgument(format!(
                        "invalid dcci exponent '{exp_str}': expected a non-negative integer"
                    ))
                })?;
                Self::new(threshold, exponent, Self::SUPPORTED_ZOOM_RATIO)
            }
            [thresh_str, exp_str, zoom_str] => {
                let threshold = thresh_str.parse::<f32>().map_err(|_| {
                    DcciError::InvalidArgument(format!(
                        "invalid dcci threshold '{thresh_str}': expected a finite float >= 1.0"
                    ))
                })?;
                let exponent = exp_str.parse::<u32>().map_err(|_| {
                    DcciError::InvalidArgument(format!(
                        "invalid dcci exponent '{exp_str}': expected a non-negative integer"
                    ))
                })?;
                let zoom_ratio = parse_zoom_ratio_str(zoom_str)?;
                Self::new(threshold, exponent, zoom_ratio)
            }
            _ => Err(DcciError::InvalidArgument(
                "dcci requires 'default', '<zoom>', '<threshold>,<exponent>[,<zoom>]', \
                 or key=value pairs (threshold, exponent, zoom)"
                    .to_owned(),
            )),
        }
    }
}

fn parse_zoom_ratio_str(val: &str) -> Result<u32, DcciError> {
    let trimmed = val.trim();
    let zoom = trimmed.parse::<u32>().map_err(|_| {
        DcciError::InvalidArgument(format!(
            "invalid dcci zoom ratio '{trimmed}': only zoom ratio 2 is supported"
        ))
    })?;
    if zoom != DcciParams::SUPPORTED_ZOOM_RATIO {
        return Err(DcciError::UnsupportedZoomRatio(zoom));
    }
    Ok(zoom)
}

impl FromStr for DcciParams {
    type Err = DcciError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_arg(s)
    }
}

/// Upscales an 8-bit grayscale (`u8`) image by 2x (`(2 * width) x (2 * height)`)
/// using DCCI with default parameters (`T = 1.15`, `k = 5`, `zoom_ratio = 2`).
///
/// # Errors
///
/// Returns [`DcciError`] if `width * height` overflows or `src.len() < width * height`.
pub fn upscale_dcci_2x(src: &[u8], width: usize, height: usize) -> Result<Vec<u8>, DcciError> {
    upscale_dcci_2x_with_params(src, width, height, DcciParams::default())
}

/// Upscales an 8-bit grayscale (`u8`) image by 2x using custom [`DcciParams`].
///
/// # Errors
///
/// Returns [`DcciError`] if `params` are invalid (including unsupported `zoom_ratio`),
/// dimensions overflow, or `src.len() < width * height`.
pub fn upscale_dcci_2x_with_params(
    src: &[u8],
    width: usize,
    height: usize,
    params: DcciParams,
) -> Result<Vec<u8>, DcciError> {
    params.validate()?;
    let dst_len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or(DcciError::DimensionOverflow { width, height })?;
    let mut dst = vec![0u8; dst_len];
    let _ = upscale_dcci_2x_into(src, width, height, &mut dst, params)?;
    Ok(dst)
}

/// Zero-allocation 2x DCCI upscaler writing directly into `dst`
/// (which must have length at least `(2 * width) * (2 * height)`),
/// returning the upscaled `(dst_width, dst_height)` dimensions.
///
/// Internally clamps `params.threshold` to `[1.0, 2300.0]` during Q10 fixed-point conversion
/// (beyond the maximum representable gradient ratio). For very large `exponent` values whose
/// power overflows `f32`, directional blending falls back to choosing the smoother direction
/// (or averaging on a tie).
///
/// # Errors
///
/// Returns [`DcciError`] if `params` are invalid, dimensions overflow, or `src`/`dst`
/// slices are smaller than required.
pub fn upscale_dcci_2x_into(
    src: &[u8],
    width: usize,
    height: usize,
    dst: &mut [u8],
    params: DcciParams,
) -> Result<(usize, usize), DcciError> {
    params.validate()?;

    let src_len =
        width.checked_mul(height).ok_or(DcciError::DimensionOverflow { width, height })?;
    if src.len() < src_len {
        return Err(DcciError::SourceTooSmall { expected: src_len, actual: src.len() });
    }

    let dst_w = width.checked_mul(2).ok_or(DcciError::DimensionOverflow { width, height })?;
    let dst_h = height.checked_mul(2).ok_or(DcciError::DimensionOverflow { width, height })?;
    let dst_len = dst_w.checked_mul(dst_h).ok_or(DcciError::DimensionOverflow { width, height })?;
    let Some(dst) = dst.get_mut(..dst_len) else {
        return Err(DcciError::DestinationTooSmall { expected: dst_len, actual: dst.len() });
    };

    if width == 0 || height == 0 {
        return Ok((0, 0));
    }

    let w_i = isize::try_from(width).map_err(|_| DcciError::DimensionOverflow { width, height })?;
    let h_i =
        isize::try_from(height).map_err(|_| DcciError::DimensionOverflow { width, height })?;
    let _ = isize::try_from(dst_w).map_err(|_| DcciError::DimensionOverflow { width, height })?;
    let _ = isize::try_from(dst_h).map_err(|_| DcciError::DimensionOverflow { width, height })?;

    let Some(src) = src.get(..src_len) else {
        return Err(DcciError::SourceTooSmall { expected: src_len, actual: src.len() });
    };

    // Convert threshold T to Q10 fixed-point (1024 = 1.0) for integer edge decisions.
    // Clamp upper bound to 2300.0 (beyond max possible ratio 2296/1) to avoid overflow.
    let thresh_q10 = (params.threshold.clamp(1.0, 2300.0) * 1024.0 + 0.5) as u32;
    let exponent = params.exponent;

    // -------------------------------------------------------------------------
    // Pass 0: Map original pixels onto even coordinates I(2x, 2y) = L(x, y).
    // -------------------------------------------------------------------------
    for (src_row, dst_row_pair) in src.chunks_exact(width).zip(dst.chunks_exact_mut(dst_w * 2)) {
        if let Some(even_row) = dst_row_pair.get_mut(..dst_w) {
            for (&px, [even, _]) in src_row.iter().zip(even_row.as_chunks_mut::<2>().0) {
                *even = px;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Pass 1: Interpolate diagonal centers I(2x + 1, 2y + 1) from 4x4 LR blocks.
    // -------------------------------------------------------------------------
    if width < 4 || height < 4 {
        for y in 0..height {
            if let Some(dst_row) = dst.get_mut((2 * y + 1) * dst_w..(2 * y + 2) * dst_w) {
                for (x, [_, odd_slot]) in dst_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let block = load_lr_4x4_clamped(src, width, w_i, h_i, x as isize, y as isize);
                    *odd_slot = eval_pass1(block, thresh_q10, exponent);
                }
            }
        }
    } else {
        // Top border row (y = 0)
        if let Some(top_row) = dst.get_mut(dst_w..2 * dst_w) {
            for (x, [_, odd_slot]) in top_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let block = load_lr_4x4_clamped(src, width, w_i, h_i, x as isize, 0);
                *odd_slot = eval_pass1(block, thresh_q10, exponent);
            }
        }

        // Interior rows (1 <= y < height - 2): fixed 4-element windows elide bounds checks.
        for y in 1..(height - 2) {
            let (Some(rm1), Some(r_0), Some(rp1), Some(rp2), Some(dst_row)) = (
                src.get((y - 1) * width..y * width),
                src.get(y * width..(y + 1) * width),
                src.get((y + 1) * width..(y + 2) * width),
                src.get((y + 2) * width..(y + 3) * width),
                dst.get_mut((2 * y + 1) * dst_w..(2 * y + 2) * dst_w),
            ) else {
                continue;
            };

            // Left border column (x = 0)
            if let Some(slot) = dst_row.get_mut(1) {
                let left_block = load_lr_4x4_clamped(src, width, w_i, h_i, 0, y as isize);
                *slot = eval_pass1(left_block, thresh_q10, exponent);
            }

            // Fast interior columns (1 <= x < width - 2) using sliding 4-column registers.
            if let (
                Some(&[a0, a1, a2]),
                Some(&[b0, b1, b2]),
                Some(&[c0, c1, c2]),
                Some(&[d0, d1, d2]),
                Some(rm1_tail),
                Some(r_0_tail),
                Some(rp1_tail),
                Some(rp2_tail),
                Some(interior_dst),
            ) = (
                rm1.first_chunk::<3>(),
                r_0.first_chunk::<3>(),
                rp1.first_chunk::<3>(),
                rp2.first_chunk::<3>(),
                rm1.get(3..),
                r_0.get(3..),
                rp1.get(3..),
                rp2.get(3..),
                dst_row.get_mut(2..2 * (width - 2)),
            ) {
                let (mut a0, mut a1, mut a2) = (i32::from(a0), i32::from(a1), i32::from(a2));
                let (mut b0, mut b1, mut b2) = (i32::from(b0), i32::from(b1), i32::from(b2));
                let (mut c0, mut c1, mut c2) = (i32::from(c0), i32::from(c1), i32::from(c2));
                let (mut d0, mut d1, mut d2) = (i32::from(d0), i32::from(d1), i32::from(d2));

                for (((&a3, &b3), (&c3, &d3)), [_, odd_slot]) in rm1_tail
                    .iter()
                    .zip(r_0_tail.iter())
                    .zip(rp1_tail.iter().zip(rp2_tail.iter()))
                    .zip(interior_dst.as_chunks_mut::<2>().0)
                {
                    let (a3, b3, c3, d3) =
                        (i32::from(a3), i32::from(b3), i32::from(c3), i32::from(d3));
                    let block =
                        [[a0, a1, a2, a3], [b0, b1, b2, b3], [c0, c1, c2, c3], [d0, d1, d2, d3]];
                    *odd_slot = eval_pass1(block, thresh_q10, exponent);
                    a0 = a1;
                    a1 = a2;
                    a2 = a3;
                    b0 = b1;
                    b1 = b2;
                    b2 = b3;
                    c0 = c1;
                    c1 = c2;
                    c2 = c3;
                    d0 = d1;
                    d1 = d2;
                    d2 = d3;
                }
            }

            // Right border columns (x = width - 2, width - 1)
            for x in (width - 2)..width {
                if let Some(slot) = dst_row.get_mut(2 * x + 1) {
                    let block = load_lr_4x4_clamped(src, width, w_i, h_i, x as isize, y as isize);
                    *slot = eval_pass1(block, thresh_q10, exponent);
                }
            }
        }

        // Bottom border rows (y = height - 2, height - 1)
        for y in (height - 2)..height {
            if let Some(dst_row) = dst.get_mut((2 * y + 1) * dst_w..(2 * y + 2) * dst_w) {
                for (x, [_, odd_slot]) in dst_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let block = load_lr_4x4_clamped(src, width, w_i, h_i, x as isize, y as isize);
                    *odd_slot = eval_pass1(block, thresh_q10, exponent);
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Pass 2: Interpolate horizontal & vertical midpoints (where i + j is odd)
    // in-place from the 16-point 7x7 HR diamond of even-parity pixels.
    // -------------------------------------------------------------------------
    if dst_w < 8 || dst_h < 8 {
        for j in 0..dst_h {
            fill_pass2_clamped_range(
                dst,
                w_i,
                h_i,
                dst_w,
                j,
                (j & 1) ^ 1,
                dst_w,
                thresh_q10,
                exponent,
            );
        }
    } else {
        // Top 3 HR rows (j = 0, 1, 2)
        for j in 0..3 {
            fill_pass2_clamped_range(
                dst,
                w_i,
                h_i,
                dst_w,
                j,
                (j & 1) ^ 1,
                dst_w,
                thresh_q10,
                exponent,
            );
        }

        // Interior HR rows (3 <= j < dst_h - 3)
        for j in 3..(dst_h - 3) {
            // Left 3 HR columns (i < 3 with i + j odd)
            fill_pass2_clamped_range(dst, w_i, h_i, dst_w, j, (j & 1) ^ 1, 3, thresh_q10, exponent);

            // Fast interior HR columns (3 <= i < dst_w - 3 with i + j odd)
            // using sliding diamond registers over fixed 2-byte pairs (zero StepBy branches).
            {
                let (above, rest) = dst.split_at_mut(j * dst_w);
                let (r0, below) = rest.split_at_mut(dst_w);
                let start = 3 + (j & 1);
                let count = (dst_w - 3 - start).div_ceil(2);
                let span = count * 2;

                let rm3_base = (j - 3) * dst_w;
                let rm2_base = (j - 2) * dst_w;
                let rm1_base = (j - 1) * dst_w;

                let (
                    Some(rm3_s),
                    Some(&init_m1_m2),
                    Some(rm2_s),
                    Some(&init_m2_m1),
                    Some(&init_0_m1),
                    Some(rm1_s),
                    Some(&init_m3_0),
                    Some(&init_m1_0),
                    Some(&init_p1_0),
                    Some(&init_m2_p1),
                    Some(&init_0_p1),
                    Some(rp1_s),
                    Some(&init_m1_p2),
                    Some(rp2_s),
                    Some(rp3_s),
                ) = (
                    above.get(rm3_base + start..rm3_base + start + span),
                    above.get(rm2_base + start - 1),
                    above.get(rm2_base + start + 1..rm2_base + start + 1 + span),
                    above.get(rm1_base + start - 2),
                    above.get(rm1_base + start),
                    above.get(rm1_base + start + 2..rm1_base + start + 2 + span),
                    r0.get(start - 3),
                    r0.get(start - 1),
                    r0.get(start + 1),
                    below.get(start - 2),
                    below.get(start),
                    below.get(start + 2..start + 2 + span),
                    below.get(dst_w + start - 1),
                    below.get(dst_w + start + 1..dst_w + start + 1 + span),
                    below.get(2 * dst_w + start..2 * dst_w + start + span),
                )
                else {
                    continue;
                };

                let r0_cells = Cell::from_mut(r0).as_slice_of_cells();
                let (Some(r0_dst_s), Some(r0_look_s)) =
                    (r0_cells.get(start..start + span), r0_cells.get(start + 2..start + 2 + span))
                else {
                    continue;
                };

                let mut n_m1_m2 = i32::from(init_m1_m2);
                let mut n_m2_m1 = i32::from(init_m2_m1);
                let mut n_0_m1 = i32::from(init_0_m1);
                let mut n_m3_0 = i32::from(init_m3_0);
                let mut n_m1_0 = i32::from(init_m1_0);
                let mut n_p1_0 = i32::from(init_p1_0);
                let mut n_m2_p1 = i32::from(init_m2_p1);
                let mut n_0_p1 = i32::from(init_0_p1);
                let mut n_m1_p2 = i32::from(init_m1_p2);

                for (
                    (
                        (
                            (
                                (((&[n_0_m3, _], &[n_p1_m2, _]), &[n_p2_m1, _]), [center, _]),
                                [_, p3_cell],
                            ),
                            &[n_p2_p1, _],
                        ),
                        &[n_p1_p2, _],
                    ),
                    &[n_0_p3, _],
                ) in rm3_s
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(rm2_s.as_chunks::<2>().0.iter())
                    .zip(rm1_s.as_chunks::<2>().0.iter())
                    .zip(r0_dst_s.as_chunks::<2>().0.iter())
                    .zip(r0_look_s.as_chunks::<2>().0.iter())
                    .zip(rp1_s.as_chunks::<2>().0.iter())
                    .zip(rp2_s.as_chunks::<2>().0.iter())
                    .zip(rp3_s.as_chunks::<2>().0.iter())
                {
                    let n_p1_m2 = i32::from(n_p1_m2);
                    let n_p2_m1 = i32::from(n_p2_m1);
                    let n_p3_0 = i32::from(p3_cell.get());
                    let n_p2_p1 = i32::from(n_p2_p1);
                    let n_p1_p2 = i32::from(n_p1_p2);

                    let diamond = Diamond16 {
                        n_0_m3: i32::from(n_0_m3),
                        n_m1_m2,
                        n_p1_m2,
                        n_m2_m1,
                        n_0_m1,
                        n_p2_m1,
                        n_m3_0,
                        n_m1_0,
                        n_p1_0,
                        n_p3_0,
                        n_m2_p1,
                        n_0_p1,
                        n_p2_p1,
                        n_m1_p2,
                        n_p1_p2,
                        n_0_p3: i32::from(n_0_p3),
                    };
                    center.set(eval_pass2(diamond, thresh_q10, exponent));

                    n_m1_m2 = n_p1_m2;
                    n_m2_m1 = n_0_m1;
                    n_0_m1 = n_p2_m1;
                    n_m3_0 = n_m1_0;
                    n_m1_0 = n_p1_0;
                    n_p1_0 = n_p3_0;
                    n_m2_p1 = n_0_p1;
                    n_0_p1 = n_p2_p1;
                    n_m1_p2 = n_p1_p2;
                }
            }

            // Right 3 HR columns (dst_w - 3 <= i < dst_w with i + j odd)
            fill_pass2_clamped_range(
                dst,
                w_i,
                h_i,
                dst_w,
                j,
                (dst_w - 3) + (j & 1),
                dst_w,
                thresh_q10,
                exponent,
            );
        }

        // Bottom 3 HR rows (dst_h - 3 <= j < dst_h)
        for j in (dst_h - 3)..dst_h {
            fill_pass2_clamped_range(
                dst,
                w_i,
                h_i,
                dst_w,
                j,
                (j & 1) ^ 1,
                dst_w,
                thresh_q10,
                exponent,
            );
        }
    }

    Ok((dst_w, dst_h))
}

#[expect(clippy::too_many_arguments, reason = "internal Pass 2 border helper")]
#[inline]
fn fill_pass2_clamped_range(
    dst: &mut [u8],
    w_i: isize,
    h_i: isize,
    dst_w: usize,
    j: usize,
    start_i: usize,
    end_i: usize,
    thresh_q10: u32,
    exponent: u32,
) {
    let mut i = start_i;
    while i < end_i {
        let val =
            eval_pass2_clamped(dst, w_i, h_i, dst_w, i as isize, j as isize, thresh_q10, exponent);
        if let Some(slot) = dst.get_mut(j * dst_w + i) {
            *slot = val;
        }
        i += 2;
    }
}

/// 16 known even-parity samples inside the 7x7 HR diamond centered at `(i, j)`.
#[derive(Clone, Copy)]
struct Diamond16 {
    n_0_m3: i32,
    n_m1_m2: i32,
    n_p1_m2: i32,
    n_m2_m1: i32,
    n_0_m1: i32,
    n_p2_m1: i32,
    n_m3_0: i32,
    n_m1_0: i32,
    n_p1_0: i32,
    n_p3_0: i32,
    n_m2_p1: i32,
    n_0_p1: i32,
    n_p2_p1: i32,
    n_m1_p2: i32,
    n_p1_p2: i32,
    n_0_p3: i32,
}

#[inline(always)]
fn load_lr_4x4_clamped(
    src: &[u8],
    stride: usize,
    w: isize,
    h: isize,
    x: isize,
    y: isize,
) -> [[i32; 4]; 4] {
    let load_row = |dy: isize| -> [i32; 4] {
        let cy = (y + dy).clamp(0, h - 1) as usize;
        let base = cy * stride;
        let sample = |dx: isize| -> i32 {
            let cx = (x + dx).clamp(0, w - 1) as usize;
            i32::from(src.get(base + cx).copied().unwrap_or(0))
        };
        [sample(-1), sample(0), sample(1), sample(2)]
    };
    [load_row(-1), load_row(0), load_row(1), load_row(2)]
}

/// Evaluates Pass 1 (45-degree Up-Right `/` vs. 135-degree Down-Right `\`).
#[inline(always)]
fn eval_pass1(p: [[i32; 4]; 4], thresh_q10: u32, exponent: u32) -> u8 {
    let [[p00, p01, p02, p03], [p10, p11, p12, p13], [p20, p21, p22, p23], [p30, p31, p32, p33]] =
        p;

    // 45-degree Up-Right (`/`) cubic estimate (scaled by 16)
    let p_up_right_x16 = -p30 + 9 * (p21 + p12) - p03;
    // 135-degree Down-Right (`\`) cubic estimate (scaled by 16)
    let p_down_right_x16 = -p00 + 9 * (p11 + p22) - p33;

    // Sum of absolute differences parallel to 45-degree Up-Right (`/`)
    let g_up_right = (p01 - p10).unsigned_abs()
        + (p02 - p11).unsigned_abs()
        + (p03 - p12).unsigned_abs()
        + (p11 - p20).unsigned_abs()
        + (p12 - p21).unsigned_abs()
        + (p13 - p22).unsigned_abs()
        + (p21 - p30).unsigned_abs()
        + (p22 - p31).unsigned_abs()
        + (p23 - p32).unsigned_abs();

    // Sum of absolute differences parallel to 135-degree Down-Right (`\`)
    let g_down_right = (p00 - p11).unsigned_abs()
        + (p01 - p12).unsigned_abs()
        + (p02 - p13).unsigned_abs()
        + (p10 - p21).unsigned_abs()
        + (p11 - p22).unsigned_abs()
        + (p12 - p23).unsigned_abs()
        + (p20 - p31).unsigned_abs()
        + (p21 - p32).unsigned_abs()
        + (p22 - p33).unsigned_abs();

    resolve_direction(
        p_up_right_x16,
        p_down_right_x16,
        g_up_right,
        g_down_right,
        thresh_q10,
        exponent,
    )
}

/// Evaluates Pass 2 (Horizontal `-` vs. Vertical `|`).
#[inline(always)]
fn eval_pass2(d: Diamond16, thresh_q10: u32, exponent: u32) -> u8 {
    let p_horiz_x16 = -d.n_m3_0 + 9 * (d.n_m1_0 + d.n_p1_0) - d.n_p3_0;
    let p_vert_x16 = -d.n_0_m3 + 9 * (d.n_0_m1 + d.n_0_p1) - d.n_0_p3;

    // 9 horizontal difference pairs inside the 7x7 diamond
    let g_horiz = (d.n_p1_m2 - d.n_m1_m2).unsigned_abs()
        + (d.n_0_m1 - d.n_m2_m1).unsigned_abs()
        + (d.n_p2_m1 - d.n_0_m1).unsigned_abs()
        + (d.n_m1_0 - d.n_m3_0).unsigned_abs()
        + (d.n_p1_0 - d.n_m1_0).unsigned_abs()
        + (d.n_p3_0 - d.n_p1_0).unsigned_abs()
        + (d.n_0_p1 - d.n_m2_p1).unsigned_abs()
        + (d.n_p2_p1 - d.n_0_p1).unsigned_abs()
        + (d.n_p1_p2 - d.n_m1_p2).unsigned_abs();

    // 9 vertical difference pairs inside the 7x7 diamond
    let g_vert = (d.n_m2_p1 - d.n_m2_m1).unsigned_abs()
        + (d.n_m1_0 - d.n_m1_m2).unsigned_abs()
        + (d.n_m1_p2 - d.n_m1_0).unsigned_abs()
        + (d.n_0_m1 - d.n_0_m3).unsigned_abs()
        + (d.n_0_p1 - d.n_0_m1).unsigned_abs()
        + (d.n_0_p3 - d.n_0_p1).unsigned_abs()
        + (d.n_p1_0 - d.n_p1_m2).unsigned_abs()
        + (d.n_p1_p2 - d.n_p1_0).unsigned_abs()
        + (d.n_p2_p1 - d.n_p2_m1).unsigned_abs();

    resolve_direction(p_horiz_x16, p_vert_x16, g_horiz, g_vert, thresh_q10, exponent)
}

#[expect(clippy::too_many_arguments, reason = "internal Pass 2 clamped evaluation helper")]
#[inline(always)]
fn eval_pass2_clamped(
    dst: &[u8],
    w: isize,
    h: isize,
    dst_w: usize,
    i: isize,
    j: isize,
    thresh_q10: u32,
    exponent: u32,
) -> u8 {
    let get = |dx: isize, dy: isize| get_known_clamped(dst, w, h, dst_w, i + dx, j + dy);
    let diamond = Diamond16 {
        n_0_m3: get(0, -3),
        n_m1_m2: get(-1, -2),
        n_p1_m2: get(1, -2),
        n_m2_m1: get(-2, -1),
        n_0_m1: get(0, -1),
        n_p2_m1: get(2, -1),
        n_m3_0: get(-3, 0),
        n_m1_0: get(-1, 0),
        n_p1_0: get(1, 0),
        n_p3_0: get(3, 0),
        n_m2_p1: get(-2, 1),
        n_0_p1: get(0, 1),
        n_p2_p1: get(2, 1),
        n_m1_p2: get(-1, 2),
        n_p1_p2: get(1, 2),
        n_0_p3: get(0, 3),
    };
    eval_pass2(diamond, thresh_q10, exponent)
}

/// Clamps high-resolution `(x_hr, y_hr)` coordinates while preserving their even/odd
/// sub-lattice parity so border lookups read exclusively from completed Pass 0 / Pass 1 slots.
#[inline(always)]
fn get_known_clamped(
    dst: &[u8],
    width: isize,
    height: isize,
    dst_w: usize,
    x_hr: isize,
    y_hr: isize,
) -> i32 {
    let cx = (((x_hr >> 1).clamp(0, width - 1)) << 1) | (x_hr & 1);
    let cy = (((y_hr >> 1).clamp(0, height - 1)) << 1) | (y_hr & 1);
    i32::from(dst.get((cy as usize) * dst_w + (cx as usize)).copied().unwrap_or(0))
}

/// Selects or blends two orthogonal cubic convolution estimates (`p_dir1_x16`, `p_dir2_x16`).
#[inline(always)]
fn resolve_direction(
    p_dir1_x16: i32,
    p_dir2_x16: i32,
    g_along_dir1: u32,
    g_along_dir2: u32,
    thresh_q10: u32,
    exponent: u32,
) -> u8 {
    // Fast-path: uniform neighborhood (background paper or solid stroke core)
    if (g_along_dir1 | g_along_dir2) == 0 {
        return ((p_dir1_x16 + 8) >> 4).clamp(0, 255) as u8;
    }

    let d1 = 1 + g_along_dir1;
    let d2 = 1 + g_along_dir2;

    // Strong edge along dir1 (variation across dir1, i.e. along dir2, dominates)
    if (d2 << 10) > d1.saturating_mul(thresh_q10) {
        return ((p_dir1_x16 + 8) >> 4).clamp(0, 255) as u8;
    }

    // Strong edge along dir2 (variation across dir2, i.e. along dir1, dominates)
    if (d1 << 10) > d2.saturating_mul(thresh_q10) {
        return ((p_dir2_x16 + 8) >> 4).clamp(0, 255) as u8;
    }

    // Smooth or textured region: reciprocal-free directional blend
    // w1 = 1 / (1 + g1^k), w2 = 1 / (1 + g2^k)  =>  w1 / (w1 + w2) = (1 + g2^k) / (2 + g1^k + g2^k)
    let w_dir1 = 1.0 + fast_pow_u32(g_along_dir2 as f32, exponent);
    let w_dir2 = 1.0 + fast_pow_u32(g_along_dir1 as f32, exponent);

    let num = w_dir1 * (p_dir1_x16 as f32) + w_dir2 * (p_dir2_x16 as f32);
    let den = 16.0 * (w_dir1 + w_dir2);
    if !num.is_finite() || !den.is_finite() || den <= 0.0 {
        // Overflow fallback for very high exponents: pick the smoother direction or average on tie.
        let chosen = if g_along_dir1 < g_along_dir2 {
            p_dir1_x16
        } else if g_along_dir2 < g_along_dir1 {
            p_dir2_x16
        } else {
            (p_dir1_x16 + p_dir2_x16) / 2
        };
        return ((chosen + 8) >> 4).clamp(0, 255) as u8;
    }

    let blended = (num / den).clamp(0.0, 255.0);
    (blended + 0.5) as u8
}

/// Computes `base^exp` without calling `f32::powf` (avoiding software `libm` in Wasm).
#[inline(always)]
fn fast_pow_u32(mut base: f32, mut exp: u32) -> f32 {
    if exp == 5 {
        let b2 = base * base;
        return b2 * b2 * base;
    }
    let mut acc = 1.0_f32;
    while exp != 0 {
        if (exp & 1) != 0 {
            acc *= base;
        }
        exp >>= 1;
        if exp != 0 {
            base *= base;
        }
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_constant_image() -> Result<(), DcciError> {
        let src = vec![142u8; 7 * 5];
        let out = upscale_dcci_2x(&src, 7, 5)?;
        assert_eq!(out.len(), 14 * 10);
        assert!(out.iter().all(|&px| px == 142));
        Ok(())
    }

    #[test]
    fn preserves_sharp_45_degree_diagonal_without_blur() -> Result<(), DcciError> {
        // 6x6 image with a clean 45-degree `/` step edge: x + y <= 5 is 0 (ink), else 255 (paper)
        let (w, h) = (6, 6);
        let mut src = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                if let Some(slot) = src.get_mut(y * w + x) {
                    *slot = if x + y <= 5 { 0 } else { 255 };
                }
            }
        }
        let out = upscale_dcci_2x(&src, w, h)?;

        // Center diagonal midpoint at LR (x=2, y=2) -> HR (5, 5) lies between
        // LR (3, 2)=0 and LR (2, 3)=0 along `/`, while LR (2, 2)=0 and LR (3, 3)=255 across `\`.
        // DCCI follows `/` and keeps the midpoint 0 instead of blurring toward ~128.
        assert_eq!(out.get(5 * (2 * w) + 5).copied(), Some(0));
        Ok(())
    }

    #[test]
    fn handles_tiny_dimensions_and_even_grid_identity() -> Result<(), DcciError> {
        assert!(upscale_dcci_2x(&[], 0, 0)?.is_empty());
        assert_eq!(upscale_dcci_2x(&[99], 1, 1)?, vec![99, 99, 99, 99]);

        let src_2x3 = [10u8, 20, 30, 40, 50, 60];
        let out_2x3 = upscale_dcci_2x(&src_2x3, 2, 3)?;
        assert_eq!(out_2x3.len(), 4 * 6);
        for y in 0..3 {
            for x in 0..2 {
                assert_eq!(
                    out_2x3.get((2 * y) * 4 + (2 * x)).copied(),
                    src_2x3.get(y * 2 + x).copied()
                );
            }
        }

        // Larger interior-exercising image (13x11 -> 26x22) preserves all even samples.
        let (w, h) = (13usize, 11usize);
        let src: Vec<u8> = (0..(w * h)).map(|i| ((i * 37 + 11) % 256) as u8).collect();
        let out = upscale_dcci_2x(&src, w, h)?;
        assert_eq!(out.len(), 4 * w * h);
        for y in 0..h {
            for x in 0..w {
                assert_eq!(
                    out.get((2 * y) * (2 * w) + (2 * x)).copied(),
                    src.get(y * w + x).copied()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn parses_params_and_rejects_unsupported_zoom_and_threshold() -> Result<(), DcciError> {
        assert_eq!(DcciParams::parse_arg("default")?, DcciParams::default());
        assert_eq!(DcciParams::parse_arg("2")?, DcciParams::default());
        assert_eq!(
            DcciParams::parse_arg("1.3,3")?,
            DcciParams { threshold: 1.3, exponent: 3, zoom_ratio: 2 }
        );
        assert_eq!(
            DcciParams::parse_arg("1.25,4,2")?,
            DcciParams { threshold: 1.25, exponent: 4, zoom_ratio: 2 }
        );
        assert_eq!(
            DcciParams::parse_arg("threshold=1.35,exponent=3,zoom=2")?,
            DcciParams { threshold: 1.35, exponent: 3, zoom_ratio: 2 }
        );
        assert_eq!(
            DcciParams::parse_arg("ratio=2,exponent=2")?,
            DcciParams { threshold: 1.15, exponent: 2, zoom_ratio: 2 }
        );

        assert_eq!(DcciParams::parse_arg("1"), Err(DcciError::UnsupportedZoomRatio(1)));
        assert_eq!(DcciParams::parse_arg("3"), Err(DcciError::UnsupportedZoomRatio(3)));
        assert_eq!(DcciParams::parse_arg("1.15,5,4"), Err(DcciError::UnsupportedZoomRatio(4)));
        assert_eq!(DcciParams::parse_arg("zoom=3"), Err(DcciError::UnsupportedZoomRatio(3)));
        assert_eq!(DcciParams::parse_arg("threshold=0.9"), Err(DcciError::InvalidThreshold));
        assert_eq!(DcciParams::parse_arg("threshold=NaN"), Err(DcciError::InvalidThreshold));
        assert!(DcciParams::parse_arg("unknown=1").is_err());
        assert!(DcciParams::parse_arg("threshold=1.2,threshold=1.3").is_err());

        assert_eq!(DcciParams::default().scaled_wolf_window_size(15), 31);
        assert_eq!(DcciParams::default().scaled_wolf_window_size(7), 15);
        assert_eq!(DcciParams::default().scaled_wolf_window_size(1), 3);

        // High exponents remain finite and never panic.
        let high_exp = DcciParams::new(1.15, 25, 2)?;
        let sample =
            vec![10u8, 200, 30, 240, 50, 180, 70, 220, 90, 160, 110, 210, 130, 140, 150, 170];
        let out = upscale_dcci_2x_with_params(&sample, 4, 4, high_exp)?;
        assert_eq!(out.len(), 64);

        // Unsupported zoom rejected directly by upscale_dcci_2x_into.
        let mut dst = vec![0u8; 64];
        let bad = DcciParams { threshold: 1.15, exponent: 5, zoom_ratio: 4 };
        assert_eq!(
            upscale_dcci_2x_into(&sample, 4, 4, &mut dst, bad),
            Err(DcciError::UnsupportedZoomRatio(4))
        );
        Ok(())
    }

    #[test]
    fn fast_interior_paths_match_clamped_reference_exactly() -> Result<(), DcciError> {
        let (w, h) = (19usize, 17usize);
        let mut src = vec![0u8; w * h];
        let mut state = 0x1357_9BDF_2468_ACE0u64;
        for slot in &mut src {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *slot = (state & 0xFF) as u8;
        }

        let params = DcciParams::new(1.25, 3, 2)?;
        let actual = upscale_dcci_2x_with_params(&src, w, h, params)?;

        // Compute pure clamped reference over the full grid (no interior fast-path slicing).
        let dst_w = w * 2;
        let dst_h = h * 2;
        let w_i = w as isize;
        let h_i = h as isize;
        let thresh_q10 = (params.threshold.clamp(1.0, 2300.0) * 1024.0 + 0.5) as u32;
        let mut expected = vec![0u8; dst_w * dst_h];

        for y in 0..h {
            for x in 0..w {
                if let (Some(&px), Some(slot)) =
                    (src.get(y * w + x), expected.get_mut((2 * y) * dst_w + 2 * x))
                {
                    *slot = px;
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let block = load_lr_4x4_clamped(&src, w, w_i, h_i, x as isize, y as isize);
                if let Some(slot) = expected.get_mut((2 * y + 1) * dst_w + (2 * x + 1)) {
                    *slot = eval_pass1(block, thresh_q10, params.exponent);
                }
            }
        }
        for j in 0..dst_h {
            fill_pass2_clamped_range(
                &mut expected,
                w_i,
                h_i,
                dst_w,
                j,
                (j & 1) ^ 1,
                dst_w,
                thresh_q10,
                params.exponent,
            );
        }

        assert_eq!(actual, expected);
        Ok(())
    }
}
