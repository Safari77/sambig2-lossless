//! End-to-end integration tests for lossless JBIG2 standalone and PDF embedded encoding.
//!
//! Verifies 100% bit-exact reconstruction across:
//! - an internal pure-Rust sequential `.jb2` verification check,
//! - `jbig2dec` (standalone `.jb2` and split `<globals> <page>` embedded streams),
//! - `mutool` (`MuPDF` rendering embedded PDF 1.4 `/JBIG2Decode` + `/JBIG2Globals`),
//! - `pdfimages` (Poppler's `JBIG2Stream` extracting raw PBM from embedded PDF 1.4).

use std::{
    error::Error,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use sambig2_lossless::{
    BitImage, BlitOp, EncoderConfig, EncodingMode, GenericTemplate, RefinementTemplate,
    ResidualStrategy, encode_pdf_split, encode_standalone, encode_standalone_multipage,
    segment::JBIG2_FILE_ID,
};

static TMP_ID: AtomicU64 = AtomicU64::new(0);

fn tmp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir();
    if dir.is_dir() {
        return dir.join(name);
    }
    let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp");
    let _ = std::fs::create_dir_all(&fallback);
    fallback.join(name)
}

fn has_tool(prog: &str) -> bool {
    #[cfg(miri)]
    {
        let _ = prog;
        return false;
    }
    #[cfg(not(miri))]
    {
        use std::process::Stdio;
        Command::new(prog)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
            || Command::new(prog)
                .arg("-v")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok()
    }
}

fn decode_jb2_jbig2dec(jb2: &[u8]) -> Result<Option<BitImage>, Box<dyn Error>> {
    if !has_tool("jbig2dec") {
        return Ok(None);
    }
    let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
    let path = tmp_path(&format!("jbig2_it_{}_{id}.jb2", std::process::id()));
    std::fs::write(&path, jb2)?;
    let out = Command::new("jbig2dec").args(["-t", "pbm", "-o", "-"]).arg(&path).output();
    let _ = std::fs::remove_file(&path);
    let out = out?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stderr.contains("ERROR"),
        "jbig2dec failed ({}): {stderr}",
        out.status
    );
    Ok(Some(BitImage::from_pbm(&out.stdout)?))
}

fn decode_embedded_jbig2dec(
    globals: &[u8],
    page: &[u8],
) -> Result<Option<BitImage>, Box<dyn Error>> {
    if !has_tool("jbig2dec") {
        return Ok(None);
    }
    let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let page_path = tmp_path(&format!("jbig2_it_p_{pid}_{id}.jb2e"));
    std::fs::write(&page_path, page)?;
    let out = if globals.is_empty() {
        Command::new("jbig2dec").args(["-e", "-t", "pbm", "-o", "-"]).arg(&page_path).output()
    } else {
        let glob_path = tmp_path(&format!("jbig2_it_g_{pid}_{id}.jb2g"));
        std::fs::write(&glob_path, globals)?;
        let res = Command::new("jbig2dec")
            .args(["-t", "pbm", "-o", "-"])
            .arg(&glob_path)
            .arg(&page_path)
            .output();
        let _ = std::fs::remove_file(&glob_path);
        res
    };
    let _ = std::fs::remove_file(&page_path);
    let out = out?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stderr.contains("ERROR"),
        "jbig2dec embedded failed ({}): {stderr}",
        out.status
    );
    Ok(Some(BitImage::from_pbm(&out.stdout)?))
}

fn build_pdf(width: u32, height: u32, globals: &[u8], page: &[u8]) -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = Vec::new();
    objs.push(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec());
    objs.push(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec());
    objs.push(
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"
        )
        .into_bytes(),
    );
    let parms = if globals.is_empty() {
        String::new()
    } else {
        " /DecodeParms << /JBIG2Globals 6 0 R >>".to_owned()
    };
    let mut im = format!(
        "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode{parms} \
         /Length {} >>\nstream\n",
        page.len()
    )
    .into_bytes();
    im.extend_from_slice(page);
    im.extend_from_slice(b"\nendstream\nendobj\n");
    objs.push(im);

    let cs = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q\n").into_bytes();
    let mut cs_obj = format!("5 0 obj\n<< /Length {} >>\nstream\n", cs.len()).into_bytes();
    cs_obj.extend_from_slice(&cs);
    cs_obj.extend_from_slice(b"\nendstream\nendobj\n");
    objs.push(cs_obj);

    if !globals.is_empty() {
        let mut g = format!("6 0 obj\n<< /Length {} >>\nstream\n", globals.len()).into_bytes();
        g.extend_from_slice(globals);
        g.extend_from_slice(b"\nendstream\nendobj\n");
        objs.push(g);
    }

    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = vec![0usize];
    for o in &objs {
        offs.push(out.len());
        out.extend_from_slice(o);
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
    for &off in offs.iter().skip(1) {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offs.len())
            .as_bytes(),
    );
    out
}

fn decode_pdf_mutool(
    w: u32,
    h: u32,
    globals: &[u8],
    page: &[u8],
) -> Result<Option<BitImage>, Box<dyn Error>> {
    if !has_tool("mutool") {
        return Ok(None);
    }
    let pdf = build_pdf(w, h, globals, page);
    let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
    let path = tmp_path(&format!("jbig2_it_mu_{}_{id}.pdf", std::process::id()));
    std::fs::write(&path, &pdf)?;
    let out = Command::new("mutool")
        .args(["draw", "-q", "-F", "pbm", "-r", "72", "-o", "-"])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stderr.contains("error"),
        "mutool failed ({}): {stderr}",
        out.status
    );
    Ok(Some(BitImage::from_pbm(&out.stdout)?))
}

fn decode_pdf_poppler(
    w: u32,
    h: u32,
    globals: &[u8],
    page: &[u8],
) -> Result<Option<BitImage>, Box<dyn Error>> {
    if !has_tool("pdfimages") {
        return Ok(None);
    }
    let pdf = build_pdf(w, h, globals, page);
    let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let pdf_path = tmp_path(&format!("jbig2_it_pop_{pid}_{id}.pdf"));
    let prefix = tmp_path(&format!("jbig2_it_pop_img_{pid}_{id}"));
    let pbm_path = tmp_path(&format!("jbig2_it_pop_img_{pid}_{id}-000.pbm"));
    std::fs::write(&pdf_path, &pdf)?;
    let out = Command::new("pdfimages").arg(&pdf_path).arg(&prefix).output();
    let _ = std::fs::remove_file(&pdf_path);
    let out = out?;
    let pbm = std::fs::read(&pbm_path);
    let _ = std::fs::remove_file(&pbm_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stderr.contains("Error"),
        "pdfimages failed ({}): {stderr}",
        out.status
    );
    Ok(Some(BitImage::from_pbm(&pbm?)?))
}

/// Lists segment types in a standalone sequential `.jb2` container to validate framing.
fn parse_standalone_segment_types(jb2: &[u8]) -> Vec<u8> {
    assert_eq!(jb2.get(0..8), Some(JBIG2_FILE_ID.as_slice()));
    assert_eq!(jb2.get(8), Some(&0x01));
    let mut pos = 13usize;
    let mut types = Vec::new();
    while pos + 11 <= jb2.len() {
        let seg_num = jb2
            .get(pos..pos + 4)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map_or(0, u32::from_be_bytes);
        let flags = jb2.get(pos + 4).copied().unwrap_or(0);
        let seg_type = flags & 0x3F;
        let long_page = (flags & 0x40) != 0;
        pos += 5;

        let ref_byte = jb2.get(pos).copied().unwrap_or(0);
        let short_count = ref_byte >> 5;
        let ref_count = if short_count < 5 {
            pos += 1;
            usize::from(short_count)
        } else {
            let word = jb2
                .get(pos..pos + 4)
                .and_then(|s| <[u8; 4]>::try_from(s).ok())
                .map_or(0, u32::from_be_bytes);
            let cnt = (word & 0x1FFF_FFFF) as usize;
            pos += 4 + (cnt + 1).div_ceil(8);
            cnt
        };
        let ref_width = if seg_num <= 256 {
            1
        } else if seg_num <= 65_536 {
            2
        } else {
            4
        };
        pos += ref_count * ref_width;
        pos += if long_page { 4 } else { 1 };
        let data_len = jb2
            .get(pos..pos + 4)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map_or(0, u32::from_be_bytes) as usize;
        pos += 4 + data_len;
        types.push(seg_type);
        if seg_type == 51 {
            break;
        }
    }
    assert_eq!(pos, jb2.len(), "trailing unparsed bytes in standalone jb2");
    types
}

/// 5x7 crisp bitmap font for synthetic 300 DPI text pages (scaled by `scale`).
fn glyph_rows(ch: u8) -> &'static [u8; 7] {
    match ch.to_ascii_uppercase() {
        b'A' => &[0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => &[0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => &[0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => &[0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => &[0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'F' => &[0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        b'G' => &[0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => &[0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => &[0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'J' => &[0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        b'K' => &[0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'L' => &[0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => &[0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => &[0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'O' => &[0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'P' => &[0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        b'Q' => &[0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        b'R' => &[0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => &[0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => &[0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => &[0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'V' => &[0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        b'W' => &[0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        b'X' => &[0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        b'Y' => &[0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        b'Z' => &[0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        b'0' => &[0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        b'1' => &[0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'2' => &[0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        b'3' => &[0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        b'4' => &[0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        b'5' => &[0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        b'6' => &[0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        b'7' => &[0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'8' => &[0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        b'9' => &[0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        b'.' => &[0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        b',' => &[0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x08],
        b'-' => &[0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        b':' => &[0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        _ => &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

fn draw_scaled_glyph(
    img: &mut BitImage,
    ch: u8,
    x0: u32,
    y0: u32,
    scale: u32,
    seed: &mut u64,
    add_scan_jitter: bool,
) {
    let rows = glyph_rows(ch);
    for (ry, &mask) in rows.iter().enumerate() {
        for rx in 0..5u32 {
            if ((mask >> (4 - rx)) & 1) != 0 {
                for sy in 0..scale {
                    for sx in 0..scale {
                        img.set_pixel(x0 + rx * scale + sx, y0 + (ry as u32) * scale + sy, 1);
                    }
                }
            }
        }
    }
    // Simulate occasional 1-pixel edge scan perturbation to exercise inline refinement (R_I = 1).
    if add_scan_jitter && ch != b' ' {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        if (*seed & 3) == 0 {
            let px = x0 + ((*seed >> 8) as u32 % (5 * scale));
            let py = y0 + ((*seed >> 16) as u32 % (7 * scale));
            let cur = img.pixel(px, py);
            img.set_pixel(px, py, cur ^ 1);
        }
    }
}

fn draw_hline(img: &mut BitImage, x0: u32, x1: u32, y: u32, thickness: u32) {
    for dy in 0..thickness {
        for x in x0..x1 {
            img.set_pixel(x, y + dy, 1);
        }
    }
}

fn draw_vline(img: &mut BitImage, x: u32, y0: u32, y1: u32, thickness: u32) {
    for y in y0..y1 {
        for dx in 0..thickness {
            img.set_pixel(x + dx, y, 1);
        }
    }
}

/// Renders a realistic synthetic 300 DPI document page with dense paragraphs,
/// a ruled multi-column data table, and sparse 1-pixel dust speckles.
fn synthesize_text_and_table_page(
    width: u32,
    height: u32,
    page_seed: u64,
    add_scan_jitter: bool,
) -> Result<BitImage, Box<dyn Error>> {
    let mut img = BitImage::try_new(width, height)?;
    let mut seed = 0xA5A5_1337_0000_0001u64 ^ page_seed;
    let scale = 3u32; // 15x21 glyph box (realistic ~10pt text at 300 DPI)
    let advance_x = 18u32;
    let line_h = 30u32;

    let corpus: &[&str] = &[
        "ITU-T RECOMMENDATION T.88 DEFINES LOSSLESS BI-LEVEL JBIG2 COMPRESSION.",
        "SYMBOL DICTIONARIES STORE REPEATED GLYPH PROTOTYPES IN HEIGHT CLASSES.",
        "INLINE REFINEMENT TRANSFORMS EACH PROTOTYPE TO EXACT TARGET BITMAPS.",
        "ARITHMETIC CODING USES THE FORTY-SEVEN STATE MQ PROBABILITY TABLE E.1.",
        "RESIDUAL CLOSURE GUARANTEES EVERY SINGLE OUTPUT PIXEL IS BIT-IDENTICAL.",
        "PDF EMBEDDED MODE SPLITS SHARED GLOBALS FROM INDIVIDUAL PAGE STREAMS.",
        "CONNECTED COMPONENT EXTRACTION ISOLATES OVERLAPPING GLYPHS CLEANLY.",
        "REPORT 2026-12-07: SECTION 4.2, TABLE 19, CHECKSUM 98471203, STATUS OK.",
    ];

    let margin_x = 60u32;
    let table_top = (height * 2) / 3;
    let mut y = 60u32;
    let mut line_idx = (page_seed as usize) % corpus.len();

    // Dense paragraph text covering top two-thirds of the page.
    while y + 24 < table_top - 30 {
        let Some(text) = corpus.get(line_idx % corpus.len()) else {
            break;
        };
        let mut x = margin_x;
        for &ch in text.as_bytes() {
            if x + 15 >= width - margin_x {
                break;
            }
            draw_scaled_glyph(&mut img, ch, x, y, scale, &mut seed, add_scan_jitter);
            x += advance_x;
        }
        y += line_h;
        line_idx += 1;
        if line_idx.is_multiple_of(8) {
            y += 12;
        }
    }

    // Ruled multi-column table in bottom third (rules excluded into residual Generic Region).
    let tx0 = margin_x;
    let tx1 = width - margin_x;
    let rows = 8u32;
    let row_h = ((height - table_top - 60) / rows).max(28);
    let ty1 = table_top + rows * row_h;
    for r in 0..=rows {
        let thick = if r == 0 || r == 1 || r == rows { 3 } else { 2 };
        draw_hline(&mut img, tx0, tx1, table_top + r * row_h, thick);
    }
    let cols = 4u32;
    let col_w = (tx1 - tx0) / cols;
    for c in 0..=cols {
        let cx = if c == cols { tx1 - 2 } else { tx0 + c * col_w };
        draw_vline(&mut img, cx, table_top, ty1 + 2, 2);
    }

    for r in 0..rows {
        let cy = table_top + r * row_h + 6;
        if cy + 21 >= height {
            break;
        }
        for c in 0..cols {
            let label = if r == 0 {
                match c {
                    0 => "ITEM ID",
                    1 => "GLYPHS",
                    2 => "BYTES",
                    _ => "RATIO",
                }
            } else {
                match c {
                    0 => "ROW-042",
                    1 => "12840",
                    2 => "4096",
                    _ => "4.82",
                }
            };
            let mut x = tx0 + c * col_w + 12;
            for &ch in label.as_bytes() {
                if x + 15 >= tx0 + (c + 1) * col_w - 6 {
                    break;
                }
                draw_scaled_glyph(&mut img, ch, x, cy, 2, &mut seed, add_scan_jitter);
                x += 13;
            }
        }
    }

    // Sparse 1-pixel dust speckles (excluded by min_width/min_height >= 2 into residual).
    for _ in 0..120 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let sx = (seed as u32) % width;
        let sy = ((seed >> 21) as u32) % height;
        img.set_pixel(sx, sy, 1);
    }

    Ok(img)
}

fn verify_standalone_all_decoders(
    image: &BitImage,
    jb2: &[u8],
    label: &str,
) -> Result<(), Box<dyn Error>> {
    let seg_types = parse_standalone_segment_types(jb2);
    assert_eq!(seg_types.first(), Some(&48), "{label}: first segment must be PageInfo (48)");
    assert_eq!(seg_types.last(), Some(&51), "{label}: last segment must be EndOfFile (51)");
    assert!(seg_types.contains(&49), "{label}: must contain EndOfPage (49)");

    if let Some(decoded) = decode_jb2_jbig2dec(jb2)? {
        assert!(
            decoded.is_identical(image),
            "{label}: jbig2dec standalone pixel mismatch (diff={:?})",
            decoded.hamming_distance(image)
        );
    }
    Ok(())
}

#[test]
fn edge_case_images_are_bit_exact_in_standalone_and_pdf_modes() -> Result<(), Box<dyn Error>> {
    let (nw, nh) = if cfg!(miri) { (33u32, 25u32) } else { (257u32, 193u32) };
    let mut noise = BitImage::try_new(nw, nh)?;
    let mut seed = 0x1122_3344_5566_7788u64;
    for y in 0..nh {
        for x in 0..nw {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            if (seed & 1) != 0 {
                noise.set_pixel(x, y, 1);
            }
        }
    }

    let mut speckles =
        BitImage::try_new(if cfg!(miri) { 40 } else { 200 }, if cfg!(miri) { 30 } else { 150 })?;
    for i in 0..20u32 {
        speckles.set_pixel((i * 19 + 3) % speckles.width(), (i * 11 + 7) % speckles.height(), 1);
    }

    let mut rules_only =
        BitImage::try_new(if cfg!(miri) { 48 } else { 320 }, if cfg!(miri) { 32 } else { 200 })?;
    let rw = rules_only.width();
    let rh = rules_only.height();
    draw_hline(&mut rules_only, 4, rw - 4, 4, 2);
    draw_hline(&mut rules_only, 4, rw - 4, rh - 6, 2);
    draw_vline(&mut rules_only, 4, 4, rh - 4, 2);
    draw_vline(&mut rules_only, rw - 6, 4, rh - 4, 2);

    // Overlapping components with nested inner blocks.
    let mut nested = BitImage::try_new(120, 80)?;
    for k in 0..4u32 {
        let ox = 10 + k * 25;
        let oy = 15 + (k % 2) * 18;
        draw_hline(&mut nested, ox, ox + 15, oy, 1);
        draw_hline(&mut nested, ox, ox + 15, oy + 14, 1);
        draw_vline(&mut nested, ox, oy, oy + 15, 1);
        draw_vline(&mut nested, ox + 14, oy, oy + 15, 1);
        let mut inner = BitImage::try_new(5, 5)?;
        inner.set_pixel(2, 0, 1);
        inner.set_pixel(1, 2, 1);
        inner.set_pixel(2, 2, 1);
        inner.set_pixel(3, 2, 1);
        inner.set_pixel(2, 4, 1);
        nested.blit(&inner, (ox + 5) as i32, (oy + 5) as i32, BlitOp::Or);
    }

    let cases: [(&str, BitImage); 8] = [
        ("1x1_white", BitImage::try_new(1, 1)?),
        ("1x1_black", BitImage::new_filled(1, 1)?),
        (
            "blank_page",
            BitImage::try_new(
                if cfg!(miri) { 32 } else { 1200 },
                if cfg!(miri) { 32 } else { 1600 },
            )?,
        ),
        (
            "solid_black",
            BitImage::new_filled(
                if cfg!(miri) { 31 } else { 301 },
                if cfg!(miri) { 29 } else { 419 },
            )?,
        ),
        ("random_noise", noise),
        ("speckles", speckles),
        ("rules_only", rules_only),
        ("nested_boxes_120x80", nested),
    ];

    let modes: &[EncodingMode] = if cfg!(miri) {
        &[EncodingMode::SymbolText]
    } else {
        &[EncodingMode::Auto, EncodingMode::SymbolText, EncodingMode::GenericOnly]
    };

    for (name, img) in &cases {
        for &mode in modes {
            let cfg = EncoderConfig::default()
                .with_mode(mode)
                .with_residual_strategy(ResidualStrategy::GenericRegion);
            let jb2 = encode_standalone(img, &cfg);
            verify_standalone_all_decoders(img, &jb2, &format!("{name}/{mode:?}"))?;

            let pdf_streams = encode_pdf_split(std::slice::from_ref(img), &cfg);
            assert_eq!(pdf_streams.page_streams.len(), 1);
            let page = pdf_streams.page_streams.first().map_or(&[][..], Vec::as_slice);
            if let Some(d) = decode_embedded_jbig2dec(&pdf_streams.globals_stream, page)? {
                assert!(d.is_identical(img), "{name}/{mode:?} jbig2dec embedded mismatch");
            }
            if let Some(d) =
                decode_pdf_mutool(img.width(), img.height(), &pdf_streams.globals_stream, page)?
            {
                assert!(d.is_identical(img), "{name}/{mode:?} mutool PDF mismatch");
            }
            if let Some(d) =
                decode_pdf_poppler(img.width(), img.height(), &pdf_streams.globals_stream, page)?
            {
                assert!(d.is_identical(img), "{name}/{mode:?} poppler PDF mismatch");
            }
        }
    }
    Ok(())
}

#[test]
fn synthetic_300dpi_text_and_table_bit_exact_and_high_compression() -> Result<(), Box<dyn Error>> {
    if cfg!(miri) {
        return Ok(());
    }
    for (label, w, h, jitter) in [
        ("clean_1200x1600", 1200u32, 1600u32, false),
        ("scanned_jitter_1200x1600", 1200, 1600, true),
        ("a4_300dpi_2480x3508", 2480, 3508, true),
    ] {
        let page = synthesize_text_and_table_page(w, h, 42, jitter)?;
        let raw_bytes = page.as_bytes().len();

        let generic_cfg = EncoderConfig::default().with_mode(EncodingMode::GenericOnly);
        let sym_cfg = EncoderConfig::default()
            .with_mode(EncodingMode::SymbolText)
            .with_dpi(300, 300)
            .with_symdict_template(GenericTemplate::Template0)
            .with_inline_refinement_template(RefinementTemplate::Template1)
            .with_residual_strategy(ResidualStrategy::Auto);

        let generic_jb2 = encode_standalone(&page, &generic_cfg);
        let sym_jb2 = encode_standalone(&page, &sym_cfg);

        let ratio_vs_generic = (generic_jb2.len() as f64) / (sym_jb2.len() as f64);
        let ratio_vs_raw = (raw_bytes as f64) / (sym_jb2.len() as f64);
        eprintln!(
            "[{label}] raw={raw_bytes}B, generic={g}B, sym+text+res={s}B, \
             gain_vs_generic={ratio_vs_generic:.2}x, vs_raw={ratio_vs_raw:.2}x",
            g = generic_jb2.len(),
            s = sym_jb2.len()
        );

        let seg_types = parse_standalone_segment_types(&sym_jb2);
        assert!(seg_types.contains(&0), "{label}: expected Symbol Dictionary (Type 0)");
        assert!(seg_types.contains(&6), "{label}: expected Text Region (Type 6)");

        verify_standalone_all_decoders(&page, &generic_jb2, &format!("{label}/generic"))?;
        verify_standalone_all_decoders(&page, &sym_jb2, &format!("{label}/symtext"))?;

        // Also check PDF embedded streams with MuPDF and Poppler.
        let pdf = encode_pdf_split(std::slice::from_ref(&page), &sym_cfg);
        let ps = pdf.page_streams.first().map_or(&[][..], Vec::as_slice);
        if let Some(d) = decode_pdf_mutool(w, h, &pdf.globals_stream, ps)? {
            assert!(d.is_identical(&page), "{label}: mutool PDF mismatch");
        }
        if let Some(d) = decode_pdf_poppler(w, h, &pdf.globals_stream, ps)? {
            assert!(d.is_identical(&page), "{label}: poppler PDF mismatch");
        }

        assert!(
            ratio_vs_generic > 1.8,
            "{label}: expected >1.8x compression vs raw Type 38, got {ratio_vs_generic:.2}x \
             (generic={}B, sym={}B)",
            generic_jb2.len(),
            sym_jb2.len()
        );
    }
    Ok(())
}

#[test]
fn multipage_pdf_split_shares_global_dictionary_and_saves_bytes() -> Result<(), Box<dyn Error>> {
    if cfg!(miri) {
        let mut a = BitImage::try_new(64, 48)?;
        let mut b = BitImage::try_new(64, 48)?;
        let mut seed = 1u64;
        for col in 0..3u32 {
            draw_scaled_glyph(&mut a, b'A', 4 + col * 16, 6, 2, &mut seed, false);
            draw_scaled_glyph(&mut b, b'A', 6 + col * 16, 10, 2, &mut seed, false);
        }
        let cfg = EncoderConfig::default()
            .with_mode(EncodingMode::SymbolText)
            .with_residual_strategy(ResidualStrategy::GenericRegion);
        let split = encode_pdf_split(&[a.clone(), b.clone()], &cfg);
        assert!(!split.globals_stream.is_empty());
        assert_eq!(split.page_streams.len(), 2);
        let pdf = sambig2_lossless::encode_pdf_document(&[a, b], &cfg);
        assert!(pdf.starts_with(b"%PDF-1.7\n"));
        return Ok(());
    }
    let p0 = synthesize_text_and_table_page(1200, 1600, 1, false)?;
    let p1 = synthesize_text_and_table_page(1200, 1600, 2, false)?;
    let p2 = synthesize_text_and_table_page(1200, 1600, 3, true)?;
    let pages = [p0, p1, p2];

    let cfg = EncoderConfig::default()
        .with_mode(EncodingMode::SymbolText)
        .with_residual_strategy(ResidualStrategy::GenericRegion);
    let split = encode_pdf_split(&pages, &cfg);

    assert!(!split.globals_stream.is_empty(), "expected non-empty shared globals dictionary");
    assert_ne!(
        split.globals_stream.get(0..8),
        Some(JBIG2_FILE_ID.as_slice()),
        "PDF globals stream must not include standalone file header"
    );
    assert_eq!(split.page_streams.len(), pages.len());

    let mut independent_total = 0usize;
    for (idx, (page, page_stream)) in pages.iter().zip(split.page_streams.iter()).enumerate() {
        independent_total += encode_standalone(page, &cfg).len();
        assert_ne!(
            page_stream.get(0..8),
            Some(JBIG2_FILE_ID.as_slice()),
            "PDF page stream must not include standalone file header"
        );
        if let Some(d) = decode_embedded_jbig2dec(&split.globals_stream, page_stream)? {
            assert!(d.is_identical(page), "page {idx}: jbig2dec split mismatch");
        }
        if let Some(d) =
            decode_pdf_mutool(page.width(), page.height(), &split.globals_stream, page_stream)?
        {
            assert!(d.is_identical(page), "page {idx}: mutool split mismatch");
        }
        if let Some(d) =
            decode_pdf_poppler(page.width(), page.height(), &split.globals_stream, page_stream)?
        {
            assert!(d.is_identical(page), "page {idx}: poppler split mismatch");
        }
    }

    let shared_total: usize =
        split.globals_stream.len() + split.page_streams.iter().map(Vec::len).sum::<usize>();
    eprintln!(
        "[multipage_pdf] globals={}B, pages={:?}, shared_total={shared_total}B, independent={independent_total}B",
        split.globals_stream.len(),
        split.page_streams.iter().map(Vec::len).collect::<Vec<_>>(),
    );
    assert!(
        shared_total < independent_total,
        "shared global dictionary ({shared_total}B) should beat independent pages ({independent_total}B)"
    );

    // Also verify standalone multi-page container header structure.
    let multi_jb2 = encode_standalone_multipage(&pages, &cfg);
    let seg_types = parse_standalone_segment_types(&multi_jb2);
    assert_eq!(seg_types.iter().filter(|&&t| t == 48).count(), 3);
    assert_eq!(seg_types.iter().filter(|&&t| t == 49).count(), 3);
    assert_eq!(seg_types.last(), Some(&51));
    Ok(())
}

#[test]
fn real_image_alisa_png_roundtrip_bit_exact() -> Result<(), Box<dyn Error>> {
    if cfg!(miri) {
        return Ok(());
    }
    let png_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("alisa.png");
    if !png_path.is_file() || !has_tool("mutool") {
        return Ok(());
    }
    let png_size = std::fs::metadata(&png_path)?.len();
    // mutool defaults PNG resolution to 96 DPI, producing exact 1:1 2400x2400 PBM (P4).
    let pbm_out = Command::new("mutool")
        .args(["draw", "-q", "-F", "pbm", "-r", "96", "-o", "-"])
        .arg(&png_path)
        .output()?;
    assert!(pbm_out.status.success(), "mutool failed reading alisa.png");
    let img = BitImage::from_pbm(&pbm_out.stdout)?;
    assert_eq!((img.width(), img.height()), (2400, 2400));

    let raw_bytes = img.as_bytes().len();
    let cfg_gen = EncoderConfig::default().with_mode(EncodingMode::GenericOnly);
    let cfg_sym = EncoderConfig::default()
        .with_mode(EncodingMode::SymbolText)
        .with_residual_strategy(ResidualStrategy::GenericRegion);
    let cfg_auto = EncoderConfig::default()
        .with_mode(EncodingMode::Auto)
        .with_residual_strategy(ResidualStrategy::GenericRegion);

    let jb2_gen = encode_standalone(&img, &cfg_gen);
    let jb2_sym = encode_standalone(&img, &cfg_sym);
    let jb2_auto = encode_standalone(&img, &cfg_auto);

    eprintln!(
        "[alisa.png 2400x2400] raw={raw_bytes}B, png={png_size}B, \
         generic={g}B ({gr:.2}x vs png), symtext={s}B, auto={a}B ({ar:.2}x vs raw)",
        g = jb2_gen.len(),
        gr = (png_size as f64) / (jb2_gen.len() as f64),
        s = jb2_sym.len(),
        a = jb2_auto.len(),
        ar = (raw_bytes as f64) / (jb2_auto.len() as f64),
    );

    verify_standalone_all_decoders(&img, &jb2_gen, "alisa/generic")?;
    verify_standalone_all_decoders(&img, &jb2_sym, "alisa/symtext")?;
    verify_standalone_all_decoders(&img, &jb2_auto, "alisa/auto")?;
    assert!(jb2_auto.len() <= jb2_gen.len());
    assert!(jb2_auto.len() <= jb2_sym.len());

    let pdf = encode_pdf_split(std::slice::from_ref(&img), &cfg_auto);
    let ps = pdf.page_streams.first().map_or(&[][..], Vec::as_slice);
    if let Some(d) = decode_embedded_jbig2dec(&pdf.globals_stream, ps)? {
        assert!(d.is_identical(&img), "alisa: jbig2dec embedded mismatch");
    }
    if let Some(d) = decode_pdf_mutool(2400, 2400, &pdf.globals_stream, ps)? {
        assert!(d.is_identical(&img), "alisa: mutool PDF mismatch");
    }
    if let Some(d) = decode_pdf_poppler(2400, 2400, &pdf.globals_stream, ps)? {
        assert!(d.is_identical(&img), "alisa: poppler PDF mismatch");
    }
    Ok(())
}

#[test]
fn pure_symbol_page_omits_residual_segment() -> Result<(), Box<dyn Error>> {
    let mut img = BitImage::try_new(160, 80)?;
    let mut seed = 1u64;
    for row in 0..2u32 {
        for col in 0..8u32 {
            let ch = if (row + col).is_multiple_of(2) { b'A' } else { b'H' };
            draw_scaled_glyph(&mut img, ch, 10 + col * 18, 12 + row * 30, 2, &mut seed, false);
        }
    }
    let cfg = EncoderConfig::default().with_mode(EncodingMode::SymbolText);
    let jb2 = encode_standalone(&img, &cfg);
    let seg_types = parse_standalone_segment_types(&jb2);
    assert_eq!(
        seg_types,
        vec![48, 0, 6, 49, 51],
        "residual segment must be omitted when P_text == I"
    );
    verify_standalone_all_decoders(&img, &jb2, "pure_symbol_no_residual")?;
    Ok(())
}

#[cfg(feature = "cli")]
#[test]
fn cli_encodes_alisa_png_and_grayscale_wolf_jolion_to_jb2_and_pdf() -> Result<(), Box<dyn Error>> {
    if cfg!(miri) {
        return Ok(());
    }
    let bin_path = std::env::var(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")))?;
    let bin = bin_path.as_str();
    let pid = std::process::id();

    // 1. Binary PNG (`alisa.png`) -> .jb2 and .pdf, verifying 100% bit-exactness.
    let alisa = Path::new(env!("CARGO_MANIFEST_DIR")).join("alisa.png");
    if alisa.is_file() && has_tool("mutool") {
        let ref_pbm = Command::new("mutool")
            .args(["draw", "-q", "-F", "pbm", "-r", "96", "-o", "-"])
            .arg(&alisa)
            .output()?;
        assert!(ref_pbm.status.success());
        let expected = BitImage::from_pbm(&ref_pbm.stdout)?;

        let out_jb2 = tmp_path(&format!("jbig2_cli_alisa_{pid}.jb2"));
        let status_jb2 =
            Command::new(bin).arg(&alisa).arg("-o").arg(&out_jb2).arg("-vv").output()?;
        let jb2_bytes = std::fs::read(&out_jb2);
        let _ = std::fs::remove_file(&out_jb2);
        assert!(
            status_jb2.status.success(),
            "CLI jb2 failed: {}",
            String::from_utf8_lossy(&status_jb2.stderr)
        );
        let jb2_bytes = jb2_bytes?;
        verify_standalone_all_decoders(&expected, &jb2_bytes, "cli/alisa.jb2")?;

        let out_pdf = tmp_path(&format!("jbig2_cli_alisa_{pid}.pdf"));
        let status_pdf = Command::new(bin)
            .arg(&alisa)
            .arg("-o")
            .arg(&out_pdf)
            .arg("--format")
            .arg("pdf")
            .arg("-vv")
            .output()?;
        let pdf_exists = out_pdf.is_file();
        assert!(
            status_pdf.status.success() && pdf_exists,
            "CLI pdf failed: {}",
            String::from_utf8_lossy(&status_pdf.stderr)
        );
        let mu_out = Command::new("mutool")
            .args(["draw", "-q", "-F", "pbm", "-r", "72", "-o", "-"])
            .arg(&out_pdf)
            .output()?;
        let _ = std::fs::remove_file(&out_pdf);
        assert!(mu_out.status.success());
        assert!(BitImage::from_pbm(&mu_out.stdout)?.is_identical(&expected));
    }

    // 2. Grayscale PGM (multi-level, uneven illumination) -> auto Wolf-Jolion -> .jb2 & .pdf.
    let (w, h) = (96u32, 48u32);
    let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let bg = 130u32 + (x * 110) / (w - 1);
            let is_bar = (x == 16 || x == 76) && (8..40).contains(&y);
            let px = if is_bar { bg.saturating_sub(80) } else { bg };
            pgm.push(px as u8);
        }
    }
    let gray_path = tmp_path(&format!("jbig2_cli_gray_{pid}.pgm"));
    let gray_jb2 = tmp_path(&format!("jbig2_cli_gray_{pid}.jb2"));
    let gray_pdf = tmp_path(&format!("jbig2_cli_gray_{pid}.pdf"));
    std::fs::write(&gray_path, &pgm)?;

    let res_jb2 = Command::new(bin)
        .arg(&gray_path)
        .arg("-o")
        .arg(&gray_jb2)
        .arg("--wolf-jolion")
        .arg("15,0.5")
        .arg("-vv")
        .output()?;
    assert!(
        res_jb2.status.success(),
        "CLI grayscale jb2 failed: {}",
        String::from_utf8_lossy(&res_jb2.stderr)
    );
    let stderr_str = String::from_utf8_lossy(&res_jb2.stderr);
    assert!(
        stderr_str.contains("wolf_jolion_auto"),
        "expected debug tracing log mentioning wolf_jolion_auto, got: {stderr_str}"
    );
    let decoded_jb2 = decode_jb2_jbig2dec(&std::fs::read(&gray_jb2)?)?;

    let res_pdf = Command::new(bin)
        .arg(&gray_path)
        .arg(&gray_path)
        .arg("-o")
        .arg(&gray_pdf)
        .arg("--dpi")
        .arg("150")
        .arg("--title")
        .arg("Grayscale Scan")
        .arg("--creator")
        .arg("Test Scanner")
        .arg("--creation-date")
        .arg("2026-12-07T18:00:00Z")
        .arg("--mod-date")
        .arg("2026-12-07T20:00:00+02:00")
        .output()?;
    assert!(
        res_pdf.status.success(),
        "CLI grayscale multipage pdf failed: {}",
        String::from_utf8_lossy(&res_pdf.stderr)
    );
    let pdf_bytes = std::fs::read(&gray_pdf)?;
    assert!(pdf_bytes.starts_with(b"%PDF-1.7\n"));
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    assert!(pdf_text.contains("/Count 2"));
    assert!(pdf_text.contains("/Title (Grayscale Scan)"));
    assert!(pdf_text.contains("/Creator (Test Scanner)"));
    assert!(pdf_text.contains("/CreationDate (D:20261207180000Z)"));
    assert!(pdf_text.contains("/ModDate (D:20261207200000+02'00)"));
    assert!(pdf_text.contains("<pdfaid:part>2</pdfaid:part>"));
    assert!(pdf_text.contains("<pdfaid:conformance>B</pdfaid:conformance>"));

    if let Some(bw) = decoded_jb2 {
        assert_eq!((bw.width(), bw.height()), (w, h));
        // Both strokes (left shadowed & right bright) must be foreground (1).
        for y in 12..36 {
            assert_eq!(bw.pixel(16, y), 1);
            assert_eq!(bw.pixel(76, y), 1);
            assert_eq!(bw.pixel(48, y), 0);
        }
    }

    let _ = std::fs::remove_file(&gray_path);
    let _ = std::fs::remove_file(&gray_jb2);
    let _ = std::fs::remove_file(&gray_pdf);
    Ok(())
}

#[cfg(feature = "cli")]
#[test]
fn cli_cc_flag_removes_stray_pixels_after_binarization() -> Result<(), Box<dyn Error>> {
    if cfg!(miri) {
        return Ok(());
    }
    let bin_path = std::env::var(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")))?;
    let bin = bin_path.as_str();
    let pid = std::process::id();

    // Build a 64x32 grayscale PGM with a large 10x10 solid square (100 px),
    // a 3-pixel stray speckle, and two 1-pixel stray dots touching diagonally.
    let (w, h) = (64u32, 32u32);
    let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let is_square = (6..16).contains(&x) && (6..16).contains(&y);
            let is_speck = (x == 40 || x == 41 || x == 42) && y == 10;
            let is_diag = (x == 50 && y == 20) || (x == 51 && y == 21);
            let px = if is_square || is_speck || is_diag { 20u8 } else { 235u8 };
            pgm.push(px);
        }
    }

    let in_pgm = tmp_path(&format!("jbig2_cli_cc_{pid}.pgm"));
    let out_raw = tmp_path(&format!("jbig2_cli_cc_raw_{pid}.jb2"));
    let out_cc = tmp_path(&format!("jbig2_cli_cc_filtered_{pid}.jb2"));
    std::fs::write(&in_pgm, &pgm)?;

    let res_raw = Command::new(bin)
        .arg(&in_pgm)
        .arg("-o")
        .arg(&out_raw)
        .arg("--binarize")
        .arg("threshold")
        .arg("--threshold")
        .arg("128")
        .output()?;
    assert!(
        res_raw.status.success(),
        "CLI without --cc failed: {}",
        String::from_utf8_lossy(&res_raw.stderr)
    );

    let res_cc = Command::new(bin)
        .env("NO_COLOR", "1")
        .arg(&in_pgm)
        .arg("-o")
        .arg(&out_cc)
        .arg("--binarize")
        .arg("threshold")
        .arg("--threshold")
        .arg("128")
        .arg("--cc")
        .arg("default")
        .arg("-vv")
        .output()?;
    assert!(
        res_cc.status.success(),
        "CLI with --cc failed: {}",
        String::from_utf8_lossy(&res_cc.stderr)
    );
    let stderr_cc = String::from_utf8_lossy(&res_cc.stderr);
    assert!(
        stderr_cc.contains("removed_pixels=5"),
        "expected debug log reporting removed_pixels=5, got: {stderr_cc}"
    );

    let raw_bytes = std::fs::read(&out_raw)?;
    let cc_bytes = std::fs::read(&out_cc)?;
    let _ = std::fs::remove_file(&in_pgm);
    let _ = std::fs::remove_file(&out_raw);
    let _ = std::fs::remove_file(&out_cc);

    if let (Some(raw_bw), Some(cc_bw)) =
        (decode_jb2_jbig2dec(&raw_bytes)?, decode_jb2_jbig2dec(&cc_bytes)?)
    {
        assert_eq!(raw_bw.count_ones(), 105);
        assert_eq!(cc_bw.count_ones(), 100);
        // Large 10x10 square survives intact.
        for y in 6..16 {
            for x in 6..16 {
                assert_eq!(cc_bw.pixel(x, y), 1);
            }
        }
        // Stray pixels are cleared.
        assert_eq!(cc_bw.pixel(40, 10), 0);
        assert_eq!(cc_bw.pixel(41, 10), 0);
        assert_eq!(cc_bw.pixel(42, 10), 0);
        assert_eq!(cc_bw.pixel(50, 20), 0);
        assert_eq!(cc_bw.pixel(51, 21), 0);
    }

    Ok(())
}
