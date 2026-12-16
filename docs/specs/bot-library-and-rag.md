# Spec: Per-Bot Library and Knowledge Base RAG

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0042](../agents/adr/0042-keep-derived-memory-as-long-as-its-source.md) · [ADR 0043](../agents/adr/0043-share-local-embedding-and-isolate-knowledge-rag.md) · [Research: Bot Library & RAG Ingestion](../agents/research/bot-library-and-rag-ingestion.md) · [Recall hybrid retrieval](recall-hybrid-search-and-knowledge-rag.md)

Baseline: `5bddac0d` on `t3/metheus-vectorization-rag-relation` (Phase 1: shared local `Embedder`, SQLite FTS5 hybrid **Recall**, and bilingual evaluation).

## Problem Statement

When I work with a **Bot** over weeks or months, I send it Word documents (`.docx`), spreadsheets (`.xlsx`), multi-page PDFs, and screenshots of receipts or bank statements, ask it to save important web pages, and have it produce finished reports and filings. Today, **Conversation** attachments only accept small plain-text files and images under 1 MiB, explicitly rejecting PDFs and Office documents. Once older messages scroll out of view and **Observational Memory** summarizes them, neither I nor the **Bot** can browse or reliably search the files, images, and deliverables that belong to that **Bot**. Meanwhile, the **Agent Workspace** is shared across all **Bots** and holds temporary scripts and raw working drafts, so dumping everything on disk into a global search index would mix unrelated work, go stale during edits, and violate my expectation that deleting a **Bot** cleans up its documents too.

## Solution

Give every **Bot** its own **Bot Library** — a browsable, searchable document and media collection backed by local-first hybrid retrieval (BM25 + embeddings) and exposed directly in the **Bot**'s drawer:

- **One Library per Bot in the Bot drawer.** Next to Overview and Settings, each **Bot** gains a **Library** tab with a search bar, `All | Media | Files` filter pills, time-grouped entries, thumbnails or file-type icons, preview/open, manual upload, and manual removal.
- **Clear ingestion boundaries without Workspace noise.** User-sent files and images, plus **Bot** reply deliverables, enter that **Bot**'s Library automatically. Fetched web pages and **Agent Workspace** files enter only when explicitly saved or attached as deliverables, while live code and scratch edits stay served by direct filesystem tools.
- **Real document & media support.** Parse UTF-8/GBK text, Markdown, code, structured HTML web snapshots, `.docx`, `.pptx`, and `.xlsx` (sheet summaries for discovery, exact calculation via tools) in pure Rust first; follow with PDF text extraction, scanned-PDF detection, page thumbnails, local OS OCR, and cached on-demand multimodal transcription for stamped or complex scans.
- **Local-first, model-extensible hybrid RAG.** Reuse the **Agent Daemon**'s shared local embedding engine and SQLite FTS5 + RRF retrieval kernel inside a dedicated `knowledge.db` (separate from the main chat database so document churn never bloats chat upgrade backups), tagging every stored vector by embedding model so alternate local models or remote embedding providers can be added later without disrupting search.
- **Complete cleanup on Permanent Deletion.** Deleting a **Bot** permanently removes that **Bot**'s Library rows, derived chunks, FTS5 terms, embeddings (under SQLite `secure_delete`), and private stored files/thumbnails, while preserving user-owned original files that live in the shared **Agent Workspace**.

## User Stories

### Bot Drawer Library UI

1. As a **Bot** user, I want a **Library** tab inside a **Bot**'s drawer alongside Overview and Settings, so that I can browse all documents and media belonging to that **Bot** without scrolling through months of **Conversation** history.
2. As a **Bot** user, I want to switch between `All`, `Media`, and `Files` filter pills in the **Library** tab, so that I can quickly narrow down screenshots/images versus documents and saved pages.
3. As a **Bot** user, I want a search box at the top of the **Library** tab that matches both titles and indexed content in Chinese, English, and mixed text, so that I can find a specific filing, bank statement, or report in seconds.
4. As a **Bot** user, I want **Library** items grouped by time (such as Today, Previous 7 Days, Older) with newest first by default, so that recent deliverables sit at the top while historical evidence stays organized below.
5. As a **Bot** user, I want each **Library** item to show a thumbnail (for images and rendered documents) or a clear file-type icon (for `.docx`, `.xlsx`, `.pdf`, Markdown, and web snapshots) alongside its readable title, so that I can recognize items at a glance.
6. As a **Bot** user, I want to click a **Library** item to preview or open it, so that I can inspect the exact original file or snapshot without hunting through folders.
7. As a **Bot** user, I want to upload or add a local file directly from the **Library** tab without sending a chat message, so that I can preload reference material for that **Bot**.
8. As a **Bot** user, I want to remove an individual item from the **Library** tab with immediate feedback, so that outdated or mistakenly added documents stop showing up in the **Bot**'s search results.
9. As a **Bot** user, I want to see a subtle indexing or extraction status badge on newly added items (such as indexing, ready, scanned/OCR pending, or unsupported/failed), so that I know when a large document is searchable or needs attention.
10. As a **Bot** user, I want every label, empty state, filter pill, time group heading, and error notice in the **Library** tab localized across all four **Display Languages**, so that the drawer matches the rest of the desktop app.
11. As a **Bot** user switching between **Bots** or switching paired **Agent Daemons**, I want the **Library** tab to clear stale results immediately and never show items from another **Bot** or another daemon connection.

### Ingestion Boundaries & Sources

12. As a **Bot** user, I want files and images I send in a **Conversation** (including `.docx`, `.xlsx`, `.pdf`, `.txt`, `.md`, and screenshots) to appear automatically in that **Bot**'s **Library** and be indexed in the background, so that I never have to upload the same material twice.
13. As a **Bot** user, I want reports, filings, or charts that a **Bot** generates in the **Agent Workspace** and attaches to a reply (or explicitly saves to its **Library**) to appear in that **Bot**'s **Library** and become searchable, even when plain text already exists on disk.
14. As a **Bot** user, I want temporary scripts, build artifacts, and live source code that a **Bot** edits in the **Agent Workspace** to stay out of the **Library** unless explicitly saved or attached, so that my **Library** is never cluttered with scratch files and live code reads stay exact on disk.
15. As a **Bot** user, I want a Workspace-linked **Library** document to automatically re-index when its underlying file changes on disk (detected via content hash), so that the **Bot** never retrieves stale sections from an earlier draft.
16. As a **Bot** user, I want ordinary background web searches and exploratory page fetches to stay out of the **Library** by default, while web pages I explicitly ask the **Bot** to save or bookmark are archived as structured snapshots in the **Library**.
17. As a **Bot** user, I want a saved web snapshot to keep its source URL, capture timestamp, and section headings, so that the **Bot** can cite where and when a fact came from even if the live page later changes.

### Document Parsing, Spreadsheets, PDFs & Scans

18. As a **Bot** user, I want `.docx` documents to preserve heading hierarchy, paragraphs, lists, tables, and footnotes when normalized for search, so that legal filings and structured reports retrieve cleanly by clause or table content.
19. As a **Bot** user, I want `.xlsx`, `.xls`, and `.ods` spreadsheets to be indexed with sheet-level structural summaries (sheet names, headers, row counts, and sample entries) rather than broken into arbitrary vector slices, so that the **Bot** discovers the right workbook and then uses exact tools for calculations.
20. As a **Bot** user, I want non-UTF-8 plain-text files (such as GBK/GB18030 Chinese logs or CSVs) decoded cleanly instead of rejected or garbled.
21. As a **Bot** user, I want text-layer PDFs (including Chinese, Japanese, and English documents) extracted with accurate reading order and page numbers, so that retrieved snippets cite exact page references.
22. As a **Bot** user, I want scanned or image-only PDFs automatically detected rather than silently indexed as empty, so that the app can route them to OCR or visual transcription.
23. As a **Bot** user, I want uploaded screenshots and scanned receipts/statements indexed immediately via fast local extraction (filename, chat caption, and local OS OCR where available) with zero extra token cost.
24. As a **Bot** user, I want an optional or on-demand multimodal transcription path for stamped, low-contrast, or dense multi-column scans (such as bank statements with red seals), caching the extracted Markdown and descriptive title so future searches cost zero repeat tokens.
25. As a **Bot** user, I want multimodal-transcribed content clearly marked by extraction method, so that the **Bot** knows to visually verify critical numbers when precision matters.

### Agentic RAG Retrieval & Model Extensibility

26. As a **Bot**, I want an on-demand **Library** search tool that combines lexical BM25 and dense vector similarity via RRF within my own **Bot** scope, so that I only pull relevant document chunks when needed instead of wasting context window on every turn.
27. As a **Bot**, I want **Library** search to degrade gracefully to lexical-only FTS5 search whenever the local embedding model is loading, unavailable, or rebuilding for a new model, so that I can always search documents by exact names, codes, and Chinese keywords.
28. As a **Bot**, I want a **Library** read tool that expands a search hit by document ID and chunk/section range, so that I can inspect full surrounding clauses or tables before answering.
29. As a **Bot**, I want a **Library** save tool so that I can explicitly archive a finished **Agent Workspace** deliverable or fetched web page into my **Library** with a clear title.
30. As a **Bot** user, I want the **Library** to run locally out of the box using the existing bundled embedding engine, while allowing future support for alternate local embedding models or configured remote embedding APIs without losing my documents or breaking lexical search during re-embedding.

### Isolation, Sync & Permanent Deletion

31. As a **Bot** user, I want each **Bot**'s **Library** isolated to that **Bot** by default, so that sensitive legal or personal files uploaded to one **Bot** do not bleed into another **Bot**'s answers.
32. As a **Bot** user paired to the same **Agent Daemon** from multiple desktops, I want the **Library** to live on the **Agent Daemon** so every paired desktop sees the same documents and updates.
33. As a **Bot** user, when I trigger **Permanent Deletion** on a **Bot**, I want that **Bot**'s **Library** records, derived text chunks, FTS5 terms, embeddings, and private uploaded files/thumbnails permanently wiped from disk, while leaving user-owned original files in the shared **Agent Workspace** untouched.
34. As a **Bot** user, I want large binary uploads and document re-indexing stored outside the main chat SQLite database, so that chat upgrades and temporary upgrade backups stay fast and compact.

## Implementation Decisions

### Storage, Persistence & Compatibility

- **Dedicated Knowledge Store (`knowledge.db`).** Store **Bot Library** metadata, extracted text chunks, FTS5 index, and embeddings in a separate SQLite database inside **Daemon Home**, with `secure_delete = ON`, WAL/busy-timeout discipline, its own `application_id` marker, and its own transactional migration runner matching the main daemon database conventions. Existing `metheus.sqlite3` v2 databases require no schema change or migration for Phase 2.
- **Bot-private asset storage.** Store private uploaded binary files, web snapshots, and generated thumbnails in a per-**Bot** subdirectory inside **Daemon Home** with owner-only filesystem permissions, rather than storing large PDFs/Office binaries as SQLite BLOBs. Workspace-linked deliverables store a normalized reference path plus `content_hash` rather than duplicating large user files.
- **Data model & transactional sync.**
  - `documents`: owned by `bot_id`, recording `kind` (`media` | `file`), `source_type` (`user_attachment` | `bot_deliverable` | `workspace_link` | `web_snapshot`), `source_uri`, `title`, `media_type`, `byte_size`, `extraction_status` (`pending` | `ready` | `needs_ocr` | `failed`), `extraction_method` (`native` | `parser` | `os_ocr` | `vlm`), `content_hash`, `parser_version`, `source_message_id` (optional), `created_at`, and `updated_at`.
  - `document_chunks`: foreign-keyed to `documents(id) ON DELETE CASCADE`, storing `chunk_index`, `section_path` (heading breadcrumb, page number, slide number, or sheet name), `text`, `start_offset`, and `end_offset`.
  - `chunk_embeddings`: foreign-keyed to `document_chunks(id) ON DELETE CASCADE`, keyed by `(chunk_id, model_id)` with `dimensions` and `embedding` BLOB. This isolates embedding model transitions from document chunks and lets the system start with the shared local `Embedder` while later supporting alternate local models or remote embedding providers with asynchronous background backfill.
  - `document_chunks_fts`: FTS5 virtual table reusing the shared CJK bigram + ASCII structured-code lexical tokenizer from Phase 1.
  - On any update to a linked Workspace file or saved web snapshot, compare `content_hash`: skip when unchanged, or replace all chunks, FTS rows, and embeddings for that document in a single SQLite transaction when changed.
- **Permanent Deletion guarantee.** Deleting a **Bot** runs deletion of that **Bot**'s `documents`, `document_chunks`, `chunk_embeddings`, and `document_chunks_fts` rows followed by FTS5 `rebuild` inside a single transaction under `secure_delete = ON`, and removes that **Bot**'s private Library asset directory on disk (marking pending cleanup if interrupted, matching browser-profile deletion resilience). Original files owned by the user in the shared **Agent Workspace** are never deleted.

### Shared Retrieval Kernel & Embedding Provider Boundary

- **Reuse Phase 1 foundations.** Both **Recall** and **Bot Library** share the daemon's single `Embedder` instance (preventing duplicate model memory) and the shared multilingual lexical tokenizer and RRF fusion primitives.
- **Internal `KnowledgeIndex` & `EmbeddingProvider` seams.** Keep the **Bot Library** behind an internal `KnowledgeIndex` trait and keep embedding generation behind a model-tagged `EmbeddingProvider` seam (`model_id`, `dimensions`, `embed_passage`, `embed_query`), so `sqlite-vec` or an external vector engine, or remote/alternate local embedding models, can be swapped in later without changing ingestion, HTTP APIs, UI, or **Agent** tools.
- **Graceful lexical fallback.** If the active embedding provider is loading, unavailable, or still backfilling a newly selected `model_id`, **Library** search returns FTS5 BM25 results with `mode: "lexical_only"` and an advisory note rather than failing.

### Ingestion Pipeline & Tiered Format Parsers

- **Unified Markdown intermediate representation.** Every supported text/document parser normalizes into structured Markdown with section/page metadata before running a single structure-aware chunker that respects headings, paragraphs, tables, and code fences within the active embedding model's token ceiling (target ~300–400 tokens with ~50-token overlap for 512-token local models).
- **Attachment limit expansion.** Expand **Conversation** file ingestion beyond the current 64 KiB plain-text / 1 MiB image cap by routing document uploads (`.docx`, `.xlsx`, `.pptx`, `.pdf`, larger text/Markdown/code files) into the **Bot Library** asset store with bounded per-file size limits and magic-byte / archive-bomb validation, while keeping inline model prompt budgets bounded so raw binaries are never dumped directly into chat context.
- **Phase 2A parsers (pure Rust, zero native binaries):**
  - UTF-8 and legacy-encoded text/Markdown/JSON/code (using existing encoding detection and Markdown parser).
  - Structured HTML-to-Markdown snapshot extraction for saved web pages (preserving headings, lists, code blocks, and tables instead of flattening to spaces).
  - `.docx` and `.pptx` via streaming ZIP + XML extraction into Markdown headings, paragraphs, lists, tables, and footnotes/slide notes (with strict uncompressed-size and entry-count limits against zip bombs).
  - `.xlsx` / `.xls` / `.ods` via pure-Rust spreadsheet parsing emitting sheet-level structural summaries (sheet names, headers, dimensions, sample rows) rather than raw row-by-row vector chunks.
- **Phase 2B parsers (PDF & visual/scanned media):**
  - Text-layer PDF extraction with CJK font/CMap support (evaluate pure-Rust `pdf_oxide` against real CJK fixtures first; fall back to `pdfium-render` only if CJK accuracy or cross-platform thumbnail/rasterization requirements demand it).
  - Automatic scanned-PDF detection (low printable text density alongside embedded images) marking items `needs_ocr` instead of silently storing empty chunks.
  - Two-stage image/scan indexing: immediate metadata + local OS OCR where available (explicit CJK + English language profiles on macOS/Windows), plus an opt-in / on-demand multimodal transcription action reusing the user's configured vision provider and caching structured Markdown + generated title into `knowledge.db` tagged `extraction_method = "vlm"`.

### Agent Tools, HTTP/IPC Protocol & Desktop UI

- **Deferred Agent tools.** Register three root-**Bot** deferred native tools via existing **Tool Discovery** (with Chinese/English aliases):
  - `library_search`: hybrid BM25 + vector RRF search scoped strictly to the calling **Bot**, returning bounded snippets, `document_id`, `chunk_index`, `title`, `kind`, `section_path`, `source_uri`, `extraction_method`, `updated_at`, and `mode` (`hybrid` | `lexical_only`).
  - `library_read`: reads the full text of a target chunk and optional surrounding chunks (or full short document) by `document_id` and `chunk_index` within the calling **Bot**'s scope.
  - `library_save`: explicitly archives a finished **Agent Workspace** file (by workspace path) or a fetched web page snapshot into the calling **Bot**'s **Library** with a readable title.
- **Additive HTTP & Tauri IPC contracts.** Add paired-device daemon endpoints under the existing **Bot** route namespace for listing/filtering/searching a **Bot**'s Library items, uploading a file to the Library, fetching an item's content or thumbnail, triggering optional VLM transcription (Phase 2B), and deleting a Library item. Emit live Library-changed events over existing **Conversation Sync** so paired desktops refresh automatically. No existing desktop protocol endpoint is removed or broken; update generated TypeScript API/IPC bindings once endpoints stabilize.
- **Desktop Bot Drawer UI.** Add a **Library** tab to the **Bot** drawer alongside Overview and Settings. Structure the view with a search bar, `All | Media | Files` filter pills, sort/refresh control, time-bucketed item list (`Today`, `Previous 7 Days`, `Older`), thumbnail or file-type icon, title, extraction status badge, preview/open action, manual file upload button, and delete action. Scope all client queries and optimistic UI updates strictly to the active `ConnectionScope` and `botId`.

### Delivery & Ticket Ownership

| Ticket | Sole owner of | Depends on |
| --- | --- | --- |
| **2A-1: Knowledge Store & Deletion** | `knowledge.db` schema/migrations, per-Bot asset directory, `KnowledgeIndex` trait, `EmbeddingProvider` seam, `content_hash` sync, hybrid FTS5+vector RRF search, and `delete_bot` cleanup + `secure_delete` tests | Phase 1 (PR #582) |
| **2A-2: Tier 1 Parsers & Chunker** | Unified Markdown normalizer, structure-aware chunker, text/encoding, HTML→Markdown snapshot, `.docx`/`.pptx`, `.xlsx` summary parsers, zip-bomb guards, and parser fixture suite | 2A-1 |
| **2A-3: Agent Tools & Attachment Routing** | `library_search`, `library_read`, `library_save` deferred tools, expanded **Conversation** attachment & reply-deliverable routing into **Bot Library**, and daemon integration suite | 2A-1, 2A-2 |
| **2A-4: Daemon HTTP API & Bot Drawer Library UI** | Paired HTTP/IPC Library endpoints, sync events, generated TypeScript contracts, Bot Drawer **Library** tab UI (`Search`, `All \| Media \| Files`, upload/preview/delete), 4-language i18n, and Bun UI tests | 2A-1, 2A-3 |
| **2B-1: PDF & Scanned Document Support** | CJK PDF parser benchmark & integration, scanned-PDF detection, page thumbnails, and PDF fixture suite | 2A-2 |
| **2B-2: Two-Stage OCR & Cached VLM Transcription** | Local OS OCR extractor seam, opt-in/on-demand VLM transcription + title generation cached with `extraction_method = "vlm"`, and end-to-end scan retrieval tests | 2B-1, 2A-4 |

## Testing Decisions

Good tests verify only external, user- or model-observable behavior (HTTP responses, **Agent** tool outputs, rendered drawer states, and on-disk deletion guarantees) rather than private internal helper methods. Prefer the smallest set of existing high-level seams:

1. **Agent Daemon integration seam (primary backend seam).**
   - Extend the existing real-daemon + real-SQLite + scripted-provider integration harness (prior art: existing conversation, attachment, and **Recall** integration suites).
   - Cover end-to-end flows: user file uploads and **Bot** reply deliverables auto-entering the **Bot Library**; Workspace scratch edits staying out of the **Library**; `library_save` archiving a Workspace report or web page; `content_hash` re-indexing after a linked Workspace file changes; `library_search` hybrid RRF, lexical-only fallback without a model, and `library_read` section expansion; strict cross-**Bot** isolation; daemon restart persistence; and HTTP Library API pagination, `all` / `media` / `files` filtering, search, upload, thumbnail/content retrieval, and deletion.
   - Include `#[ignore]` real-ONNX bilingual retrieval checks guarded by `METHEUS_AGENT_RECALL_TEST_MODEL_DIR`, matching existing **Recall** tests.
2. **Persistence deletion & deterministic parser fixture seam.**
   - Extend existing disk-level deletion verification (prior art: store permanent-deletion byte-scan tests) to confirm that deleting a **Bot** leaves zero bytes of private document text, FTS5 shadow terms, or private files/thumbnails in `knowledge.db` (and sidecars) or the Bot's Library asset directory, while leaving user-owned shared **Agent Workspace** files intact.
   - Add compact, deterministic static fixtures covering UTF-8/GBK text, Markdown, HTML snapshots, `.docx` headings/tables, multi-sheet `.xlsx` summaries, malformed/zip-bomb rejection, and (in Phase 2B) CJK text-layer vs. scanned PDF detection. Test OCR and VLM extraction through an injected extractor boundary without live network calls.
3. **Desktop UI & generated contract seam.**
   - Extend existing Bun desktop UI rendering and localization suites (prior art: conversation sync and multi-language settings/tasks tests) against the proxied Daemon API boundary to verify the **Bot** drawer **Library** tab: tab switching, `Search`, `All | Media | Files` filters, time grouping, status badges, upload/delete flows, `ConnectionScope` + `botId` isolation, and complete translations across all four **Display Languages**.
   - Keep HTTP/IPC contract snapshots verified by the existing generated TypeScript binding checks.

## Out of Scope

- Cross-**Bot** shared/team knowledge bases or **Space**-level shared Libraries (each **Library** is scoped to one **Bot** in this spec; shared cross-**Bot** libraries can build on the same `knowledge.db` schema later).
- Automatic full-**Agent Workspace** filesystem crawling or code-repository vector indexing.
- In-app document editing or collaborative annotation inside the **Library** preview.
- Remote embedding provider settings UI and provider-key management (the `chunk_embeddings` schema and `EmbeddingProvider` boundary are built now; exposing remote embedding configuration in **Desktop Settings** is a follow-up spec).
- Replacing SQLite with LanceDB or another external vector database before single-**Bot** scale warrants it.
- Audio/video transcription or multi-frame video indexing.

## Further Notes

- Phase 1 (shared `Embedder`, SQLite FTS5 hybrid **Recall**, CJK identifier fix, lexical fallback, context expansion, and bilingual evaluation) is already implemented on `t3/metheus-vectorization-rag-relation` (PR #582) and serves as the foundation for every ticket above.
- Keep `GLOSSARY.md` updated once the **Bot Library** term is finalized during Ticket 2A-1 implementation, ensuring all user-facing text and docs use consistent domain language across all four **Display Languages**.
