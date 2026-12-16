//! ITU-T T.88 Clause 6.2 & 7.4.6 Generic Region arithmetic encoder (`MMR = 0`).
//!
//! Supports all four arithmetic templates (`GBTEMPLATE = 0..=3`), adaptive
//! template (`AT`) pixel offsets, and optional typical prediction (`TPGDON`).

use crate::{
    bitmap::BitImage,
    mq::{ContextState, MqEncoder},
    segment::RegionSegmentInfo,
};

/// Arithmetic template selection (`GBTEMPLATE` / `SDTEMPLATE`, Figures 3–6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GenericTemplate {
    /// 16-pixel template with 4 adaptive template pixels (65,536 contexts).
    #[default]
    Template0 = 0,
    /// 13-pixel template with 1 adaptive template pixel (8,192 contexts).
    Template1 = 1,
    /// 10-pixel template with 1 adaptive template pixel (1,024 contexts).
    Template2 = 2,
    /// 10-pixel single-previous-row template with 1 adaptive template pixel (1,024 contexts).
    Template3 = 3,
}

impl GenericTemplate {
    /// Number of MQ contexts required by this template.
    #[inline]
    #[must_use]
    pub const fn context_count(self) -> usize {
        match self {
            Self::Template0 => 1 << 16,
            Self::Template1 => 1 << 13,
            Self::Template2 | Self::Template3 => 1 << 10,
        }
    }

    /// Number of adaptive template (`AT`) pixels serialized in the header.
    #[inline]
    #[must_use]
    pub const fn at_pixel_count(self) -> usize {
        match self {
            Self::Template0 => 4,
            Self::Template1 | Self::Template2 | Self::Template3 => 1,
        }
    }

    /// Default nominal adaptive template pixel offsets `(dx, dy)`.
    #[inline]
    #[must_use]
    pub const fn default_at_pixels(self) -> [(i8, i8); 4] {
        match self {
            Self::Template0 => [(3, -1), (-3, -1), (2, -2), (-2, -2)],
            Self::Template1 => [(3, -1), (0, 0), (0, 0), (0, 0)],
            Self::Template2 | Self::Template3 => [(2, -1), (0, 0), (0, 0), (0, 0)],
        }
    }

    /// Special `SLTP` context index used when `TPGDON = 1` (Clause 6.2.5.7).
    #[inline]
    #[must_use]
    pub const fn sltp_context(self) -> usize {
        match self {
            Self::Template0 => 0x9B25,
            Self::Template1 => 0x0795,
            Self::Template2 => 0x00E5,
            Self::Template3 => 0x0195,
        }
    }

    /// Appends the `GBAT` / `SDAT` bytes (`2 * at_pixel_count` signed bytes) to `out`.
    pub fn write_at_bytes(self, at_pixels: [(i8, i8); 4], out: &mut Vec<u8>) {
        let count = self.at_pixel_count();
        for &(dx, dy) in at_pixels.iter().take(count) {
            out.push(dx.cast_unsigned());
            out.push(dy.cast_unsigned());
        }
    }
}

/// Configuration for encoding a Generic Region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenericRegionParams {
    /// Context template (`0..=3`).
    pub template: GenericTemplate,
    /// Enable typical prediction (`TPGDON`, Clause 6.2.5.7).
    pub tpgdon: bool,
    /// Adaptive template pixel coordinates `(dx, dy)`.
    pub at_pixels: [(i8, i8); 4],
}

impl GenericRegionParams {
    /// Creates parameters using default nominal `AT` coordinates for `template`.
    #[must_use]
    pub const fn new(template: GenericTemplate, tpgdon: bool) -> Self {
        Self { template, tpgdon, at_pixels: template.default_at_pixels() }
    }

    /// Returns `true` if `at_pixels` match the nominal template defaults.
    #[inline]
    #[must_use]
    pub fn uses_nominal_at(&self) -> bool {
        let defaults = self.template.default_at_pixels();
        let count = self.template.at_pixel_count();
        self.at_pixels.get(..count) == defaults.get(..count)
    }
}

/// Encodes `bitmap` into an existing `mq` encoder sharing `contexts` (Clause 6.2.5).
///
/// `contexts` must have at least `params.template.context_count()` entries.
/// This entry point is shared by standalone generic regions and symbol dictionary
/// bitmap coding (Clause 6.5.9).
pub fn encode_generic_bitmap_into(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState],
    bitmap: &BitImage,
    params: &GenericRegionParams,
) {
    let width = bitmap.width();
    let height = bitmap.height();
    if width == 0 || height == 0 {
        return;
    }

    if params.uses_nominal_at() {
        let handled = match params.template {
            GenericTemplate::Template0 => {
                if let Some(ctx_arr) = contexts
                    .get_mut(..65_536)
                    .and_then(|s| <&mut [ContextState; 65_536]>::try_from(s).ok())
                {
                    encode_nominal_t0(mq, ctx_arr, bitmap, params.tpgdon);
                    true
                } else {
                    false
                }
            }
            GenericTemplate::Template1 => {
                if let Some(ctx_arr) = contexts
                    .get_mut(..8_192)
                    .and_then(|s| <&mut [ContextState; 8_192]>::try_from(s).ok())
                {
                    encode_nominal_t1(mq, ctx_arr, bitmap, params.tpgdon);
                    true
                } else {
                    false
                }
            }
            GenericTemplate::Template2 => {
                if let Some(ctx_arr) = contexts
                    .get_mut(..1_024)
                    .and_then(|s| <&mut [ContextState; 1_024]>::try_from(s).ok())
                {
                    encode_nominal_t2(mq, ctx_arr, bitmap, params.tpgdon);
                    true
                } else {
                    false
                }
            }
            GenericTemplate::Template3 => {
                if let Some(ctx_arr) = contexts
                    .get_mut(..1_024)
                    .and_then(|s| <&mut [ContextState; 1_024]>::try_from(s).ok())
                {
                    encode_nominal_t3(mq, ctx_arr, bitmap, params.tpgdon);
                    true
                } else {
                    false
                }
            }
        };
        if !handled {
            encode_custom_at(mq, contexts, bitmap, params);
        }
    } else {
        encode_custom_at(mq, contexts, bitmap, params);
    }
}

/// Encodes a complete Generic Region segment data payload (Clause 7.4.6).
///
/// Covers Immediate (Type 38), Immediate Lossless (Type 39), and Intermediate (Type 36)
/// segment payloads.
#[must_use]
pub fn encode_generic_region_segment(
    bitmap: &BitImage,
    region_info: &RegionSegmentInfo,
    params: &GenericRegionParams,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(18 + 8 + bitmap.as_bytes().len() / 4 + 16);
    region_info.write_to(&mut payload);

    // 7.4.6.2 Generic region segment flags (MMR = 0).
    let flags = ((params.template as u8) << 1) | (u8::from(params.tpgdon) << 3);
    payload.push(flags);

    // 7.4.6.3 Generic region segment AT flags.
    params.template.write_at_bytes(params.at_pixels, &mut payload);

    let mut mq = MqEncoder::with_prefix(payload);
    let mut contexts = vec![ContextState::new(); params.template.context_count()];
    encode_generic_bitmap_into(&mut mq, &mut contexts, bitmap, params);
    mq.finish()
}

/// Encodes a Generic Region segment payload, aborting early and returning `None` if the
/// encoded payload would exceed `max_bytes` (inclusive).
pub(crate) fn encode_generic_region_segment_bounded(
    bitmap: &BitImage,
    region_info: &RegionSegmentInfo,
    params: &GenericRegionParams,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let init_cap = (18 + 8 + bitmap.as_bytes().len() / 4 + 16).min(max_bytes.saturating_add(32));
    let mut payload = Vec::with_capacity(init_cap);
    region_info.write_to(&mut payload);

    let flags = ((params.template as u8) << 1) | (u8::from(params.tpgdon) << 3);
    payload.push(flags);
    params.template.write_at_bytes(params.at_pixels, &mut payload);
    if payload.len() > max_bytes {
        return None;
    }

    let mut mq = MqEncoder::with_prefix_and_limit(payload, max_bytes.saturating_add(1));
    let mut contexts = vec![ContextState::new(); params.template.context_count()];
    encode_generic_bitmap_into(&mut mq, &mut contexts, bitmap, params);
    if mq.is_over_limit() {
        return None;
    }
    let finished = mq.finish();
    (finished.len() <= max_bytes).then_some(finished)
}

#[inline]
fn row_equals_prev(bitmap: &BitImage, y: u32) -> bool {
    let Some(cur) = bitmap.row(y) else {
        return true;
    };
    if y == 0 { cur.iter().all(|&b| b == 0) } else { bitmap.row(y - 1) == Some(cur) }
}

#[inline]
fn maybe_skip_typical_row(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState],
    bitmap: &BitImage,
    y: u32,
    ltp: &mut u8,
    sltp_ctx: usize,
) -> bool {
    let is_typical = u8::from(row_equals_prev(bitmap, y));
    let sltp = is_typical ^ *ltp;
    if let Some(cx) = contexts.get_mut(sltp_ctx) {
        mq.encode(cx, sltp);
    }
    *ltp = is_typical;
    *ltp != 0
}

#[inline]
fn maybe_skip_typical_row_slices(
    mq: &mut MqEncoder,
    sltp_cx: &mut ContextState,
    row0: &[u8],
    prev_row1: &[u8],
    ltp: &mut u8,
) -> bool {
    let is_typical = u8::from(if prev_row1.is_empty() {
        row0.iter().all(|&b| b == 0)
    } else {
        row0 == prev_row1
    });
    let sltp = is_typical ^ *ltp;
    mq.encode(sltp_cx, sltp);
    *ltp = is_typical;
    *ltp != 0
}

fn encode_nominal_t0(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 65_536],
    bitmap: &BitImage,
    tpgdon: bool,
) {
    let width = bitmap.width();
    let stride = bitmap.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = GenericTemplate::Template0.sltp_context();
    let mut ltp = 0u8;
    let mut prev_row2: &[u8] = &[];
    let mut prev_row1: &[u8] = &[];

    for row0 in bitmap.as_bytes().chunks_exact(stride) {
        if mq.is_over_limit() {
            return;
        }
        if tpgdon
            && let Some(sltp_cx) = contexts.get_mut(sltp_ctx)
            && maybe_skip_typical_row_slices(mq, sltp_cx, row0, prev_row1, &mut ltp)
        {
            prev_row2 = prev_row1;
            prev_row1 = row0;
            continue;
        }

        let mut w2 = u32::from(prev_row2.first().copied().unwrap_or(0)) << 8;
        let mut w1 = u32::from(prev_row1.first().copied().unwrap_or(0)) << 8;
        let mut r0 = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            w2 |= u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
            w1 |= u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = row0.get(bx).copied().unwrap_or(0);

            if ((w2 & 0x0003_FFC0) | (w1 & 0x0007_FFE0) | (r0 & 0x0F) | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                w2 <<= 8;
                w1 <<= 8;
                r0 = 0;
                bx += 1;
                while bx < full_bytes {
                    let nb0 = row0.get(bx).copied().unwrap_or(0);
                    let n2 = w2 | u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
                    let n1 = w1 | u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
                    if ((n2 & 0x0003_FFC0) | (n1 & 0x0007_FFE0) | u32::from(nb0)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    w2 = n2 << 8;
                    w1 = n1 << 8;
                    bx += 1;
                }
                if let Some(cx0) = contexts.get_mut(0) {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let ctx = ((w2 >> 2) & 0xF800) | ((w1 >> 8) & 0x07F0) | (r0 & 0x000F);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut(usize::from(ctx as u16)) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = row0.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let ctx = ((w2 >> 2) & 0xF800) | ((w1 >> 8) & 0x07F0) | (r0 & 0x000F);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut(usize::from(ctx as u16)) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
        }

        prev_row2 = prev_row1;
        prev_row1 = row0;
    }
}

fn encode_nominal_t1(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 8_192],
    bitmap: &BitImage,
    tpgdon: bool,
) {
    let width = bitmap.width();
    let stride = bitmap.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = GenericTemplate::Template1.sltp_context();
    let mut ltp = 0u8;
    let mut prev_row2: &[u8] = &[];
    let mut prev_row1: &[u8] = &[];

    for row0 in bitmap.as_bytes().chunks_exact(stride) {
        if mq.is_over_limit() {
            return;
        }
        if tpgdon
            && let Some(sltp_cx) = contexts.get_mut(sltp_ctx)
            && maybe_skip_typical_row_slices(mq, sltp_cx, row0, prev_row1, &mut ltp)
        {
            prev_row2 = prev_row1;
            prev_row1 = row0;
            continue;
        }

        let mut w2 = u32::from(prev_row2.first().copied().unwrap_or(0)) << 8;
        let mut w1 = u32::from(prev_row1.first().copied().unwrap_or(0)) << 8;
        let mut r0 = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            w2 |= u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
            w1 |= u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = row0.get(bx).copied().unwrap_or(0);

            if ((w2 & 0x0001_FFC0) | (w1 & 0x0003_FFE0) | (r0 & 0x07) | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                w2 <<= 8;
                w1 <<= 8;
                r0 = 0;
                bx += 1;
                while bx < full_bytes {
                    let nb0 = row0.get(bx).copied().unwrap_or(0);
                    let n2 = w2 | u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
                    let n1 = w1 | u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
                    if ((n2 & 0x0001_FFC0) | (n1 & 0x0003_FFE0) | u32::from(nb0)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    w2 = n2 << 8;
                    w1 = n1 << 8;
                    bx += 1;
                }
                if let Some(cx0) = contexts.get_mut(0) {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let ctx = ((w2 >> 4) & 0x1E00) | ((w1 >> 9) & 0x01F8) | (r0 & 0x0007);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = row0.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let ctx = ((w2 >> 4) & 0x1E00) | ((w1 >> 9) & 0x01F8) | (r0 & 0x0007);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
        }

        prev_row2 = prev_row1;
        prev_row1 = row0;
    }
}

fn encode_nominal_t2(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 1_024],
    bitmap: &BitImage,
    tpgdon: bool,
) {
    let width = bitmap.width();
    let stride = bitmap.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = GenericTemplate::Template2.sltp_context();
    let mut ltp = 0u8;
    let mut prev_row2: &[u8] = &[];
    let mut prev_row1: &[u8] = &[];

    for row0 in bitmap.as_bytes().chunks_exact(stride) {
        if mq.is_over_limit() {
            return;
        }
        if tpgdon
            && let Some(sltp_cx) = contexts.get_mut(sltp_ctx)
            && maybe_skip_typical_row_slices(mq, sltp_cx, row0, prev_row1, &mut ltp)
        {
            prev_row2 = prev_row1;
            prev_row1 = row0;
            continue;
        }

        let mut w2 = u32::from(prev_row2.first().copied().unwrap_or(0)) << 8;
        let mut w1 = u32::from(prev_row1.first().copied().unwrap_or(0)) << 8;
        let mut r0 = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            w2 |= u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
            w1 |= u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = row0.get(bx).copied().unwrap_or(0);

            if ((w2 & 0x0001_FF80) | (w1 & 0x0003_FFC0) | (r0 & 0x03) | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                w2 <<= 8;
                w1 <<= 8;
                r0 = 0;
                bx += 1;
                while bx < full_bytes {
                    let nb0 = row0.get(bx).copied().unwrap_or(0);
                    let n2 = w2 | u32::from(prev_row2.get(bx + 1).copied().unwrap_or(0));
                    let n1 = w1 | u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
                    if ((n2 & 0x0001_FF80) | (n1 & 0x0003_FFC0) | u32::from(nb0)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    w2 = n2 << 8;
                    w1 = n1 << 8;
                    bx += 1;
                }
                if let Some(cx0) = contexts.get_mut(0) {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let ctx = ((w2 >> 7) & 0x0380) | ((w1 >> 11) & 0x007C) | (r0 & 0x0003);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = row0.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let ctx = ((w2 >> 7) & 0x0380) | ((w1 >> 11) & 0x007C) | (r0 & 0x0003);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                w2 <<= 1;
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
        }

        prev_row2 = prev_row1;
        prev_row1 = row0;
    }
}

fn encode_nominal_t3(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 1_024],
    bitmap: &BitImage,
    tpgdon: bool,
) {
    let width = bitmap.width();
    let stride = bitmap.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = GenericTemplate::Template3.sltp_context();
    let mut ltp = 0u8;
    let mut prev_row1: &[u8] = &[];

    for row0 in bitmap.as_bytes().chunks_exact(stride) {
        if mq.is_over_limit() {
            return;
        }
        if tpgdon
            && let Some(sltp_cx) = contexts.get_mut(sltp_ctx)
            && maybe_skip_typical_row_slices(mq, sltp_cx, row0, prev_row1, &mut ltp)
        {
            prev_row1 = row0;
            continue;
        }

        let mut w1 = u32::from(prev_row1.first().copied().unwrap_or(0)) << 8;
        let mut r0 = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            w1 |= u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = row0.get(bx).copied().unwrap_or(0);

            if ((w1 & 0x0007_FFC0) | (r0 & 0x0F) | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                w1 <<= 8;
                r0 = 0;
                bx += 1;
                while bx < full_bytes {
                    let nb0 = row0.get(bx).copied().unwrap_or(0);
                    let n1 = w1 | u32::from(prev_row1.get(bx + 1).copied().unwrap_or(0));
                    if ((n1 & 0x0007_FFC0) | u32::from(nb0)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    w1 = n1 << 8;
                    bx += 1;
                }
                if let Some(cx0) = contexts.get_mut(0) {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let ctx = ((w1 >> 9) & 0x03F0) | (r0 & 0x000F);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = row0.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let ctx = ((w1 >> 9) & 0x03F0) | (r0 & 0x000F);
                let pix = cur >> 7;
                cur <<= 1;
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                w1 <<= 1;
                r0 = (r0 << 1) | u32::from(pix);
            }
        }

        prev_row1 = row0;
    }
}

fn encode_custom_at(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState],
    bitmap: &BitImage,
    params: &GenericRegionParams,
) {
    let width = bitmap.width();
    let height = bitmap.height();
    let sltp_ctx = params.template.sltp_context();
    let mut ltp = 0u8;

    for y in 0..height {
        if params.tpgdon && maybe_skip_typical_row(mq, contexts, bitmap, y, &mut ltp, sltp_ctx) {
            continue;
        }
        let yi = y as i32;
        for x in 0..width {
            let ctx = generic_context_at(bitmap, x as i32, yi, params.template, params.at_pixels);
            let pix = bitmap.pixel(x, y);
            if let Some(cx) = contexts.get_mut(ctx) {
                mq.encode(cx, pix);
            }
        }
    }
}

/// Computes the exact ITU-T T.88 generic context index for `(x, y)` with arbitrary `AT` offsets.
#[inline]
pub(crate) fn generic_context_at(
    bitmap: &BitImage,
    x: i32,
    y: i32,
    template: GenericTemplate,
    at: [(i8, i8); 4],
) -> usize {
    let p = |dx: i32, dy: i32| -> usize { usize::from(bitmap.pixel_signed(x + dx, y + dy)) };
    let [(ax1, ay1), (ax2, ay2), (ax3, ay3), (ax4, ay4)] = at;
    match template {
        GenericTemplate::Template0 => {
            (p(i32::from(ax4), i32::from(ay4)) << 15)
                | (p(-1, -2) << 14)
                | (p(0, -2) << 13)
                | (p(1, -2) << 12)
                | (p(i32::from(ax3), i32::from(ay3)) << 11)
                | (p(i32::from(ax2), i32::from(ay2)) << 10)
                | (p(-2, -1) << 9)
                | (p(-1, -1) << 8)
                | (p(0, -1) << 7)
                | (p(1, -1) << 6)
                | (p(2, -1) << 5)
                | (p(i32::from(ax1), i32::from(ay1)) << 4)
                | (p(-4, 0) << 3)
                | (p(-3, 0) << 2)
                | (p(-2, 0) << 1)
                | p(-1, 0)
        }
        GenericTemplate::Template1 => {
            (p(-1, -2) << 12)
                | (p(0, -2) << 11)
                | (p(1, -2) << 10)
                | (p(2, -2) << 9)
                | (p(-2, -1) << 8)
                | (p(-1, -1) << 7)
                | (p(0, -1) << 6)
                | (p(1, -1) << 5)
                | (p(2, -1) << 4)
                | (p(i32::from(ax1), i32::from(ay1)) << 3)
                | (p(-3, 0) << 2)
                | (p(-2, 0) << 1)
                | p(-1, 0)
        }
        GenericTemplate::Template2 => {
            (p(-1, -2) << 9)
                | (p(0, -2) << 8)
                | (p(1, -2) << 7)
                | (p(-2, -1) << 6)
                | (p(-1, -1) << 5)
                | (p(0, -1) << 4)
                | (p(1, -1) << 3)
                | (p(i32::from(ax1), i32::from(ay1)) << 2)
                | (p(-2, 0) << 1)
                | p(-1, 0)
        }
        GenericTemplate::Template3 => {
            (p(-3, -1) << 9)
                | (p(-2, -1) << 8)
                | (p(-1, -1) << 7)
                | (p(0, -1) << 6)
                | (p(1, -1) << 5)
                | (p(i32::from(ax1), i32::from(ay1)) << 4)
                | (p(-4, 0) << 3)
                | (p(-3, 0) << 2)
                | (p(-2, 0) << 1)
                | p(-1, 0)
        }
    }
}

/// Companion arithmetic generic bitmap decoder for internal verification tests.
#[cfg(test)]
pub(crate) fn decode_generic_bitmap_into(
    mq: &mut crate::mq::MqDecoder<'_>,
    contexts: &mut [ContextState],
    width: u32,
    height: u32,
    params: &GenericRegionParams,
) -> Result<BitImage, crate::bitmap::BitmapError> {
    let mut out = BitImage::try_new(width, height)?;
    let sltp_ctx = params.template.sltp_context();
    let mut ltp = 0u8;

    for y in 0..height {
        if params.tpgdon {
            let sltp = contexts.get_mut(sltp_ctx).map_or(0, |cx| mq.decode(cx));
            ltp ^= sltp;
            if ltp != 0 {
                if y > 0
                    && let Some(prev) = out.row(y - 1).map(<[u8]>::to_vec)
                    && let Some(cur) = out.row_mut(y)
                {
                    cur.copy_from_slice(&prev);
                }
                continue;
            }
        }
        let yi = y as i32;
        for x in 0..width {
            let ctx = generic_context_at(&out, x as i32, yi, params.template, params.at_pixels);
            let pix = contexts.get_mut(ctx).map_or(0, |cx| mq.decode(cx));
            if pix != 0 {
                out.set_pixel(x, y, 1);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        GenericRegionParams, GenericTemplate, decode_generic_bitmap_into,
        encode_generic_bitmap_into, encode_generic_region_segment,
    };
    use crate::{
        bitmap::BitImage,
        mq::{ContextState, MqDecoder, MqEncoder},
        segment::{
            CombinationOperator, PageInfo, RegionSegmentInfo, SegmentType, write_file_header,
            write_segment,
        },
        test_util::decode_standalone_with_jbig2dec,
    };

    fn make_pattern(width: u32, height: u32, kind: u8) -> BitImage {
        let Ok(mut img) = BitImage::try_new(width, height) else {
            return BitImage::from_packed_bytes(0, 0, Vec::new())
                .unwrap_or_else(|_| unreachable!());
        };
        let mut seed = 0xCAFE_BABE_1234_5678u64 ^ (u64::from(width) << 16) ^ u64::from(height);
        for y in 0..height {
            for x in 0..width {
                let on = match kind {
                    0 => false,                                                 // blank white
                    1 => true,                                                  // solid black
                    2 => ((x + y) & 1) == 0,                                    // checkerboard
                    3 => x == 0 || y == 0 || x + 1 == width || y + 1 == height, // border
                    4 => x == y || (x + y + 1) == width || y % 5 == 0,          // diag + bars
                    5 => (y / 4) % 2 == 0 && (x % 7) < 4, // repeated rows (TPGDON)
                    _ => {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed & 3) == 0
                    }
                };
                if on {
                    img.set_pixel(x, y, 1);
                }
            }
        }
        img
    }

    fn wrap_generic_standalone(bitmap: &BitImage, params: &GenericRegionParams) -> Vec<u8> {
        let mut file = Vec::new();
        write_file_header(&mut file, 1);
        let page_info = PageInfo::lossless(bitmap.width(), bitmap.height(), false).encode();
        write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
        let region_info =
            RegionSegmentInfo::new(bitmap.width(), bitmap.height(), 0, 0, CombinationOperator::Or);
        let payload = encode_generic_region_segment(bitmap, &region_info, params);
        write_segment(&mut file, 1, SegmentType::ImmediateGenericRegion, &[], 1, &payload);
        write_segment(&mut file, 2, SegmentType::EndOfPage, &[], 1, &[]);
        write_segment(&mut file, 3, SegmentType::EndOfFile, &[], 0, &[]);
        file
    }

    #[test]
    fn all_templates_and_tpgdon_roundtrip_internal_and_jbig2dec() {
        let templates = [
            GenericTemplate::Template0,
            GenericTemplate::Template1,
            GenericTemplate::Template2,
            GenericTemplate::Template3,
        ];
        let dims: &[(u32, u32)] = if cfg!(miri) {
            &[(1, 1), (7, 1), (13, 11)]
        } else {
            &[(1, 1), (1, 7), (7, 1), (8, 8), (17, 23), (64, 33), (301, 419)]
        };

        for template in templates {
            for tpgdon in [false, true] {
                let params = GenericRegionParams::new(template, tpgdon);
                for &(w, h) in dims {
                    let kinds: &[u8] = if cfg!(miri) {
                        &[2, 5, 6]
                    } else if w > 100 {
                        &[4, 5, 6]
                    } else {
                        &[0, 1, 2, 3, 4, 5, 6]
                    };
                    for &kind in kinds {
                        let img = make_pattern(w, h, kind);

                        // Fast internal roundtrip verifies sliding window vs reference context fn.
                        let mut mq = MqEncoder::new();
                        let mut enc_ctx = vec![ContextState::new(); template.context_count()];
                        encode_generic_bitmap_into(&mut mq, &mut enc_ctx, &img, &params);
                        let arith = mq.finish();

                        let mut dmq = MqDecoder::new(&arith);
                        let mut dec_ctx = vec![ContextState::new(); template.context_count()];
                        let decoded_internal =
                            decode_generic_bitmap_into(&mut dmq, &mut dec_ctx, w, h, &params);
                        assert_eq!(
                            decoded_internal.as_ref().ok(),
                            Some(&img),
                            "internal mismatch tpl={template:?} tpgdon={tpgdon} {w}x{h} kind={kind}"
                        );

                        // Independent verification via jbig2dec CLI when installed.
                        if w >= 17 || kind == 2 || (w == 1 && h == 1) {
                            let jb2 = wrap_generic_standalone(&img, &params);
                            if let Some(ext) = decode_standalone_with_jbig2dec(&jb2) {
                                assert_eq!(
                                    ext, img,
                                    "jbig2dec mismatch tpl={template:?} tpgdon={tpgdon} {w}x{h} kind={kind}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn custom_at_pixels_match_jbig2dec() {
        let img = make_pattern(37, 29, 6);
        let params = GenericRegionParams {
            template: GenericTemplate::Template0,
            tpgdon: false,
            at_pixels: [(4, -1), (-4, -1), (3, -2), (-3, -2)],
        };
        let jb2 = wrap_generic_standalone(&img, &params);
        if let Some(ext) = decode_standalone_with_jbig2dec(&jb2) {
            assert_eq!(ext, img);
        }
    }
}
