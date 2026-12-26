//! Repeatable performance and resource-bound checks (ignored by default).
//!
//! Run with:
//! `cargo test --release -- --ignored --nocapture`
//! Recorded thresholds live in `docs/BENCHMARKS.md` and are also exercised by
//! `scripts/perf-check.sh`.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use ratatui::layout::Size;
use ratatui_image::picker::Picker;
use tempfile::TempDir;

use crate::fs::dir::DirectoryWorker;
use crate::preview::PreviewRegistry;
use crate::preview::worker::{PREVIEW_RESULT_CAPACITY, PreviewWorker};

fn release_threshold(release_ms: u64, debug_ms: u64) -> Duration {
    Duration::from_millis(if cfg!(debug_assertions) {
        debug_ms
    } else {
        release_ms
    })
}

fn rss_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
    })
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_100k_directory_navigation() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    for index in 0..100_000u32 {
        fs::write(root.join(format!("entry-{index:06}.txt")), b"").unwrap();
    }

    let start = Instant::now();
    let listing = crate::fs::read_dir_detailed(root, false).unwrap();
    let direct = start.elapsed();
    assert_eq!(listing.entries.len(), 100_000);
    assert_eq!(listing.entries[0].name, "entry-000000.txt");
    assert_eq!(listing.entries[99_999].name, "entry-099999.txt");

    let mut worker = DirectoryWorker::spawn();
    let start = Instant::now();
    let generation = worker.request(root, false);
    let result = worker
        .results()
        .recv_timeout(Duration::from_secs(30))
        .expect("directory worker should answer within 30s");
    let roundtrip = start.elapsed();
    assert_eq!(result.generation, generation);
    assert_eq!(result.listing.unwrap().entries.len(), 100_000);
    worker.shutdown();

    let threshold = release_threshold(5_000, 30_000);
    println!(
        "BENCH directory_100k direct_ms={} worker_roundtrip_ms={} threshold_ms={}",
        direct.as_millis(),
        roundtrip.as_millis(),
        threshold.as_millis()
    );
    assert!(
        direct < threshold,
        "100k directory scan took {:?} (threshold {:?})",
        direct,
        threshold
    );
    assert!(
        roundtrip < threshold,
        "100k directory worker roundtrip took {:?} (threshold {:?})",
        roundtrip,
        threshold
    );
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_100k_list_render_virtualization() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use std::collections::{HashMap, HashSet};

    let entries: Vec<crate::fs::FileEntry> = (0..100_000u32)
        .map(|index| crate::fs::FileEntry {
            name: format!("entry-{index:06}.txt"),
            path: Path::new("/tmp/kuro-bench").join(format!("entry-{index:06}.txt")),
            is_dir: false,
            size: 0,
            mode: 0o644,
            is_symlink: false,
            is_special: false,
            mtime: 0,
        })
        .collect();
    let marks = HashSet::new();
    let statuses = HashMap::new();
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let frames = 60u32;
    let start = Instant::now();
    for _ in 0..frames {
        terminal
            .draw(|frame| {
                crate::ui::list::render(
                    frame,
                    Rect::new(0, 0, 120, 30),
                    "Current: /tmp/kuro-bench",
                    &entries,
                    &crate::ui::list::ListDecor {
                        selected: Some(50_000),
                        marks: &marks,
                        filter: None,
                        statuses: &statuses,
                        dir_sizes: None,
                        empty_text: "(empty)",
                    },
                    crate::ui::theme::Theme::default(),
                );
            })
            .unwrap();
    }
    let elapsed = start.elapsed();
    let per_frame_ms = elapsed.as_secs_f64() * 1000.0 / f64::from(frames);
    let threshold = release_threshold(1_500, 10_000);
    println!(
        "BENCH list_100k_render frames={} total_ms={} per_frame_ms={:.2} threshold_ms={}",
        frames,
        elapsed.as_millis(),
        per_frame_ms,
        threshold.as_millis()
    );
    assert!(
        elapsed < threshold,
        "100k-entry list rendering took {:?} (threshold {:?})",
        elapsed,
        threshold
    );
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_rapid_key_repeat_preview_cancellation() {
    let tmp = TempDir::new().unwrap();
    let mut files = Vec::new();
    let body = "fn f(x: u32) -> u32 { x.wrapping_mul(31).wrapping_add(7) }\n".repeat(900);
    for index in 0..24u32 {
        let path = tmp.path().join(format!("sample-{index:02}.rs"));
        fs::write(&path, &body).unwrap();
        files.push(crate::test_support::entry_for_path(&path));
    }

    let registry = PreviewRegistry::with_picker(Picker::halfblocks());
    let mut worker = PreviewWorker::spawn(registry);

    let start = Instant::now();
    for round in 0..500u32 {
        let entry = &files[(round as usize) % files.len()];
        worker.request(entry);
        if round % 8 == 0 {
            worker.cancel_pending();
        }
    }
    let cancelled = worker.cancel_pending();
    let request_elapsed = start.elapsed();

    // Drain anything that completed while requests were being queued.
    let buffered = worker.results().try_iter().count();
    assert!(
        buffered <= PREVIEW_RESULT_CAPACITY,
        "result channel exceeded bound: {buffered} > {PREVIEW_RESULT_CAPACITY}"
    );

    let shutdown_start = Instant::now();
    worker.shutdown();
    let shutdown_elapsed = shutdown_start.elapsed();

    let threshold = release_threshold(2_000, 10_000);
    println!(
        "BENCH preview_key_repeat requests=500 cancelled_generation={} queue_ms={} shutdown_ms={} buffered_results={} threshold_ms={}",
        cancelled,
        request_elapsed.as_millis(),
        shutdown_elapsed.as_millis(),
        buffered,
        threshold.as_millis()
    );
    assert!(
        request_elapsed < threshold,
        "rapid preview requests took {:?} (threshold {:?})",
        request_elapsed,
        threshold
    );
    assert!(
        shutdown_elapsed < threshold,
        "preview worker shutdown took {:?} (threshold {:?})",
        shutdown_elapsed,
        threshold
    );
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_image_decode_and_resize() {
    let image = image::RgbImage::from_fn(1920, 1080, |x, y| {
        image::Rgb([
            u8::try_from(x % 256).unwrap(),
            u8::try_from(y % 256).unwrap(),
            u8::try_from((x + y) % 256).unwrap(),
        ])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let bytes = png.into_inner();

    let start = Instant::now();
    let decoded = crate::preview::image::decode_image_bytes(&bytes).unwrap();
    let decode_elapsed = start.elapsed();
    assert_eq!(decoded.width(), 1920);
    assert_eq!(decoded.height(), 1080);

    let picker = Picker::halfblocks();
    let start = Instant::now();
    let preview =
        crate::preview::image::encode_preview(&picker, tmp_png_path(), decoded, Size::new(80, 24))
            .unwrap();
    let encode_elapsed = start.elapsed();
    assert_eq!(preview.path, tmp_png_path());
    assert!(preview.size.width <= 80 && preview.size.height <= 24);

    let threshold = release_threshold(3_000, 15_000);
    println!(
        "BENCH image_1080p decode_ms={} encode_preview_ms={} threshold_ms={}",
        decode_elapsed.as_millis(),
        encode_elapsed.as_millis(),
        threshold.as_millis()
    );
    assert!(
        decode_elapsed < threshold,
        "1080p image decode took {:?} (threshold {:?})",
        decode_elapsed,
        threshold
    );
    assert!(
        encode_elapsed < threshold,
        "image preview encode took {:?} (threshold {:?})",
        encode_elapsed,
        threshold
    );
}

fn tmp_png_path() -> std::path::PathBuf {
    std::env::temp_dir().join("kuro-bench-preview.png")
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_syntax_highlight_cpu() {
    use std::fmt::Write as _;
    let mut code = String::new();
    let mut index = 0u32;
    while code.len() < crate::preview::text::MAX_PREVIEW_BYTES {
        let _ = writeln!(
            code,
            "pub fn handler_{index}(value: u32) -> Result<u32, &'static str> {{\n    let doubled = value.wrapping_mul(2);\n    Ok(doubled + {index})\n}}"
        );
        index += 1;
    }

    // Warm up the lazily loaded syntect asset set before timing.
    let warmup_start = Instant::now();
    let warmup =
        crate::preview::text::preview_text_bytes(Path::new("bench.rs"), code.as_bytes(), false)
            .unwrap();
    let cold_elapsed = warmup_start.elapsed();
    assert!(matches!(
        warmup,
        crate::preview::PreviewContent::Text { .. }
    ));

    let start = Instant::now();
    let content =
        crate::preview::text::preview_text_bytes(Path::new("bench.rs"), code.as_bytes(), false)
            .unwrap();
    let warm_elapsed = start.elapsed();
    match content {
        crate::preview::PreviewContent::Text { lines, .. } => assert!(lines.len() > 100),
        other => panic!("expected highlighted text, got {other:?}"),
    }

    let threshold = release_threshold(30, 500);
    println!(
        "BENCH syntax_highlight bytes={} cold_ms={} warm_ms={} threshold_ms={}",
        code.len(),
        cold_elapsed.as_millis(),
        warm_elapsed.as_millis(),
        threshold.as_millis()
    );
    assert!(
        warm_elapsed < threshold,
        "syntax highlight took {:?} (threshold {:?})",
        warm_elapsed,
        threshold
    );
}

#[test]
#[ignore = "performance benchmark; run with --release --ignored --nocapture"]
fn bench_content_search_walk() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let filler =
        "let value = value.wrapping_mul(31).wrapping_add(7); // filler line for benchmark\n";
    for dir in 0..10u32 {
        let dir_path = root.join(format!("dir-{dir:02}"));
        fs::create_dir(&dir_path).unwrap();
        for file in 0..10u32 {
            let mut body = String::new();
            for line in 0..60u32 {
                if file == 5 && line == 30 {
                    body.push_str("// needle is here\n");
                } else {
                    body.push_str(filler);
                }
            }
            fs::write(dir_path.join(format!("file-{file:02}.txt")), body).unwrap();
        }
    }

    let mut worker = crate::fs::content_search::ContentSearchWorker::spawn();
    let options = crate::fs::content_search::ContentSearchOptions {
        max_files: 10_000,
        max_file_bytes: 64 * 1024,
        max_hits: 1_000,
        ..crate::fs::content_search::ContentSearchOptions::default()
    };
    let start = Instant::now();
    let generation = worker.request(root, "needle", options);
    let mut hits = 0usize;
    let mut scanned_bytes = 0u64;
    loop {
        let update = worker
            .results()
            .recv_timeout(Duration::from_secs(30))
            .expect("content search should finish within 30s");
        if update.generation != generation {
            continue;
        }
        hits += update.hits.len();
        scanned_bytes = scanned_bytes.max(update.scanned_bytes);
        if update.done {
            assert!(update.error.is_none());
            break;
        }
    }
    let elapsed = start.elapsed();
    worker.shutdown();
    assert_eq!(hits, 10);

    let threshold = release_threshold(3_000, 20_000);
    println!(
        "BENCH content_search files=100 hits={} scanned_bytes={} elapsed_ms={} threshold_ms={}",
        hits,
        scanned_bytes,
        elapsed.as_millis(),
        threshold.as_millis()
    );
    assert!(
        elapsed < threshold,
        "content search took {:?} (threshold {:?})",
        elapsed,
        threshold
    );
}

#[test]
#[ignore = "resource-bound check; run with --release --ignored --nocapture"]
fn verify_memory_bounds_and_rss_ceiling() {
    use crate::preview::archive;
    use crate::preview::image;
    use crate::preview::pdf;
    use crate::preview::text;
    use crate::preview::worker;

    let size_caps: [(&str, usize, usize); 10] = [
        (
            "preview cache",
            std::hint::black_box(worker::PREVIEW_CACHE_CAPACITY),
            32,
        ),
        (
            "image cache",
            std::hint::black_box(image::IMAGE_CACHE_CAPACITY),
            8,
        ),
        (
            "gif cache",
            std::hint::black_box(image::GIF_CACHE_CAPACITY),
            2,
        ),
        (
            "gif frames",
            std::hint::black_box(image::MAX_GIF_FRAMES),
            64,
        ),
        (
            "pdf page cache",
            std::hint::black_box(pdf::PDF_PAGE_CACHE_CAPACITY),
            8,
        ),
        (
            "pdf count cache",
            std::hint::black_box(pdf::PDF_COUNT_CACHE_CAPACITY),
            32,
        ),
        (
            "text preview bytes",
            std::hint::black_box(text::MAX_PREVIEW_BYTES),
            64 * 1024,
        ),
        (
            "binary sniff bytes",
            std::hint::black_box(text::BINARY_SNIFF_BYTES),
            8 * 1024,
        ),
        (
            "archive entries",
            std::hint::black_box(archive::MAX_ARCHIVE_ENTRIES),
            10_000,
        ),
        (
            "archive preview bytes",
            std::hint::black_box(archive::MAX_ARCHIVE_PREVIEW_BYTES),
            16 * 1024 * 1024,
        ),
    ];
    for (label, value, limit) in size_caps {
        assert!(value <= limit, "{label} bound {value} exceeds {limit}");
    }
    let byte_caps: [(&str, u64, u64); 2] = [
        (
            "archive extract entry bytes",
            std::hint::black_box(archive::MAX_ARCHIVE_EXTRACT_ENTRY_BYTES),
            128 * 1024 * 1024,
        ),
        (
            "archive extract total bytes",
            std::hint::black_box(archive::MAX_ARCHIVE_EXTRACT_TOTAL_BYTES),
            512 * 1024 * 1024,
        ),
    ];
    for (label, value, limit) in byte_caps {
        assert!(value <= limit, "{label} bound {value} exceeds {limit}");
    }

    let rss_kib = rss_kib().expect("/proc/self/status should expose VmRSS on Linux");
    let ceiling_kib = 512 * 1024;
    println!(
        "BENCH rss_kib={} ceiling_kib={} preview_cache_cap={} image_cache_cap={}",
        rss_kib,
        ceiling_kib,
        worker::PREVIEW_CACHE_CAPACITY,
        image::IMAGE_CACHE_CAPACITY
    );
    assert!(
        rss_kib < ceiling_kib,
        "test process RSS {rss_kib} KiB exceeded {ceiling_kib} KiB ceiling"
    );
}
