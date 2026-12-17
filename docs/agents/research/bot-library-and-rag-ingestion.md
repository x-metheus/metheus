# Research: Bot Library Ingestion Boundaries, Document Parsing & OCR/VLM Strategy

Related: [ADR 0043](../adr/0043-share-local-embedding-and-isolate-knowledge-rag.md) · [Spec: Recall hybrid retrieval and Knowledge Base RAG](../../specs/recall-hybrid-search-and-knowledge-rag.md)

## Research Questions

1. **Ingestion boundary (especially Workspace files):** When a **Bot** generates a file in the **Agent Workspace** (where plain text already exists on disk), should it enter the Knowledge Base / RAG index? What about user-sent attachments and fetched web pages?
2. **Document format & parsing strategy:** How should Metheus parse real-world user files — specifically `.docx`, `.xlsx`, text PDFs, scanned PDFs, and annotated/stamped images/screenshots (such as bank statements and legal evidence) — inside a cross-platform Rust desktop daemon (`agent-daemon`)?

---

## 1. Ingestion Boundaries: Workspace Files vs. Bot Library

### 1.1 Industry Primary-Source Patterns

| Product / System | How It Handles Local Files vs. Knowledge Index | Primary Source & Key Takeaway |
| --- | --- | --- |
| **Anthropic Claude Code** | Abandoned vector RAG for live codebases; uses agentic filesystem tools (`grep`, `glob`, `read`) directly on disk. | Claude Code engineering lead Boris Cherny / Anthropic context-engineering guidance ([anthropic.com](https://www.anthropic.com/engineering/contextual-retrieval)): pre-computed indexes go stale during active edits, approximate similarity hurts exact symbol lookup, and live text files are already cheaply searchable on disk. |
| **Anthropic Claude Projects** | Explicitly curated per-project Knowledge Base. Loads files directly into context when small; automatically switches to on-demand RAG tool retrieval when files approach the context window (expanding capacity up to 10x). | Official Claude Projects RAG docs ([claude.com](https://support.claude.com)): clear separation between *explicit project library items* and *working conversation turns*. |
| **OpenAI Responses API (`file_search`)** | Managed Vector Stores index explicitly attached documents (`.pdf`, `.docx`, `.txt`, `.md`, code, HTML; default 800-token chunks / 400-token overlap), while explicitly **excluding** `.csv` / `.xlsx` from vector chunking in favor of tabular/code tools. | OpenAI File Search & Vector Stores docs ([platform.openai.com](https://platform.openai.com/docs/assistants/tools/file-search)): vector chunking excels at prose/documents, not raw spreadsheets. |
| **Anthropic Files API** | Separates `document` blocks (`.pdf`, `.txt`/`.md`), `image` blocks (vision/OCR), and `container_upload` (`.xlsx` / datasets for script execution); `.docx` must be converted to text/PDF before sending to the model. | Anthropic Files API & PDF support docs ([docs.anthropic.com](https://docs.anthropic.com)): binary Office files always require an extraction layer before model consumption or indexing. |

### 1.2 Metheus-Specific Constraints (From Codebase)

- **Workspace is shared across all Bots and outlives Bot deletion:** `GLOSSARY.md` defines **Agent Workspace** as shared by all Bots on the Agent Daemon, and [memory-currency-and-deletion.md](../../specs/memory-currency-and-deletion.md) guarantees Workspace files remain when a Bot is permanently deleted.
- **Attachments are Bot-scoped and currently narrow:** [attachments.rs](../../../crates/daemon-core/src/attachments.rs) stores attachments in `metheus.sqlite3` (`attachments` + `message_attachments`) with an `AFTER DELETE` cleanup trigger, and currently only accepts `text/plain` (`<= 64 KiB`) and images (`<= 1 MiB`), explicitly rejecting `.pdf` and Office binaries.
- **Bot Drawer UI & deletion requirement (Owner Decision):** Each Bot will have a **Library** tab in [BotDetails.tsx](../../../apps/metheus/src/components/BotDetails.tsx) (`All | Media | Files`, search bar, time-grouped list with thumbnails/icons), and **Permanent Deletion** of a Bot must also clean up that Bot's Library items and derived index entries.

### 1.3 Direct Answer: Should a Bot-Generated Workspace File Enter the Knowledge Index?

**Conclusion: Do NOT blindly index the whole Workspace; DO index Bot-delivered / Library-registered outputs — even when they are plain text on disk.**

Why the distinction matters:

1. **Keep out of the Library & index (use live filesystem tools `read` / `glob` / `grep`):**
   - Source code repositories, build outputs, temp scripts, scratchpads, logs, and intermediate edits while a Bot is working.
   - Rationale: Matches Claude Code's lesson — live editing causes index churn/staleness, and auto-ingesting every scratch file would flood the Bot Drawer's `Library` tab with noise.
2. **Enter the Bot's Library & index (even if the file also lives as plain text in Workspace):**
   - **Deliverables attached to a reply or explicitly saved to the Bot's Library** (e.g., `分析报告.md`, `证据目录.docx`, `检举控告书.docx`, exported tables, generated charts).
   - **Why local text on disk is NOT enough by itself:**
     - **Visibility in the Bot Drawer `Library`:** Users expect to browse, filter (`All | Media | Files`), and search everything exchanged with or produced by *this Bot* in one place.
     - **Cross-turn recall after context compression:** Months later, after **Observational Memory** summarizes old turns, a Bot no longer remembers exact filenames in a shared Workspace. Hybrid search (BM25 + embeddings) lets the Bot rediscover a report by Chinese/English paraphrase without guessing paths.
     - **Non-text formats:** Binary files like `.docx`, `.pdf`, `.xlsx`, and screenshots cannot be searched by `grep`/`rg` at all.
     - **Clean Bot-scoped ownership & deletion:** A Workspace-linked Library entry stores a **reference + `content_hash` + derived chunks/index** scoped to `bot_id`. If the local file changes, `content_hash` triggers single-transaction re-indexing; if the Bot is deleted, its Library record and index chunks are wiped without deleting the user's shared Workspace file (whereas uploaded chat attachments / Bot-private snapshots stored under the Bot's library directory are deleted completely).
3. **Summary Ingestion Matrix:**

| Source | Auto-enter Bot Library? | Indexed for Hybrid RAG? | On Bot Permanent Deletion |
| --- | --- | --- | --- |
| **User-sent chat files & images** | **Yes** (into `Files` or `Media`) | **Yes** (async extract → Markdown → FTS5 + vector) | Delete private blob/file + DB row + FTS5 + vectors |
| **Bot reply attachments / explicit Library saves** (`.md`, `.docx`, `.pdf`, images) | **Yes** | **Yes** (linked to Workspace path + `content_hash`, or stored as Bot asset) | Delete Library row + FTS5 + vectors (keep shared Workspace original if user-owned) |
| **Bot's raw Workspace scratch/code edits** | **No** (use `read`/`grep`/`glob` on disk) | **No** (unless user/Bot attaches or saves to Library) | Untouched (Workspace belongs to user) |
| **Web pages (`web_fetch`)** | **No by default** (prevents search noise); **Yes** when user shares/pins a link or Bot explicitly saves it | **Yes** once saved to Library | Delete snapshot + DB row + FTS5 + vectors |

---

## 2. Document Formats, Rust Parsing & OCR/VLM Strategy

Real user workflows (including legal/financial evidence libraries with `.docx` filings, scanned multi-page `.pdf` resolutions, and phone screenshots of stamped bank statements) span **four fundamentally different format classes**.

### 2.1 Format-by-Format Technical Comparison

#### A. Plain Text, Markdown, Code & Web Pages (Tier 1 — Ready Immediately)
- **Plain text / Markdown / JSON / YAML / Code:** Native UTF-8 read (`encoding_rs` is already in `crates/daemon-core/Cargo.toml` for non-UTF-8 GBK/Shift-JIS fallback!) + `pulldown-cmark` (already in `Cargo.toml`) for heading/section-aware chunking.
- **Web pages (HTML):** Existing [web_fetch/page.rs](../../../crates/agent/src/agent/web_fetch/page.rs) already fetches and sanitizes HTML with `scraper`, but currently flattens all block tags into spaces (`html_text`). For Library snapshots, add a lightweight HTML-to-Markdown pass preserving `h1`–`h6`, paragraphs, lists, code blocks, and tables so section paths and citations survive chunking.

#### B. Office Documents — `.docx`, `.xlsx`, `.pptx` (Tier 1 — Pure Rust, Zero Native Deps)
- **`.docx` (Word):** OOXML is a ZIP archive (`word/document.xml`, comments, footnotes).
  - **Recommended:** Pure Rust **`zip` + `quick-xml`** (or minimal crate like `docx-lite`), emitting Markdown headings (`Heading1`..`Heading6`), paragraphs, lists, and Markdown tables (`<w:tbl>`). Small binary footprint, deterministic, zero C/Python dependencies, cross-compiles cleanly on macOS/Windows/Linux.
- **`.xlsx` / `.xls` / `.ods` (Spreadsheets):**
  - **Recommended:** Pure Rust **`calamine`** ([docs.rs/calamine](https://docs.rs/calamine/), widely adopted, zero C deps).
  - **Crucial RAG nuance (aligned with OpenAI `file_search` & Anthropic Files API):** Do **not** blindly chop a 5,000-row ledger into arbitrary 400-token vector chunks — numerical lookup and aggregation fail catastrophically on chunked spreadsheets. Instead, index a **sheet-level structured summary** (sheet names, column headers, row count, sample rows, and key entity terms) so hybrid search discovers the right workbook/sheet, while the Bot uses structured reading/query tools for exact row/cell calculations.
- **`.pptx` (Slides):** Same `zip` + `quick-xml` pattern reading `ppt/slides/slide*.xml` + speaker notes (`notesSlides`), emitting one section per slide (`## Slide N`).

#### C. PDF Documents — Text Layer vs. Scanned Pages (Tier 2 — Highest CJK Risk)
Primary-source findings on Rust PDF libraries for Chinese/Japanese/Korean (CJK):

| Option | Implementation | CJK Text Accuracy | Page Thumbnail / Image Rendering | Distribution Cost |
| --- | --- | --- | --- | --- |
| **`lopdf`** | Pure Rust | **Poor** — no built-in CMap/CIDFont resolution; returns garbled glyphs on many CJK PDFs | None | Tiny |
| **`pdf-extract`** | Pure Rust (over `lopdf`) | **Moderate / inconsistent** — fails on subset CJK fonts and spacing | None | Small |
| **`pdf_oxide`** | Pure Rust (MIT/Apache-2.0) | **High** — supports `ToUnicode` + Adobe-GB1/CNS1/Japan1/Korea1 registries, XY-Cut reading order, native Markdown output (~0.8ms/page) | None (text/layout focus) | Small, pure Rust |
| **`pdfium-render`** | C++ PDFium bindings | **Highest** (Chromium-grade layout & CJK font engine) | **Yes** — renders crisp page thumbnails for Library UI + PNG pages for OCR/VLM | ~20 MB native binary per OS/arch |

**Recommendation for PDF:**
1. Benchmark **`pdf_oxide`** first against a small corpus of real Chinese contracts, Word-exported PDFs, and government/bank PDFs. If CJK extraction passes cleanly, use `pdf_oxide` for zero-C-dependency text extraction.
2. Detect **scanned / image-only PDFs** automatically (e.g., extracted printable characters per page `< 30` despite embedded images). Flag them as `needs_ocr` rather than silently storing empty chunks.
3. If we also need high-fidelity **PDF page thumbnails** (like the Library screenshot) AND **page-to-PNG rendering** for scanned PDFs on all platforms, **`pdfium-render`** solves text extraction + thumbnails + rasterization in one battle-tested engine (worth weighing its ~20 MB per-platform bundle against pure Rust + OS previewers).

#### D. Images, Screenshots & Scanned Evidence (Tier 2/3 — Two-Stage OCR + Optional VLM)
Real-world user uploads (e.g., `"IMG_5405 第22行 严萍英 100万"`, `"问题1：第37行流水号被印章盖住"`) expose the exact trade-off between **local OS OCR** and **Multimodal LLMs (VLMs)**:

- **Stage 1 — Fast, Free, Private Local Extraction (Default on Ingest):**
  - **Filename + user caption/message text:** Indexed immediately even before OCR runs.
  - **OS-native OCR where available:** Apple Vision (`VNRecognizeTextRequest` with explicit `["zh-Hans", "zh-Hant", "en-US"]` on macOS, ~50–150ms, >98% on clean screenshots, zero binary bloat) and `Windows.Media.Ocr` on Windows; optional fallback on headless Linux. Gives exact, zero-hallucination verbatim text for clean screenshots and typed scans.
- **Stage 2 — On-Demand / Background VLM Transcription & Title Generation (Optional / Triggered):**
  - Traditional OCR degrades sharply on **red stamps over digits, skewed photos, handwritten annotations, and dense multi-column bank statements** — exactly the cases where VLMs excel via contextual visual reasoning.
  - Because Metheus already connects to the user's configured multimodal LLM provider, offer an **opt-in / on-demand "deep read / transcribe"** step (or auto-trigger when a user asks the Bot to analyze an image/scanned PDF): save the VLM's structured Markdown transcription + concise title back into `knowledge.db` once, so every future search hits local FTS5 + embeddings at zero repeat token cost.
  - **Guardrail:** Mark VLM-transcribed text with `extraction_method: "vlm"` so the Bot knows exact figures from stamped scans should be double-checked visually if critical (avoiding silent VLM hallucination).

---

## 3. Recommended Phased Rollout Aligned With Settled Decisions

Incorporating owner decisions (#2 delete with Bot, #4 local-first with future multi-model/remote embeddings, #5 Bot Drawer `Library` tab):

1. **Storage & Lifecycle (`knowledge.db` + Bot asset dir):**
   - Keep `knowledge.db` separate from `metheus.sqlite3` (avoids bloating chat upgrade backups), but **every document row is owned by `bot_id`** (with `secure_delete = ON`).
   - Deleting a Bot purges that Bot's `documents`, `document_chunks`, `document_chunks_fts` (with FTS5 `rebuild`), and Bot-private stored files/thumbnails in `<daemon-home>/library/<bot-id>/`, while leaving user-owned shared Workspace originals untouched.
2. **Pluggable Embedding Metadata (Future-Proofing #4):**
   - Store `(embedding_model, dimensions, embedding)` per chunk (or in a separate `chunk_embeddings` table keyed by `(chunk_id, model_id)`).
   - Start with the shared local `Embedder` (`multilingual-e5-small`). Adding a larger local ONNX model or remote Embedding API later simply introduces a new `EmbeddingProvider` implementation + `model_id` and re-embeds asynchronously while FTS5 lexical search stays 100% available.
3. **Bot Drawer `Library` Tab (UI #5):**
   - Add a `Library` tab alongside `Overview` / `Settings` in [BotDetails.tsx](../../../apps/metheus/src/components/BotDetails.tsx) (matching the reference layout: `Search`, `All | Media | Files` filter pills, time grouping, thumbnail/file-type icon, extraction/index status badge, preview/open, and manual delete/add).
4. **Parser Rollout Order:**
   - **Phase 2A:** Bot Library store (`knowledge.db`), `library_search` / `library_read` / `library_save` tools, Tier 1 parsers (UTF-8/GBK text, Markdown, code, HTML→Markdown, `.docx`, `.xlsx` summary), Bot deletion cleanup, and Bot Drawer `Library` tab UI.
   - **Phase 2B:** PDF text extraction (`pdf_oxide` benchmark vs `pdfium-render`), page thumbnails, scanned-PDF detection, and two-stage image/scan OCR (Apple Vision / Windows OCR + cached VLM deep transcription).
