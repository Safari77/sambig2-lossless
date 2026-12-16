//! ITU-T T.88 Clause 7.2 segment header framing and Annex D standalone file container.

/// Standard 8-byte JBIG2 standalone file identifier (Annex D.4.1).
pub const JBIG2_FILE_ID: [u8; 8] = [0x97, 0x4A, 0x42, 0x32, 0x0D, 0x0A, 0x1A, 0x0A];

/// ITU-T T.88 Clause 7.3 segment types used by this encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SegmentType {
    /// Symbol dictionary (Type 0).
    SymbolDictionary = 0,
    /// Intermediate text region (Type 4).
    IntermediateTextRegion = 4,
    /// Immediate text region (Type 6).
    ImmediateTextRegion = 6,
    /// Immediate lossless text region (Type 7).
    ImmediateLosslessTextRegion = 7,
    /// Intermediate generic region (Type 36).
    IntermediateGenericRegion = 36,
    /// Immediate generic region (Type 38).
    ImmediateGenericRegion = 38,
    /// Immediate lossless generic region (Type 39).
    ImmediateLosslessGenericRegion = 39,
    /// Intermediate generic refinement region (Type 40).
    IntermediateGenericRefinementRegion = 40,
    /// Immediate generic refinement region (Type 42).
    ImmediateGenericRefinementRegion = 42,
    /// Immediate lossless generic refinement region (Type 43).
    ImmediateLosslessGenericRefinementRegion = 43,
    /// Page information (Type 48).
    PageInformation = 48,
    /// End of page (Type 49).
    EndOfPage = 49,
    /// End of file (Type 51).
    EndOfFile = 51,
}

/// Region segment combination operator (Clause 7.4.1.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CombinationOperator {
    /// Logical OR (`0`).
    Or = 0,
    /// Logical AND (`1`).
    And = 1,
    /// Logical XOR (`2`).
    Xor = 2,
    /// Logical XNOR (`3`).
    Xnor = 3,
    /// Replace destination pixels (`4`).
    Replace = 4,
}

/// 17-byte Region Segment Information Field (Clause 7.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionSegmentInfo {
    /// Region width in pixels.
    pub width: u32,
    /// Region height in pixels.
    pub height: u32,
    /// Region X offset relative to the page top-left.
    pub x: u32,
    /// Region Y offset relative to the page top-left.
    pub y: u32,
    /// Combination operator applied onto the destination page buffer.
    pub comb_op: CombinationOperator,
}

impl RegionSegmentInfo {
    /// Creates a region info positioned at `(x, y)` with `width x height`.
    #[must_use]
    pub const fn new(
        width: u32,
        height: u32,
        x: u32,
        y: u32,
        comb_op: CombinationOperator,
    ) -> Self {
        Self { width, height, x, y, comb_op }
    }

    /// Appends the 17-byte serialized Region Segment Information Field to `out`.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.x.to_be_bytes());
        out.extend_from_slice(&self.y.to_be_bytes());
        out.push(self.comb_op as u8);
    }
}

/// Page Information segment payload descriptor (Type 48, Clause 7.4.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageInfo {
    /// Page bitmap width in pixels.
    pub width: u32,
    /// Page bitmap height in pixels.
    pub height: u32,
    /// Horizontal resolution in pixels per meter (`0` = unknown).
    pub x_resolution: u32,
    /// Vertical resolution in pixels per meter (`0` = unknown).
    pub y_resolution: u32,
    /// Whether the page might contain refinement regions.
    pub might_contain_refinements: bool,
    /// Default background pixel (`0` = white, `1` = black).
    pub default_pixel: u8,
    /// Default page combination operator.
    pub default_comb_op: CombinationOperator,
}

impl PageInfo {
    /// Creates a lossless white-background page descriptor with unknown DPI.
    #[must_use]
    pub const fn lossless(width: u32, height: u32, might_contain_refinements: bool) -> Self {
        Self {
            width,
            height,
            x_resolution: 0,
            y_resolution: 0,
            might_contain_refinements,
            default_pixel: 0,
            default_comb_op: CombinationOperator::Or,
        }
    }

    /// Serializes the 19-byte Page Information segment data payload.
    #[must_use]
    pub fn encode(&self) -> [u8; 19] {
        let mut buf = [0u8; 19];
        let flags: u8 = 0x01 // bit 0: page is eventually lossless
            | (u8::from(self.might_contain_refinements) << 1)
            | ((self.default_pixel & 1) << 2)
            | (((self.default_comb_op as u8) & 0x03) << 3);

        let w = self.width.to_be_bytes();
        let h = self.height.to_be_bytes();
        let xr = self.x_resolution.to_be_bytes();
        let yr = self.y_resolution.to_be_bytes();

        if let Some(dst) = buf.get_mut(0..4) {
            dst.copy_from_slice(&w);
        }
        if let Some(dst) = buf.get_mut(4..8) {
            dst.copy_from_slice(&h);
        }
        if let Some(dst) = buf.get_mut(8..12) {
            dst.copy_from_slice(&xr);
        }
        if let Some(dst) = buf.get_mut(12..16) {
            dst.copy_from_slice(&yr);
        }
        if let Some(dst) = buf.get_mut(16) {
            *dst = flags;
        }
        // Bytes 17..19 stay 0 (page is not striped).
        buf
    }
}

/// Appends the 13-byte sequential standalone JBIG2 file header (Annex D.4).
pub fn write_file_header(out: &mut Vec<u8>, num_pages: u32) {
    out.extend_from_slice(&JBIG2_FILE_ID);
    // Bit 0 = 1 (sequential organization), bit 1 = 0 (number of pages known).
    out.push(0x01);
    out.extend_from_slice(&num_pages.to_be_bytes());
}

/// Appends a single JBIG2 segment header (Clause 7.2) followed by `payload`.
pub fn write_segment(
    out: &mut Vec<u8>,
    segment_number: u32,
    seg_type: SegmentType,
    referred_to: &[u32],
    page_association: u32,
    payload: &[u8],
) {
    // 7.2.2 Segment number (4 bytes BE).
    out.extend_from_slice(&segment_number.to_be_bytes());

    // 7.2.3 Segment header flags (1 byte).
    let long_page_assoc = page_association > u32::from(u8::MAX);
    let flags = ((seg_type as u8) & 0x3F) | (u8::from(long_page_assoc) << 6);
    out.push(flags);

    // 7.2.4 Referred-to segment count and retention flags.
    let ref_count = referred_to.len();
    if ref_count <= 4 {
        out.push(((ref_count as u8) & 0x07) << 5);
    } else {
        let count_word = (0x07u32 << 29) | ((ref_count as u32) & 0x1FFF_FFFF);
        out.extend_from_slice(&count_word.to_be_bytes());
        let retain_bytes = (ref_count + 1).div_ceil(8);
        out.resize(out.len() + retain_bytes, 0u8);
    }

    // 7.2.5 Referred-to segment numbers.
    if segment_number <= 256 {
        for &r in referred_to {
            out.push(r as u8);
        }
    } else if segment_number <= 65_536 {
        for &r in referred_to {
            out.extend_from_slice(&(r as u16).to_be_bytes());
        }
    } else {
        for &r in referred_to {
            out.extend_from_slice(&r.to_be_bytes());
        }
    }

    // 7.2.6 Page association.
    if long_page_assoc {
        out.extend_from_slice(&page_association.to_be_bytes());
    } else {
        out.push(page_association as u8);
    }

    // 7.2.7 Segment data length (4 bytes BE).
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());

    // Payload.
    out.extend_from_slice(payload);
}

#[cfg(test)]
mod tests {
    use super::{JBIG2_FILE_ID, PageInfo, SegmentType, write_file_header, write_segment};

    #[test]
    fn file_header_and_segment_sizes() {
        let mut out = Vec::new();
        write_file_header(&mut out, 1);
        assert_eq!(out.len(), 13);
        assert_eq!(out.get(0..8), Some(JBIG2_FILE_ID.as_slice()));
        assert_eq!(out.get(8), Some(&0x01));
        assert_eq!(out.get(9..13), Some([0, 0, 0, 1].as_slice()));

        let info = PageInfo::lossless(100, 200, true).encode();
        assert_eq!(info.len(), 19);
        assert_eq!(info.get(16), Some(&0x03));

        out.clear();
        write_segment(&mut out, 0, SegmentType::PageInformation, &[], 1, &info);
        // 4 (seg#) + 1 (flags) + 1 (ref count) + 1 (page assoc) + 4 (len) + 19 (payload) = 30.
        assert_eq!(out.len(), 30);
    }

    #[test]
    fn long_referred_to_and_large_page_association() {
        let mut out = Vec::new();
        let refs = [0u32, 1, 2, 3, 4];
        write_segment(&mut out, 300, SegmentType::ImmediateTextRegion, &refs, 300, &[0xAA]);
        // 4 (seg#) + 1 (flags with 0x40) + 4 (count) + 1 (retain flags)
        // + 10 (5 * u16 refs) + 4 (u32 page assoc) + 4 (len) + 1 (payload) = 29.
        assert_eq!(out.len(), 29);
        assert_eq!(out.get(4), Some(&(0x40 | 6)));
    }
}
