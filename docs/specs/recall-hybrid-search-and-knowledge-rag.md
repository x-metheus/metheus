# Spec: Recall hybrid retrieval and Knowledge Base RAG architecture

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0042](../agents/adr/0042-keep-derived-memory-as-long-as-its-source.md) · [ADR 0043](../agents/adr/0043-share-local-embedding-and-isolate-knowledge-rag.md) · [Memory currency and deletion](memory-currency-and-deletion.md)

## Problem Statement

**Recall** currently relies on a local 135 MB ONNX embedding model (`multilingual-e5-small`) plus a narrow `identifiers()` heuristic, with no lexical search engine and no bilingual evaluation suite. In real multilingual usage this fails in several concrete ways:

1. **Broken CJK-adjacent identifier matching.** `identifiers()` splits on `!char::is_alphanumeric()`, which treats Chinese and Japanese characters as alphanumeric. `查一下订单LP-832-A的进度` collapses into one token instead of extracting `LP-832-A`, breaking exact matching in `current_bot` and causing `source_bot` queries like `上周3个方案` to return empty results.
2. **Brittle ranking and uncalibrated `0.8` cutoff.** Pure numbers like `2025` override semantic relevance, while non-numeric names and error identifiers receive zero lexical boost. In `source_bot` lookups, `SOURCE_MIN_SIMILARITY = 0.8` both drops valid cross-lingual hits (`0.746`–`0.798`) and admits unrelated queries (`0.835`–`0.854`).
3. **No degradation without the local model.** When the embedding model is loading, missing, or disabled, `recall` fails completely even though the daemon already holds the full message text.
4. **No surrounding context.** Hits return a single <=480-byte passage with no way for a **Bot** to expand the full message or read the immediately adjacent user question / assistant answer.
5. **No shared foundation for Knowledge Base RAG.** Metheus will index mutable user-uploaded files, fetched web pages, and Agent-generated workspace documents. Keeping model lifecycle private to `Recall` and mixing mutable documents into `recall_vectors` would duplicate model memory and violate **Bot** **Permanent Deletion** guarantees.

## Solution

Deliver the retrieval architecture in two phases sharing one local `Embedder` and one SQLite hybrid retrieval kernel (`FTS5` BM25 + dense vector similarity fused with Reciprocal Rank Fusion):

### Phase 1 — Shared Embedder & Recall Hybrid Retrieval (implemented now)

- **Shared `Embedder` service.** Extract the pinned FastEmbed / ONNX Runtime encoder from `recall.rs` into `metheus_daemon_core::embedder`. Keep bounded ONNX threads, serialized inference, and SHA-256 asset verification intact while exposing clean `embed_passage` / `embed_query` / `availability` APIs for both **Recall** and the future **Knowledge Base**.
- **CJK-aware lexical indexing in SQLite FTS5.** Add schema migration v2 (`recall_fts`) storing normalized lexical tokens (ASCII words, structured alphanumeric codes, CJK bigrams, and single-CJK fallback for 1-character queries). Backfill `recall_fts` fast without needing the ML model, and purge + rebuild `recall_fts` during `delete_bot` so SQLite `secure_delete` leaves zero deleted text on disk.
- **Fixed code/identifier extraction.** Extract ASCII alphanumeric codes containing both an ASCII letter and an ASCII digit (`LP-832-A`, `GDN-417-Q`, `A17`, `v2.1`) bounded by non-ASCII-identifier characters, so CJK text adjacent to an order code never fuses into the token and plain numbers like `2025` or `3` never hijack ranking.
- **Hybrid RRF ranking & graceful lexical fallback.**
  - When `Embedder` is `Ready`, combine lexical BM25 rank, vector similarity rank, and exact code-match boost via Reciprocal Rank Fusion (RRF).
  - When `Embedder` is `Loading` or `Unavailable`, fall back to lexical-only FTS5 search instead of failing, reporting `"mode": "lexical_only"` and a concise advisory `"note"` in the tool JSON output.
  - For `source_bot`, drop the hard identifier rejection rule and gate candidates using calibrated lexical evidence or vector similarity margin/threshold so genuine paraphrases survive while unrelated queries stay empty.
- **Message context expansion.** Extend the `recall` tool to accept `message_id` (with optional `context_window`, default `1`, max `2`) to read the full original message and its immediately preceding/following messages within the caller's `RecallScope` (`through` boundary and authorized `bot_id`, including a `source_bot` hit's Bot when explicitly targeted or current Bot by default).
- **Bilingual evaluation suite.** Add a realistic 100+ query Chinese/English/Japanese/mixed evaluation fixture and runner measuring Recall@1, Recall@5, MRR, and unrelated-query false-positive rate across three modes: lexical-only, vector-only, and hybrid RRF.

### Phase 2 — Per-Bot Library & Knowledge Base RAG (`knowledge.db`, updated with owner decisions)

See also [Research: Bot Library Ingestion Boundaries, Document Parsing & OCR/VLM Strategy](../agents/research/bot-library-and-rag-ingestion.md).

- **Isolated, Bot-scoped storage (`knowledge.db` + Bot library directory).** Store Library metadata and index data in `<daemon-home>/knowledge.db` (`secure_delete = ON`), separate from `metheus.sqlite3`, and store Bot-private binary files/thumbnails under `<daemon-home>/library/<bot-id>/`:
  - `documents`: `id`, `bot_id`, `kind` (`media` | `file`), `source_type` (`user_attachment` | `bot_deliverable` | `workspace_link` | `web_snapshot`), `source_uri`, `title`, `media_type`, `extraction_method`, `content_hash`, `parser_version`, `created_at`, `updated_at`.
  - `document_chunks`: `id`, `document_id` (`ON DELETE CASCADE`), `chunk_index`, `section_path` (heading breadcrumb / page number / slide / sheet), `text`, `start_offset`, `end_offset`.
  - `chunk_embeddings`: `chunk_id` (`ON DELETE CASCADE`), `model_id`, `dimensions`, `embedding` (BLOB) — starts with the shared local `Embedder` (`multilingual-e5-small`), allowing future alternate local models or remote embedding providers to backfill asynchronously without interrupting FTS5 search.
  - `document_chunks_fts`: FTS5 virtual table using the same CJK-aware lexical tokenizer as `recall_fts`.
- **Selective ingestion boundaries (no blind full-Workspace crawl).**
  - **Auto-ingest:** User-sent chat files/images and Bot reply deliverables attached to a turn enter that Bot's Library automatically.
  - **Explicit ingest:** Web pages (`web_fetch`) and Workspace drafts enter the Library only when the user shares/saves them or the Bot explicitly registers a deliverable (raw code/scratch edits stay served by live `read`/`grep`/`glob` tools).
- **Tiered document parsing & Markdown normalization.**
  - **Phase 2A (pure Rust, zero native deps):** UTF-8/GBK text, Markdown, code, structured HTML→Markdown (`scraper`), `.docx` / `.pptx` (`zip` + `quick-xml`), and `.xlsx`/`.ods` sheet summaries (`calamine`, leaving exact tabular math to script/table tools rather than chunked vectors).
  - **Phase 2B (PDF & images/scans):** Benchmark `pdf_oxide` vs `pdfium-render` on real CJK PDFs; detect image-only/scanned PDFs; combine fast local OS OCR (`VNRecognizeTextRequest` on macOS / `Windows.Media.Ocr` on Windows) with cached, opt-in/on-demand VLM transcription for stamped/complex scans.
  - Run one structure-aware Markdown chunker respecting heading/paragraph/code-fence boundaries and the active embedding model's token ceiling.
- **Transactional `content_hash` sync & Bot Permanent Deletion.**
  - Re-indexing an updated linked Workspace file or web snapshot checks `content_hash`; unchanged sources skip work, changed sources replace chunks, FTS rows, and embeddings in one transaction.
  - Deleting a **Bot** wipes all `documents`, `document_chunks`, `chunk_embeddings`, `document_chunks_fts` (with FTS5 `rebuild` under `secure_delete = ON`), and `<daemon-home>/library/<bot-id>/` private files/thumbnails, while preserving user-owned shared Workspace originals.
- **Bot Drawer `Library` tab UI & Agentic tools.**
  - Add a **Library** tab to [BotDetails.tsx](../../apps/metheus/src/components/BotDetails.tsx) for the active Bot: search input, `All | Media | Files` filter pills, time-grouped list with thumbnails/file-type icons, preview/open, manual upload/add, and remove.
  - Register deferred native tools `library_search` (hybrid BM25 + vector RRF search returning snippets, `document_id`, `chunk_index`, `section_path`, `source_uri`, `updated_at`) and `library_read` (expand full section / surrounding chunks) plus `library_save` (explicitly archive a Workspace deliverable or web page to the current Bot's Library).
  - Keep `KnowledgeIndex` behind an internal trait so `sqlite-vec` or `LanceDB` can replace the vector backend later without changing ingestion, sync, UI, or Agent tools.

## Compatibility & Persistence Decisions

- **Main database schema (`metheus.sqlite3`).** Append migration v2 in `crates/daemon-core/src/store/schema.rs` creating `recall_fts` and backfilling existing `conversation_messages` inside the single migration transaction. Existing v1 (`MTH2`) databases upgrade automatically; downgrade continues to be rejected cleanly via `SchemaTooNew` with the temporary upgrade backup mechanism.
- **`recall` tool contract.** Existing arguments (`query`, `card_id`, `revision`, `scope`) and hit fields (`bot_id`, `message_id`, `created_at`, `bot_name`, `role`, `text`, `start_byte`, `end_byte`) remain backward-compatible. New optional arguments (`message_id`, `context_window`) and new response metadata (`mode`, optional `note`, optional `truncated`) are strictly additive.
- **HTTP `/recall/status` and CLI flags.** `/recall/status`, `--prepare-recall-model`, and `--verify-recall-model` keep their existing contracts and status payloads, now backed by `Embedder`.

## Testing Decisions

1. **Unit tests (`metheus-daemon-core`).**
   - Code/identifier extraction across CJK-adjacent codes (`查一下订单LP-832-A的进度`, `订单LP-832-A已发货`), plain numbers (`上周3个方案`, `roadmap for 2025`), and standard ASCII codes (`A17`, `GDN-417-Q`).
   - Multilingual lexical tokenizer covering 2-char Chinese words (`订单`, `钥匙`), Japanese kana/kanji, English words, and mixed queries.
   - Hybrid RRF ranking, lexical-only fallback when `Embedder` is unconfigured, and `message_id` context window expansion respecting `RecallScope.through` and Bot isolation.
   - Schema v1 -> v2 upgrade test verifying `recall_fts` creation and backfill.
   - **Permanent Deletion test (`store/deletion_tests.rs`).** Verify that deleting a **Bot** leaves zero bytes of `private-` markers anywhere in the SQLite file or sidecars, including `recall_fts` shadow tables.
2. **Daemon integration tests (`metheus-agent-daemon`).**
   - Verify `recall` degrades to lexical search when the model is missing (returning `mode: "lexical_only"` and matching lexical hits, while `/recall/status` still reports `unavailable`).
   - Verify existing real-model tests (`recall_returns_original_messages_from_the_calling_bot_after_restart`, `source_bot_recall_returns_matching_originals_in_the_current_conversation`, `deletion`) pass with the cached ONNX model.
3. **Bilingual Recall evaluation (`recall_eval`).**
   - Run the 100+ query bilingual benchmark against the pinned ONNX model and record Recall@1, Recall@5, MRR, and unrelated-query false-positive rate for lexical-only, vector-only, and hybrid RRF.

## Delivery

| Phase / Ticket | Scope |
| --- | --- |
| Phase 1 (this branch) | Shared `Embedder`, schema v2 `recall_fts`, CJK identifier fix, hybrid RRF + lexical fallback, `message_id` context expansion, bilingual Recall eval, deletion & migration verification |
| Phase 2A — Knowledge Store | `knowledge.db` schema, `KnowledgeIndex` trait, `content_hash` transactional upsert/delete, shared FTS5 + `Embedder` wiring |
| Phase 2B — Ingestion | Markdown normalizers for workspace docs, `web_fetch` pages, and user files (PDF/DOCX/text/code) + structure-aware chunker |
| Phase 2C — Agent Tools & Sync | `knowledge_search` / `knowledge_read` deferred tools, workspace file-change indexing hooks, and Knowledge RAG evaluation suite |
