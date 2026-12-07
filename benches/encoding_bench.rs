//! Criterion benchmarks covering core encoding primitives, Wolf-Jolion binarization,
//! and end-to-end JBIG2 standalone / PDF encoding for future optimization work.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use sambig2_lossless::{
    BitImage, EncoderConfig, EncodingMode, ResidualStrategy, WolfJolionConfig,
    cc::{ComponentFilter, extract_components},
    cluster::{ClusterConfig, cluster_components},
    encode_pdf_document, encode_pdf_split, encode_standalone,
    generic::{GenericRegionParams, GenericTemplate, encode_generic_region_segment},
    mq::{ContextState, MqEncoder},
    refinement::{RefinementParams, RefinementTemplate, encode_refinement_region_segment},
    segment::{CombinationOperator, RegionSegmentInfo},
    wolf_jolion_binarize,
};

fn glyph_rows(ch: u8) -> &'static [u8; 7] {
    match ch.to_ascii_uppercase() {
        b'A' => &[0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => &[0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => &[0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => &[0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => &[0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'G' => &[0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => &[0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => &[0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'L' => &[0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => &[0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => &[0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'O' => &[0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'R' => &[0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => &[0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => &[0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        _ => &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

fn make_text_page(width: u32, height: u32, jitter: bool) -> BitImage {
    let Ok(mut img) = BitImage::try_new(width, height) else {
        return BitImage::from_packed_bytes(0, 0, Vec::new()).unwrap_or_else(|_| unreachable!());
    };
    let line = b"THE LOSSLESS JBIG2 ENCODER STORES SYMBOL PROTOTYPES AND REFINES GLYPHS ";
    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    let scale = 3u32;
    let mut y = 40u32;
    while y + 24 < height - 40 {
        let mut x = 40u32;
        for &ch in line {
            if x + 18 >= width - 40 {
                break;
            }
            let rows = glyph_rows(ch);
            for (ry, &mask) in rows.iter().enumerate() {
                for rx in 0..5u32 {
                    if ((mask >> (4 - rx)) & 1) != 0 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                img.set_pixel(x + rx * scale + sx, y + (ry as u32) * scale + sy, 1);
                            }
                        }
                    }
                }
            }
            if jitter && ch != b' ' {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                if (seed & 3) == 0 {
                    let px = x + ((seed >> 8) as u32 % (5 * scale));
                    let py = y + ((seed >> 16) as u32 % (7 * scale));
                    let cur = img.pixel(px, py);
                    img.set_pixel(px, py, cur ^ 1);
                }
            }
            x += 18;
        }
        y += 30;
    }
    // Add a couple of horizontal table rules so the residual layer is non-empty.
    for x in 40..width - 40 {
        img.set_pixel(x, height - 30, 1);
        img.set_pixel(x, height - 29, 1);
    }
    img
}

fn make_grayscale_page(width: u32, height: u32) -> Vec<u8> {
    let bw = make_text_page(width, height, false);
    let mut luma = Vec::with_capacity((width as usize) * (height as usize));
    for y in 0..height {
        for x in 0..width {
            let bg = 160u8 + (((x * 80) / width.max(1)) as u8);
            let px = if bw.pixel(x, y) != 0 { bg.saturating_sub(110) } else { bg };
            luma.push(px);
        }
    }
    luma
}

fn bench_mq_encoder(c: &mut Criterion) {
    let data: Vec<u8> =
        (0..65_536u32).map(|i| ((i.wrapping_mul(2654435761) >> 24) as u8) & 1).collect();
    let mut group = c.benchmark_group("mq_encoder");
    group.throughput(Throughput::Elements(data.len() as u64));
    group.bench_function("encode_64k_bits", |b| {
        b.iter(|| {
            let mut mq = MqEncoder::with_capacity(8192);
            let mut cx = ContextState::new();
            for &bit in black_box(&data) {
                mq.encode(&mut cx, bit);
            }
            black_box(mq.finish())
        });
    });
    group.finish();
}

fn bench_generic_region(c: &mut Criterion) {
    let page = make_text_page(1200, 1600, false);
    let region_info =
        RegionSegmentInfo::new(page.width(), page.height(), 0, 0, CombinationOperator::Or);
    let mut group = c.benchmark_group("generic_region_1200x1600");
    group.throughput(Throughput::Bytes(page.as_bytes().len() as u64));

    for (name, tpl, tpgdon) in [
        ("t0_tpgdon", GenericTemplate::Template0, true),
        ("t0_plain", GenericTemplate::Template0, false),
        ("t1_tpgdon", GenericTemplate::Template1, true),
        ("t2_tpgdon", GenericTemplate::Template2, true),
        ("t3_tpgdon", GenericTemplate::Template3, true),
    ] {
        let params = GenericRegionParams::new(tpl, tpgdon);
        group.bench_with_input(BenchmarkId::from_parameter(name), &params, |b, p| {
            b.iter(|| {
                black_box(encode_generic_region_segment(
                    black_box(&page),
                    black_box(&region_info),
                    black_box(p),
                ))
            });
        });
    }
    group.finish();
}

fn bench_refinement_region(c: &mut Criterion) {
    let reference = make_text_page(1200, 1600, false);
    let target = make_text_page(1200, 1600, true);
    let region_info =
        RegionSegmentInfo::new(target.width(), target.height(), 0, 0, CombinationOperator::Replace);
    let mut group = c.benchmark_group("refinement_region_1200x1600");
    group.throughput(Throughput::Bytes(target.as_bytes().len() as u64));

    for (name, tpl) in [
        ("grtemplate_0", RefinementTemplate::Template0),
        ("grtemplate_1", RefinementTemplate::Template1),
    ] {
        let params = RefinementParams::new(tpl, 0, 0, false);
        group.bench_with_input(BenchmarkId::from_parameter(name), &params, |b, p| {
            b.iter(|| {
                black_box(encode_refinement_region_segment(
                    black_box(&target),
                    black_box(&reference),
                    black_box(&region_info),
                    black_box(p),
                ))
            });
        });
    }
    group.finish();
}

fn bench_cc_and_clustering(c: &mut Criterion) {
    let clean = make_text_page(1200, 1600, false);
    let jitter = make_text_page(1200, 1600, true);
    let filter = ComponentFilter::default();

    let mut cc_group = c.benchmark_group("connected_components");
    cc_group.throughput(Throughput::Bytes(clean.as_bytes().len() as u64));
    cc_group.bench_function("extract_1200x1600_clean", |b| {
        b.iter(|| black_box(extract_components(black_box(&clean), black_box(&filter))));
    });
    cc_group.bench_function("extract_1200x1600_jitter", |b| {
        b.iter(|| black_box(extract_components(black_box(&jitter), black_box(&filter))));
    });
    cc_group.finish();

    let clean_ccs = vec![extract_components(&clean, &filter)];
    let jitter_ccs = vec![extract_components(&jitter, &filter)];
    let cluster_cfg = ClusterConfig::default();

    let mut cl_group = c.benchmark_group("symbol_clustering");
    cl_group.bench_function("cluster_clean", |b| {
        b.iter(|| black_box(cluster_components(black_box(&clean_ccs), black_box(&cluster_cfg))));
    });
    cl_group.bench_function("cluster_jitter_refinement", |b| {
        b.iter(|| black_box(cluster_components(black_box(&jitter_ccs), black_box(&cluster_cfg))));
    });
    cl_group.finish();
}

fn bench_wolf_jolion(c: &mut Criterion) {
    let cfg = WolfJolionConfig::default();
    let mut group = c.benchmark_group("wolf_jolion_binarize");
    for (w, h) in [(512u32, 512u32), (1200, 1600)] {
        let luma = make_grayscale_page(w, h);
        group.throughput(Throughput::Bytes(luma.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("w15_k0.5", format!("{w}x{h}")),
            &luma,
            |b, buf| {
                b.iter(|| black_box(wolf_jolion_binarize(black_box(buf), w, h, black_box(&cfg))));
            },
        );
    }
    group.finish();
}

fn bench_end_to_end(c: &mut Criterion) {
    let clean = make_text_page(1200, 1600, false);
    let jitter = make_text_page(1200, 1600, true);

    let cfg_gen = EncoderConfig::new().with_mode(EncodingMode::GenericOnly);
    let cfg_sym = EncoderConfig::new()
        .with_mode(EncodingMode::SymbolText)
        .with_residual_strategy(ResidualStrategy::GenericRegion);
    let cfg_auto = EncoderConfig::new().with_mode(EncodingMode::Auto);

    let mut group = c.benchmark_group("encode_end_to_end_1200x1600");
    group.throughput(Throughput::Bytes(clean.as_bytes().len() as u64));
    group.bench_function("standalone_generic_clean", |b| {
        b.iter(|| black_box(encode_standalone(black_box(&clean), black_box(&cfg_gen))));
    });
    group.bench_function("standalone_symtext_clean", |b| {
        b.iter(|| black_box(encode_standalone(black_box(&clean), black_box(&cfg_sym))));
    });
    group.bench_function("standalone_symtext_jitter", |b| {
        b.iter(|| black_box(encode_standalone(black_box(&jitter), black_box(&cfg_sym))));
    });
    group.bench_function("standalone_auto_clean", |b| {
        b.iter(|| black_box(encode_standalone(black_box(&clean), black_box(&cfg_auto))));
    });
    let two_pages = [clean.clone(), jitter];
    group.bench_function("pdf_split_2pages", |b| {
        b.iter(|| black_box(encode_pdf_split(black_box(&two_pages), black_box(&cfg_sym))));
    });
    group.bench_function("pdf_document_2pages", |b| {
        b.iter(|| black_box(encode_pdf_document(black_box(&two_pages), black_box(&cfg_sym))));
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_mq_encoder,
    bench_generic_region,
    bench_refinement_region,
    bench_cc_and_clustering,
    bench_wolf_jolion,
    bench_end_to_end
);
criterion_main!(benches);
