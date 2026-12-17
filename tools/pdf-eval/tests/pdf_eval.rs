//! Offline PDF engine decision for #631. See ../README.md for the scoring rules.

use std::path::Path;
use std::time::{Duration, Instant};

use pdf_oxide::{PdfDocument, rendering::render_page_fit};
use serde::Deserialize;

const FIXTURES: &str = "../../crates/daemon-core/tests/fixtures/pdf";
const EDGE: u32 = 256;

#[derive(Deserialize)]
struct Document {
    file: String,
    pages: Vec<Page>,
}

#[derive(Deserialize)]
struct Page {
    number: usize,
    lines: Vec<String>,
    image: bool,
    needs_ocr: bool,
}

fn corpus() -> Vec<Document> {
    let docs: Vec<Document> = serde_json::from_str(include_str!(
        "../../../crates/daemon-core/tests/fixtures/pdf/pages.json"
    ))
    .expect("parse PDF fixture");
    assert_eq!(
        docs.len(),
        4,
        "expected Word, ledger, columns and scan PDFs"
    );
    docs
}

impl Page {
    fn check_text(&self, label: &str, text: &str, image: bool) {
        let actual = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let expected = self.lines.join(" ");
        let errors = strsim::levenshtein(&expected, &actual);
        let chars = expected.chars().count();
        println!(
            "{label} edits={errors} chars={chars} lines={}",
            self.lines.len()
        );
        assert!(errors * 100 <= chars, "{label} extracted {actual:?}");

        // Require every line start in sequence, even on pages long enough to
        // tolerate a misplaced short heading under the character error budget.
        let mut remaining = actual.as_str();
        for line in &self.lines {
            let anchor: String = line.chars().take(5).collect();
            remaining = remaining
                .split_once(&anchor)
                .unwrap_or_else(|| panic!("{label} missing or reordered {anchor:?} in {actual:?}"))
                .1;
        }
        assert_eq!(image, self.image, "{label} embedded image");
        let printable = text
            .chars()
            .filter(|ch| !ch.is_control() && !ch.is_whitespace())
            .count();
        assert_eq!(image && printable < 30, self.needs_ocr, "{label} needs_ocr");
    }

    fn check_thumbnail(&self, label: &str, png: &[u8]) {
        assert!(png.len() <= 64 * 1024, "{label} PNG too large");
        let bitmap = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .expect("decode rendered PNG")
            .to_luma8();
        let (w, h) = bitmap.dimensions();
        assert!((180..=EDGE).contains(&w) && h == EDGE, "{label} {w}x{h}");
        // Text is above the 40% mark and the raster receipt is below it. A
        // rendered stamp alone must not conceal a missing CJK text layer.
        let ink = |start, end| {
            bitmap
                .enumerate_pixels()
                .filter(|(_, y, pixel)| (start..end).contains(y) && pixel[0] < 220)
                .count()
        };
        let top = ink(0, h * 2 / 5);
        let lower = ink(h * 2 / 5, h);
        println!(
            "{label} {w}x{h} bytes={} text_ink={top} receipt_ink={lower}",
            png.len()
        );
        assert!(top + lower < (w * h / 2) as usize, "{label} overfilled");
        assert_eq!(top >= 8, !self.lines.is_empty(), "{label} text region");
        assert_eq!(lower >= 64, self.image, "{label} receipt region");
    }
}

#[derive(Default)]
struct Measurements {
    open: Vec<Duration>,
    extract: Vec<Duration>,
    thumbnail: Vec<Duration>,
}

fn evaluate(docs: &[Document], times: &mut Measurements) {
    let first_pass = times.open.is_empty();
    for case in docs {
        let start = Instant::now();
        let pdf = PdfDocument::open(Path::new(FIXTURES).join(&case.file))
            .unwrap_or_else(|err| panic!("opening {}: {err}", case.file));
        let count = pdf.page_count().expect("read PDF page count");
        times.open.push(start.elapsed());
        assert_eq!(count, case.pages.len(), "{} page count", case.file);
        for (index, page) in case.pages.iter().enumerate() {
            let label = format!("{} p{}", case.file, page.number);
            assert_eq!(page.number, index + 1, "{label} physical page");
            let start = Instant::now();
            let text = pdf.extract_text(index).expect("extract page text");
            let image = !pdf
                .page_image_handles(index)
                .expect("list images")
                .is_empty();
            times.extract.push(start.elapsed());
            let start = Instant::now();
            let png = render_page_fit(&pdf, index, EDGE, EDGE, &Default::default())
                .expect("render page thumbnail");
            times.thumbnail.push(start.elapsed());
            if first_pass {
                page.check_text(&label, &text, image);
                page.check_thumbnail(&label, &png.data);
            }
        }
    }
}

#[test]
fn preserves_physical_pages_text_order_scan_evidence_and_thumbnails() {
    evaluate(&corpus(), &mut Measurements::default());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run alone in release mode on the benchmark host"]
fn measure_pdf_engine() {
    fn p95(name: &str, samples: &mut [Duration]) -> Duration {
        let first = samples[0];
        samples.sort_unstable();
        let n = samples.len();
        let p95 = samples[(n * 95).div_ceil(100) - 1];
        println!(
            "{name} n={n} first={first:?} p50={:?} p95={p95:?} max={:?}",
            samples[n.div_ceil(2) - 1],
            samples[n - 1]
        );
        p95
    }

    let docs = corpus();
    let mut times = Measurements::default();
    for _ in 0..20 {
        evaluate(&docs, &mut times);
    }
    let status = std::fs::read_to_string("/proc/self/status").expect("read process memory");
    let peak_kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix(" kB"))
        .and_then(|value| value.parse().ok())
        .expect("Linux peak resident set in KiB");
    println!("peak RSS {peak_kib} KiB");
    let open = p95("open", &mut times.open);
    let extract = p95("extract", &mut times.extract);
    let thumbnail = p95("thumbnail", &mut times.thumbnail);
    assert!(open <= Duration::from_millis(25), "open {open:?}");
    assert!(extract <= Duration::from_millis(25), "extract {extract:?}");
    assert!(
        thumbnail <= Duration::from_millis(150),
        "thumbnail {thumbnail:?}"
    );
    assert!(peak_kib <= 256 * 1024, "peak RSS {peak_kib} KiB");
}
