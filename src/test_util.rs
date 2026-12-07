//! Internal verification helpers invoking external reference decoders when available.

use std::{
    io::Write,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::bitmap::BitImage;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_file_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir();
    if dir.is_dir() {
        return dir.join(name);
    }
    let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp");
    let _ = std::fs::create_dir_all(&fallback);
    fallback.join(name)
}

/// Returns `true` if `program` can be launched from `PATH`.
///
/// Always returns `false` under Miri, where subprocess execution is unsupported.
pub(crate) fn has_tool(program: &str) -> bool {
    #[cfg(miri)]
    {
        let _ = program;
        return false;
    }
    #[cfg(not(miri))]
    {
        use std::process::Stdio;
        Command::new(program)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
            || Command::new(program)
                .arg("-v")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok()
    }
}

/// Decodes a standalone `.jb2` stream with `jbig2dec` into a [`BitImage`].
///
/// Returns `None` if `jbig2dec` is not installed on `PATH`.
pub(crate) fn decode_standalone_with_jbig2dec(jb2: &[u8]) -> Option<BitImage> {
    if !has_tool("jbig2dec") {
        return None;
    }
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = temp_file_path(&format!("sambig2_lossless_{}_{id}.jb2", std::process::id()));
    let write_ok = std::fs::File::create(&path).and_then(|mut f| f.write_all(jb2));
    assert!(write_ok.is_ok(), "failed to write temp jb2 {}: {:?}", path.display(), write_ok.err());

    let output = Command::new("jbig2dec").args(["-t", "pbm", "-o", "-"]).arg(&path).output();
    let _ = std::fs::remove_file(&path);

    let output = output.ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && !stderr.contains("ERROR"),
        "jbig2dec failed (status={}): {stderr}",
        output.status,
    );
    let parsed = BitImage::from_pbm(&output.stdout);
    assert!(parsed.is_ok(), "failed to parse jbig2dec PBM output: {:?}", parsed.err());
    parsed.ok()
}

/// Decodes a PDF-style `(globals, page)` embedded JBIG2 pair with `jbig2dec`.
///
/// Returns `None` if `jbig2dec` is not installed on `PATH`.
#[allow(dead_code)]
pub(crate) fn decode_embedded_with_jbig2dec(globals: &[u8], page: &[u8]) -> Option<BitImage> {
    if !has_tool("jbig2dec") {
        return None;
    }
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let page_path = temp_file_path(&format!("sambig2_lossless_p_{pid}_{id}.jb2e"));
    let write_ok = std::fs::write(&page_path, page);
    assert!(write_ok.is_ok(), "failed to write temp page: {:?}", write_ok.err());

    let output = if globals.is_empty() {
        Command::new("jbig2dec").args(["-e", "-t", "pbm", "-o", "-"]).arg(&page_path).output()
    } else {
        let glob_path = temp_file_path(&format!("sambig2_lossless_g_{pid}_{id}.jb2g"));
        let g_ok = std::fs::write(&glob_path, globals);
        assert!(g_ok.is_ok(), "failed to write temp globals: {:?}", g_ok.err());
        let res = Command::new("jbig2dec")
            .args(["-t", "pbm", "-o", "-"])
            .arg(&glob_path)
            .arg(&page_path)
            .output();
        let _ = std::fs::remove_file(&glob_path);
        res
    };
    let _ = std::fs::remove_file(&page_path);

    let output = output.ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && !stderr.contains("ERROR"),
        "jbig2dec embedded failed (status={}): {stderr}",
        output.status,
    );
    let parsed = BitImage::from_pbm(&output.stdout);
    assert!(parsed.is_ok(), "failed to parse jbig2dec embedded PBM output: {:?}", parsed.err());
    parsed.ok()
}

/// Builds a minimal single-page PDF 1.4 embedding a `/JBIG2Decode` image stream
/// (and optional `/JBIG2Globals` stream) at 72 DPI (`1 pt == 1 px`).
#[allow(dead_code)]
pub(crate) fn build_minimal_jbig2_pdf(
    width: u32,
    height: u32,
    globals: &[u8],
    page_stream: &[u8],
) -> Vec<u8> {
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
    let decode_parms = if globals.is_empty() {
        String::new()
    } else {
        " /DecodeParms << /JBIG2Globals 6 0 R >>".to_owned()
    };
    let mut img_obj = format!(
        "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode{decode_parms} \
         /Length {} >>\nstream\n",
        page_stream.len()
    )
    .into_bytes();
    img_obj.extend_from_slice(page_stream);
    img_obj.extend_from_slice(b"\nendstream\nendobj\n");
    objs.push(img_obj);

    let cs = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q\n").into_bytes();
    let mut cs_obj = format!("5 0 obj\n<< /Length {} >>\nstream\n", cs.len()).into_bytes();
    cs_obj.extend_from_slice(&cs);
    cs_obj.extend_from_slice(b"\nendstream\nendobj\n");
    objs.push(cs_obj);

    if !globals.is_empty() {
        let mut g_obj = format!("6 0 obj\n<< /Length {} >>\nstream\n", globals.len()).into_bytes();
        g_obj.extend_from_slice(globals);
        g_obj.extend_from_slice(b"\nendstream\nendobj\n");
        objs.push(g_obj);
    }

    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len() + 1);
    offsets.push(0usize);
    for obj in &objs {
        offsets.push(out.len());
        out.extend_from_slice(obj);
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for &off in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

/// Extracts an embedded PDF JBIG2 image with `pdfimages` (Poppler's `JBIG2Stream`) when available.
#[allow(dead_code)]
pub(crate) fn decode_pdf_with_pdftoppm(
    width: u32,
    height: u32,
    globals: &[u8],
    page_stream: &[u8],
) -> Option<BitImage> {
    if !has_tool("pdfimages") {
        return None;
    }
    let pdf = build_minimal_jbig2_pdf(width, height, globals, page_stream);
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let pdf_path = temp_file_path(&format!("sambig2_lossless_{pid}_{id}.pdf"));
    let prefix = temp_file_path(&format!("sambig2_lossless_img_{pid}_{id}"));
    let out_pbm = temp_file_path(&format!("sambig2_lossless_img_{pid}_{id}-000.pbm"));
    let write_ok = std::fs::write(&pdf_path, &pdf);
    assert!(write_ok.is_ok(), "failed to write temp pdf: {:?}", write_ok.err());

    let output = Command::new("pdfimages").arg(&pdf_path).arg(&prefix).output();
    let _ = std::fs::remove_file(&pdf_path);

    let output = output.ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let pbm_bytes = std::fs::read(&out_pbm);
    let _ = std::fs::remove_file(&out_pbm);
    assert!(
        output.status.success() && !stderr.contains("Error"),
        "pdfimages failed (status={}): {stderr}",
        output.status,
    );
    let raw = pbm_bytes.ok()?;
    let parsed = BitImage::from_pbm(&raw);
    assert!(parsed.is_ok(), "failed to parse pdfimages PBM: {:?}", parsed.err());
    parsed.ok()
}

/// Renders an embedded PDF JBIG2 image with `mutool` (`MuPDF`) when available.
pub(crate) fn decode_pdf_with_mutool(
    width: u32,
    height: u32,
    globals: &[u8],
    page_stream: &[u8],
) -> Option<BitImage> {
    if !has_tool("mutool") {
        return None;
    }
    let pdf = build_minimal_jbig2_pdf(width, height, globals, page_stream);
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = temp_file_path(&format!("sambig2_lossless_mu_{}_{id}.pdf", std::process::id()));
    let write_ok = std::fs::write(&path, &pdf);
    assert!(write_ok.is_ok(), "failed to write temp pdf: {:?}", write_ok.err());

    let output = Command::new("mutool")
        .args(["draw", "-q", "-F", "pbm", "-r", "72", "-o", "-"])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);

    let output = output.ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && !stderr.contains("error"),
        "mutool failed (status={}): {stderr}",
        output.status,
    );
    let parsed = BitImage::from_pbm(&output.stdout);
    assert!(parsed.is_ok(), "failed to parse mutool PBM: {:?}", parsed.err());
    parsed.ok()
}
