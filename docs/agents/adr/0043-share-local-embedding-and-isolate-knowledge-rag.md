# Share local embedding and isolate Knowledge Base RAG from Recall

## Status

Accepted for design.

## Decision

Metheus keeps its local embedding engine (`fastembed` over ONNX Runtime) as a shared `Embedder` service in `metheus-daemon-core` instead of embedding model management inside **Recall** or adopting Rig's RAG/memory crates. Both **Recall** and the per-Bot **Library** (Knowledge Base RAG) share this `Embedder` behind a model-tagged embedding boundary so Metheus starts local-first and can later support alternate local models or optional remote embedding providers without rewriting storage or retrieval. Both layers share a SQLite hybrid retrieval kernel combining lexical BM25 (SQLite FTS5 with CJK-aware tokenization) and dense vector similarity via Reciprocal Rank Fusion (RRF).

**Recall** and the **Bot Library** stay separated at the storage boundary while sharing one crash-safe **Bot** **Permanent Deletion** contract:

- **Recall** remains in the main daemon database (`metheus.sqlite3`), derived from append-only `conversation_messages`, and is overwritten with `secure_delete` when a **Bot** undergoes **Permanent Deletion** ([ADR 0042](0042-keep-derived-memory-as-long-as-its-source.md)).
- **Bot Library** indexes mutable, Bot-scoped documents and media (user-sent files/images, immutable **Bot** reply **Snapshots**, explicitly saved web snapshots, and explicitly authorized **Workspace Links**) in a separate SQLite database (`knowledge.db`, using rollback journal mode + `secure_delete = ON`) synced transactionally by `content_hash` and monotonic `document_revision`. Keeping `knowledge.db` separate prevents large document churn from bloating `metheus.sqlite3` upgrade backups, while recording `pending_library_deletions` inside the main database's `delete_bot` transaction guarantees crash-safe cleanup of `knowledge.db` (with FTS5 `rebuild`) and per-**Bot** private asset directories without deleting user-owned shared **Agent Workspace** originals.
- Cross-**Bot** queries (`source_bot`) expose **provenance metadata only** (owning **Bot**, timestamp, title, and linked conversation context via **Recall**) while keeping document body reading (`library_read`) strictly `current_bot`-only, preserving clean isolation for future **Bot**-to-**Bot** delegation.

Not every file in the shared **Agent Workspace** is auto-indexed: working code and scratch files stay served by live filesystem tools (`read`/`grep`/`glob`), while user attachments, Bot deliverables, and explicitly saved sources enter the Bot's Library, normalize to metadata-bearing Markdown before structure-aware chunking, and remain on-demand Agentic tools rather than unconditional per-turn prompt injection.

## Considered Options

- **Adopt `rig-fastembed`, `rig-sqlite` / `rig-lancedb`, and `rig-memory`.** Rejected. `rig-fastembed` wraps synchronous inference in async futures without bounded ONNX thread pools or pinned SHA-256 offline verification. Rig's `VectorStoreIndex` covers only pure vector top-K lookup, leaving hybrid BM25+vector fusion, CJK tokenization, incremental `content_hash` document sync, and Metheus scoping (`current_bot`, `source_bot`, `through`, `secure_delete`) outside its contract. `rig-memory` covers single-conversation summarization but not shared `UserMemory` evidence/forgetting semantics; Metheus continues reusing only its pure helper functions (`request_tokens`, `summary_text`).
- **Introduce LanceDB or Tantivy now for both Recall and Knowledge Base.** Rejected for the current phase. A second non-SQLite storage engine breaks single-transaction consistency between metadata, FTS, and vectors, complicates `secure_delete` and upgrade backup/rollback, and adds heavy compile-time and binary-size overhead (Arrow/DataFusion). The retrieval layer stays behind an internal index boundary so a dedicated vector engine can replace the `knowledge.db` backend later if single-host document scale outgrows SQLite.
- **Store documents in `recall_vectors` alongside chat messages.** Rejected. Chat history is append-only and owned by one **Bot**; documents are mutable, versioned, and shared across **Bots**. Mixing them couples document lifecycle to **Permanent Deletion** and forces incompatible chunking rules (short chat passages vs. structured Markdown sections).
- **Drop the local ONNX model and rely purely on lexical search.** Rejected now that Knowledge Base RAG over multilingual files, web pages, and generated documents is a committed product direction; cross-lingual and paraphrased retrieval remains valuable, and the bilingual evaluation harness measures lexical-only, vector-only, and hybrid modes side by side.

## Consequences

- **Recall** degrades gracefully to lexical-only FTS5 retrieval when the local embedding model is loading or unavailable, rather than failing all content lookups.
- **Permanent Deletion** of a **Bot** must purge and rebuild/optimize `recall_fts` inside the deletion transaction so FTS5 shadow tables never retain tombstoned terms on disk under `secure_delete`.
- When a single **Bot** (or cross-Bot `source_bot` scan) approaches 100,000 messages or exceeds a 1-second lookup budget, or when `knowledge.db` outgrows linear vector scans, `sqlite-vec` can be enabled inside the same SQLite architecture before considering an external engine.
- Future document ingestion must maintain one Markdown normalization and structured chunking pipeline rather than per-format ad-hoc chunkers.
