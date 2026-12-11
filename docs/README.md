# Code map

| Area | Starting points | Key contracts and tests |
| --- | --- | --- |
| Conversations, events, attachments, pairing | `apps/agent-daemon/src/api.rs`, `apps/agent-daemon/src/api/`, `crates/daemon-core/src/store/` | `apps/agent-daemon/tests/conversation.rs`, `apps/agent-daemon/src/bindings_tests.rs`, `apps/metheus/src/lib/generated/daemonApi.ts`, `apps/metheus/src/lib/agentDaemon.ts` |
| Shared protocol, codes, recovery guards/receipts | `crates/protocol/src/lib.rs`, `crates/daemon-core/src/store/recovery.rs`, `crates/daemon-core/src/store/recovery/dispatch.rs` | [ADR 0029](agents/adr/0029-minimum-protocol-version.md), [ADR 0028](agents/adr/0028-exclude-tool-activity-from-conversation-timeline.md), `crates/daemon-core/src/store/schema/` |
| Daemon Home, local lifecycle, graceful shutdown | `crates/daemon-instance/src/lib.rs`, `crates/daemon-core/src/instance.rs`, `crates/daemon-core/src/shutdown.rs`, `apps/agent-daemon/src/api/shutdown.rs`, `apps/metheus/src-tauri/src/agent_daemon.rs` | [ADR 0026](agents/adr/0026-local-daemon-lifecycle-modes.md), [ADR 0032](agents/adr/0032-shared-crate-responsibilities.md), `apps/agent-daemon/tests/instance.rs` |
| Agent runtime, work control, memory | `crates/agent/src/agent/`, `crates/daemon-core/src/user_memory.rs`, `crates/daemon-core/src/recall.rs` | `apps/agent-daemon/tests/`, `tools/rig-acl/check.py` |
| Shared local file/shell tools, private-fs, egress, redaction | `crates/local-tools/src/lib.rs`, `crates/private-fs/`, `crates/egress/`, `crates/credential-redaction/` | [ADR 0032](agents/adr/0032-shared-crate-responsibilities.md), `crates/protocol/` |
| MCP connections and tool execution | `crates/daemon-core/src/mcp.rs`, `crates/daemon-core/src/mcp/`, `apps/agent-daemon/src/api/mcp.rs`, `crates/daemon-core/src/store/mcp.rs` | `crates/daemon-core/src/mcp/mcpCatalog.json` |
| Desktop IPC proxy, onboarding, UI state | `apps/metheus/src-tauri/src/connection_ipc.rs`, `apps/metheus/src-tauri/src/daemon_proxy.rs`, `apps/metheus/src/lib/generated/bindings.ts`, `apps/metheus/src/lib/appUiStore.ts`, `apps/metheus/src/lib/providerSettings.ts` | [ADR 0027](agents/adr/0027-proxy-daemon-traffic-through-tauri-ipc.md), `apps/metheus/tests/native-bindings.test.ts` |
| Runtime logging and diagnostics | `crates/logging/`, `apps/metheus/src-tauri/src/logging.rs`, `crates/daemon-core/src/logging.rs` | `apps/agent-daemon/tests/diagnostic_codes.rs`, `crates/logging/src/validation.rs` |
| Platform packaging and updates | `.github/workflows/app-release.yml`, `tools/release/` | `tools/release/` |
