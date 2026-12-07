//! ITU-T T.88 Clause 6.3 & 7.4.7 Generic Refinement Region arithmetic encoder.
//!
//! Supports both two-plane refinement templates (`GRTEMPLATE = 0` with 13-bit
//! context and 2 adaptive pixels, and `GRTEMPLATE = 1` with 10-bit fixed
//! context), arbitrary signed `(GRREFERENCEDX, GRREFERENCEDY)` offsets, and
//! optional typical prediction (`TPGRON`).

use crate::{
    bitmap::BitImage,
    mq::{ContextState, MqEncoder},
    segment::RegionSegmentInfo,
};

/// Generic refinement template selection (`GRTEMPLATE` / `SBRTEMPLATE`, Figures 12–13).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RefinementTemplate {
    /// 13-pixel two-plane template (4 target + 9 reference) with 2 `GRAT` pixels (8,192 contexts).
    #[default]
    Template0 = 0,
    /// 10-pixel fixed two-plane template (4 target + 6 reference), no `GRAT` bytes (1,024 contexts).
    Template1 = 1,
}

impl RefinementTemplate {
    /// Number of MQ contexts required by this refinement template.
    #[inline]
    #[must_use]
    pub const fn context_count(self) -> usize {
        match self {
            Self::Template0 => 1 << 13,
            Self::Template1 => 1 << 10,
        }
    }

    /// Default nominal `GRAT` pixel offsets `[(GRATX1, GRATY1), (GRATX2, GRATY2)]`.
    #[inline]
    #[must_use]
    pub const fn default_at_pixels() -> [(i8, i8); 2] {
        [(-1, -1), (-1, -1)]
    }

    /// Special `SLTP` context index used when `TPGRON = 1` (Clause 6.3.5.6).
    #[inline]
    #[must_use]
    pub const fn sltp_context(self) -> usize {
        match self {
            Self::Template0 => 0x0010,
            Self::Template1 => 0x0008,
        }
    }

    /// Appends the `GRAT` / `SBRAT` bytes (4 bytes for template 0, 0 bytes for template 1).
    pub fn write_at_bytes(self, at_pixels: [(i8, i8); 2], out: &mut Vec<u8>) {
        if self == Self::Template0 {
            let [(ax1, ay1), (ax2, ay2)] = at_pixels;
            out.push(ax1.cast_unsigned());
            out.push(ay1.cast_unsigned());
            out.push(ax2.cast_unsigned());
            out.push(ay2.cast_unsigned());
        }
    }
}

/// Parameters for Clause 6.3 Generic Refinement Region encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefinementParams {
    /// Refinement context template (`0` or `1`).
    pub template: RefinementTemplate,
    /// Enable typical prediction for generic refinement (`TPGRON`, Clause 6.3.5.6).
    pub tpgron: bool,
    /// Horizontal offset `GRREFERENCEDX`: target `(x, y)` maps to reference `(x - ref_dx, y - ref_dy)`.
    pub ref_dx: i32,
    /// Vertical offset `GRREFERENCEDY`: target `(x, y)` maps to reference `(x - ref_dx, y - ref_dy)`.
    pub ref_dy: i32,
    /// Adaptive template pixels `[(GRATX1, GRATY1), (GRATX2, GRATY2)]` (used when `template == Template0`).
    pub at_pixels: [(i8, i8); 2],
}

impl RefinementParams {
    /// Creates refinement parameters using default nominal `GRAT` offsets `(-1, -1)`.
    #[must_use]
    pub const fn new(template: RefinementTemplate, ref_dx: i32, ref_dy: i32, tpgron: bool) -> Self {
        Self {
            template,
            tpgron,
            ref_dx,
            ref_dy,
            at_pixels: RefinementTemplate::default_at_pixels(),
        }
    }

    /// Returns `true` when `at_pixels` equal the nominal `[(-1, -1), (-1, -1)]` positions.
    #[inline]
    #[must_use]
    pub const fn uses_nominal_at(&self) -> bool {
        let [(ax1, ay1), (ax2, ay2)] = self.at_pixels;
        ax1 == -1 && ay1 == -1 && ax2 == -1 && ay2 == -1
    }
}

/// Encodes `target` refined from `reference` into an existing `mq` stream sharing `contexts`.
///
/// Used both for standalone Generic Refinement Region segments (Types 40/42/43) and
/// inline Text Region symbol refinement (Clause 6.4.11).
pub fn encode_refinement_bitmap_into(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState],
    target: &BitImage,
    reference: &BitImage,
    params: &RefinementParams,
) {
    let width = target.width();
    let height = target.height();
    if width == 0 || height == 0 {
        return;
    }

    // Fast sliding-window path for same-size zero-offset nominal refinement (full-page residual).
    if params.uses_nominal_at() {
        let same_aligned = params.ref_dx == 0
            && params.ref_dy == 0
            && reference.width() == width
            && reference.height() == height;
        if same_aligned {
            let handled = match (params.template, params.tpgron) {
                (RefinementTemplate::Template0, false) => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..8_192)
                        .and_then(|s| <&mut [ContextState; 8_192]>::try_from(s).ok())
                    {
                        encode_aligned_nominal_t0::<false>(mq, ctx_arr, target, reference);
                        true
                    } else {
                        false
                    }
                }
                (RefinementTemplate::Template0, true) => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..8_192)
                        .and_then(|s| <&mut [ContextState; 8_192]>::try_from(s).ok())
                    {
                        encode_aligned_nominal_t0::<true>(mq, ctx_arr, target, reference);
                        true
                    } else {
                        false
                    }
                }
                (RefinementTemplate::Template1, false) => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..1_024)
                        .and_then(|s| <&mut [ContextState; 1_024]>::try_from(s).ok())
                    {
                        encode_aligned_nominal_t1::<false>(mq, ctx_arr, target, reference);
                        true
                    } else {
                        false
                    }
                }
                (RefinementTemplate::Template1, true) => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..1_024)
                        .and_then(|s| <&mut [ContextState; 1_024]>::try_from(s).ok())
                    {
                        encode_aligned_nominal_t1::<true>(mq, ctx_arr, target, reference);
                        true
                    } else {
                        false
                    }
                }
            };
            if handled {
                return;
            }
        } else if !params.tpgron {
            let handled = match params.template {
                RefinementTemplate::Template0 => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..8_192)
                        .and_then(|s| <&mut [ContextState; 8_192]>::try_from(s).ok())
                    {
                        encode_unaligned_nominal_t0(
                            mq,
                            ctx_arr,
                            target,
                            reference,
                            params.ref_dx,
                            params.ref_dy,
                        );
                        true
                    } else {
                        false
                    }
                }
                RefinementTemplate::Template1 => {
                    if let Some(ctx_arr) = contexts
                        .get_mut(..1_024)
                        .and_then(|s| <&mut [ContextState; 1_024]>::try_from(s).ok())
                    {
                        encode_unaligned_nominal_t1(
                            mq,
                            ctx_arr,
                            target,
                            reference,
                            params.ref_dx,
                            params.ref_dy,
                        );
                        true
                    } else {
                        false
                    }
                }
            };
            if handled {
                return;
            }
        }
    }

    let sltp_ctx = params.template.sltp_context();
    let mut ltp = 0u8;

    for y in 0..height {
        if mq.is_over_limit() {
            return;
        }
        let yi = y as i32;
        if params.tpgron {
            let can_be_typical =
                row_supports_tpgron(target, reference, yi, params.ref_dx, params.ref_dy);
            let new_ltp = u8::from(can_be_typical);
            let sltp = new_ltp ^ ltp;
            if let Some(cx) = contexts.get_mut(sltp_ctx) {
                mq.encode(cx, sltp);
            }
            ltp = new_ltp;
        }

        for x in 0..width {
            let xi = x as i32;
            let rx = xi - params.ref_dx;
            let ry = yi - params.ref_dy;
            if ltp != 0 && ref_3x3_uniform(reference, rx, ry).is_some() {
                continue;
            }
            let ctx = refinement_context(
                target,
                reference,
                xi,
                yi,
                rx,
                ry,
                params.template,
                params.at_pixels,
            );
            let pix = target.pixel(x, y);
            if let Some(cx) = contexts.get_mut(ctx) {
                mq.encode(cx, pix);
            }
        }
    }
}

/// Encodes a complete Generic Refinement Region segment payload (Clause 7.4.7).
///
/// Covers Intermediate (Type 40), Immediate (Type 42), and Immediate Lossless (Type 43).
#[must_use]
pub fn encode_refinement_region_segment(
    target: &BitImage,
    reference: &BitImage,
    region_info: &RegionSegmentInfo,
    params: &RefinementParams,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(22 + target.as_bytes().len() / 8 + 16);
    region_info.write_to(&mut payload);

    // 7.4.7.2 Generic refinement region segment flags.
    let flags = (params.template as u8) | (u8::from(params.tpgron) << 1);
    payload.push(flags);

    // 7.4.7.3 Generic refinement region segment AT flags.
    params.template.write_at_bytes(params.at_pixels, &mut payload);

    let mut mq = MqEncoder::with_prefix(payload);
    let mut contexts = vec![ContextState::new(); params.template.context_count()];
    encode_refinement_bitmap_into(&mut mq, &mut contexts, target, reference, params);
    mq.finish()
}

/// Encodes a Generic Refinement Region segment payload, aborting early and returning `None`
/// if the encoded payload would exceed `max_bytes` (inclusive).
pub(crate) fn encode_refinement_region_segment_bounded(
    target: &BitImage,
    reference: &BitImage,
    region_info: &RegionSegmentInfo,
    params: &RefinementParams,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let init_cap = (22 + target.as_bytes().len() / 8 + 16).min(max_bytes.saturating_add(32));
    let mut payload = Vec::with_capacity(init_cap);
    region_info.write_to(&mut payload);

    let flags = (params.template as u8) | (u8::from(params.tpgron) << 1);
    payload.push(flags);
    params.template.write_at_bytes(params.at_pixels, &mut payload);
    if payload.len() > max_bytes {
        return None;
    }

    let mut mq = MqEncoder::with_prefix_and_limit(payload, max_bytes.saturating_add(1));
    let mut contexts = vec![ContextState::new(); params.template.context_count()];
    encode_refinement_bitmap_into(&mut mq, &mut contexts, target, reference, params);
    if mq.is_over_limit() {
        return None;
    }
    let finished = mq.finish();
    (finished.len() <= max_bytes).then_some(finished)
}

/// Fast sliding-window Template 0 encoder when `target` and `reference` are aligned (`dx = dy = 0`)
/// with identical dimensions and nominal `GRAT` pixels.
fn encode_aligned_nominal_t0<const TPGRON: bool>(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 8_192],
    target: &BitImage,
    reference: &BitImage,
) {
    let width = target.width();
    let stride = target.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = RefinementTemplate::Template0.sltp_context();
    let mut ltp = 0u8;

    let t_bytes = target.as_bytes();
    let r_bytes = reference.as_bytes();
    let empty: &[u8] = &[];
    let mut t_prev: &[u8] = empty;
    let mut r_prev: &[u8] = empty;
    let mut r_iter = r_bytes.chunks_exact(stride);
    let mut next_r = r_iter.next();

    for (y, t_cur) in t_bytes.chunks_exact(stride).enumerate() {
        if mq.is_over_limit() {
            return;
        }
        let Some(r_cur) = next_r else {
            break;
        };
        let r_next_opt = r_iter.next();
        next_r = r_next_opt;
        let r_next = r_next_opt.unwrap_or(empty);

        if TPGRON {
            let can_be_typical = row_supports_tpgron_aligned(
                t_cur,
                if y >= 1 { Some(r_prev) } else { None },
                r_cur,
                r_next_opt,
                width,
            );
            let new_ltp = u8::from(can_be_typical);
            let sltp = new_ltp ^ ltp;
            if let Some(cx) = contexts.get_mut(sltp_ctx) {
                mq.encode(cx, sltp);
            }
            ltp = new_ltp;
        }

        let mut wt1 = u32::from(t_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr0 = u32::from(r_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr1 = u32::from(r_cur.first().copied().unwrap_or(0)) << 8;
        let mut wr2 = u32::from(r_next.first().copied().unwrap_or(0)) << 8;
        let mut t_left = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            wt1 |= u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
            wr0 |= u32::from(r_prev.get(bx + 1).copied().unwrap_or(0));
            wr1 |= u32::from(r_cur.get(bx + 1).copied().unwrap_or(0));
            wr2 |= u32::from(r_next.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = t_cur.get(bx).copied().unwrap_or(0);

            if (((wt1 | wr0 | wr1 | wr2) & 0x0001_FF80) | t_left | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                wt1 <<= 8;
                wr0 <<= 8;
                wr1 <<= 8;
                wr2 <<= 8;
                bx += 1;
                while bx < full_bytes {
                    let nb = t_cur.get(bx).copied().unwrap_or(0);
                    let nt1 = wt1 | u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
                    let nr0 = wr0 | u32::from(r_prev.get(bx + 1).copied().unwrap_or(0));
                    let nr1 = wr1 | u32::from(r_cur.get(bx + 1).copied().unwrap_or(0));
                    let nr2 = wr2 | u32::from(r_next.get(bx + 1).copied().unwrap_or(0));
                    if (((nt1 | nr0 | nr1 | nr2) & 0x0001_FF80) | u32::from(nb)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    wt1 = nt1 << 8;
                    wr0 = nr0 << 8;
                    wr1 = nr1 << 8;
                    wr2 = nr2 << 8;
                    bx += 1;
                }
                if !(TPGRON && ltp != 0)
                    && let Some(cx0) = contexts.get_mut(0)
                {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let pix = cur >> 7;
                cur <<= 1;
                if TPGRON && ltp != 0 {
                    let ref_top = (wr0 >> 14) & 0x07;
                    let ref_mid = (wr1 >> 14) & 0x07;
                    let ref_bot = (wr2 >> 14) & 0x07;
                    if (ref_top == 0 && ref_mid == 0 && ref_bot == 0)
                        || (ref_top == 7 && ref_mid == 7 && ref_bot == 7)
                    {
                        wt1 <<= 1;
                        wr0 <<= 1;
                        wr1 <<= 1;
                        wr2 <<= 1;
                        t_left = u32::from(pix);
                        continue;
                    }
                }
                let ctx = ((wt1 >> 4) & 0x1C00)
                    | (t_left << 9)
                    | ((wr0 >> 8) & 0x01C0)
                    | ((wr1 >> 11) & 0x0038)
                    | ((wr2 >> 14) & 0x0007);
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = t_cur.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let pix = cur >> 7;
                cur <<= 1;
                if TPGRON && ltp != 0 {
                    let ref_top = (wr0 >> 14) & 0x07;
                    let ref_mid = (wr1 >> 14) & 0x07;
                    let ref_bot = (wr2 >> 14) & 0x07;
                    if (ref_top == 0 && ref_mid == 0 && ref_bot == 0)
                        || (ref_top == 7 && ref_mid == 7 && ref_bot == 7)
                    {
                        wt1 <<= 1;
                        wr0 <<= 1;
                        wr1 <<= 1;
                        wr2 <<= 1;
                        t_left = u32::from(pix);
                        continue;
                    }
                }
                let ctx = ((wt1 >> 4) & 0x1C00)
                    | (t_left << 9)
                    | ((wr0 >> 8) & 0x01C0)
                    | ((wr1 >> 11) & 0x0038)
                    | ((wr2 >> 14) & 0x0007);
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        t_prev = t_cur;
        r_prev = r_cur;
    }
}

/// Fast sliding-window Template 1 encoder when `target` and `reference` are aligned (`dx = dy = 0`)
/// with identical dimensions.
fn encode_aligned_nominal_t1<const TPGRON: bool>(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 1_024],
    target: &BitImage,
    reference: &BitImage,
) {
    let width = target.width();
    let stride = target.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let sltp_ctx = RefinementTemplate::Template1.sltp_context();
    let mut ltp = 0u8;

    let t_bytes = target.as_bytes();
    let r_bytes = reference.as_bytes();
    let empty: &[u8] = &[];
    let mut t_prev: &[u8] = empty;
    let mut r_prev: &[u8] = empty;
    let mut r_iter = r_bytes.chunks_exact(stride);
    let mut next_r = r_iter.next();

    for (y, t_cur) in t_bytes.chunks_exact(stride).enumerate() {
        if mq.is_over_limit() {
            return;
        }
        let Some(r_cur) = next_r else {
            break;
        };
        let r_next_opt = r_iter.next();
        next_r = r_next_opt;
        let r_next = r_next_opt.unwrap_or(empty);

        if TPGRON {
            let can_be_typical = row_supports_tpgron_aligned(
                t_cur,
                if y >= 1 { Some(r_prev) } else { None },
                r_cur,
                r_next_opt,
                width,
            );
            let new_ltp = u8::from(can_be_typical);
            let sltp = new_ltp ^ ltp;
            if let Some(cx) = contexts.get_mut(sltp_ctx) {
                mq.encode(cx, sltp);
            }
            ltp = new_ltp;
        }

        let mut wt1 = u32::from(t_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr0 = u32::from(r_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr1 = u32::from(r_cur.first().copied().unwrap_or(0)) << 8;
        let mut wr2 = u32::from(r_next.first().copied().unwrap_or(0)) << 8;
        let mut t_left = 0u32;
        let mut bx = 0usize;

        while bx < full_bytes {
            wt1 |= u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
            wr0 |= u32::from(r_prev.get(bx + 1).copied().unwrap_or(0));
            wr1 |= u32::from(r_cur.get(bx + 1).copied().unwrap_or(0));
            wr2 |= u32::from(r_next.get(bx + 1).copied().unwrap_or(0));
            let cur_byte = t_cur.get(bx).copied().unwrap_or(0);

            if (((wt1 | wr0 | wr1 | wr2) & 0x0001_FF80) | t_left | u32::from(cur_byte)) == 0 {
                let mut zero_bits = 8u32;
                wt1 <<= 8;
                wr0 <<= 8;
                wr1 <<= 8;
                wr2 <<= 8;
                bx += 1;
                while bx < full_bytes {
                    let nb = t_cur.get(bx).copied().unwrap_or(0);
                    let nt1 = wt1 | u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
                    let nr0 = wr0 | u32::from(r_prev.get(bx + 1).copied().unwrap_or(0));
                    let nr1 = wr1 | u32::from(r_cur.get(bx + 1).copied().unwrap_or(0));
                    let nr2 = wr2 | u32::from(r_next.get(bx + 1).copied().unwrap_or(0));
                    if (((nt1 | nr0 | nr1 | nr2) & 0x0001_FF80) | u32::from(nb)) != 0 {
                        break;
                    }
                    zero_bits += 8;
                    wt1 = nt1 << 8;
                    wr0 = nr0 << 8;
                    wr1 = nr1 << 8;
                    wr2 = nr2 << 8;
                    bx += 1;
                }
                if !(TPGRON && ltp != 0)
                    && let Some(cx0) = contexts.get_mut(0)
                {
                    mq.encode_zeros(cx0, zero_bits);
                }
                continue;
            }

            let mut cur = cur_byte;
            for _ in 0..8 {
                let pix = cur >> 7;
                cur <<= 1;
                if TPGRON && ltp != 0 {
                    let ref_top = (wr0 >> 14) & 0x07;
                    let ref_mid = (wr1 >> 14) & 0x07;
                    let ref_bot = (wr2 >> 14) & 0x07;
                    if (ref_top == 0 && ref_mid == 0 && ref_bot == 0)
                        || (ref_top == 7 && ref_mid == 7 && ref_bot == 7)
                    {
                        wt1 <<= 1;
                        wr0 <<= 1;
                        wr1 <<= 1;
                        wr2 <<= 1;
                        t_left = u32::from(pix);
                        continue;
                    }
                }
                let ctx = ((wt1 >> 7) & 0x0380)
                    | (t_left << 6)
                    | ((wr0 >> 10) & 0x0020)
                    | ((wr1 >> 12) & 0x001C)
                    | ((wr2 >> 14) & 0x0003);
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
            bx += 1;
        }

        if tail_bits != 0 {
            let mut cur = t_cur.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let pix = cur >> 7;
                cur <<= 1;
                if TPGRON && ltp != 0 {
                    let ref_top = (wr0 >> 14) & 0x07;
                    let ref_mid = (wr1 >> 14) & 0x07;
                    let ref_bot = (wr2 >> 14) & 0x07;
                    if (ref_top == 0 && ref_mid == 0 && ref_bot == 0)
                        || (ref_top == 7 && ref_mid == 7 && ref_bot == 7)
                    {
                        wt1 <<= 1;
                        wr0 <<= 1;
                        wr1 <<= 1;
                        wr2 <<= 1;
                        t_left = u32::from(pix);
                        continue;
                    }
                }
                let ctx = ((wt1 >> 7) & 0x0380)
                    | (t_left << 6)
                    | ((wr0 >> 10) & 0x0020)
                    | ((wr1 >> 12) & 0x001C)
                    | ((wr2 >> 14) & 0x0003);
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        t_prev = t_cur;
        r_prev = r_cur;
    }
}

#[inline]
fn row_signed(bitmap: &BitImage, y: i32) -> &[u8] {
    if y < 0 { &[] } else { bitmap.row(y.cast_unsigned()).unwrap_or(&[]) }
}

#[inline]
fn row_byte_signed(row: &[u8], idx: i32) -> u8 {
    if idx < 0 { 0 } else { row.get(idx.cast_unsigned() as usize).copied().unwrap_or(0) }
}

#[inline]
fn shifted_ref_byte(row: &[u8], byte_idx: i32, bit_off: u32) -> u8 {
    if row.is_empty() {
        return 0;
    }
    let b0 = row_byte_signed(row, byte_idx);
    if bit_off == 0 {
        b0
    } else {
        let b1 = row_byte_signed(row, byte_idx + 1);
        (b0 << bit_off) | (b1 >> (8 - bit_off))
    }
}

/// Fast sliding-window Template 0 encoder for nominal `GRAT` with arbitrary `(ref_dx, ref_dy)`
/// and `TPGRON = 0` (used for inline symbol refinement).
fn encode_unaligned_nominal_t0(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 8_192],
    target: &BitImage,
    reference: &BitImage,
    ref_dx: i32,
    ref_dy: i32,
) {
    let width = target.width();
    let height = target.height();
    let stride = target.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let base_rx = -ref_dx;
    let byte_off = base_rx.div_euclid(8);
    let bit_off = base_rx.rem_euclid(8).cast_unsigned();
    let empty: &[u8] = &[];
    let mut t_prev: &[u8] = empty;

    for (y, t_cur) in target.as_bytes().chunks_exact(stride).enumerate() {
        let ry = (y as i32) - ref_dy;
        let r_prev = row_signed(reference, ry - 1);
        let r_cur = row_signed(reference, ry);
        let r_next = row_signed(reference, ry + 1);

        let mut wt1 = u32::from(t_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr0 = (u32::from(reference.pixel_signed(base_rx - 1, ry - 1)) << 16)
            | (u32::from(shifted_ref_byte(r_prev, byte_off, bit_off)) << 8);
        let mut wr1 = (u32::from(reference.pixel_signed(base_rx - 1, ry)) << 16)
            | (u32::from(shifted_ref_byte(r_cur, byte_off, bit_off)) << 8);
        let mut wr2 = (u32::from(reference.pixel_signed(base_rx - 1, ry + 1)) << 16)
            | (u32::from(shifted_ref_byte(r_next, byte_off, bit_off)) << 8);
        let mut t_left = 0u32;

        for bx in 0..full_bytes {
            wt1 |= u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
            let next_bi = byte_off + (bx as i32) + 1;
            wr0 |= u32::from(shifted_ref_byte(r_prev, next_bi, bit_off));
            wr1 |= u32::from(shifted_ref_byte(r_cur, next_bi, bit_off));
            wr2 |= u32::from(shifted_ref_byte(r_next, next_bi, bit_off));
            let mut cur = t_cur.get(bx).copied().unwrap_or(0);

            for _ in 0..8 {
                let pix = cur >> 7;
                cur <<= 1;
                let ctx = ((wt1 >> 4) & 0x1C00)
                    | (t_left << 9)
                    | ((wr0 >> 8) & 0x01C0)
                    | ((wr1 >> 11) & 0x0038)
                    | ((wr2 >> 14) & 0x0007);
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        if tail_bits != 0 {
            let next_bi = byte_off + (full_bytes as i32) + 1;
            wr0 |= u32::from(shifted_ref_byte(r_prev, next_bi, bit_off));
            wr1 |= u32::from(shifted_ref_byte(r_cur, next_bi, bit_off));
            wr2 |= u32::from(shifted_ref_byte(r_next, next_bi, bit_off));
            let mut cur = t_cur.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let pix = cur >> 7;
                cur <<= 1;
                let ctx = ((wt1 >> 4) & 0x1C00)
                    | (t_left << 9)
                    | ((wr0 >> 8) & 0x01C0)
                    | ((wr1 >> 11) & 0x0038)
                    | ((wr2 >> 14) & 0x0007);
                if let Some(cx) = contexts.get_mut((ctx & 0x1FFF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        t_prev = t_cur;
        if y + 1 >= height as usize {
            break;
        }
    }
}

/// Fast sliding-window Template 1 encoder for arbitrary `(ref_dx, ref_dy)` and `TPGRON = 0`
/// (used for inline symbol refinement).
fn encode_unaligned_nominal_t1(
    mq: &mut MqEncoder,
    contexts: &mut [ContextState; 1_024],
    target: &BitImage,
    reference: &BitImage,
    ref_dx: i32,
    ref_dy: i32,
) {
    let width = target.width();
    let height = target.height();
    let stride = target.stride();
    let full_bytes = (width >> 3) as usize;
    let tail_bits = width & 7;
    let base_rx = -ref_dx;
    let byte_off = base_rx.div_euclid(8);
    let bit_off = base_rx.rem_euclid(8).cast_unsigned();
    let empty: &[u8] = &[];
    let mut t_prev: &[u8] = empty;

    for (y, t_cur) in target.as_bytes().chunks_exact(stride).enumerate() {
        let ry = (y as i32) - ref_dy;
        let r_prev = row_signed(reference, ry - 1);
        let r_cur = row_signed(reference, ry);
        let r_next = row_signed(reference, ry + 1);

        let mut wt1 = u32::from(t_prev.first().copied().unwrap_or(0)) << 8;
        let mut wr0 = (u32::from(reference.pixel_signed(base_rx - 1, ry - 1)) << 16)
            | (u32::from(shifted_ref_byte(r_prev, byte_off, bit_off)) << 8);
        let mut wr1 = (u32::from(reference.pixel_signed(base_rx - 1, ry)) << 16)
            | (u32::from(shifted_ref_byte(r_cur, byte_off, bit_off)) << 8);
        let mut wr2 = (u32::from(reference.pixel_signed(base_rx - 1, ry + 1)) << 16)
            | (u32::from(shifted_ref_byte(r_next, byte_off, bit_off)) << 8);
        let mut t_left = 0u32;

        for bx in 0..full_bytes {
            wt1 |= u32::from(t_prev.get(bx + 1).copied().unwrap_or(0));
            let next_bi = byte_off + (bx as i32) + 1;
            wr0 |= u32::from(shifted_ref_byte(r_prev, next_bi, bit_off));
            wr1 |= u32::from(shifted_ref_byte(r_cur, next_bi, bit_off));
            wr2 |= u32::from(shifted_ref_byte(r_next, next_bi, bit_off));
            let mut cur = t_cur.get(bx).copied().unwrap_or(0);

            for _ in 0..8 {
                let pix = cur >> 7;
                cur <<= 1;
                let ctx = ((wt1 >> 7) & 0x0380)
                    | (t_left << 6)
                    | ((wr0 >> 10) & 0x0020)
                    | ((wr1 >> 12) & 0x001C)
                    | ((wr2 >> 14) & 0x0003);
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        if tail_bits != 0 {
            let next_bi = byte_off + (full_bytes as i32) + 1;
            wr0 |= u32::from(shifted_ref_byte(r_prev, next_bi, bit_off));
            wr1 |= u32::from(shifted_ref_byte(r_cur, next_bi, bit_off));
            wr2 |= u32::from(shifted_ref_byte(r_next, next_bi, bit_off));
            let mut cur = t_cur.get(full_bytes).copied().unwrap_or(0);
            for _ in 0..tail_bits {
                let pix = cur >> 7;
                cur <<= 1;
                let ctx = ((wt1 >> 7) & 0x0380)
                    | (t_left << 6)
                    | ((wr0 >> 10) & 0x0020)
                    | ((wr1 >> 12) & 0x001C)
                    | ((wr2 >> 14) & 0x0003);
                if let Some(cx) = contexts.get_mut((ctx & 0x03FF) as usize) {
                    mq.encode(cx, pix);
                }
                wt1 <<= 1;
                wr0 <<= 1;
                wr1 <<= 1;
                wr2 <<= 1;
                t_left = u32::from(pix);
            }
        }

        t_prev = t_cur;
        if y + 1 >= height as usize {
            break;
        }
    }
}

fn row_supports_tpgron_aligned(
    t_cur: &[u8],
    r_prev: Option<&[u8]>,
    r_cur: &[u8],
    r_next: Option<&[u8]>,
    width: u32,
) -> bool {
    let stride = t_cur.len();
    let mut wr0 = u32::from(r_prev.and_then(|r| r.first().copied()).unwrap_or(0)) << 8;
    let mut wr1 = u32::from(r_cur.first().copied().unwrap_or(0)) << 8;
    let mut wr2 = u32::from(r_next.and_then(|r| r.first().copied()).unwrap_or(0)) << 8;

    for bx in 0..stride {
        wr0 |= u32::from(r_prev.and_then(|r| r.get(bx + 1).copied()).unwrap_or(0));
        wr1 |= u32::from(r_cur.get(bx + 1).copied().unwrap_or(0));
        wr2 |= u32::from(r_next.and_then(|r| r.get(bx + 1).copied()).unwrap_or(0));
        let tb = t_cur.get(bx).copied().unwrap_or(0);
        let rb = r_cur.get(bx).copied().unwrap_or(0);
        let diff = tb ^ rb;
        if diff == 0 {
            wr0 <<= 8;
            wr1 <<= 8;
            wr2 <<= 8;
            continue;
        }
        let bits = (width - (bx as u32) * 8).min(8);
        for k in 0..bits {
            if ((diff >> (7 - k)) & 1) != 0 {
                let top = (wr0 >> 14) & 0x07;
                let mid = (wr1 >> 14) & 0x07;
                let bot = (wr2 >> 14) & 0x07;
                if (top == 0 && mid == 0 && bot == 0) || (top == 7 && mid == 7 && bot == 7) {
                    return false;
                }
            }
            wr0 <<= 1;
            wr1 <<= 1;
            wr2 <<= 1;
        }
    }
    true
}

fn row_supports_tpgron(
    target: &BitImage,
    reference: &BitImage,
    y: i32,
    ref_dx: i32,
    ref_dy: i32,
) -> bool {
    let ry = y - ref_dy;
    for x in 0..target.width() {
        let rx = (x as i32) - ref_dx;
        if let Some(predicted) = ref_3x3_uniform(reference, rx, ry)
            && target.pixel(x, y as u32) != predicted
        {
            return false;
        }
    }
    true
}

/// Returns `Some(v)` if all 9 pixels in the 3x3 reference window around `(rx, ry)` equal `v`.
#[inline]
pub(crate) fn ref_3x3_uniform(reference: &BitImage, rx: i32, ry: i32) -> Option<u8> {
    let center = reference.pixel_signed(rx, ry);
    for dy in -1..=1 {
        for dx in -1..=1 {
            if reference.pixel_signed(rx + dx, ry + dy) != center {
                return None;
            }
        }
    }
    Some(center)
}

/// Computes the exact ITU-T T.88 Clause 6.3.5.3 refinement context index.
#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "maps ITU-T T.88 Clause 6.3.5.3 refinement context inputs directly without packing overhead"
)]
pub(crate) fn refinement_context(
    target: &BitImage,
    reference: &BitImage,
    x: i32,
    y: i32,
    rx: i32,
    ry: i32,
    template: RefinementTemplate,
    at: [(i8, i8); 2],
) -> usize {
    let t = |dx: i32, dy: i32| -> usize { usize::from(target.pixel_signed(x + dx, y + dy)) };
    let r = |dx: i32, dy: i32| -> usize { usize::from(reference.pixel_signed(rx + dx, ry + dy)) };
    match template {
        RefinementTemplate::Template0 => {
            let [(ax1, ay1), (ax2, ay2)] = at;
            (t(i32::from(ax1), i32::from(ay1)) << 12)
                | (t(0, -1) << 11)
                | (t(1, -1) << 10)
                | (t(-1, 0) << 9)
                | (r(i32::from(ax2), i32::from(ay2)) << 8)
                | (r(0, -1) << 7)
                | (r(1, -1) << 6)
                | (r(-1, 0) << 5)
                | (r(0, 0) << 4)
                | (r(1, 0) << 3)
                | (r(-1, 1) << 2)
                | (r(0, 1) << 1)
                | r(1, 1)
        }
        RefinementTemplate::Template1 => {
            (t(-1, -1) << 9)
                | (t(0, -1) << 8)
                | (t(1, -1) << 7)
                | (t(-1, 0) << 6)
                | (r(0, -1) << 5)
                | (r(-1, 0) << 4)
                | (r(0, 0) << 3)
                | (r(1, 0) << 2)
                | (r(0, 1) << 1)
                | r(1, 1)
        }
    }
}

/// Companion arithmetic generic refinement decoder for internal verification tests.
#[cfg(test)]
pub(crate) fn decode_refinement_bitmap_into(
    mq: &mut crate::mq::MqDecoder<'_>,
    contexts: &mut [ContextState],
    width: u32,
    height: u32,
    reference: &BitImage,
    params: &RefinementParams,
) -> Result<BitImage, crate::bitmap::BitmapError> {
    let mut out = BitImage::try_new(width, height)?;
    let sltp_ctx = params.template.sltp_context();
    let mut ltp = 0u8;

    for y in 0..height {
        let yi = y as i32;
        if params.tpgron {
            let sltp = contexts.get_mut(sltp_ctx).map_or(0, |cx| mq.decode(cx));
            ltp ^= sltp;
        }
        for x in 0..width {
            let xi = x as i32;
            let rx = xi - params.ref_dx;
            let ry = yi - params.ref_dy;
            let pix = if ltp != 0
                && let Some(pred) = ref_3x3_uniform(reference, rx, ry)
            {
                pred
            } else {
                let ctx = refinement_context(
                    &out,
                    reference,
                    xi,
                    yi,
                    rx,
                    ry,
                    params.template,
                    params.at_pixels,
                );
                contexts.get_mut(ctx).map_or(0, |cx| mq.decode(cx))
            };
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
        RefinementParams, RefinementTemplate, decode_refinement_bitmap_into,
        encode_refinement_bitmap_into, encode_refinement_region_segment,
    };
    use crate::{
        bitmap::{BitImage, BitmapError},
        generic::{GenericRegionParams, GenericTemplate, encode_generic_region_segment},
        mq::{ContextState, MqDecoder, MqEncoder},
        segment::{
            CombinationOperator, PageInfo, RegionSegmentInfo, SegmentType, write_file_header,
            write_segment,
        },
        test_util::{
            decode_pdf_with_mutool, decode_pdf_with_pdftoppm, decode_standalone_with_jbig2dec,
        },
    };

    fn make_pair(
        ref_w: u32,
        ref_h: u32,
        tgt_w: u32,
        tgt_h: u32,
        dx: i32,
        dy: i32,
    ) -> Result<(BitImage, BitImage), BitmapError> {
        let mut reference = BitImage::try_new(ref_w, ref_h)?;
        let mut seed = 0x55AA_1234_9876_FEDC_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for y in 0..ref_h {
            for x in 0..ref_w {
                if (x + y * 2) % 5 == 0 || (x == ref_w / 2 && y > 1) || (next() & 15) == 0 {
                    reference.set_pixel(x, y, 1);
                }
            }
        }
        let mut target = BitImage::try_new(tgt_w, tgt_h)?;
        for y in 0..tgt_h {
            for x in 0..tgt_w {
                let mut p = reference.pixel_signed(x as i32 - dx, y as i32 - dy);
                if (next() & 31) == 0 {
                    p ^= 1;
                }
                if p != 0 {
                    target.set_pixel(x, y, 1);
                }
            }
        }
        Ok((reference, target))
    }

    #[test]
    fn refinement_templates_and_offsets_internal_roundtrip() -> Result<(), BitmapError> {
        let offsets: &[i32] = if cfg!(miri) { &[-1, 0, 1] } else { &[-3, -1, 0, 1, 3] };
        let (rw, rh, tw, th) = if cfg!(miri) { (9, 7, 11, 7) } else { (23, 19, 25, 17) };
        for template in [RefinementTemplate::Template0, RefinementTemplate::Template1] {
            for tpgron in [false, true] {
                for &dy in offsets {
                    for &dx in offsets {
                        let (reference, target) = make_pair(rw, rh, tw, th, dx, dy)?;
                        let params = RefinementParams::new(template, dx, dy, tpgron);
                        let mut mq = MqEncoder::new();
                        let mut enc_ctx = vec![ContextState::new(); template.context_count()];
                        encode_refinement_bitmap_into(
                            &mut mq,
                            &mut enc_ctx,
                            &target,
                            &reference,
                            &params,
                        );
                        let bytes = mq.finish();

                        let mut dmq = MqDecoder::new(&bytes);
                        let mut dec_ctx = vec![ContextState::new(); template.context_count()];
                        let decoded = decode_refinement_bitmap_into(
                            &mut dmq,
                            &mut dec_ctx,
                            target.width(),
                            target.height(),
                            &reference,
                            &params,
                        )?;
                        assert_eq!(
                            decoded, target,
                            "mismatch tpl={template:?} tpgron={tpgron} dx={dx} dy={dy}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn intermediate_generic_type36_plus_refinement_type42_framing_and_internal()
    -> Result<(), BitmapError> {
        // Note: jbig2dec 0.20 and Poppler do not implement Type 36 (intermediate generic region),
        // so this test verifies exact Type 36 + Type 42 segment framing and roundtrip decoding
        // via the internal T.88 decoder. External decoder parity is checked below via Type 38 + 42.
        let dims: &[(u32, u32)] =
            if cfg!(miri) { &[(1, 1), (9, 7)] } else { &[(1, 1), (17, 23), (64, 48)] };
        for template in [RefinementTemplate::Template0, RefinementTemplate::Template1] {
            for tpgron in [false, true] {
                for &(w, h) in dims {
                    let (reference, target) = make_pair(w, h, w, h, 0, 0)?;

                    let mut file = Vec::new();
                    write_file_header(&mut file, 1);
                    let page_info = PageInfo::lossless(w, h, true).encode();
                    write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);

                    // Segment 1: Intermediate Generic Region (Type 36).
                    let ref_info = RegionSegmentInfo::new(w, h, 0, 0, CombinationOperator::Or);
                    let ref_gen_params =
                        GenericRegionParams::new(GenericTemplate::Template0, false);
                    let ref_payload =
                        encode_generic_region_segment(&reference, &ref_info, &ref_gen_params);
                    write_segment(
                        &mut file,
                        1,
                        SegmentType::IntermediateGenericRegion,
                        &[],
                        1,
                        &ref_payload,
                    );

                    // Segment 2: Immediate Generic Refinement Region (Type 42) referring to Seg 1.
                    let tgt_info = RegionSegmentInfo::new(w, h, 0, 0, CombinationOperator::Replace);
                    let ref_params = RefinementParams::new(template, 0, 0, tpgron);
                    let tgt_payload = encode_refinement_region_segment(
                        &target,
                        &reference,
                        &tgt_info,
                        &ref_params,
                    );
                    write_segment(
                        &mut file,
                        2,
                        SegmentType::ImmediateGenericRefinementRegion,
                        &[1],
                        1,
                        &tgt_payload,
                    );

                    write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
                    write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

                    // Parse payload offsets inside ref_payload and tgt_payload and verify decode.
                    let ref_hdr_len = 17 + 1 + ref_gen_params.template.at_pixel_count() * 2;
                    let ref_arith = ref_payload.get(ref_hdr_len..).unwrap_or(&[]);
                    let mut g_mq = MqDecoder::new(ref_arith);
                    let mut g_ctx =
                        vec![ContextState::new(); ref_gen_params.template.context_count()];
                    let dec_ref = crate::generic::decode_generic_bitmap_into(
                        &mut g_mq,
                        &mut g_ctx,
                        w,
                        h,
                        &ref_gen_params,
                    )?;
                    assert_eq!(dec_ref, reference);

                    let tgt_hdr_len =
                        17 + 1 + if template == RefinementTemplate::Template0 { 4 } else { 0 };
                    let tgt_arith = tgt_payload.get(tgt_hdr_len..).unwrap_or(&[]);
                    let mut r_mq = MqDecoder::new(tgt_arith);
                    let mut r_ctx = vec![ContextState::new(); template.context_count()];
                    let dec_tgt = decode_refinement_bitmap_into(
                        &mut r_mq,
                        &mut r_ctx,
                        w,
                        h,
                        &dec_ref,
                        &ref_params,
                    )?;
                    assert_eq!(
                        dec_tgt, target,
                        "type 36+42 internal mismatch tpl={template:?} tpgron={tpgron} {w}x{h}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn page_buffer_refinement_type42_matches_all_external_decoders() -> Result<(), BitmapError> {
        if cfg!(miri) {
            return Ok(());
        }
        for template in [RefinementTemplate::Template0, RefinementTemplate::Template1] {
            for (page_w, page_h) in [(1u32, 1u32), (17, 23), (53, 41), (113, 79)] {
                let (base_page, target_full) = make_pair(page_w, page_h, page_w, page_h, 0, 0)?;

                let mut file = Vec::new();
                write_file_header(&mut file, 1);
                let page_info = PageInfo::lossless(page_w, page_h, true).encode();
                write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);

                let base_info =
                    RegionSegmentInfo::new(page_w, page_h, 0, 0, CombinationOperator::Or);
                let base_payload = encode_generic_region_segment(
                    &base_page,
                    &base_info,
                    &GenericRegionParams::new(GenericTemplate::Template0, true),
                );
                write_segment(
                    &mut file,
                    1,
                    SegmentType::ImmediateGenericRegion,
                    &[],
                    1,
                    &base_payload,
                );

                let ref_info =
                    RegionSegmentInfo::new(page_w, page_h, 0, 0, CombinationOperator::Replace);
                let ref_params = RefinementParams::new(template, 0, 0, false);
                let ref_payload = encode_refinement_region_segment(
                    &target_full,
                    &base_page,
                    &ref_info,
                    &ref_params,
                );
                write_segment(
                    &mut file,
                    2,
                    SegmentType::ImmediateGenericRefinementRegion,
                    &[],
                    1,
                    &ref_payload,
                );

                write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
                write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

                let embedded = file.get(13..file.len() - 22).unwrap_or(&[]);
                if let Some(decoded) = decode_standalone_with_jbig2dec(&file) {
                    assert_eq!(
                        decoded, target_full,
                        "jbig2dec mismatch tpl={template:?} {page_w}x{page_h}"
                    );
                }
                if let Some(mupdf) = decode_pdf_with_mutool(page_w, page_h, &[], embedded) {
                    assert_eq!(
                        mupdf, target_full,
                        "mutool mismatch tpl={template:?} {page_w}x{page_h}"
                    );
                }
                if let Some(poppler) = decode_pdf_with_pdftoppm(page_w, page_h, &[], embedded) {
                    assert_eq!(
                        poppler, target_full,
                        "poppler mismatch tpl={template:?} {page_w}x{page_h}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn subrect_page_refinement_type42_jbig2dec_and_poppler_crop() -> Result<(), BitmapError> {
        if cfg!(miri) {
            return Ok(());
        }
        // When referred_to is empty and (rx, ry) != (0, 0), jbig2dec aligns GRREFERENCE to the
        // full page bitmap at (0, 0) per T.88 Clause 7.4.7.5 items 4-6. Full-page refinement at
        // (0, 0) (used by residual.rs) is identical across jbig2dec, MuPDF, and Poppler.
        let page_w = 48u32;
        let page_h = 39u32;
        let rx = 7u32;
        let ry = 9u32;
        let rw = 25u32;
        let rh = 19u32;

        let (base_page, full_target) = make_pair(page_w, page_h, page_w, page_h, 0, 0)?;
        let sub_target = full_target.crop(crate::bitmap::Rect::new(rx, ry, rw, rh));

        let mut expected = base_page.clone();
        for y in 0..rh {
            for x in 0..rw {
                expected.set_pixel(rx + x, ry + y, sub_target.pixel(x, y));
            }
        }

        for template in [RefinementTemplate::Template0, RefinementTemplate::Template1] {
            let mut file = Vec::new();
            write_file_header(&mut file, 1);
            let page_info = PageInfo::lossless(page_w, page_h, true).encode();
            write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);

            let base_info = RegionSegmentInfo::new(page_w, page_h, 0, 0, CombinationOperator::Or);
            let base_payload = encode_generic_region_segment(
                &base_page,
                &base_info,
                &GenericRegionParams::new(GenericTemplate::Template1, false),
            );
            write_segment(&mut file, 1, SegmentType::ImmediateGenericRegion, &[], 1, &base_payload);

            let tgt_info = RegionSegmentInfo::new(rw, rh, rx, ry, CombinationOperator::Replace);
            let tgt_payload = encode_refinement_region_segment(
                &sub_target,
                &base_page,
                &tgt_info,
                &RefinementParams::new(template, 0, 0, false),
            );
            write_segment(
                &mut file,
                2,
                SegmentType::ImmediateGenericRefinementRegion,
                &[],
                1,
                &tgt_payload,
            );
            write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
            write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

            if let Some(decoded) = decode_standalone_with_jbig2dec(&file) {
                assert_eq!(decoded, expected, "subrect jbig2dec mismatch tpl={template:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn custom_grat_pixels_match_all_external_decoders() -> Result<(), BitmapError> {
        if cfg!(miri) {
            return Ok(());
        }
        let (reference, target) = make_pair(31, 27, 31, 27, 0, 0)?;
        let params = RefinementParams {
            template: RefinementTemplate::Template0,
            tpgron: false,
            ref_dx: 0,
            ref_dy: 0,
            at_pixels: [(-2, -1), (0, -2)],
        };

        let mut file = Vec::new();
        write_file_header(&mut file, 1);
        let page_info = PageInfo::lossless(31, 27, true).encode();
        write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
        let ri = RegionSegmentInfo::new(31, 27, 0, 0, CombinationOperator::Or);
        let rp = encode_generic_region_segment(
            &reference,
            &ri,
            &GenericRegionParams::new(GenericTemplate::Template0, false),
        );
        write_segment(&mut file, 1, SegmentType::ImmediateGenericRegion, &[], 1, &rp);
        let ti = RegionSegmentInfo::new(31, 27, 0, 0, CombinationOperator::Replace);
        let tp = encode_refinement_region_segment(&target, &reference, &ti, &params);
        write_segment(&mut file, 2, SegmentType::ImmediateGenericRefinementRegion, &[], 1, &tp);
        write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
        write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

        if let Some(decoded) = decode_standalone_with_jbig2dec(&file) {
            assert_eq!(decoded, target);
        }
        let embedded = file.get(13..file.len() - 22).unwrap_or(&[]);
        if let Some(poppler) = decode_pdf_with_pdftoppm(31, 27, &[], embedded) {
            assert_eq!(poppler, target);
        }
        Ok(())
    }

    #[test]
    fn template0_tpgron_matches_jbig2dec() -> Result<(), BitmapError> {
        if cfg!(miri) {
            return Ok(());
        }
        let (reference, target) = make_pair(53, 41, 53, 41, 0, 0)?;
        let mut file = Vec::new();
        write_file_header(&mut file, 1);
        let page_info = PageInfo::lossless(53, 41, true).encode();
        write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
        let ri = RegionSegmentInfo::new(53, 41, 0, 0, CombinationOperator::Or);
        let rp = encode_generic_region_segment(
            &reference,
            &ri,
            &GenericRegionParams::new(GenericTemplate::Template0, false),
        );
        write_segment(&mut file, 1, SegmentType::ImmediateGenericRegion, &[], 1, &rp);
        let ti = RegionSegmentInfo::new(53, 41, 0, 0, CombinationOperator::Replace);
        let tp = encode_refinement_region_segment(
            &target,
            &reference,
            &ti,
            &RefinementParams::new(RefinementTemplate::Template0, 0, 0, true),
        );
        write_segment(&mut file, 2, SegmentType::ImmediateGenericRefinementRegion, &[], 1, &tp);
        write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
        write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

        if let Some(decoded) = decode_standalone_with_jbig2dec(&file) {
            assert_eq!(decoded, target);
        }
        Ok(())
    }
}
