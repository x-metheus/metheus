# A2UI 1.0 conformance fixtures

The four JSON schemas and the repository license in `LICENSE` are unmodified copies from [A2UI at fa271470](https://github.com/a2ui-project/a2ui/tree/fa271470695c5b585f2e396ed78c5b9f172a5905/specification/v1_0/json). Tests resolve the schemas offline. The `catalog.json` reference in the official schemas represents the negotiated catalogs, so the test registers a local union of their component and function definitions.

The [default catalog](../../../../crates/daemon-core/src/cards/bot-card-v1.json) adapts the [Basic Catalog](https://github.com/a2ui-project/a2ui/blob/fa271470695c5b585f2e396ed78c5b9f172a5905/catalogs/basic/v1/catalog.json) under a Metheus ID. It retains the reviewed components and local functions, constrains properties for trusted rendering, and provides examples for the model. [Metheus extensions](../../../../crates/daemon-core/src/cards/metheus-v1.json) use a separate ID. Only the daemon attaches component routing and surface metadata to model input.

Run `bun test tests/a2ui tests/conversation-sync.test.ts` from `apps/metheus`. The daemon and desktop use the same examples in `apps/agent-daemon/tests/fixtures`.
