//! End-to-end integration tests for the `sambig2-lossless` CLI binary.

use std::{
    error::Error,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use sambig2_pdf_core::BitImage;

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
    Command::new(prog).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
        || Command::new(prog).arg("-v").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

fn decode_jb2_jbig2dec(jb2: &[u8]) -> Result<Option<BitImage>, Box<dyn Error>> {
    if !has_tool("jbig2dec") {
        return Ok(None);
    }
    let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
    let path = tmp_path(&format!("jbig2_cli_it_{}_{id}.jb2", std::process::id()));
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

#[test]
fn cli_encodes_alisa_png_and_grayscale_wolf_jolion_to_jb2_and_pdf() -> Result<(), Box<dyn Error>> {
    let bin = env!("CARGO_BIN_EXE_sambig2-lossless");
    let pid = std::process::id();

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
        if let Some(decoded) = decode_jb2_jbig2dec(&jb2_bytes)? {
            assert!(decoded.is_identical(&expected));
        }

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

    // Grayscale PGM (multi-level, uneven illumination) -> auto Wolf-Jolion -> .jb2 & .pdf.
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

#[test]
fn cli_cc_flag_removes_stray_pixels_after_binarization() -> Result<(), Box<dyn Error>> {
    let bin = env!("CARGO_BIN_EXE_sambig2-lossless");
    let pid = std::process::id();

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
        for y in 6..16 {
            for x in 6..16 {
                assert_eq!(cc_bw.pixel(x, y), 1);
            }
        }
        assert_eq!(cc_bw.pixel(40, 10), 0);
        assert_eq!(cc_bw.pixel(41, 10), 0);
        assert_eq!(cc_bw.pixel(42, 10), 0);
        assert_eq!(cc_bw.pixel(50, 20), 0);
        assert_eq!(cc_bw.pixel(51, 21), 0);
    }

    Ok(())
}

#[test]
fn cli_dcci_upscales_2x_scales_wolf_window_and_rejects_other_zoom_ratios()
-> Result<(), Box<dyn Error>> {
    let bin = env!("CARGO_BIN_EXE_sambig2-lossless");
    let pid = std::process::id();

    // Color PPM with isoluminant red-orange stroke on teal background (tests grayscale-before-DCCI).
    let (w, h) = (32u32, 24u32);
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            if (6..18).contains(&y) && (12..18).contains(&x) {
                ppm.extend_from_slice(&[228, 114, 15]);
            } else {
                ppm.extend_from_slice(&[60, 150, 140]);
            }
        }
    }

    let in_ppm = tmp_path(&format!("jbig2_cli_dcci_{pid}.ppm"));
    let out_jb2 = tmp_path(&format!("jbig2_cli_dcci_{pid}.jb2"));
    std::fs::write(&in_ppm, &ppm)?;

    let ok_res = Command::new(bin)
        .env("NO_COLOR", "1")
        .arg(&in_ppm)
        .arg("-o")
        .arg(&out_jb2)
        .arg("--grayscale")
        .arg("auto-pca")
        .arg("--dcci")
        .arg("threshold=1.3,exponent=3,zoom=2")
        .arg("-vv")
        .output()?;
    assert!(
        ok_res.status.success(),
        "CLI with --dcci failed: {}",
        String::from_utf8_lossy(&ok_res.stderr)
    );
    let stderr_ok = String::from_utf8_lossy(&ok_res.stderr);
    assert!(
        stderr_ok.contains("scaled_wolf_window=31"),
        "expected scaled Wolf-Jolion window 31 in debug log, got: {stderr_ok}"
    );

    let jb2_bytes = std::fs::read(&out_jb2)?;
    if let Some(decoded) = decode_jb2_jbig2dec(&jb2_bytes)? {
        assert_eq!((decoded.width(), decoded.height()), (w * 2, h * 2));
        assert_eq!(decoded.pixel(2, 2), 0);
        assert_eq!(decoded.pixel(30, 24), 1);
    }

    // Unsupported zoom ratio must exit non-zero with a clear error message.
    let bad_zoom = Command::new(bin)
        .arg(&in_ppm)
        .arg("-o")
        .arg(&out_jb2)
        .arg("--dcci")
        .arg("threshold=1.15,exponent=5,zoom=3")
        .output()?;
    assert!(!bad_zoom.status.success(), "zoom=3 must fail");
    let bad_stderr = String::from_utf8_lossy(&bad_zoom.stderr);
    assert!(
        bad_stderr.contains("zoom ratio 3"),
        "expected zoom ratio error message, got: {bad_stderr}"
    );

    let _ = std::fs::remove_file(&in_ppm);
    let _ = std::fs::remove_file(&out_jb2);
    Ok(())
}

#[test]
fn cli_webp_output_and_auto_grayscale_mode() -> Result<(), Box<dyn Error>> {
    let bin = env!("CARGO_BIN_EXE_sambig2-lossless");
    let pid = std::process::id();

    // Isoluminant red-orange stroke on teal background triggers Auto -> auto-pca.
    let (w, h) = (32u32, 24u32);
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            if (6..18).contains(&y) && (12..18).contains(&x) {
                ppm.extend_from_slice(&[228, 114, 15]);
            } else {
                ppm.extend_from_slice(&[60, 150, 140]);
            }
        }
    }

    let in_ppm = tmp_path(&format!("jbig2_cli_webp_{pid}.ppm"));
    let out_bin_webp = tmp_path(&format!("jbig2_cli_webp_bin_{pid}.webp"));
    let out_gray_webp = tmp_path(&format!("jbig2_cli_webp_gray_{pid}.webp"));
    let out_pdf = tmp_path(&format!("jbig2_cli_webp_err_{pid}.pdf"));
    std::fs::write(&in_ppm, &ppm)?;

    // 1. Default lossless WebP (binarized 1-bit) + --grayscale auto -v reports selected mode.
    let bin_res = Command::new(bin)
        .env("NO_COLOR", "1")
        .arg(&in_ppm)
        .arg("-o")
        .arg(&out_bin_webp)
        .arg("--grayscale")
        .arg("auto")
        .arg("--dcci")
        .arg("-v")
        .output()?;
    assert!(
        bin_res.status.success(),
        "CLI lossless WebP (binarized) failed: {}",
        String::from_utf8_lossy(&bin_res.stderr)
    );
    let stderr_bin = String::from_utf8_lossy(&bin_res.stderr);
    assert!(
        stderr_bin.contains("selected_mode=auto-pca"),
        "expected info log reporting auto-detected mode, got: {stderr_bin}"
    );
    let bin_webp_bytes = std::fs::read(&out_bin_webp)?;
    assert!(bin_webp_bytes.starts_with(b"RIFF"));
    assert_eq!(bin_webp_bytes.get(8..16), Some(&b"WEBPVP8L"[..]));

    // 2. Grayscale lossless WebP (--webp-mode grayscale) writes valid VP8L.
    let gray_res = Command::new(bin)
        .arg(&in_ppm)
        .arg("-o")
        .arg(&out_gray_webp)
        .arg("--grayscale")
        .arg("auto")
        .arg("--webp-mode")
        .arg("grayscale")
        .output()?;
    assert!(
        gray_res.status.success(),
        "CLI lossless WebP (grayscale) failed: {}",
        String::from_utf8_lossy(&gray_res.stderr)
    );
    let gray_webp_bytes = std::fs::read(&out_gray_webp)?;
    assert!(gray_webp_bytes.starts_with(b"RIFF"));
    assert_eq!(gray_webp_bytes.get(8..16), Some(&b"WEBPVP8L"[..]));

    // 3. Reject multiple inputs for --format webp.
    let multi_res =
        Command::new(bin).arg(&in_ppm).arg(&in_ppm).arg("-o").arg(&out_bin_webp).output()?;
    assert!(!multi_res.status.success(), "multiple inputs must fail for WebP output");

    // 4. Reject --webp-mode with non-WebP formats.
    let mismatch_res = Command::new(bin)
        .arg(&in_ppm)
        .arg("-o")
        .arg(&out_pdf)
        .arg("--webp-mode")
        .arg("grayscale")
        .output()?;
    assert!(!mismatch_res.status.success(), "--webp-mode must fail for PDF output");

    let _ = std::fs::remove_file(&in_ppm);
    let _ = std::fs::remove_file(&out_bin_webp);
    let _ = std::fs::remove_file(&out_gray_webp);
    let _ = std::fs::remove_file(&out_pdf);
    Ok(())
}
