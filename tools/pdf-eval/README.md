# Bot Library PDF engine decision

**Use `pdf_oxide` 0.3.78 with the `rendering` feature as the sole engine in [#632](https://github.com/x-metheus/metheus/issues/632).** It passed every [#631](https://github.com/x-metheus/metheus/issues/631) gate below. Use `PdfDocument::extract_text` and `page_image_handles` on each physical page, and `render_page_fit` for bounded previews. Preserve the one-based page when handing text to the existing Markdown pipeline, including after a skipped scan. Keep index and OCR work in their owning tickets.

The [format matrix](../../docs/specs/bot-library-and-rag.md#tiered-format-support-matrix--extraction-pipelines) calls for a PDFium fallback evaluation if CJK extraction or thumbnails require it. The [earlier research](../../docs/agents/research/bot-library-and-rag-ingestion.md) listed no rendering support for `pdf_oxide`. The [tested release](https://docs.rs/pdf_oxide/0.3.78/pdf_oxide/rendering/fn.render_page_fit.html) now renders PNGs. Both gates passed, so the PDFium comparison below covers packaging only. No PDFium runtime measurements or head-to-head speed claims.

## Reproduce

The test follows the [Recall evaluation](../../crates/daemon-core/tests/recall_eval.rs) convention of static inputs and a separate ignored measurement run. Its own Cargo workspace and lockfile isolate candidate dependencies from daemon builds. From the repository root, fetch once if needed and run offline. The second test command measures Linux process RSS and must run alone in release mode.

```sh
cargo fetch --locked --manifest-path tools/pdf-eval/Cargo.toml
cargo test --manifest-path tools/pdf-eval/Cargo.toml --target-dir target --release --locked --offline -- --nocapture
cargo test --manifest-path tools/pdf-eval/Cargo.toml --target-dir target --release --locked --offline -- --ignored --nocapture
```

No provider, OCR service, model, Python or PDF utility is needed to run the tests. The [corpus and provenance](../../crates/daemon-core/tests/fixtures/pdf/README.md) are shared with production parser regressions. Run this tool explicitly when changing fixtures or upgrading the engine. It is outside `cargo test --workspace` at the repository root.

## Results on oma

Linux 7.3.6-17-omarchy x86_64, AMD Ryzen 9 7900X, Rust 1.97.1, release build. These are selection thresholds for the small fixture set, not production resource limits. All gates must pass. Per-page accuracy catches a weak language that could be hidden by an aggregate. Order, scan decisions and physical citations allow no errors.

| Measure | Pass criterion | Observed |
| --- | --- | --- |
| Text accuracy | At least 99% per nonempty page, empty layer stays empty | Simplified Chinese 97/97, Traditional Chinese 93/93, Japanese 102/102. Word 36/36, two columns 129/130, boundary pages 29/29 and 30/30. Both empty layers stayed empty. |
| Reading order | All line anchors in order | 25/25, including all six column anchors |
| Page preservation | Exact counts and expected content at each one-based position | 9/9 across four PDFs, including all six mixed-document positions |
| Scan evidence | Image presence and `< 30` printable characters plus image agree with every label | 9/9, three `needs_ocr` pages including the 29-character case. The 30-character and full mixed pages stayed searchable. |
| Thumbnail | Every page decodes as PNG, 180–256 px wide by 256 px high, ≤64 KiB, expected text and receipt regions visible | 9/9, 192 or 198 px wide, 4,384–19,237 bytes |
| Peak resident memory | ≤256 MiB for the process | 15,320 KiB (`VmHWM` from `/proc/self/status`) |

Text accuracy is one minus Unicode scalar Levenshtein distance divided by reference length. Collapse whitespace to single spaces and join expected lines with spaces. Preserve punctuation, case and intra-word spaces. All 280 non-space CJK-page characters matched. The only edit across 517 normalized characters was `five` → `fi ve` on the two-column page. This can affect exact keyword matching. Check each line's first five characters sequentially. Count non-whitespace, non-control characters for scan detection.

The PNG check counts pixels with luma below 220. Expect at least eight in the top 40% for text and at least 64 below it for an embedded receipt, with the opposite result in absent regions. Reject images with half or more of all pixels dark. These bounds test blank, flooded and missing-layer previews on these portrait fixtures. They do not certify glyph fidelity or OCR quality.

| Timed operation | Samples | First (ms) | Median (ms) | p95 (ms) | Max (ms) | p95 limit (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Open and count pages per document | 80 | 0.248 | 0.046 | 0.095 | 0.248 | 25 |
| Extract text and inspect image handles per page | 180 | 0.822 | 0.079 | 1.432 | 1.788 | 25 |
| Fit and encode a PNG per page | 180 | 11.458 | 1.000 | 1.826 | 11.458 | 150 |

Twenty sequential passes reopen each file in manifest order, including the first pass and ordinary OS caching. The first operation uses `word.pdf`. Percentiles use nearest rank. Timings exclude assertions, decoding the returned PNG and later indexing. Peak RSS includes the harness and first-pass validation. The separate render budget allows previews to cost more than text extraction. Only the first page normally needs a Library thumbnail.

## Packaging and limits

- `pdf_oxide` (MIT or Apache-2.0) builds the tested renderer into Rust code. The `rendering` feature brings rasterization, image codecs and system font lookup. No separate PDF engine binary, dynamic loader search or runtime download is required. Keep `table-ml` disabled because it introduces PDFium. Recheck the lockfile, licensing, fonts and installed package size on each shipping target.
- [`pdfium-render` 0.9.7](https://docs.rs/crate/pdfium-render/0.9.7) wraps native Chromium PDFium. Bundling would require matching the bindings to per-architecture builds, shipping and locating a DLL, dylib or `.so` (or linking static archives), handling notices and native updates, and signing nested binaries where applicable. Depending on a system library adds availability and version risk. Do not include a second engine.
- This run covers embedded subsets, a real Word export, synthetic horizontal CJK, aligned columns and raster receipts. Vertical writing, missing CMaps, camera scans, complex forms, large or malformed inputs and other OS/CPU combinations remain unmeasured. #632 still needs production byte, pixel, page and execution bounds and platform checks. The rendering measurement covers thumbnail size only.
