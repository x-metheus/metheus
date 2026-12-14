# A2UI 1.0 conformance fixtures

The four JSON schemas and the repository license in `LICENSE` are unmodified copies from [A2UI at fa271470](https://github.com/a2ui-project/a2ui/tree/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json). Tests resolve the schemas offline. The `catalog.json` reference in the official schemas represents the negotiated catalogs, so the test registers a local union of their component and function definitions.

The [default catalog](../../../../crates/daemon-core/src/cards/bot-card-v1.json) adapts the [Basic Catalog](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/catalogs/basic/v1/catalog.json) under a Metheus ID. It retains the reviewed components and local functions, constrains properties for trusted rendering, and provides examples for the model. [Metheus extensions](../../../../crates/daemon-core/src/cards/metheus-v1.json) use a separate ID. Only the daemon attaches component routing and surface metadata to model input.

## Reproducing the #367 acceptance checks

Run from the repository root after installing the locked dependencies. The Conversation tests use temporary databases, paired test clients and a scripted Provider. CI ([frontend](../../../../.github/workflows/ci-frontend.yml) and [rust](../../../../.github/workflows/ci-rust.yml)) runs both suites as part of `bun test` in `apps/metheus` and the daemon's `conversation` test binary. The focused local command omits the Recall ML engine.

```sh
(cd apps/metheus && bun run typecheck && bun test tests/a2ui tests/conversation-sync.test.ts)
cargo test --locked -p metheus-agent-daemon --no-default-features --test conversation -- \
  --test-threads=2 bot_card bot_questions:: card_ scheduled_tasks::questions:: \
  credential_requests:: host_tools::attach_images activity_status::a_question message_retry_continues
```

### Reading the shared examples

At #389, [bot-cards.json](../../../agent-daemon/tests/fixtures/bot-cards.json) contains 16 accepted and 66 rejected examples. Each of the 20 components appears in an accepted card and in a rejected card as the only component with ID `root`. [bot-card-functions.json](../../../agent-daemon/tests/fixtures/bot-card-functions.json) adds one accepted and six rejected examples.

- `error` identifies a required daemon diagnostic. Conversation Sync expects an unavailable card with no active controls, navigation or submission for each rejection. The daemon tests stage the noninteractive fixtures together and check committed card order. Interactive examples run in the decision, restart and review scenarios below.
- `schemaError` defaults to false and describes the official message schema with the negotiated catalogs. `processorError` defaults to `schemaError` and records differences in the SDK. For example, the schema rejects an unknown component even when the SDK reports no error. Duplicate IDs pass the schema but fail processing. A bound Slider value between steps passes both and fails Metheus validation.
- [bot-card-action.json](../../../agent-daemon/tests/fixtures/bot-card-action.json) connects the `independent forms` click, renderer-to-agent schema and paired-client admission. The client supplies the timestamp and the daemon test substitutes its committed surface ID. The shared examples cross separate public interfaces. They do not run a graphical client connected to the test daemon.

### Scenario evidence

The [Conversation integration modules](../../../agent-daemon/tests/conversation) and [client interactions](../conversation-sync.test.ts) cover these scenarios.

| Scenario | Evidence |
| --- | --- |
| Protocol and rendering | [Catalog tests](catalogs.test.ts), `card_functions` and `bot_cards` check both catalogs, bindings, local functions, correlated errors, staged updates, diagnostics and deletion. The client checks fallback and refusal of automatic model transmission. |
| Independent answers | `bot_questions` runs mixed native and composed replies in both orders, queued work, optional and repeatable actions, a free-text race, keyed record settlement and competing clients. The paired snapshot must match the accepted receipts in order. `independent actions` checks one readable user entry per accepted action after replay. |
| Revisions and privacy | `bot_questions`, `card_recall` and `card_withdrawal` cover reordered and removed records, stale actions, conflicting updates, retries after restart, exact history and withdrawal. `independent forms`, `local draft recovery`, `draft invalidation` and the list cases check field isolation, conflicts, recovery and clearing. |
| Trust boundaries | `mcp`, `vault_http` and `credential_requests` exercise separate review, provenance and credential handling. `bot_cards` rejects cross-form bindings. The name-only submission checks the Provider input and paired snapshot for leaked edits. |
| Publication and recovery | `activity_status`, `bot_cards`, `bot_card_repair` and `scheduled_tasks::questions` cover final commit, cancellation, card-only results, silent runs, blocking requests, retry deduplication and fallback after failed repairs. `host_tools` and Conversation Sync exercise ordinary sends, retries and attachments. |

See [native checks and remaining limits](accessibility.md) for keyboard, accessibility and reflow evidence. Live model selection, quality, cost and latency require the separate #367 evaluation.
