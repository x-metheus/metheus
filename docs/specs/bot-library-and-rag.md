# Spec: Per-Bot Library and Knowledge Base RAG

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0042](../agents/adr/0042-keep-derived-memory-as-long-as-its-source.md) · [ADR 0043](../agents/adr/0043-share-local-embedding-and-isolate-knowledge-rag.md) · [Research: Bot Library & RAG Ingestion](../agents/research/bot-library-and-rag-ingestion.md) · [Recall hybrid retrieval](recall-hybrid-search-and-knowledge-rag.md)

Baseline: `5bddac0d` on `t3/metheus-vectorization-rag-relation` (Phase 1: shared local `Embedder`, SQLite FTS5 hybrid **Recall**, and bilingual evaluation). Revised after independent architecture review by `pi/magpie/codex/gpt-6.3-astra` and owner decisions on clean-break format/protocol evolution and cross-**Bot** provenance.

## Problem Statement

When I work with a **Bot** over weeks or months, I send it Word documents (`.docx`), spreadsheets (`.xlsx`), multi-page PDFs, and screenshots of receipts or bank statements, ask it to save important web pages, and have it produce finished reports and filings. Today, **Conversation** attachments only accept small UTF-8 plain-text files (`<= 64 KiB`) and images (`<= 1 MiB`), explicitly rejecting PDFs and Office documents. Once older messages scroll out of view and **Observational Memory** summarizes them, neither I nor the **Bot** can browse or reliably search the files, images, and deliverables belonging to that **Bot**. And when I accidentally ask **Bot** A whether I sent it a file that I actually sent to **Bot** B weeks ago, **Bot** A cannot tell me that **Bot** B received it on a specific date or what we did with it. Meanwhile, the **Agent Workspace** is shared across all **Bots** and holds temporary scripts and raw working drafts, so crawling the entire workspace would mix unrelated work, go stale during edits, and violate my expectation that **Permanent Deletion** of a **Bot** cleans up its documents too.

## Solution

Give every **Bot** its own **Bot Library** — a browsable, searchable document and media collection backed by local-first hybrid retrieval (BM25 + embeddings) and exposed directly in the **Bot**'s drawer:

- **One Library per Bot in the Bot drawer.** Next to Overview and Settings, each **Bot** gains a **Library** tab with a search box, `All | Media | Files` filter pills, time-grouped entries, thumbnails or file-type icons, preview/open, manual upload, and manual removal.
- **Clear ingestion boundaries without Workspace noise.** User-sent files and images, plus **Bot** reply deliverables, enter that **Bot**'s **Library** automatically. Ordinary **Bot** reply deliverables are captured as immutable **Snapshots**; continuous re-indexing on disk changes applies only to explicitly authorized **Workspace Links**. Live code and scratch edits stay served by direct filesystem tools, and ordinary `web_fetch` browsing stays out of the **Library** unless explicitly saved.
- **Cross-Bot provenance without breaking data isolation.** Each **Bot** reads only its own **Library** contents (`library_read` is strictly `current_bot`). When I ask **Bot** A about a file or past action that actually happened with **Bot** B, **Bot** A can use `source_bot` provenance search (joining **Library** metadata with **Recall**) to tell me *"You did not send `xyz.doc` to me — you sent it to **Bot** B on Month/Day, where you used it to..."* without reading **Bot** B's private file body. (Acting on **Bot** B's file directly from **Bot** A belongs to future **Bot**-to-**Bot** delegation, where **Bot** A asks **Bot** B to summarize its own file.)
- **Clean-break format and protocol upgrade.** No legacy data conversion or cross-version Desktop/Daemon compatibility shims: upgrade the binary attachment transport, database schemas, and minimum protocol version together cleanly, while still refusing unrecognized databases without deleting user data.
- **Real document, spreadsheet, PDF, and scan support.** Phase 2A ships pure-Rust parsing (UTF-8/GBK text, Markdown, code, structured HTML-to-Markdown snapshots, `.docx`, `.pptx`, and `.xlsx`/`.xls`/`.ods` sheet summaries plus bounded sheet/range reading). Phase 2B adds CJK PDF extraction, scanned-PDF detection, page thumbnails, local OS OCR, and opt-in cached multimodal transcription.
- **Local-first, model-extensible hybrid RAG.** Reuse the **Agent Daemon**'s shared local embedding engine and SQLite FTS5 + RRF retrieval kernel inside a dedicated `knowledge.db`, tagging stored vectors by embedding model identity so alternate local or remote embedding models can be added later without interrupting lexical search.
- **Crash-safe Permanent Deletion with zero on-disk residue.** Deleting a **Bot** records durable deletion intent in the main database transaction, purges `knowledge.db` rows and FTS5 shadow tables under `secure_delete = ON` with rollback-journal semantics (no lingering WAL frames), deletes the **Bot**'s private Library asset directory, and leaves user-owned originals in the shared **Agent Workspace** untouched.

## User Stories

### Bot Drawer Library UI

1. As a **Bot** user, I want a **Library** tab inside a **Bot**'s drawer alongside Overview and Settings, so that I can browse all documents and media belonging to that **Bot** without scrolling through months of **Conversation** history.
2. As a **Bot** user, I want to switch between `All`, `Media`, and `Files` filter pills in the **Library** tab, so that I can quickly narrow down screenshots/images versus documents and saved web snapshots.
3. As a **Bot** user, I want a search box at the top of the **Library** tab that matches titles, filenames, captions, and indexed content in Chinese, English, and mixed text, so that I can find a specific filing, bank statement, or report in seconds — even before OCR finishes.
4. As a **Bot** user, I want **Library** items grouped by time (Today, Previous 7 Days, Older, rendered in the saved or host time zone) sorted newest-first by default, and ordered by relevance when an active search query is entered, so that browsing and searching both feel natural.
5. As a **Bot** user, I want each **Library** item to show a thumbnail (for images and rendered documents) or a clear file-type icon (for `.docx`, `.xlsx`, `.pdf`, Markdown, and web snapshots) alongside its readable title, so that I can recognize items at a glance.
6. As a **Bot** user, I want to click a **Library** item to preview or open it through the paired daemon connection (including when connected to a remote **Agent Daemon**), so that I can inspect the exact original file or snapshot safely.
7. As a **Bot** user, I want to upload or add a local file directly from the **Library** tab without sending a chat message, so that I can preload reference material for that **Bot**.
8. As a **Bot** user, I want to remove an individual item from the **Library** tab with clear feedback (and clean UI recovery if deletion fails), so that outdated or mistakenly added items stop appearing in the **Library** and in the **Bot**'s search results.
9. As a **Bot** user, I want to see an indexing/extraction status badge on items (such as indexing, ready, scanned/OCR needed, workspace link disconnected, or unsupported/failed), so that I know when a document is searchable or needs attention.
10. As a **Bot** user, I want every label, empty state, filter pill, time-group heading, status badge, and error message in the **Library** tab localized across all four **Display Languages**, so that the drawer matches the rest of the desktop app.
11. As a **Bot** user switching between **Bots** or switching paired **Agent Daemons**, I want the **Library** tab to cancel in-flight reads/downloads from the previous connection generation and never display items from another **Bot** or daemon.

### Ingestion Boundaries, Snapshots & Workspace Links

12. As a **Bot** user, I want files and images I send in a **Conversation** (including `.docx`, `.xlsx`, `.xls`, `.ods`, `.pptx`, `.pdf`, `.txt`, `.md`, code, and screenshots) uploaded through a unified binary transport and added automatically to that **Bot**'s **Library**, so that I never have to upload the same material twice.
13. As a **Bot** user, I want reports, filings, or charts that a **Bot** generates in the **Agent Workspace** and attaches to a reply to be captured as **Snapshots** in that **Bot**'s **Library** and indexed, even when plain text already exists on disk.
14. As a **Bot** user, I want temporary scripts, build artifacts, and live source code that a **Bot** edits in the **Agent Workspace** to stay out of the **Library** unless explicitly attached or saved, so that my **Library** stays clean and live code reads stay exact on disk.
15. As a **Bot** user, I want continuous auto-reindexing of a Workspace file to happen only when I explicitly authorize a **Workspace Link** (distinct from a one-time reply **Snapshot**), so that approving one attachment never silently grants permanent future reads of whatever later occupies that path.
16. As a **Bot** user, when a **Workspace Link**'s underlying file changes on disk (detected via `content_hash`), I want it to re-index atomically without stale chunks; and if the file is deleted, moved, turned into an unsafe symlink, its Workspace root changes, or I revoke access, I want re-indexing to stop immediately and mark the item disconnected.
17. As a **Bot** user, I want ordinary exploratory web browsing (`web_fetch`) to stay out of the **Library** by default, while web pages I ask the **Bot** to save are archived as structured Markdown snapshots preserving source URL, capture timestamp, and headings.

### Cross-Bot Provenance & Collaboration Boundary

18. As a **Bot** user, if I sent `xyz.doc` (or a PDF/screenshot) to **Bot** B weeks ago and later ask **Bot** A *"Did I send you `xyz.doc`?"*, I want **Bot** A to tell me it was not sent to **Bot** A, and instead identify that I sent it to **Bot** B on the exact date and summarize what **Bot** B and I did with it based on the associated conversation messages.
19. As a **Bot** user, even if I forget the filename and ask **Bot** A *"Which Bot helped me organize the shareholder resolution last month?"*, I want **Bot** A's cross-**Bot** **Recall** lookup to surface both the matching conversation context and the attached **Library** document titles, dates, and owning **Bot**.
20. As a **Bot** user, I want **Bot** A never to silently read **Bot** B's private **Library** document bodies directly; every **Bot**'s document reading stays strictly isolated to its own **Library** so the data boundary cleanly supports future **Bot**-to-**Bot** delegation (where **Bot** A asks **Bot** B to summarize **Bot** B's own file).

### Collaboration evidence admissibility

The Knowledge/Collaboration seam admits deterministic table-copy protection only from trusted physical-cell evidence. A trusted cell records the owning document revision, sheet or section, physical row and column, value, and a source span tied to the published chunk. The parser supplies this identity before chunk storage. Collaboration never reconstructs it from rendered answer evidence.

| Evidence supplied to collaboration | Status | Answer, recovery and report behavior |
|---|---|---|
| Parser-owned physical CSV cells with a document revision and chunk identity | Trusted | Physical cells can reject a complete table or body-column copy. Partial summaries remain eligible. Repeated values consume independent physical cells, and a compound cell remains one value. |
| Rendered Markdown tables, workbook sheet summaries and sample rows, Office table sections, clipped or rechunked continuations, and chunks written before this evidence contract | Unverifiable | A cited answer is refused with the existing `Failed` collaboration outcome during answer acceptance. Pending-delivery recovery rechecks the same evidence and stops with `Failed`. Report publication repeats the check and refuses publication. |
| Plain prose passages without structured-table evidence | Verifiable for this check | Ordinary non-table summaries continue through the existing citation, revision and authorization checks. |

When a trusted source does not provide a reliable header role, the validator does not infer one from text, column names, value shape, or samples. It checks the complete physical table and a conservative view with the first physical row removed. This preserves headerless first records as evidence while still protecting a complete body-column copy when the first row is an explicit header. No physical cell is relabeled or discarded in storage.

The current implementation persists `document_cells` in `knowledge.db` at schema version 5. The CSV parser is the trusted structured producer. Spreadsheet summary extraction, rendered Markdown tables and Office table extraction retain their content for Library use while remaining unverifiable in collaboration. Existing chunks are marked unverifiable during the schema advance because they lack cell identity. The authoritative validation path is `crates/daemon-core/src/store/collaboration/answer.rs`, `content.rs`, `attempts.rs`, and `knowledge/evidence.rs`. Validation entry points are the real collaboration tests in `crates/daemon-core/src/store/collaboration/tests/answer.rs` and parser tests under `crates/daemon-core/src/store/knowledge/tests/`.

### Document Parsing, Spreadsheets, PDFs & Scans

21. As a **Bot** user, I want `.docx` and `.pptx` documents normalized to Markdown preserving headings, paragraphs, lists, tables, footnotes, and slide notes while rejecting zip bombs and oversized archives.
22. As a **Bot** user, I want `.xlsx`, `.xls`, and `.ods` workbooks indexed with sheet-level structural summaries (sheet names, column headers, row counts, sample rows) for discovery, AND readable by the **Bot** through a bounded structured sheet/range read interface so the **Bot** can inspect exact cells and rows even for uploaded workbooks stored outside the **Agent Workspace**.
23. As a **Bot** user, I want non-UTF-8 plain-text files (such as GBK/GB18030 Chinese exports or logs) decoded cleanly instead of rejected or garbled.
24. As a **Bot** user, I want text-layer PDFs (including Chinese, Japanese, and English documents) extracted with accurate reading order and page numbers so retrieved snippets cite exact pages.
25. As a **Bot** user, I want scanned or image-only PDFs automatically detected rather than silently indexed as empty, and mixed PDFs tracked with per-page extraction methods.
26. As a **Bot** user, I want uploaded screenshots and scanned receipts indexed immediately via metadata (filename and chat caption) plus fast, free local OS OCR where the daemon host supports it, with zero extra token cost.
27. As a **Bot** user, I want an explicit opt-in / on-demand multimodal transcription action for stamped, skewed, or complex scans (such as sealed bank statements), respecting explicit confirmation and page/cost caps, and caching the structured Markdown and descriptive title so future searches cost zero repeat tokens.
28. As a **Bot** user, I want every multimodal-transcribed snippet clearly tagged with its extraction method so the **Bot** knows to double-check critical figures visually when accuracy matters.

### Agentic RAG Retrieval & Model Extensibility

29. As a **Bot**, I want an on-demand **Library** search tool combining lexical BM25 and dense vector similarity via RRF (defaulting to `current_bot`, with `source_bot` returning provenance metadata only), so that I retrieve relevant context only when needed.
30. As a **Bot**, I want **Library** search to degrade gracefully to lexical-only FTS5 search whenever the local embedding model is loading, unavailable, or backfilling a new embedding model.
31. As a **Bot**, I want a **Library** read tool (`current_bot` only) that expands a search hit by document ID and chunk/section range — or reads a bounded sheet/row range for spreadsheets — before answering.
32. As a **Bot**, I want a **Library** save tool to archive an approved **Agent Workspace** file (as a **Snapshot**, or as a **Workspace Link** when explicitly authorized) or a structured web page snapshot into my **Library**.
33. As a **Bot** user, I want the **Library** to run locally out of the box using the existing bundled embedding engine while keeping storage model-tagged so alternate local embedding models or remote embedding providers can be added later without losing documents or mixing incompatible vector spaces.

### Lifecycle, Multi-Desktop Sync & Permanent Deletion

34. As a **Bot** user paired to the same **Agent Daemon** from multiple desktops, I want **Library** additions, indexing completions, and deletions to converge reliably across all desktops — including after one desktop was offline and reconnects.
35. As a **Bot** user, removing a single item from the **Library** tab must remove its search index and hide it from the **Library** permanently (never resurrected on restart), while keeping raw attachments still referenced by historical chat messages readable in the **Conversation Timeline**.
36. As a **Bot** user, when I trigger **Permanent Deletion** on a **Bot**, I want that **Bot**'s **Library** rows, chunks, FTS5 shadow terms, embeddings, and private uploaded files/thumbnails permanently wiped from disk — even if the daemon crashes midway and restarts — while leaving user-owned original files in the shared **Agent Workspace** untouched.

37. As a user, I can ask an ordinary question about a past document, see which version supports each material conclusion, and open the cited page or cells. If two versions disagree, I can see the conflict before acting.
38. As a user, I can approve the exact pages and maximum spend for visual transcription, stop work and resume without paying again for completed pages.
39. As a user, I can distinguish removal of access from completed disk cleanup and retry outstanding cleanup without restarting the Daemon.

## Implementation Decisions

### Clean-Break Compatibility & Protocol Policy

- **No legacy data or cross-version compatibility shims.** Per explicit owner decision, Phase 2 does not carry legacy migration bridges from earlier development schemas or dual-protocol fallback paths for older desktop clients.
- **Database version enforcement.** Both `metheus.sqlite3` and `knowledge.db` carry explicit `application_id` markers and `user_version` headers. Unrecognized or older incompatible development databases are refused cleanly at startup without modifying or deleting user files (matching the project's existing refusal guarantee).
- **Protocol version bump.** Bump the daemon/desktop minimum protocol version (per ADR 0029) when the binary upload transport and **Bot Library** APIs land so paired clients and daemons speak one uniform contract without legacy attachment-type downgrade branches.
- **Tauri IPC proxy discipline.** All **Library** HTTP calls, streaming binary uploads, previews, and thumbnail/file downloads route through the native Tauri IPC proxy (per ADR 0027), keeping the WebView off direct daemon networking. Files hosted on a remote **Agent Daemon** are always fetched through proxied daemon endpoints and never opened as local desktop paths.

### Dual-Database Persistence, Backup & Crash-Safe Permanent Deletion

- **Dedicated `knowledge.db` with rollback journal mode.** Store **Bot Library** metadata, document-message links, extracted chunks, metadata/chunk FTS5 tables, and model-tagged embeddings in a dedicated SQLite database inside **Daemon Home**, configured with `secure_delete = ON`, `foreign_keys = ON`, `synchronous = FULL`, busy timeout, and **rollback journal mode (`DELETE`, not WAL)**. Using rollback journal mode ensures that once a deletion transaction commits, no residual WAL frames retain deleted terms on disk.
- **Independent upgrade & backup lifecycle.** `knowledge.db` uses its own schema migration runner and its own fixed pre-upgrade backup path separate from `metheus.sqlite3`'s pre-upgrade backup, with owner-only file permissions, rollback on failed migration, and automatic discard once the daemon serves its local API. Startup refuses to serve if either database fails migration or is too new, preserving both pre-upgrade backups intact until a clean start succeeds.
- **Per-Bot private asset directory.** Store private uploaded binaries, web snapshots, and generated thumbnails in an owner-only per-**Bot** subdirectory under **Daemon Home** (never storing multi-megabyte PDFs/Office binaries as SQLite BLOBs).
- **Cross-database Permanent Deletion protocol (owned solely by Ticket 2A-1a).**
  - Add a `pending_library_deletions` table to the main daemon database schema.
  - Deleting a **Bot** records `pending_library_deletions(bot_id)` inside the **exact same transaction** that deletes the **Bot** and its messages (mirroring `pending_profile_deletions`).
  - While a `bot_id` is in `pending_library_deletions`, all **Library** reads, uploads, searches, and background indexing/OCR/VLM commits for that **Bot** are rejected, and in-flight jobs for that **Bot** are cancelled.
  - The deletion worker then executes a single `knowledge.db` transaction deleting all `documents` (cascading chunks, embeddings, message links, and tombstones) and FTS5 entries for that **Bot** followed by FTS5 `rebuild` on both metadata and chunk FTS tables, deletes the **Bot**'s private Library asset directory on disk, and only after both succeed removes the `pending_library_deletions` marker.
  - On daemon startup, any surviving rows in `pending_library_deletions` are replayed idempotently to completion. Startup **never** deletes Library rows or asset directories solely because a **Bot** is absent from a fresh main database.
  - Scope of the zero-residue guarantee: covers all app-managed database files, sidecars, temporary upgrade backups (once discarded at clean start), and private asset directories; explicitly excludes OS/SSD physical wear-leveling and user-created external backups.

#### User-visible cleanup (#607 follow-up)

The main commit removes the **Bot** from all desktops and prevents access immediately. A failure before commit leaves the **Bot** available and reports that deletion failed. After commit, the Daemon owns completion, even if the initiating desktop disconnects. Finish runtime teardown regardless of the Library cleanup outcome.

| State after commit | Evidence and user action |
|---|---|
| Cleaning up | The Daemon is processing marked work or has scheduled a bounded retry. Show that access has ended and local data may remain. |
| Cleanup failed | Retries were exhausted or manual intervention is needed. Show a safe explanation and a retry action on paired desktops, including after reconnect. |
| Complete | The Library and browser profile markers have both cleared. Only now report permanent deletion complete. |

Use the existing deletion markers as the durable authority. Retry only marked work with backoff, serialize attempts per Bot and keep startup recovery. Manual retry is idempotent. Never recreate a deleted Bot, retain its name or paths in a cleanup log, or infer permission to delete an unknown directory. Preserve the original DELETE caller contract. Surface outstanding work through the paired Daemon and native proxy even after the Bot leaves the drawer. Localize all states and actions in all four languages. Cover each marker independently, pre-commit failure, concurrent retries, lost responses, restart and a second paired desktop in `store/deletion_tests.rs`, `conversation/deletion.rs` and desktop tests around `AgentDesktop.tsx`.

### Attachment & Library Ownership Model

- **Orthogonal modeling of origin vs. storage mode.** Separate why an item exists (`origin`: `chat_upload` | `library_upload` | `bot_reply` | `workspace_snapshot` | `workspace_link` | `web_snapshot`) from how its bytes are stored (`storage_mode`: `private_asset` | `workspace_link`). Reserve `bot_reply` for snapshots attached to a published **Bot** reply and `workspace_snapshot` for standalone one-time snapshots saved via `library_save`.
- **Many-to-many message linkage.** Replace the single nullable `source_message_id` concept with a `document_messages(document_id, message_id, attached_at)` join table so one uploaded asset referenced by multiple messages keeps every message association, while direct `library_upload` items need no synthetic message row.
- **Ownership & deletion matrix:**

| Action | Behavior |
| --- | --- |
| User sends file/image in **Conversation** | Stored as Bot-private asset via unified binary upload; linked in `document_messages`; appears in that **Bot**'s **Library** and queues async indexing. |
| Multiple messages in same **Bot** reference same attachment | Reuses the existing asset identity and adds a row to `document_messages`. |
| Different **Bots** upload identical file bytes | Stored as independent per-**Bot** private assets so authorization and deletion stay strictly independent. |
| User uploads directly in **Library** tab | Stored as Bot-private asset (`origin = library_upload`), no chat message created. |
| **Bot** attaches a Workspace file in a reply | Captured as an immutable **Snapshot** (`storage_mode = private_asset`, `origin = bot_reply`) using the approved bytes at reply time. |
| User removes a single item from **Library** tab | Sets `removed_from_library = 1` (persistent tombstone preventing resurrection on restart or re-index) and immediately deletes its chunks, FTS rows, and embeddings. If still referenced by `document_messages`, raw bytes remain readable in the **Conversation Timeline**; otherwise the private asset and thumbnail are deleted immediately. |
| Message submission fails after upload | Unreferenced staged upload assets expire and are swept by temp-asset cleanup on failure and startup. |
| **Permanent Deletion** of a **Bot** | Destroys all `documents`, tombstones, `document_messages`, chunks, FTS rows, embeddings, and private files/thumbnails for that **Bot**; never deletes user-owned originals in the shared **Agent Workspace**. |

- **Unified availability resolution.** Chat attachment download/availability checks resolve both inline small-attachment storage (if retained) and Daemon-managed private assets by stable asset ID so disk-backed files never spuriously return HTTP 410.

Explicitly adding a removed item creates a new entry. Keep its old tombstone so historical messages, reindexing or model changes cannot resurrect it. Within one Bot, retain private bytes while a live reference needs them. Across Bots, keep independent copies, vectors, OCR results and transcription caches even for identical content.

### Workspace Link Authorization Boundary

- **Snapshot by default; explicit opt-in for Workspace Links.** Ordinary **Bot** reply deliverables never create auto-reindexing links. A **Workspace Link** is created only when explicitly authorized as a linked document, persisting workspace root identity, canonicalized relative path, authorization timestamp, and revocation flag.
- **Safe file access on every re-index and read.** Every re-index check, preview, and read of a **Workspace Link** opens the file through the existing safe workspace path boundary (rejecting path traversal and symlinks along any ancestor). If the file disappears, moves, becomes an unsafe symlink, the workspace root changes, or authorization is revoked, the daemon stops re-indexing immediately, marks `source_status = disconnected`, and retains only clear status metadata until the user reconnects or removes the item.

### Unified Binary Upload & Model Prompt Budgeting

- **Single end-to-end binary upload contract.** Replace the fragmented 64 KiB / 1 MiB / 2 MiB JSON-base64 limits with a unified streaming/multipart binary upload endpoint shared by **Conversation** composer uploads and **Library** tab uploads, enforced consistently across Desktop UI, Tauri native IPC proxy, and Agent Daemon.
- **Bounded limits & safety.** Enforce explicit per-file size caps (e.g., 25 MiB per document/PDF, 10 MiB per image, 512 MiB default per-**Bot** Library quota, configurable), strict magic-byte sniffing, archive entry-count / uncompressed-size limits against zip bombs, request cancellation, and idempotent retry keys.
- **Inline vs. indexed prompt handling.** Small plain-text files and images keep inline model visibility in the originating turn as today; large or binary documents (`.docx`, `.xlsx`, `.pdf`, large text) pass compact metadata + indexing status + bounded excerpt into the turn and rely on `library_search` / `library_read` for deep inspection.

### Versioned Indexing State Machine, Metadata Search & Model Extensibility

- **Monotonic document revisions & conditional commits.** Every document row carries a monotonic `document_revision` incremented on content updates or manual re-extract requests, plus orthogonal status columns (`source_status`, `parse_status`, `ocr_status`, `embed_status`). Every background parser, OCR, VLM, and embedding worker binds its job to `(bot_id, document_id, document_revision, parser_version)` and commits conditionally only if the **Bot** is not pending deletion, the document is not removed from the Library, and `document_revision` still matches.
- **Immediate metadata searchability.** Maintain a `documents_fts` metadata index covering `title`, filename, user caption, and `source_uri` (using the shared CJK bigram + ASCII code tokenizer) alongside `document_chunks_fts`. Items in `pending`, `needs_ocr`, or `failed` states remain immediately searchable by name, caption, and date before text extraction completes.
- **Model-tagged embeddings & clean model switching.**
  - `chunk_embeddings` is keyed by `(chunk_id, model_id)` where `model_id` uniquely identifies model + preprocessing + dimensions (e.g., `multilingual-e5-small-xenova-int8-v1:384`).
  - Keep embedding generation behind a model-tagged `EmbeddingProvider` seam (`model_id`, `dimensions`, `max_tokens`, `embed_passage`, `embed_query`), backed first by the shared local `Embedder` instance (reusing Phase 1 without loading a second ONNX copy).
  - Never mix vectors from different `model_id` spaces in one ranking. If a future model has a smaller token ceiling or `chunker_version` changes, re-chunking increments `document_revision` cleanly; during backfill or model unavailability, search degrades cleanly to `mode: "lexical_only"`.
  - Background document embedding yields the shared inference lock between small batches so interactive **Recall** and `library_search` queries stay responsive.

### Tiered Format Support Matrix & Extraction Pipelines

| Format Group | Phase | Upload & Open Original | Text / Metadata Extraction | Indexing Strategy |
| --- | :---: | :---: | --- | --- |
| Plain text, Markdown, JSON, YAML, CSV, source code (UTF-8 & GBK/GB18030) | 2A | Yes | Encoding-detected text → Markdown IR | Structure-aware chunks (~300–400 tokens, ~50 overlap) |
| Saved web snapshots (HTML / XHTML) | 2A | Yes | Capture structured HTML→Markdown during `web_fetch` (before flattening/truncation) or via approved re-fetch | Heading/paragraph/table Markdown chunks + URL & capture timestamp |
| Word (`.docx`) & PowerPoint (`.pptx`) | 2A | Yes | Pure-Rust streaming ZIP + XML (headings, lists, tables, footnotes, slide notes; zip-bomb guarded) | Section/slide-aware Markdown chunks |
| Spreadsheets (`.xlsx`, `.xls`, `.ods`) | 2A | Yes | Pure-Rust spreadsheet reader | Sheet-level structural summaries for discovery + bounded structured sheet/range read in `library_read` |
| Images (`.png`, `.jpg`, `.webp`, `.gif`) | 2A (metadata) / 2B (OCR+VLM) | Yes + thumbnail | 2A: filename + caption; 2B: local OS OCR on macOS/Windows + opt-in cached VLM transcription | `documents_fts` immediately; OCR/VLM Markdown chunks in 2B |
| PDF (`.pdf`) — text layer & scanned | 2A (upload/open/metadata) / 2B (full parsing) | Yes in 2A (stored, openable, searchable by title/metadata with status `unsupported_pending`; automatically re-indexed in 2B without re-uploading) | 2B: benchmark pure-Rust CJK PDF parser (`pdf_oxide`) against CJK accuracy/reading-order/speed criteria; fall back to `pdfium-render` if CJK accuracy or page thumbnail rendering requires it; auto-detect scanned pages (`< 30` printable chars + embedded image) | Per-page chunks with exact page numbers and per-page `extraction_method` (`parser` \| `os_ocr` \| `vlm`) |

- **VLM transcription guardrails (Phase 2B).** Never silently send private documents to a remote vision model during background ingest. Trigger VLM transcription only on explicit user action in the UI or explicit user request in chat (with per-document page caps, cancel support, and clear indication that content will be sent to the active multimodal provider). Cache the generated Markdown and descriptive title keyed by `(content_hash, vlm_model_id, prompt_version)` scoped to that **Bot**'s deletion boundary, and tag each resulting page/chunk with `extraction_method = "vlm"`.
- **Platform-aware OS OCR.** Detect OS OCR capability on the **Agent Daemon** host (macOS Apple Vision with explicit `zh-Hans`/`zh-Hant`/`en-US` profiles; Windows native OCR; headless Linux reports OS OCR unavailable and keeps metadata search + opt-in VLM available).

#### Page selection, consent and recovery (#635 and #636)

- Ingest performs local extraction, available OS OCR and local embedding only. Uploading never buys a remote summary, title, transcription or other model call. Local OCR unavailability leaves explicit visual transcription available where supported.
- #635 owns the Daemon policy, page ledger, chat action and cost enforcement. #636 presents the same action from the Library menu and current page preview. A chat request can open the action. One explicit approval covers the displayed file revision, provider, model, selected pages and maximum budget. Make whole-file selection explicit and show totals before approval. A change to provider, model, source revision, scope or increased spend requires fresh approval. Explain which images leave the host. Show a reliable cost estimate when available, otherwise the model, page count and enforced token budget. Do not start when the configured cap cannot be enforced.
- Default to the current page in preview or the first three pages elsewhere, clipped to the file. Limit each batch to five pages, each approval to 20 pages and each document to 100 pages by default (configurable). Run one VLM request at a time. A larger document requires separately approved ranges within the document cap. Never split a large selection silently into new authorizations.
- Track completed physical pages inside each Bot's existing `(content_hash, vlm_model_id, prompt_version)` cache entry. Deduplicate overlapping concurrent requests across desktops. After pages 1–5 succeed, selecting 3–8 sends only 6–8. Retain completed results on model switch. Reprocess with another model only on explicit request. Check authorization and revision before dispatch and publication. A cache hit grants no access by itself.
- Stop dispatch on cancellation, attempt to abort the active request and retain committed pages. Expose partial coverage and retry only missing or failed pages. Never automatically replay an uncertain paid dispatch. Publish completed text, title, extraction provenance and search updates consistently. Test partial overlap, in-flight cancellation, reconnect, changed file, budget exhaustion, model change and same-content isolation with a counting fake provider. Critical figures from visual transcription require visual verification or an explicit uncertainty warning.

### Agent Tools & Cross-Bot Provenance Contract

- **Deferred native tools (root Bot Agents only, registered in Tool Discovery with Chinese/English aliases):**
  - `library_search`: accepts `query`, optional `kind` (`all` | `media` | `files`), and `scope` (`current_bot` default | `source_bot`).
    - Under `current_bot`: returns hybrid BM25 + vector RRF hits (`document_id`, `chunk_index`, `title`, `kind`, `section_path`, `source_uri`, `created_at`, `updated_at`, `extraction_method`, bounded snippet, `mode`, optional `note`).
    - Under `source_bot`: **provenance metadata only** — returns `bot_id`, `bot_name`, `document_id`, `title`, `kind`, `created_at`, `source_message_ids`, and a short provenance locator (matched title or section heading, **never full document body chunks**), strictly for answering which **Bot** received/holds a document and when.
  - `library_read`: strictly **`current_bot` only** (rejects cross-**Bot** document IDs). Reads full chunk + surrounding chunks by `document_id` + `chunk_index` (or full short document), and supports optional `sheet` + `row_start`/`row_limit` for spreadsheets stored as Bot-private assets.
  - `library_save`: explicitly saves an approved **Agent Workspace** file (as a **Snapshot**, or as a **Workspace Link** only when explicitly authorized) or a structured web snapshot into the calling **Bot**'s **Library**.
- **Bidirectional linkage with Recall.**
  - Extend **Recall** `Hit` and `ContextMessage` payloads with optional lightweight attachment metadata (`attachments: [{id, title, kind}]`) for messages linked to attachments/Library items, where `id` is the stable Library `document_id` (underlying private file asset IDs stay managed internally; never guess linkage by filename or hash).
  - Together, `library_search(scope: "source_bot")` → `source_message_ids` → `recall(message_id, scope: "source_bot", context_window: 2)` and `recall(query, scope: "source_bot")` → `attachments` let **Bot** A accurately answer both *"Did I send you `xyz.doc`?"* and *"Which Bot handled that filing last month?"* while preserving strict read isolation of **Bot** B's files.
  - Tool guidance instructs **Bot** A never to claim ownership of a `source_bot` file or attempt to summarize its unread contents; until **Bot**-to-**Bot** delegation ships, **Bot** A names the owning **Bot**, date, and past conversation context and directs the user to that **Bot**.

#### Retrieval and citations (#622, #623, #624 and #621)

- #622 owns tool guidance and current-Bot evidence. Use **Recall** for earlier conversation, Library search and bounded reads for document questions, both for past work involving a file, and a direct bounded read for a specified new attachment. Let the Agent initiate these steps without requiring users to mention search. Ordinary greetings and unrelated drafting need no retrieval. Defer automatic per-turn hints until evaluations demonstrate missed retrieval. Never automatically inject document bodies.
- Prefer the user's explicit file, then evidence of effective date or version. Upload time is supporting evidence only. Cite conflicting values with both sources and ask which applies when the conflict affects the answer. Distinguish historical claims from statements verified against the file.
- Attach a clickable citation to each material Library-backed claim. Bind the citation to the owning Bot, stable document ID, revision and the narrowest useful locator (section, physical page, slide, sheet and cell range). #622 owns the citation contract, generated types and evidence attached to the reply. Integrate the citation portion of #621 after #622. #621 owns rendering citations and opening those targets through the authorized native preview. Recheck ownership and revision on open. Identify unavailable or changed sources instead of presenting a different revision as evidence. Never give the model a local path or a reusable download credential.
- #623 owns message-to-document links. Use the linked message timestamp for “when did I send it?” and distinguish repeated sends from the Library creation date. #624 owns cross-Bot attribution. A source-only link leads the user to the owning Bot and permitted conversation context. It cannot expand into a cross-Bot body read.
- Test current-file lookup versus unrelated drafting, an older effective version uploaded last, conflicting figures, a stale citation and a repeated attachment. Keep live model judgment separate from offline routing and evidence checks.

### Multi-Desktop Sync & Bot Drawer Library UI

- **Monotonic Library revision & invalidation events.** Maintain a per-**Bot** monotonic `library_revision` in `knowledge.db`. Every committed Library mutation (add, index ready, rename/title update, single-item remove, Bot deletion) notifies the daemon's live event stream with `{bot_id, library_revision}`.
- **Authoritative refetch on reconnect/gaps.** Because the live event stream starts at subscription time without replaying offline history, the desktop client fetches the authoritative Library list when opening the **Library** tab, on SSE `caught_up` reconnect, and whenever an observed `library_revision` skips a version. All queries, pagination cursors, thumbnail loads, uploads, and delete mutations bind strictly to `(ConnectionScope, botId)` and drop stale-generation responses.
- **Bot Drawer UI behavior.** Extend the drawer tab state to `overview | library | settings`. In the **Library** tab:
  - Search input (debounced; when empty, show time-grouped list `Today`, `Previous 7 Days`, `Older` sorted newest-first by `created_at`; when nonempty, show relevance-ordered results with document-level deduplication).
  - Filter pills: `All`, `Media`, `Files`.
  - Item row: thumbnail or file-type icon, readable title, timestamp/status badge, click-to-preview/open, remove action with error recovery, and an Upload/Add button.
  - Complete localization across all four **Display Languages** (English, Simplified Chinese, Traditional Chinese, Japanese).

### Delivery & Acyclic Ticket Ownership

| Ticket | Sole owner of | Depends on |
| --- | --- | --- |
| **2A-1a: Dual-DB Lifecycle & Deletion Protocol** | `knowledge.db` schema/migrations, rollback-journal + `secure_delete` config, independent pre-upgrade backup/recovery, per-**Bot** private asset dir, main-DB `pending_library_deletions` + crash-safe `delete_bot` coordinator, and disk-level zero-residue deletion tests | Phase 1 (PR #582) |
| **2A-1b: Knowledge Index, Metadata Search & Versioned Jobs** | `KnowledgeIndex` trait, `EmbeddingProvider` seam (model-tagged `chunk_embeddings`), `documents_fts` + `document_chunks_fts` hybrid RRF & lexical-only fallback, `document_revision` state machine with conditional commits, and deterministic fake-embedder + concurrency race tests | 2A-1a |
| **2A-2: Tier 1 Parsers, Markdown IR & Chunker** | Unified Markdown normalizer, structure-aware chunker, UTF-8/GBK text, structured HTML→Markdown snapshot extractor, `.docx`/`.pptx` streaming OOXML parser (zip-bomb guards), `.xlsx`/`.xls`/`.ods` summary + bounded sheet reader, and static parser fixture suite | 2A-1a |
| **2A-3a: Unified Binary Upload, Protocol Bump & Tauri IPC** | Clean-break minimum protocol version bump, unified streaming/multipart binary upload & download endpoints, stable attachment-to-Library ID mapping, temp-asset cleanup on failed sends, Tauri IPC proxy binary allowlist & `ConnectionScope` cancellation, and generated TypeScript bindings | 2A-1a |
| **2A-3b: Agent Tools, Recall Linkage & Workspace Link Auth** | Deferred `library_search` (`current_bot` + `source_bot` provenance-only), `library_read` (`current_bot`-only + spreadsheet range), `library_save`, **Recall** attachment metadata linkage, **Conversation** upload/reply-Snapshot routing, explicit **Workspace Link** authorization & safe-path re-index, and daemon integration + product-eval contrast tests | 2A-1b, 2A-2, 2A-3a |
| **2A-4: Library Browse/Manage API, Sync & Bot Drawer UI** | Paired HTTP list/filter/search/upload/preview/delete endpoints, per-**Bot** `library_revision` invalidation events + reconnect refetch, Bot Drawer `Library` tab UI (`Search`, `All \| Media \| Files`, time groups, status badges, preview/upload/remove), 4-language i18n, and Bun UI + multi-desktop sync tests | 2A-1b, 2A-3a, 2A-3b |
| **2B-1: PDF Parsing, Scan Detection & Thumbnails** | CJK PDF parser benchmark & selection (`pdf_oxide` vs `pdfium-render` against quantitative accuracy/reading-order/latency criteria), per-page extraction metadata, scanned-PDF detection, page thumbnail generation, and PDF fixture suite | 2A-2, 2A-3a |
| **2B-2: Two-Stage OS OCR & Cached VLM Transcription** | Platform-aware OS OCR extractor seam (macOS/Windows, graceful skip on Linux), opt-in/on-demand VLM transcription & title generation with cost/page caps, `(content_hash, vlm_model_id, prompt_version)` caching scoped to Bot deletion and tagged `extraction_method = "vlm"`, UI trigger, and end-to-end scan retrieval tests | 2B-1, 2A-4 |

## Testing Decisions

Good tests assert only external, observable behavior (HTTP responses, **Agent** tool outputs, rendered desktop states, and on-disk deletion invariants) rather than private helper internals. Extend the existing three highest-level seams rather than inventing parallel harnesses:

1. **Agent Daemon integration seam (primary backend seam).**
   - Extend the existing real-daemon + real-SQLite + scripted-provider integration suites (prior art: conversation, attachment, host-tool, and **Recall** integration tests).
   - Provide a deterministic fake `EmbeddingProvider` so default offline CI verifies hybrid RRF ranking, lexical-only fallback, embedding dimension/model switches, and async backfill; keep `#[ignore]` real-ONNX bilingual tests guarded by `METHEUS_AGENT_RECALL_TEST_MODEL_DIR`.
   - Cover:
     - **Ingestion & ownership:** chat upload, direct Library upload, multi-message attachment reuse, cross-**Bot** independent copies, single-item Library removal (tombstone stays removed after restart while chat attachment stays readable), upload retry / failed-message temp cleanup, and Workspace scratch files staying unindexed.
     - **Cross-Bot provenance:** **Bot** A answering *"Did I send you `xyz.doc`?"* via `library_search(scope: "source_bot")` + `recall(message_id, scope: "source_bot")` and answering topic queries via `recall` attachment metadata; verify `library_read` strictly rejects cross-**Bot** document IDs.
     - **Workspace Link security:** Snapshot vs. authorized Workspace Link, `content_hash` re-indexing on edit, symlink replacement / root change / revocation stopping re-index immediately.
     - **Background races:** late OCR/embedding from an older `document_revision` cannot overwrite a newer revision or resurrect a deleted item/Bot; interactive queries complete while background indexing is active.
     - **Product behavior evaluations:** add offline product-eval contrast cases verifying tool selection, source-Bot attribution, and `extraction_method = "vlm"` verification behavior, explicitly reporting live-model judgment as unmeasured.
2. **Persistence, crash-recovery, upgrade & deterministic parser seam.**
   - Extend existing disk-level permanent-deletion byte scans (prior art: store deletion tests) to verify **while the database connection remains open** that after `delete_bot`, zero bytes of private document text, FTS5 tokens, embedding BLOB markers, thumbnails, or private files survive anywhere in `knowledge.db`, its sidecars, or the **Bot**'s Library directory — while user-owned shared **Agent Workspace** originals and other **Bots**' data remain intact.
   - Test crash-recovery checkpoints: crash after main-DB commit before `knowledge.db` cleanup, crash after `knowledge.db` cleanup before asset directory removal, repeated startup recovery, and preservation of unknown directories on a fresh database.
   - Test independent `knowledge.db` schema upgrade, failed migration rollback, backup non-overwrite, and refusal of too-new/unrecognized markers.
   - Test Tier 1 & Tier 2 parsers with compact static fixtures (UTF-8/GBK, Markdown, HTML→Markdown, `.docx` headings/tables, `.xlsx` summaries + sheet ranges, zip-bomb rejection, CJK text-layer vs. scanned PDFs) and injected OCR/VLM extractor doubles.
3. **Desktop UI, Tauri IPC proxy & multi-desktop sync seam.**
   - Extend existing Tauri daemon-proxy tests for binary upload/download caps, cancellation, remote-daemon proxying, and protocol-version gating.
   - Extend existing Bun desktop UI and localization suites (prior art: conversation sync, daemon IPC, message-send retry, and multi-language tests) for the **Bot** drawer **Library** tab: tab switching, `Search`, `All | Media | Files`, time grouping, status badges, preview/upload/remove failure recovery, multi-desktop offline deletion + `caught_up` reconnect refetch, `ConnectionScope + botId` stale-response dropping, and all four **Display Languages**.
   - Lock all HTTP/IPC contract shapes with the existing generated TypeScript snapshot tests.

## Out of Scope

- [**Bot Collaboration**](bot-collaboration.md) is Phase 3. Phase 2 establishes the per-Bot read isolation and `source_bot` discovery it relies on. #583 does not send collaboration requests.
- Cross-**Bot** or **Space**-level shared Libraries (each **Library** is owned by one **Bot** in this Spec).
- Backward compatibility with older desktop/daemon protocol versions or legacy pre-Phase-2 development databases.
- Automatic full-**Agent Workspace** filesystem crawling or code-repository vector indexing.
- In-app document editing or collaborative annotation inside the **Library** preview.
- Remote embedding provider settings UI and API-key management (the `EmbeddingProvider` seam and model-tagged `chunk_embeddings` schema are built now; exposing provider controls in **Desktop Settings** is a follow-up spec).
- Replacing SQLite with LanceDB or another external vector database before single-**Bot** scale warrants it.
- Audio/video transcription or multi-frame video indexing.

## Further Notes

- Phase 1 (shared `Embedder`, SQLite FTS5 hybrid **Recall**, CJK identifier fix, lexical fallback, context expansion, and bilingual evaluation) is implemented in PR #582 (`t3/metheus-vectorization-rag-relation`) and provides the foundation for all tickets above.
- Update `GLOSSARY.md` alongside Ticket 2A-1a to formalize **Bot Library**, **Library Snapshot**, and **Workspace Link** so all code, UI labels across all four **Display Languages**, and follow-up specs share one exact vocabulary.
