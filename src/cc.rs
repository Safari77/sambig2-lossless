//! Fast 8-connected foreground component extraction via horizontal run-length union-find.
//!
//! Each candidate component bitmap is materialized strictly from its own runs,
//! guaranteeing that neighboring or overlapping components never bleed into a
//! symbol bitmap (`P_text` is always a subset of the original page bitmap `I`).

use crate::bitmap::{BitImage, Rect};

/// Size filter selecting which 8-connected components qualify as candidate symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentFilter {
    /// Minimum bounding-box width in pixels (inclusive).
    pub min_width: u32,
    /// Minimum bounding-box height in pixels (inclusive).
    pub min_height: u32,
    /// Maximum bounding-box width in pixels (inclusive).
    pub max_width: u32,
    /// Maximum bounding-box height in pixels (inclusive).
    pub max_height: u32,
    /// Minimum foreground pixel count (inclusive).
    pub min_pixels: u32,
    /// Safety cap on total extracted candidate components per page.
    pub max_components: usize,
}

impl Default for ComponentFilter {
    fn default() -> Self {
        Self {
            min_width: 2,
            min_height: 2,
            max_width: 128,
            max_height: 128,
            min_pixels: 2,
            max_components: 100_000,
        }
    }
}

/// An isolated 8-connected candidate symbol extracted from a page bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedComponent {
    /// Tight bounding box on the source page.
    pub bbox: Rect,
    /// Number of foreground (`1`) pixels in this component.
    pub pixel_count: u32,
    /// Isolated bitmap of size `bbox.width x bbox.height` containing only this component's pixels.
    pub bitmap: BitImage,
}

/// A horizontal contiguous run of `1` pixels `[x0, x1)` on row `y`.
#[derive(Debug, Clone, Copy)]
struct Run {
    y: u32,
    x0: u32,
    x1: u32,
    label: u32,
}

/// Disjoint-set union node tracking exact component bounding box and pixel count.
#[derive(Debug, Clone, Copy)]
struct LabelNode {
    parent: u32,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    pixels: u32,
}

/// Extracts all 8-connected components of `image` that satisfy `filter`.
///
/// Components outside `filter` bounds (1-pixel speckle noise, wide rules, borders,
/// illustrations) are omitted without allocating per-component bitmaps so they
/// remain in the page residual layer.
#[must_use]
pub fn extract_components(image: &BitImage, filter: &ComponentFilter) -> Vec<ConnectedComponent> {
    extract_components_inner(image, filter, false)
}

/// Variant used by `EncodingMode::Auto` that aborts before materializing bitmaps when a page
/// is overwhelmingly halftone/dither noise (`>= 10,000` qualifying components with `>= 80%`
/// `<= 8×8`), where Generic Region coding strictly beats symbol dictionary coding.
#[must_use]
pub(crate) fn extract_components_for_auto(
    image: &BitImage,
    filter: &ComponentFilter,
) -> Vec<ConnectedComponent> {
    extract_components_inner(image, filter, true)
}

fn extract_components_inner(
    image: &BitImage,
    filter: &ComponentFilter,
    skip_halftone: bool,
) -> Vec<ConnectedComponent> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 || filter.max_components == 0 {
        return Vec::new();
    }

    let stride = image.stride();
    let initial_runs = (height as usize).saturating_mul(8).min(65_536);
    let initial_nodes = (height as usize).min(4_096);
    let mut runs: Vec<Run> = Vec::with_capacity(initial_runs);
    let mut nodes: Vec<LabelNode> = Vec::with_capacity(initial_nodes);
    let mut prev_start = 0usize;
    let mut prev_end = 0usize;

    for (y_usize, row) in image.as_bytes().chunks_exact(stride).enumerate() {
        let y = y_usize as u32;
        let cur_start = runs.len();
        scan_row_runs(row, width, y, &mut runs);
        let cur_end = runs.len();

        // Merge 8-connected runs between previous row [prev_start..prev_end) and current row.
        // Runs that attach to a previous-row run inherit its root directly without allocating
        // a new union-find node, keeping `nodes` proportional to component count rather than run count.
        if prev_start < prev_end && cur_start < cur_end {
            let mut pi = prev_start;
            let mut ci = cur_start;
            while pi < prev_end && ci < cur_end {
                let (px0, px1, plabel) = match runs.get(pi) {
                    Some(r) => (r.x0, r.x1, r.label),
                    None => break,
                };
                let (cx0, cx1, clabel) = match runs.get(ci) {
                    Some(r) => (r.x0, r.x1, r.label),
                    None => break,
                };

                // Two half-open runs [px0, px1) and [cx0, cx1) are 8-adjacent iff
                // px0 <= cx1 && cx0 <= px1.
                if px1 < cx0 {
                    pi += 1;
                } else if cx1 < px0 {
                    ci += 1;
                } else {
                    if clabel == u32::MAX {
                        let root = find_root(&mut nodes, plabel);
                        if let Some(cur_run) = runs.get_mut(ci) {
                            cur_run.label = root;
                        }
                        if let Some(node) = nodes.get_mut(root as usize) {
                            node.min_x = node.min_x.min(cx0);
                            node.max_x = node.max_x.max(cx1 - 1);
                            node.max_y = y;
                            node.pixels = node.pixels.saturating_add(cx1 - cx0);
                        }
                    } else {
                        let root = union_labels(&mut nodes, clabel, plabel);
                        if let Some(cur_run) = runs.get_mut(ci) {
                            cur_run.label = root;
                        }
                    }
                    if px1 <= cx1 {
                        pi += 1;
                    } else {
                        ci += 1;
                    }
                }
            }
        }

        // Allocate new union-find nodes only for current-row runs with no previous-row parent.
        if let Some(cur_runs) = runs.get_mut(cur_start..cur_end) {
            for run in cur_runs {
                if run.label == u32::MAX {
                    let label = nodes.len() as u32;
                    nodes.push(LabelNode {
                        parent: label,
                        min_x: run.x0,
                        min_y: y,
                        max_x: run.x1 - 1,
                        max_y: y,
                        pixels: run.x1 - run.x0,
                    });
                    run.label = label;
                }
            }
        }

        prev_start = cur_start;
        prev_end = cur_end;
    }

    if nodes.is_empty() {
        return Vec::new();
    }

    if skip_halftone {
        let mut qualifying = 0usize;
        let mut tiny = 0usize;
        for (idx, node) in nodes.iter().enumerate() {
            if node.parent as usize != idx {
                continue;
            }
            let bw = node.max_x - node.min_x + 1;
            let bh = node.max_y - node.min_y + 1;
            if bw < filter.min_width
                || bw > filter.max_width
                || bh < filter.min_height
                || bh > filter.max_height
                || node.pixels < filter.min_pixels
            {
                continue;
            }
            qualifying += 1;
            if bw <= 8 && bh <= 8 {
                tiny += 1;
            }
            if qualifying >= filter.max_components {
                break;
            }
        }
        if qualifying >= 10_000 && tiny.saturating_mul(5) >= qualifying.saturating_mul(4) {
            return Vec::new();
        }
    }

    // Assign compact output slot indices to qualifying roots and flatten all labels
    // in a single linear pass (union_labels always attaches the higher root to the
    // lower root, so every non-root satisfies node.parent < idx).
    let mut label_to_out: Vec<u32> = Vec::with_capacity(nodes.len());
    let mut components: Vec<ConnectedComponent> = Vec::new();

    for (idx, node) in nodes.iter().enumerate() {
        let parent = node.parent as usize;
        if parent != idx {
            let mapped = label_to_out.get(parent).copied().unwrap_or(u32::MAX);
            label_to_out.push(mapped);
            continue;
        }
        let bw = node.max_x - node.min_x + 1;
        let bh = node.max_y - node.min_y + 1;
        if bw < filter.min_width
            || bw > filter.max_width
            || bh < filter.min_height
            || bh > filter.max_height
            || node.pixels < filter.min_pixels
            || components.len() >= filter.max_components
        {
            label_to_out.push(u32::MAX);
            continue;
        }
        let Ok(bitmap) = BitImage::try_new(bw, bh) else {
            label_to_out.push(u32::MAX);
            continue;
        };
        let out_idx = components.len() as u32;
        label_to_out.push(out_idx);
        components.push(ConnectedComponent {
            bbox: Rect::new(node.min_x, node.min_y, bw, bh),
            pixel_count: node.pixels,
            bitmap,
        });
    }

    if components.is_empty() {
        return components;
    }

    // Paint each run directly into its owning component bitmap using byte-span fills.
    for run in &runs {
        let out_idx = label_to_out.get(run.label as usize).copied().unwrap_or(u32::MAX);
        if out_idx == u32::MAX {
            continue;
        }
        if let Some(comp) = components.get_mut(out_idx as usize) {
            let local_y = run.y - comp.bbox.y;
            let local_x0 = run.x0 - comp.bbox.x;
            let local_x1 = run.x1 - comp.bbox.x;
            fill_row_span(&mut comp.bitmap, local_y, local_x0, local_x1);
        }
    }

    components
}

/// Extracts maximal contiguous `1`-pixel runs `[x0, x1)` from packed MSB-first `row`.
///
/// Relies on the [`BitImage`] invariant that trailing padding bits beyond `width` are `0`.
fn scan_row_runs(row: &[u8], width: u32, y: u32, runs: &mut Vec<Run>) {
    let mut in_run = false;
    let mut run_start = 0u32;
    let mut base_x = 0u32;

    let (chunks, rem) = row.as_chunks::<8>();
    for &arr in chunks {
        let word = u64::from_be_bytes(arr);
        if word == 0 {
            if in_run {
                runs.push(Run { y, x0: run_start, x1: base_x, label: u32::MAX });
                in_run = false;
            }
            base_x += 64;
            continue;
        }
        if word == u64::MAX {
            if !in_run {
                run_start = base_x;
                in_run = true;
            }
            base_x += 64;
            continue;
        }
        scan_word_runs(word, base_x, y, &mut in_run, &mut run_start, runs);
        base_x += 64;
    }

    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        if let Some(dst) = buf.get_mut(..rem.len()) {
            dst.copy_from_slice(rem);
        }
        let word = u64::from_be_bytes(buf);
        if word == 0 {
            if in_run {
                runs.push(Run { y, x0: run_start, x1: base_x, label: u32::MAX });
                in_run = false;
            }
        } else {
            scan_word_runs(word, base_x, y, &mut in_run, &mut run_start, runs);
        }
    }

    if in_run {
        runs.push(Run { y, x0: run_start, x1: width, label: u32::MAX });
    }
}

#[inline]
fn scan_word_runs(
    mut rem: u64,
    base_x: u32,
    y: u32,
    in_run: &mut bool,
    run_start: &mut u32,
    runs: &mut Vec<Run>,
) {
    let mut pos = 0u32;
    while pos < 64 {
        if !*in_run {
            let lz = rem.leading_zeros();
            let step = lz.min(64 - pos);
            pos += step;
            if pos == 64 {
                break;
            }
            rem <<= step;
            *run_start = base_x + pos;
            *in_run = true;
        } else {
            let lo = rem.leading_ones();
            let step = lo.min(64 - pos);
            pos += step;
            if pos == 64 {
                break;
            }
            rem <<= step;
            runs.push(Run { y, x0: *run_start, x1: base_x + pos, label: u32::MAX });
            *in_run = false;
        }
    }
}

#[inline]
fn find_root(nodes: &mut [LabelNode], mut x: u32) -> u32 {
    loop {
        let Some(p) = nodes.get(x as usize).map(|n| n.parent) else {
            return x;
        };
        if p == x {
            return x;
        }
        let gp = nodes.get(p as usize).map_or(p, |n| n.parent);
        if let Some(node) = nodes.get_mut(x as usize) {
            node.parent = gp;
        }
        x = gp;
    }
}

#[inline]
fn union_labels(nodes: &mut [LabelNode], a: u32, b: u32) -> u32 {
    let ra = find_root(nodes, a);
    let rb = find_root(nodes, b);
    if ra == rb {
        return ra;
    }
    let (keep, merge) = if ra < rb { (ra, rb) } else { (rb, ra) };
    let Some(m) = nodes.get(merge as usize).copied() else {
        return keep;
    };
    if let Some(k) = nodes.get_mut(keep as usize) {
        k.min_x = k.min_x.min(m.min_x);
        k.min_y = k.min_y.min(m.min_y);
        k.max_x = k.max_x.max(m.max_x);
        k.max_y = k.max_y.max(m.max_y);
        k.pixels = k.pixels.saturating_add(m.pixels);
    }
    if let Some(m_mut) = nodes.get_mut(merge as usize) {
        m_mut.parent = keep;
    }
    keep
}

/// Sets all bits `[x0, x1)` on row `y` of `bitmap` using packed byte masks.
#[inline]
fn fill_row_span(bitmap: &mut BitImage, y: u32, x0: u32, x1: u32) {
    if x0 >= x1 {
        return;
    }
    let Some(row) = bitmap.row_mut(y) else {
        return;
    };
    let first_byte = (x0 >> 3) as usize;
    let last_byte = ((x1 - 1) >> 3) as usize;
    let start_mask = 0xFFu8 >> (x0 & 7);
    let end_rem = x1 & 7;
    let end_mask = if end_rem == 0 { 0xFF } else { 0xFFu8.wrapping_shl(8 - end_rem) };

    if first_byte == last_byte {
        if let Some(b) = row.get_mut(first_byte) {
            *b |= start_mask & end_mask;
        }
    } else {
        if let Some(b) = row.get_mut(first_byte) {
            *b |= start_mask;
        }
        if let Some(mid) = row.get_mut(first_byte + 1..last_byte) {
            mid.fill(0xFF);
        }
        if let Some(b) = row.get_mut(last_byte) {
            *b |= end_mask;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ComponentFilter, extract_components};
    use crate::bitmap::{BitImage, BitmapError, BlitOp, Rect};

    #[test]
    fn eight_connectivity_merges_diagonals_and_isolates_nested() -> Result<(), BitmapError> {
        let mut img = BitImage::try_new(20, 20)?;
        // Hollow 7x7 outer ring at (1, 1)..=(7, 7) with an isolated 3x3 square inside at (3, 3)..=(5, 5).
        for i in 1..=7 {
            img.set_pixel(i, 1, 1);
            img.set_pixel(i, 7, 1);
            img.set_pixel(1, i, 1);
            img.set_pixel(7, i, 1);
        }
        for y in 3..=5 {
            for x in 3..=5 {
                img.set_pixel(x, y, 1);
            }
        }
        // Diagonal 4-pixel chain starting at (12, 2) -> single 8-connected 4x4 component!
        for d in 0..4 {
            img.set_pixel(12 + d, 2 + d, 1);
        }
        // Single-pixel speckle noise at (18, 18) -> excluded by default filter.
        img.set_pixel(18, 18, 1);

        let comps = extract_components(&img, &ComponentFilter::default());
        assert_eq!(comps.len(), 3);

        // Verify outer ring does NOT contain inner square pixels (conservative isolation).
        let mut reconstructed = BitImage::try_new(20, 20)?;
        for c in &comps {
            assert_eq!(c.bitmap.count_ones(), u64::from(c.pixel_count));
            reconstructed.blit(&c.bitmap, c.bbox.x as i32, c.bbox.y as i32, BlitOp::Or);
        }
        assert!(reconstructed.is_subset_of(&img));
        let outer = comps.iter().find(|c| c.bbox == Rect::new(1, 1, 7, 7));
        assert_eq!(outer.map(|c| c.pixel_count), Some(24));
        let inner = comps.iter().find(|c| c.bbox == Rect::new(3, 3, 3, 3));
        assert_eq!(inner.map(|c| c.pixel_count), Some(9));
        let diag = comps.iter().find(|c| c.bbox == Rect::new(12, 2, 4, 4));
        assert_eq!(diag.map(|c| c.pixel_count), Some(4));

        // Only the 1px speckle should remain outside the extracted components.
        let residual = img.subtract(&reconstructed);
        assert_eq!(residual.map(|r| r.count_ones()), Some(1));
        Ok(())
    }

    #[test]
    fn excludes_giant_rules_and_keeps_glyphs() -> Result<(), BitmapError> {
        let mut img = BitImage::try_new(200, 50)?;
        // Horizontal rule of width 180 (> max_width 128).
        for x in 10..190 {
            img.set_pixel(x, 40, 1);
            img.set_pixel(x, 41, 1);
        }
        // Small 5x7 glyph.
        for y in 10..17 {
            for x in 20..25 {
                img.set_pixel(x, y, 1);
            }
        }
        let comps = extract_components(&img, &ComponentFilter::default());
        assert_eq!(comps.len(), 1);
        assert_eq!(comps.first().map(|c| c.bbox), Some(Rect::new(20, 10, 5, 7)));
        Ok(())
    }
}
