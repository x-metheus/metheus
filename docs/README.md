# Project documentation

The [development guide](development.md) covers skill selection, GitHub specifications and tickets, repository documents, and verification commands. Coding agents start with the [project instructions](../AGENTS.md).

The [Agent Daemon guide](../apps/agent-daemon/README.md) covers standalone startup, pairing, and smoke tests for both model protocols. The [Rig Agent Daemon decision](agents/adr/0017-rig-agent-daemon.md) explains how the daemon and Tauri desktop share responsibility.

The [Provider Settings specification](specs/provider-settings.md) covers the desktop Settings dialog, custom providers, model discovery, and Rig's OAuth support.

The [MCP support list](mcp-support.md) records available Connect Apps connections, their authorization and deployment requirements, and the official apps planned for phase one.

The [Credential Vault specification](specs/credential-vault.md) covers daemon-owned **Vault Credentials**, memory-only **Ephemeral Secrets**, in-chat **Credential Requests**, controlled HTTP and temporary-file delivery, and write-only **Desktop Settings** management.

## Code map

These paths are starting points. Follow imports, contracts, and tests when a change crosses packages.

| Area | Starting points | Read together when relevant |
| --- | --- | --- |
| Bot identity, Conversations, events, attachments, and pairing | `apps/agent-daemon/src/api.rs`, `apps/agent-daemon/src/api/`, `crates/daemon-core/src/store/` | Daemon [protocol tests](../apps/agent-daemon/tests/conversation.rs), `apps/agent-daemon/src/bindings_tests.rs`, `apps/metheus/src/lib/generated/daemonApi.ts`, and `apps/metheus/src/lib/agentDaemon.ts` |
| Cross-package contracts | `crates/daemon-core/Cargo.toml` (`specta` feature), Specta export tests in `apps/agent-daemon/src/bindings_tests.rs`, and generated `apps/metheus/src/lib/generated/daemonApi.ts` | `apps/metheus/tests/translation-catalogs.test.ts`, `apps/agent-daemon/tests/diagnostic_codes.rs`, `crates/logging/src/validation.rs`, and `tools/rig-acl/check.py` |
| Shared protocol codes, version, and recovery guards/receipts | `crates/protocol/src/lib.rs`, `crates/daemon-core/src/store/recovery.rs`, `crates/daemon-core/src/store/recovery/dispatch.rs` | [ADR 0029](agents/adr/0029-minimum-protocol-version.md), [ADR 0028](agents/adr/0028-exclude-tool-activity-from-conversation-timeline.md), and `crates/daemon-core/src/store/schema/` |
| Daemon Home, local daemon lifecycle, and graceful shutdown | `crates/daemon-instance/src/lib.rs`, `crates/daemon-core/src/instance.rs`, `crates/daemon-core/src/shutdown.rs`, `apps/agent-daemon/src/api/shutdown.rs`, `apps/metheus/src-tauri/src/agent_daemon.rs` | [ADR 0026](agents/adr/0026-local-daemon-lifecycle-modes.md), [ADR 0031](agents/adr/0031-shared-crate-responsibilities.md), and `apps/agent-daemon/tests/instance.rs` |
| Agent runtime, work control, and memory | `crates/agent/src/agent/`, `crates/daemon-core/src/user_memory.rs`, `crates/daemon-core/src/recall.rs` | [Agent Daemon guide](../apps/agent-daemon/README.md), Conversation scenarios in `apps/agent-daemon/tests/`, and the Rig/Bevy boundary tests in `tools/rig-acl/check.py` |
| Shared local file and shell tools | `crates/local-tools/src/lib.rs` | [ADR 0031](agents/adr/0031-shared-crate-responsibilities.md) and the Target Device tool types in `crates/protocol/` |
| MCP connections and tool execution | `crates/daemon-core/src/mcp.rs`, `crates/daemon-core/src/mcp/`, `apps/agent-daemon/src/api/mcp.rs`, `crates/daemon-core/src/store/mcp.rs` | [MCP module layout](research/mcp-client-and-authorization.md#daemon-的-mcp-模块布局) and [support list](mcp-support.md) |
| Desktop IPC proxy, onboarding, and UI state | `apps/metheus/src-tauri/src/connection_ipc.rs`, `apps/metheus/src-tauri/src/daemon_proxy/`, `apps/metheus/src/lib/generated/bindings.ts`, `apps/metheus/src/lib/appUiStore.ts`, `apps/metheus/src/lib/providerSettings.ts` | [ADR 0027](agents/adr/0027-proxy-daemon-traffic-through-tauri-ipc.md), [frontend instructions](../apps/metheus/AGENTS.md), and `apps/metheus/tests/native-bindings.test.ts` |
| Private filesystem access | `crates/private-fs/` | [ADR 0031](agents/adr/0031-shared-crate-responsibilities.md), the Daemon Home, and credential file roots in the App and Agent Daemon |
| Outbound HTTP destination checks and bounded reads | `crates/egress/`, `crates/daemon-core/src/network.rs`, `apps/metheus/src-tauri/src/remote_images.rs` | [ADR 0031](agents/adr/0031-shared-crate-responsibilities.md) |
| Runtime logging | `crates/logging/` | App and Agent Daemon log destinations in `apps/metheus/src-tauri/src/logging.rs` and `crates/daemon-core/src/logging.rs` |
| Platform packaging and updates | `.github/workflows/app-release.yml`, `tools/release/` | Platform WebView release checks and release manifest tests |

Code paths in this table are relative to the repository root. The [Cargo workspace](../Cargo.toml) defines the native crates. Read the affected Bun package's configuration and existing tests for frontend or release-tool changes.
