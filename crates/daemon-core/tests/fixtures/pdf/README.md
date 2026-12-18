# PDF regression corpus

[The offline evaluation](../../../../../tools/pdf-eval/README.md) owns these inputs for [#631](https://github.com/x-metheus/metheus/issues/631). Use the same PDFs and [page expectations](pages.json) for [#632](https://github.com/x-metheus/metheus/issues/632). `number` is the one-based physical page, including unindexed scans. `lines` contains visible text in reading order, excluding text drawn into raster images. `image` means an embedded page image. `needs_ocr` is the expected scan decision before any OCR runs.

- `ledger.pdf` contains a Simplified Chinese contract, raster receipt, Traditional Chinese bank record with a raster receipt, Japanese delivery terms, and two receipt pages bearing 29 and 30 text-layer characters. The text after the scan catches renumbering that drops image-only pages.
- `columns.pdf` draws two aligned English columns row by row. Read down the left column before the right.
- `scan.pdf` is an image-only document, including its first page.
- `word.pdf` is an unchanged [Apache Tika test document](https://github.com/apache/tika/blob/76c7d9be1a9de4572ffd4217d8ce699a8b43064e/tika-parsers/tika-parsers-standard/tika-parsers-standard-modules/tika-parser-pdf-module/src/test/resources/test-documents/testAnnotations.pdf) created with Microsoft Office Word 2007 and produced by Quartz. The visible comment is included in the reference. `qpdf --check` warns about a zero offset for object 7 in the original. Keep that file intact. Its SHA-256 is `9ded4c4df46c85b51af002ed484765603c46c95d81c8e14a2fbb47a6539e2e51`.

The committed PDFs are the benchmark inputs. To intentionally refresh the three synthetic documents, run `python -B tools/pdf-eval/generate.py` from the repository root and inspect the output before accepting changes. The original run used Pycairo 1.29.2, Cairo 1.18.6, PyGObject 3.58.1, Pango 1.58.2 and Noto Sans CJK (Arch `noto-fonts-cjk` 20240730-1). The script fixes the creation date. Font or renderer changes can alter the bytes.

## Notice for word.pdf

Apache Tika

Copyright 2007-2026 The Apache Software Foundation

This product includes software developed at The Apache Software Foundation (http://www.apache.org/).

Distributed under the [Apache License, Version 2.0](Apache-2.0.txt).
