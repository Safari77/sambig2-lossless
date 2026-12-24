//! Lossless-oriented symbol clustering across one or more pages.
//!
//! 1. Deduplicates byte-identical connected components in linear time via `HashMap`.
//! 2. Optionally merges near-matching unique bitmaps within tight `(dw, dh)` and
//!    alignment-optimized XOR Hamming distance tolerances into refinement clusters.
//! 3. Selects an occurrence-weighted medoid prototype for multi-variant clusters.
//! 4. Rejects singletons (or unprofitable tiny clusters) so they stay in the
//!    page residual layer instead of inflating dictionary and `IAID` bit cost.

use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hash, Hasher},
};

use crate::{
    bitmap::BitImage,
    cc::ConnectedComponent,
    text::{SymbolInstance, inline_ref_offset, rd_offset_for_ref_shift},
};

/// Fast non-cryptographic hasher (`FxHash`) for internal glyph deduplication and bucketing.
#[derive(Default)]
struct FxHasher(u64);

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &arr in chunks {
            self.add_word(u64::from_ne_bytes(arr));
        }
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.add_word(tail);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Borrowed [`BitImage`] key with fast word-oriented hashing for exact Stage-1 deduplication.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BitmapKey<'a>(&'a BitImage);

impl Hash for BitmapKey<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let dims = (u64::from(self.0.width()) << 32) | u64::from(self.0.height());
        state.write_u64(dims);
        state.write(self.0.as_bytes());
    }
}

/// Maximum number of prototype candidates scanned per `(width, height)` bucket.
const MAX_BUCKET_CANDIDATES: usize = 64;

/// Maximum distinct variants in a cluster for exact medoid re-selection.
const MAX_MEDOID_VARIANTS: usize = 24;

/// Tuning parameters controlling lossless symbol clustering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClusterConfig {
    /// Allow near-match clustering encoded via inline symbol refinement (`R_I = 1`).
    pub enable_refinement: bool,
    /// Maximum allowed absolute width/height difference `|dw|, |dh|` between member and prototype.
    pub max_dim_delta: u32,
    /// Maximum `|rdx|, |rdy|` alignment search radius around the floor-centered offset.
    pub max_align_shift: i32,
    /// Maximum allowed XOR mismatch as a fraction of `max(proto_area, member_area)` (e.g. `0.20`).
    pub max_xor_ratio: f32,
    /// Minimum total occurrences required for a cluster to enter the Symbol Dictionary.
    pub min_cluster_occurrences: usize,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enable_refinement: true,
            max_dim_delta: 2,
            max_align_shift: 1,
            max_xor_ratio: 0.20,
            min_cluster_occurrences: 2,
        }
    }
}

/// Output of clustering components extracted from `num_pages` pages.
#[derive(Debug, Clone)]
pub struct ClusteredDocument {
    /// Prototype bitmaps selected for the Symbol Dictionary (pre-sorting).
    pub prototypes: Vec<BitImage>,
    /// Per-page symbol instances referencing indices in `prototypes`.
    pub page_instances: Vec<Vec<SymbolInstance>>,
    /// Count of exact-match instances (`R_I = 0`).
    pub exact_count: usize,
    /// Count of inline-refined instances (`R_I = 1`).
    pub refined_count: usize,
    /// Count of candidate components pruned back into the residual layer.
    pub pruned_count: usize,
}

#[derive(Debug, Clone, Copy)]
struct Occurrence {
    page_idx: usize,
    x: i32,
    y: i32,
}

#[derive(Debug)]
struct UniqueGlyph<'a> {
    bitmap: &'a BitImage,
    ones: u64,
    occurrences: Vec<Occurrence>,
    /// Start offset in `rows_u32` when `bitmap.stride() <= 4`, or `u32::MAX` otherwise.
    row_start: u32,
    row_len: u16,
    /// Inline 8-row × 16-bit packed bitmap when `width <= 12 && height <= 8`, or `0` otherwise.
    /// Each 16-bit lane holds 2 left guard bits, 12 MSB-first pixels, and 2 right guard bits.
    small_lo: u64,
    small_hi: u64,
}

/// Compact bucket entry storing prototype metadata inline to avoid pointer chasing
/// into `clusters` and `uniques` during Stage-2 candidate filtering and matching.
#[derive(Debug, Clone, Copy)]
struct BucketEntry {
    small_lo: u64,
    small_hi: u64,
    cid: u32,
    proto_uid: u32,
    proto_ones: u32,
    row_start: u32,
    dil_start: u32,
    row_len: u16,
}

#[derive(Debug, Clone, Copy)]
struct ClusterMember {
    unique_idx: usize,
    rdx: i32,
    rdy: i32,
    xor_dist: u64,
}

#[derive(Debug)]
struct Cluster {
    proto_unique_idx: usize,
    members: Vec<ClusterMember>,
    total_occurrences: usize,
}

/// Packs a `width <= 12 && height <= 8` bitmap into a single `u128` split as `(lo, hi)`.
///
/// Row `y` occupies 16-bit lane `y` with 2 left guard bits (14..=15), 12 MSB-first pixel
/// bits (2..=13), and 2 right guard bits (0..=1), preventing cross-lane carries for any
/// horizontal shift `|dx| <= 2`. Returns `(0, 0)` when ineligible or empty.
#[inline]
fn pack_small_u128(bitmap: &BitImage) -> (u64, u64) {
    let w = bitmap.width();
    let h = bitmap.height();
    if w == 0 || w > 12 || h == 0 || h > 8 {
        return (0, 0);
    }
    let stride = bitmap.stride();
    let bytes = bitmap.as_bytes();
    let mut packed = 0u128;
    match stride {
        1 => {
            for (y, &b0) in bytes.iter().take(h as usize).enumerate() {
                let lane = u128::from(b0) << 6;
                packed |= lane << (y * 16);
            }
        }
        2 => {
            let (chunks, _) = bytes.as_chunks::<2>();
            for (y, &[b0, b1]) in chunks.iter().take(h as usize).enumerate() {
                let row12 = u16::from_be_bytes([b0, b1]) >> 4;
                let lane = u128::from(row12) << 2;
                packed |= lane << (y * 16);
            }
        }
        _ => return (0, 0),
    }
    (packed as u64, (packed >> 64) as u64)
}

/// Packs all rows of a `stride <= 4` bitmap into `arena` as MSB-aligned `u32` words.
/// Returns `u32::MAX` when the bitmap is wider than 32 pixels or empty.
#[inline]
fn pack_rows_u32(bitmap: &BitImage, arena: &mut Vec<u32>) -> (u32, u16) {
    let stride = bitmap.stride();
    let h = bitmap.height();
    if stride == 0 || stride > 4 || h == 0 || h > u32::from(u16::MAX) {
        return (u32::MAX, 0);
    }
    let Some(start) = u32::try_from(arena.len()).ok() else {
        return (u32::MAX, 0);
    };
    let bytes = bitmap.as_bytes();
    arena.reserve(h as usize);
    match stride {
        1 => {
            for &a in bytes {
                arena.push(u32::from(a) << 24);
            }
        }
        2 => {
            let (chunks, _) = bytes.as_chunks::<2>();
            for &[a, b] in chunks {
                arena.push(u32::from(u16::from_be_bytes([a, b])) << 16);
            }
        }
        3 => {
            let (chunks, _) = bytes.as_chunks::<3>();
            for &[a, b, c] in chunks {
                arena.push((u32::from(a) << 24) | (u32::from(b) << 16) | (u32::from(c) << 8));
            }
        }
        4 => {
            let (chunks, _) = bytes.as_chunks::<4>();
            for &arr in chunks {
                arena.push(u32::from_be_bytes(arr));
            }
        }
        _ => return (u32::MAX, 0),
    }
    (start, h as u16)
}

/// Builds a 3×3-dilated `u64` representation (length `rows.len() + 2`, centered at bit 16)
/// covering all shifts `(rdx, rdy) in {-1, 0, +1}^2` simultaneously for O(1)-per-row exact pruning.
fn pack_dil3x3_u64(rows: &[u32], arena: &mut Vec<u64>) -> u32 {
    if rows.is_empty() {
        return u32::MAX;
    }
    let Some(start) = u32::try_from(arena.len()).ok() else {
        return u32::MAX;
    };
    let ph = rows.len();
    arena.reserve(ph + 2);
    let mut prev = 0u64;
    let first_r = u64::from(rows.first().copied().unwrap_or(0)) << 16;
    let mut cur = first_r | (first_r << 1) | (first_r >> 1);
    arena.push(cur);
    for y in 0..ph {
        let next = if let Some(&nxt) = rows.get(y + 1) {
            let r = u64::from(nxt) << 16;
            r | (r << 1) | (r >> 1)
        } else {
            0
        };
        arena.push(prev | cur | next);
        prev = cur;
        cur = next;
    }
    arena.push(prev);
    start
}

/// Clusters connected components across `pages_components` into dictionary prototypes
/// and per-page exact/refined [`SymbolInstance`] lists.
///
/// # Heuristics & Clamping
///
/// - `max_align_shift` is clamped to `0..=3`, and `max_xor_ratio` is clamped to `0.0..=0.5`.
/// - Near-match clustering is skipped for glyphs with area `< 9` pixels, and rejects
///   candidates whose XOR distance exceeds `45%` of `member_ones + proto_ones` regardless of
///   `max_xor_ratio`.
/// - Each `(width, height)` candidate bucket retains at most 64 prototype entries.
/// - Exact medoid promotion runs only for clusters with `3..=24` distinct variants.
/// - Two-occurrence clusters with 2 distinct variants are pruned if `proto_area < 25` and
///   `xor_dist > 2`.
#[must_use]
pub fn cluster_components(
    pages_components: &[Vec<ConnectedComponent>],
    config: &ClusterConfig,
) -> ClusteredDocument {
    let num_pages = pages_components.len();
    let mut page_instances: Vec<Vec<SymbolInstance>> = (0..num_pages).map(|_| Vec::new()).collect();

    // Stage 1: exact deduplication across all pages (borrowing component bitmaps without cloning).
    let total_comps: usize = pages_components.iter().map(Vec::len).sum();
    let initial_uniques = (total_comps / 4).clamp(16, 4096);
    let mut uniques: Vec<UniqueGlyph<'_>> = Vec::with_capacity(initial_uniques);
    let mut rows_u32: Vec<u32> = Vec::with_capacity(initial_uniques.saturating_mul(16));
    let mut bitmap_to_unique: FxHashMap<BitmapKey<'_>, usize> =
        FxHashMap::with_capacity_and_hasher(initial_uniques, BuildHasherDefault::default());

    for (page_idx, comps) in pages_components.iter().enumerate() {
        for comp in comps {
            if comp.bitmap.is_empty_dimensions() {
                continue;
            }
            let occ = Occurrence { page_idx, x: comp.bbox.x as i32, y: comp.bbox.y as i32 };
            let key = BitmapKey(&comp.bitmap);
            if let Some(&uid) = bitmap_to_unique.get(&key) {
                if let Some(u) = uniques.get_mut(uid) {
                    u.occurrences.push(occ);
                }
            } else {
                let uid = uniques.len();
                bitmap_to_unique.insert(key, uid);
                let (row_start, row_len, small_lo, small_hi) = if config.enable_refinement {
                    let (rs, rl) = pack_rows_u32(&comp.bitmap, &mut rows_u32);
                    let (slo, shi) = pack_small_u128(&comp.bitmap);
                    (rs, rl, slo, shi)
                } else {
                    (u32::MAX, 0, 0, 0)
                };
                uniques.push(UniqueGlyph {
                    bitmap: &comp.bitmap,
                    ones: u64::from(comp.pixel_count),
                    occurrences: vec![occ],
                    row_start,
                    row_len,
                    small_lo,
                    small_hi,
                });
            }
        }
    }

    if uniques.is_empty() {
        return ClusteredDocument {
            prototypes: Vec::new(),
            page_instances,
            exact_count: 0,
            refined_count: 0,
            pruned_count: 0,
        };
    }

    // Sort unique glyph indices by descending frequency so common clean glyphs seed clusters.
    let mut sorted_uids: Vec<usize> = (0..uniques.len()).collect();
    sorted_uids.sort_by(|&a, &b| {
        let ua = uniques.get(a);
        let ub = uniques.get(b);
        match (ua, ub) {
            (Some(ga), Some(gb)) => gb
                .occurrences
                .len()
                .cmp(&ga.occurrences.len())
                .then_with(|| ga.bitmap.height().cmp(&gb.bitmap.height()))
                .then_with(|| ga.bitmap.width().cmp(&gb.bitmap.width()))
                .then_with(|| a.cmp(&b)),
            _ => a.cmp(&b),
        }
    });

    // Stage 2: near-match clustering indexed by prototype (width, height).
    let mut clusters: Vec<Cluster> = Vec::with_capacity(uniques.len().min(512));
    let mut dil_u64: Vec<u64> = Vec::new();
    let mut buckets: FxHashMap<(u32, u32), Vec<BucketEntry>> =
        FxHashMap::with_capacity_and_hasher(64, BuildHasherDefault::default());
    let max_delta = if config.enable_refinement { config.max_dim_delta } else { 0 };
    let max_shift = config.max_align_shift.clamp(0, 3);
    let max_ratio = f64::from(config.max_xor_ratio.clamp(0.0, 0.5));

    for uid in sorted_uids {
        let Some(glyph) = uniques.get(uid) else {
            continue;
        };
        let gw = glyph.bitmap.width();
        let gh = glyph.bitmap.height();
        let g_area = u64::from(gw) * u64::from(gh);

        let mut best_match: Option<(usize, i32, i32, u64)> = None;

        if config.enable_refinement && max_ratio > 0.0 && g_area >= 9 {
            // Probe exact-dimension bucket (gw, gh) first: most near-matches share exact
            // dimensions, and an immediate dist <= 1 hit skips scanning all neighbor buckets.
            if let Some(cands) = buckets.get(&(gw, gh)) {
                let area_limit = (g_area as f64 * max_ratio).floor() as u64;
                if area_limit > 0 {
                    scan_bucket(
                        glyph,
                        cands,
                        &uniques,
                        &rows_u32,
                        &dil_u64,
                        0,
                        0,
                        area_limit,
                        max_shift,
                        &mut best_match,
                    );
                }
            }

            // Probe remaining neighbor buckets in increasing |dw| + |dh| order to tighten
            // best_match early and maximize early exits.
            if best_match.is_none_or(|m| m.3 > 1) && max_delta > 0 {
                let md = max_delta as i32;
                let max_manhattan = md * 2;
                'bucket_search: for manhattan in 1..=max_manhattan {
                    let dy_lo = (-md).max(-manhattan);
                    let dy_hi = md.min(manhattan);
                    for d_h in dy_lo..=dy_hi {
                        let rem = manhattan - d_h.abs();
                        if rem > md {
                            continue;
                        }
                        let Some(ph) = gh.checked_add_signed(d_h).filter(|&v| v >= 1) else {
                            continue;
                        };
                        let dws: &[i32] = if rem == 0 { &[0] } else { &[-rem, rem] };
                        for &d_w in dws {
                            let Some(pw) = gw.checked_add_signed(d_w).filter(|&v| v >= 1) else {
                                continue;
                            };
                            let Some(cands) = buckets.get(&(pw, ph)) else {
                                continue;
                            };
                            let p_area = u64::from(pw) * u64::from(ph);
                            let max_area = g_area.max(p_area);
                            let area_limit = (max_area as f64 * max_ratio).floor() as u64;
                            if area_limit == 0 {
                                continue;
                            }
                            let rdw = -d_w;
                            let rdh = -d_h;
                            scan_bucket(
                                glyph,
                                cands,
                                &uniques,
                                &rows_u32,
                                &dil_u64,
                                rdw,
                                rdh,
                                area_limit,
                                max_shift,
                                &mut best_match,
                            );
                            if best_match.is_some_and(|m| m.3 <= 1) {
                                break 'bucket_search;
                            }
                        }
                    }
                }
            }
        }

        if let Some((cid, rdx, rdy, xor_dist)) = best_match {
            if let Some(cluster) = clusters.get_mut(cid) {
                cluster.members.push(ClusterMember { unique_idx: uid, rdx, rdy, xor_dist });
                cluster.total_occurrences += glyph.occurrences.len();
            }
        } else {
            let cid = clusters.len();
            clusters.push(Cluster {
                proto_unique_idx: uid,
                members: vec![ClusterMember { unique_idx: uid, rdx: 0, rdy: 0, xor_dist: 0 }],
                total_occurrences: glyph.occurrences.len(),
            });
            let bucket = buckets.entry((gw, gh)).or_default();
            if bucket.len() < MAX_BUCKET_CANDIDATES {
                let dil_start = if config.enable_refinement
                    && max_shift == 1
                    && gw >= 8
                    && gh >= 10
                    && glyph.row_start != u32::MAX
                    && let Some(p_rows) = rows_u32.get(
                        glyph.row_start as usize
                            ..glyph.row_start as usize + usize::from(glyph.row_len),
                    ) {
                    pack_dil3x3_u64(p_rows, &mut dil_u64)
                } else {
                    u32::MAX
                };
                bucket.push(BucketEntry {
                    small_lo: glyph.small_lo,
                    small_hi: glyph.small_hi,
                    cid: cid as u32,
                    proto_uid: uid as u32,
                    proto_ones: glyph.ones as u32,
                    row_start: glyph.row_start,
                    dil_start,
                    row_len: glyph.row_len,
                });
            }
        }
    }

    // Stage 3: medoid refinement for multi-variant clusters & singleton/cost pruning.
    let min_occ = config.min_cluster_occurrences.max(1);
    let mut prototypes: Vec<BitImage> = Vec::new();
    let mut exact_count = 0usize;
    let mut refined_count = 0usize;
    let mut pruned_count = 0usize;

    for cluster in &mut clusters {
        if cluster.total_occurrences < min_occ {
            pruned_count += cluster.total_occurrences;
            continue;
        }
        // Reject tiny 2-occurrence clusters whose only non-prototype member differs heavily,
        // since inline refinement headers + dictionary overhead can exceed residual generic cost.
        if cluster.total_occurrences == 2 && cluster.members.len() == 2 {
            let dist = cluster.members.get(1).map_or(0, |m| m.xor_dist);
            let proto_area = uniques
                .get(cluster.proto_unique_idx)
                .map_or(0, |u| u64::from(u.bitmap.width()) * u64::from(u.bitmap.height()));
            if proto_area < 25 && dist > 2 {
                pruned_count += cluster.total_occurrences;
                continue;
            }
        }

        if cluster.members.len() >= 3 && cluster.members.len() <= MAX_MEDOID_VARIANTS {
            promote_medoid(cluster, &uniques, &rows_u32, max_shift);
        }

        let Some(proto_glyph) = uniques.get(cluster.proto_unique_idx) else {
            continue;
        };
        let sym_id = prototypes.len() as u32;
        prototypes.push(proto_glyph.bitmap.clone());

        for member in &cluster.members {
            let Some(u) = uniques.get(member.unique_idx) else {
                continue;
            };
            let is_exact = member.unique_idx == cluster.proto_unique_idx;
            for &occ in &u.occurrences {
                if let Some(dst) = page_instances.get_mut(occ.page_idx) {
                    if is_exact {
                        dst.push(SymbolInstance::exact(sym_id, occ.x, occ.y));
                        exact_count += 1;
                    } else {
                        dst.push(SymbolInstance::refined(
                            sym_id,
                            occ.x,
                            occ.y,
                            u.bitmap.clone(),
                            member.rdx,
                            member.rdy,
                        ));
                        refined_count += 1;
                    }
                }
            }
        }
    }

    ClusteredDocument { prototypes, page_instances, exact_count, refined_count, pruned_count }
}

/// Exact lower-bound check using the prototype's 3×3-dilated mask.
///
/// For any shift `(rdx, rdy) in {-1, 0, +1}^2`, every foreground pixel of `T` falling
/// outside `dil3x3(P)` is guaranteed to contribute `1` to `T \ P_shifted`. Because
/// `d_XOR = 2 * |T \ P_shifted| + |P| - |T|`, exceeding `u_t_limit = floor((limit + |T| - |P|) / 2)`
/// mathematically proves `d_XOR > limit` for all 9 shifts simultaneously.
#[inline]
fn passes_dil3x3_lower_bound(
    t_rows: &[u32],
    p_dil: &[u64],
    shift_t: u32,
    base_dy: i32,
    u_t_limit: u32,
) -> bool {
    let th = t_rows.len() as i32;
    let d_len = p_dil.len() as i32;
    let off = base_dy - 1;
    let ov_start = 0.max(off);
    let ov_end = th.min(off.saturating_add(d_len));

    let mut u_t = 0u32;
    if ov_start > 0 {
        for &t32 in t_rows.iter().take(ov_start.min(th) as usize) {
            u_t += t32.count_ones();
            if u_t > u_t_limit {
                return false;
            }
        }
    }
    if ov_end < th
        && let Some(tail) = t_rows.get(ov_end.max(0) as usize..)
    {
        for &t32 in tail {
            u_t += t32.count_ones();
            if u_t > u_t_limit {
                return false;
            }
        }
    }
    if ov_start < ov_end
        && let (Some(t_ov), Some(d_ov)) = (
            t_rows.get(ov_start as usize..ov_end as usize),
            p_dil.get((ov_start - off) as usize..(ov_end - off) as usize),
        )
    {
        for (&t32, &d64) in t_ov.iter().zip(d_ov.iter()) {
            u_t += ((u64::from(t32) << shift_t) & !d64).count_ones();
            if u_t > u_t_limit {
                return false;
            }
        }
    }
    true
}

/// Exact branch-free alignment search for `width <= 12 && height <= 8` glyphs packed into `u128`.
///
/// Evaluates all 3 horizontal shifts `(0, -1, +1)` per vertical shift in a handful of XOR + POPCNT
/// instructions with zero loops or memory accesses.
#[inline]
fn best_alignment_u128(
    t: u128,
    p: u128,
    base_dx: i32,
    base_dy: i32,
    max_shift: i32,
    limit: u64,
) -> Option<(i32, i32, u64)> {
    let mut cur_limit = limit.min(u64::from(u32::MAX - 1)) as u32;
    let shift_x = |v: u128| -> u128 {
        if base_dx == 1 {
            v >> 1
        } else if base_dx == -1 {
            v << 1
        } else {
            v
        }
    };

    if max_shift == 0 {
        let (p_dy, overhang) = match base_dy {
            0 => (p, 0u32),
            1 => (p << 16, (p >> 112).count_ones()),
            -1 => (p >> 16, (p & 0xFFFF).count_ones()),
            _ => return None,
        };
        let d = overhang + (t ^ shift_x(p_dy)).count_ones();
        return (d <= cur_limit).then_some((0, 0, u64::from(d)));
    }

    let mut best: Option<(i32, i32, u64)> = None;
    for rdy in [0i32, -1, 1] {
        let dy = base_dy + rdy;
        let (p_dy, overhang) = match dy {
            0 => (p, 0u32),
            1 => (p << 16, (p >> 112).count_ones()),
            -1 => (p >> 16, (p & 0xFFFF).count_ones()),
            2 => (p << 32, (p >> 96).count_ones()),
            -2 => (p >> 32, (p & 0xFFFF_FFFF).count_ones()),
            _ => continue,
        };
        if overhang > cur_limit {
            continue;
        }
        let p_mid = shift_x(p_dy);
        let d_mid = overhang + (t ^ p_mid).count_ones();
        let d_neg = overhang + (t ^ (p_mid << 1)).count_ones();
        let d_pos = overhang + (t ^ (p_mid >> 1)).count_ones();

        let mut best_rdx = 0i32;
        let mut best_d = d_mid;
        if d_neg < best_d {
            best_d = d_neg;
            best_rdx = -1;
        }
        if d_pos < best_d {
            best_d = d_pos;
            best_rdx = 1;
        }
        if best_d <= cur_limit {
            best = Some((best_rdx, rdy, u64::from(best_d)));
            if best_d == 0 {
                return best;
            }
            cur_limit = best_d - 1;
        }
    }
    best
}

/// Scans candidate clusters in a single `(width, height)` bucket against `glyph`.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper passing Stage-2 bucket search context without wrapper allocation"
)]
fn scan_bucket(
    glyph: &UniqueGlyph<'_>,
    cands: &[BucketEntry],
    uniques: &[UniqueGlyph<'_>],
    rows_u32: &[u32],
    dil_u64: &[u64],
    rdw: i32,
    rdh: i32,
    area_limit: u64,
    max_shift: i32,
    best_match: &mut Option<(usize, i32, i32, u64)>,
) {
    let g_ones = glyph.ones;
    let base_dx = inline_ref_offset(rdw, 0);
    let base_dy = inline_ref_offset(rdh, 0);
    let t_small = u128::from(glyph.small_lo) | (u128::from(glyph.small_hi) << 64);

    // Ultra-fast inline u128 path for width <= 12 && height <= 8 glyphs (zero arena loads).
    if t_small != 0
        && max_shift <= 1
        && (-1..=1).contains(&base_dx)
        && (-1..=1).contains(&base_dy)
        && let Some(first) = cands.first()
        && (first.small_lo | first.small_hi) != 0
    {
        for &entry in cands {
            let p_ones = u64::from(entry.proto_ones);
            let ink_limit = ((g_ones + p_ones) * 45) / 100;
            let current_best = best_match.map_or(u64::MAX, |m| m.3);
            let limit = area_limit.min(ink_limit).min(current_best.saturating_sub(1));
            if g_ones.abs_diff(p_ones) > limit {
                continue;
            }
            let p_small = u128::from(entry.small_lo) | (u128::from(entry.small_hi) << 64);
            if let Some((rdx, rdy, dist)) =
                best_alignment_u128(t_small, p_small, base_dx, base_dy, max_shift, limit)
            {
                *best_match = Some((entry.cid as usize, rdx, rdy, dist));
                if dist <= 1 {
                    break;
                }
            }
        }
        return;
    }

    let g_rows = if glyph.row_start != u32::MAX {
        let s = glyph.row_start as usize;
        rows_u32.get(s..s + usize::from(glyph.row_len))
    } else {
        None
    };
    let use_dil = max_shift == 1 && (-14..=14).contains(&base_dx);
    let shift_t = (16 + base_dx) as u32;

    for &entry in cands {
        let p_ones = u64::from(entry.proto_ones);
        // Reject structurally incompatible shapes on sparse glyphs.
        let ink_limit = ((g_ones + p_ones) * 45) / 100;
        let current_best = best_match.map_or(u64::MAX, |m| m.3);
        let limit = area_limit.min(ink_limit).min(current_best.saturating_sub(1));
        if g_ones.abs_diff(p_ones) > limit {
            continue;
        }

        let found = if let Some(t_rows) = g_rows
            && entry.row_start != u32::MAX
        {
            if use_dil
                && entry.dil_start != u32::MAX
                && let Some(p_dil) = dil_u64.get(
                    entry.dil_start as usize
                        ..entry.dil_start as usize + usize::from(entry.row_len) + 2,
                )
            {
                let u_t_limit = ((limit + g_ones - p_ones) / 2).min(u64::from(u32::MAX - 1)) as u32;
                if !passes_dil3x3_lower_bound(t_rows, p_dil, shift_t, base_dy, u_t_limit) {
                    continue;
                }
            }
            if let Some(p_rows) = rows_u32.get(
                entry.row_start as usize..entry.row_start as usize + usize::from(entry.row_len),
            ) {
                best_alignment_u32(t_rows, p_rows, rdw, rdh, max_shift, limit)
            } else {
                None
            }
        } else if let Some(proto) = uniques.get(entry.proto_uid as usize) {
            best_alignment_bitmap(glyph.bitmap, proto.bitmap, rdw, rdh, max_shift, limit)
        } else {
            None
        };

        if let Some((rdx, rdy, dist)) = found {
            *best_match = Some((entry.cid as usize, rdx, rdy, dist));
            if dist <= 1 {
                break;
            }
        }
    }
}

/// Computes non-overlapping top/bottom row foreground pixel count when placing `p_rows` at vertical offset `dy`.
#[inline]
fn vertical_overhang_ones(t_rows: &[u32], p_rows: &[u32], dy: i32) -> u32 {
    let th = t_rows.len() as i32;
    let ph = p_rows.len() as i32;
    if dy == 0 && th == ph {
        return 0;
    }
    let mut dist = 0u32;

    if dy < 0 {
        let top_end = (-dy).min(ph) as usize;
        for &r in p_rows.iter().take(top_end) {
            dist += r.count_ones();
        }
    } else if dy > 0 {
        let top_end = dy.min(th) as usize;
        for &r in t_rows.iter().take(top_end) {
            dist += r.count_ones();
        }
    }

    let o_end = dy.saturating_add(ph);
    if o_end > th {
        let bot_start = 0.max(th - dy) as usize;
        if let Some(tail) = p_rows.get(bot_start..) {
            for &r in tail {
                dist += r.count_ones();
            }
        }
    } else if th > o_end {
        let bot_start = 0.max(o_end) as usize;
        if let Some(tail) = t_rows.get(bot_start..) {
            for &r in tail {
                dist += r.count_ones();
            }
        }
    }
    dist
}

/// Evaluates all three horizontal shifts `(0, -1, +1)` for a single vertical offset `dy`.
fn eval_row_shifts_max1(
    t_rows: &[u32],
    p_rows: &[u32],
    dy: i32,
    shift_mid: u32,
    cur_limit: u32,
) -> Option<(i32, u32)> {
    let base_dist = vertical_overhang_ones(t_rows, p_rows, dy);
    if base_dist > cur_limit {
        return None;
    }
    let mut d_mid = base_dist;
    let mut d_neg = base_dist;
    let mut d_pos = base_dist;

    let th = t_rows.len() as i32;
    let ph = p_rows.len() as i32;
    let y_start = 0.max(dy);
    let y_end = th.min(dy.saturating_add(ph));
    if y_start < y_end
        && let (Some(t_ov), Some(p_ov)) = (
            t_rows.get(y_start as usize..y_end as usize),
            p_rows.get((y_start - dy) as usize..(y_end - dy) as usize),
        )
    {
        for (&a32, &b32) in t_ov.iter().zip(p_ov.iter()) {
            let a = u64::from(a32) << 16;
            let b = u64::from(b32) << shift_mid;
            d_mid += (a ^ b).count_ones();
            d_neg += (a ^ (b << 1)).count_ones();
            d_pos += (a ^ (b >> 1)).count_ones();
            if d_mid.min(d_neg).min(d_pos) > cur_limit {
                return None;
            }
        }
    }

    let mut best_rdx = 0i32;
    let mut best_d = d_mid;
    if d_neg < best_d {
        best_d = d_neg;
        best_rdx = -1;
    }
    if d_pos < best_d {
        best_d = d_pos;
        best_rdx = 1;
    }
    if best_d <= cur_limit { Some((best_rdx, best_d)) } else { None }
}

/// Fast alignment search over pre-packed `u32` rows (`width <= 32`), evaluating all three
/// horizontal shifts `(0, -1, +1)` in a single pass per vertical shift when `max_shift == 1`.
fn best_alignment_u32(
    t_rows: &[u32],
    p_rows: &[u32],
    rdw: i32,
    rdh: i32,
    max_shift: i32,
    limit: u64,
) -> Option<(i32, i32, u64)> {
    let base_dx = inline_ref_offset(rdw, 0);
    if !(-15..=15).contains(&base_dx) || max_shift > 1 {
        return best_alignment_u32_general(t_rows, p_rows, rdw, rdh, max_shift, limit);
    }

    let shift_mid = (16 - base_dx) as u32;
    let mut cur_limit = limit.min(u64::from(u32::MAX - 1)) as u32;

    if max_shift == 0 {
        let th = t_rows.len() as i32;
        let ph = p_rows.len() as i32;
        let dy = inline_ref_offset(rdh, 0);
        let mut d = vertical_overhang_ones(t_rows, p_rows, dy);
        if d > cur_limit {
            return None;
        }
        let y_start = 0.max(dy);
        let y_end = th.min(dy.saturating_add(ph));
        if y_start < y_end
            && let (Some(t_ov), Some(p_ov)) = (
                t_rows.get(y_start as usize..y_end as usize),
                p_rows.get((y_start - dy) as usize..(y_end - dy) as usize),
            )
        {
            for (&a32, &b32) in t_ov.iter().zip(p_ov.iter()) {
                let a = u64::from(a32) << 16;
                let b = u64::from(b32) << shift_mid;
                d += (a ^ b).count_ones();
                if d > cur_limit {
                    return None;
                }
            }
        }
        return Some((0, 0, u64::from(d)));
    }

    let mut best: Option<(i32, i32, u64)> = None;
    let base_dy = inline_ref_offset(rdh, 0);
    for rdy in [0i32, -1, 1] {
        if let Some((rdx, d)) =
            eval_row_shifts_max1(t_rows, p_rows, base_dy + rdy, shift_mid, cur_limit)
        {
            best = Some((rdx, rdy, u64::from(d)));
            if d == 0 {
                return best;
            }
            cur_limit = d - 1;
        }
    }
    best
}

#[cold]
#[inline(never)]
fn best_alignment_u32_general(
    t_rows: &[u32],
    p_rows: &[u32],
    rdw: i32,
    rdh: i32,
    max_shift: i32,
    limit: u64,
) -> Option<(i32, i32, u64)> {
    let th = t_rows.len() as i32;
    let ph = p_rows.len() as i32;
    let mut best: Option<(i32, i32, u64)> = None;
    let mut cur_limit = limit.min(u64::from(u32::MAX - 1)) as u32;

    for rdy in -max_shift..=max_shift {
        let dy = inline_ref_offset(rdh, rdy);
        let base_dist = vertical_overhang_ones(t_rows, p_rows, dy);
        if base_dist > cur_limit {
            continue;
        }
        let y_start = 0.max(dy);
        let y_end = th.min(dy.saturating_add(ph));
        let ov = if y_start < y_end {
            t_rows
                .get(y_start as usize..y_end as usize)
                .zip(p_rows.get((y_start - dy) as usize..(y_end - dy) as usize))
        } else {
            None
        };
        for rdx in -max_shift..=max_shift {
            let shift_x = inline_ref_offset(rdw, rdx);
            if !(-16..=16).contains(&shift_x) {
                continue;
            }
            let shift = (16 - shift_x) as u32;
            let mut d = base_dist;
            if let Some((t_ov, p_ov)) = ov {
                for (&a32, &b32) in t_ov.iter().zip(p_ov.iter()) {
                    let a = u64::from(a32) << 16;
                    let b = u64::from(b32) << shift;
                    d += (a ^ b).count_ones();
                    if d > cur_limit {
                        break;
                    }
                }
            }
            if d <= cur_limit {
                best = Some((rdx, rdy, u64::from(d)));
                if d == 0 {
                    return best;
                }
                cur_limit = d - 1;
            }
        }
    }
    best
}

/// Finds `(rdx, rdy, xor_dist)` minimizing shifted XOR distance between `target` and `proto`.
///
/// Remember Clause 6.4.11: `GRREFERENCEDX = floor(rdw / 2) + rdx`, so `proto` placed at
/// `(ref_dx, ref_dy)` aligns `proto(x - ref_dx, y - ref_dy)` with `target(x, y)`.
fn best_alignment_bitmap(
    target: &BitImage,
    proto: &BitImage,
    rdw: i32,
    rdh: i32,
    max_shift: i32,
    limit: u64,
) -> Option<(i32, i32, u64)> {
    let mut best: Option<(i32, i32, u64)> = None;
    let mut cur_limit = limit;

    // Check centered alignment (0, 0) first to tighten the early-exit bound immediately.
    let base_dx = inline_ref_offset(rdw, 0);
    let base_dy = inline_ref_offset(rdh, 0);
    let d0 = target.shifted_xor_distance_bounded(proto, base_dx, base_dy, cur_limit);
    if d0 <= cur_limit {
        best = Some((0, 0, d0));
        if d0 == 0 {
            return best;
        }
        cur_limit = d0 - 1;
    }

    for rdy in -max_shift..=max_shift {
        for rdx in -max_shift..=max_shift {
            if rdx == 0 && rdy == 0 {
                continue;
            }
            let shift_x = inline_ref_offset(rdw, rdx);
            let shift_y = inline_ref_offset(rdh, rdy);
            let d = target.shifted_xor_distance_bounded(proto, shift_x, shift_y, cur_limit);
            if d <= cur_limit {
                let actual_rdx = rd_offset_for_ref_shift(rdw, shift_x);
                let actual_rdy = rd_offset_for_ref_shift(rdh, shift_y);
                best = Some((actual_rdx, actual_rdy, d));
                if d == 0 {
                    return best;
                }
                cur_limit = d - 1;
            }
        }
    }
    best
}

#[inline]
fn best_alignment_glyph(
    target: &UniqueGlyph<'_>,
    proto: &UniqueGlyph<'_>,
    rows_u32: &[u32],
    rdw: i32,
    rdh: i32,
    max_shift: i32,
    limit: u64,
) -> Option<(i32, i32, u64)> {
    if target.row_start != u32::MAX
        && proto.row_start != u32::MAX
        && let (Some(t_rows), Some(p_rows)) = (
            rows_u32.get(
                target.row_start as usize..target.row_start as usize + usize::from(target.row_len),
            ),
            rows_u32.get(
                proto.row_start as usize..proto.row_start as usize + usize::from(proto.row_len),
            ),
        )
    {
        best_alignment_u32(t_rows, p_rows, rdw, rdh, max_shift, limit)
    } else {
        best_alignment_bitmap(target.bitmap, proto.bitmap, rdw, rdh, max_shift, limit)
    }
}

/// Promotes whichever member minimizes occurrence-weighted shifted XOR distance to all members.
fn promote_medoid(
    cluster: &mut Cluster,
    uniques: &[UniqueGlyph<'_>],
    rows_u32: &[u32],
    max_shift: i32,
) {
    let mut best_proto_uid = cluster.proto_unique_idx;
    let mut best_cost = u64::MAX;

    for cand in &cluster.members {
        let Some(c_glyph) = uniques.get(cand.unique_idx) else {
            continue;
        };
        let mut total_cost = 0u64;
        for other in &cluster.members {
            if other.unique_idx == cand.unique_idx {
                continue;
            }
            let Some(o_glyph) = uniques.get(other.unique_idx) else {
                continue;
            };
            let weight = o_glyph.occurrences.len() as u64;
            let pair_limit = if best_cost == u64::MAX {
                u64::MAX
            } else {
                (best_cost.saturating_sub(total_cost).saturating_sub(1)) / weight.max(1)
            };
            if o_glyph.ones.abs_diff(c_glyph.ones) > pair_limit {
                total_cost = best_cost;
                break;
            }
            let rdw = (o_glyph.bitmap.width() as i32) - (c_glyph.bitmap.width() as i32);
            let rdh = (o_glyph.bitmap.height() as i32) - (c_glyph.bitmap.height() as i32);
            let Some((_, _, dist)) =
                best_alignment_glyph(o_glyph, c_glyph, rows_u32, rdw, rdh, max_shift, pair_limit)
            else {
                total_cost = best_cost;
                break;
            };
            total_cost = total_cost.saturating_add(dist.saturating_mul(weight));
            if total_cost >= best_cost {
                break;
            }
        }
        if total_cost < best_cost {
            best_cost = total_cost;
            best_proto_uid = cand.unique_idx;
        }
    }

    if best_proto_uid == cluster.proto_unique_idx {
        return;
    }
    let Some(new_proto) = uniques.get(best_proto_uid) else {
        return;
    };
    cluster.proto_unique_idx = best_proto_uid;
    for member in &mut cluster.members {
        if member.unique_idx == best_proto_uid {
            member.rdx = 0;
            member.rdy = 0;
            member.xor_dist = 0;
        } else if let Some(o_glyph) = uniques.get(member.unique_idx) {
            let rdw = (o_glyph.bitmap.width() as i32) - (new_proto.bitmap.width() as i32);
            let rdh = (o_glyph.bitmap.height() as i32) - (new_proto.bitmap.height() as i32);
            if let Some((rdx, rdy, dist)) =
                best_alignment_glyph(o_glyph, new_proto, rows_u32, rdw, rdh, max_shift, u64::MAX)
            {
                member.rdx = rdx;
                member.rdy = rdy;
                member.xor_dist = dist;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ClusterConfig, cluster_components};
    use crate::{
        bitmap::{BitImage, BitmapError, Rect},
        cc::ConnectedComponent,
    };

    fn make_cc(rows: &[&str], x: u32, y: u32) -> Result<ConnectedComponent, BitmapError> {
        let h = rows.len() as u32;
        let w = rows.first().map_or(0, |r| r.len() as u32);
        let mut bm = BitImage::try_new(w, h)?;
        for (ry, row) in rows.iter().enumerate() {
            for (rx, ch) in row.bytes().enumerate() {
                if ch == b'#' {
                    bm.set_pixel(rx as u32, ry as u32, 1);
                }
            }
        }
        let pixel_count = bm.count_ones() as u32;
        Ok(ConnectedComponent { bbox: Rect::new(x, y, w, h), pixel_count, bitmap: bm })
    }

    #[test]
    fn clusters_exact_and_near_matches_and_prunes_singletons() -> Result<(), BitmapError> {
        let clean = &[".#####.", "##...##", "##.....", "######.", "##...##", "##...##", ".#####."];
        // One pixel perturbed.
        let noisy = &[".#####.", "##...##", "##.....", "#######", "##...##", "##...##", ".#####."];
        // Completely unrelated singleton.
        let singleton =
            &["#.....#", ".#...#.", "..#.#..", "...#...", "..#.#..", ".#...#.", "#.....#"];

        let comps = vec![
            make_cc(clean, 10, 10)?,
            make_cc(clean, 30, 10)?,
            make_cc(noisy, 50, 10)?,
            make_cc(singleton, 70, 10)?,
        ];
        let res = cluster_components(&[comps], &ClusterConfig::default());
        assert_eq!(res.prototypes.len(), 1);
        assert_eq!(res.exact_count, 2);
        assert_eq!(res.refined_count, 1);
        assert_eq!(res.pruned_count, 1);
        Ok(())
    }

    #[test]
    fn cross_page_clustering_shares_single_occurrence_per_page() -> Result<(), BitmapError> {
        let glyph = &["#####", "#...#", "#####", "#...#", "#####"];
        let p0 = vec![make_cc(glyph, 4, 4)?];
        let p1 = vec![make_cc(glyph, 12, 8)?];
        let res = cluster_components(&[p0, p1], &ClusterConfig::default());
        assert_eq!(res.prototypes.len(), 1);
        assert_eq!(res.exact_count, 2);
        assert_eq!(res.page_instances.first().map(Vec::len), Some(1));
        assert_eq!(res.page_instances.get(1).map(Vec::len), Some(1));
        Ok(())
    }
}
