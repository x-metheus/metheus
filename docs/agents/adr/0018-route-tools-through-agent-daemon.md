# Route MCP and paired desktop tools through the Agent Daemon

## Status

Proposed. Extends [ADR 0017](0017-rig-agent-daemon.md).

## Decision

Keep the Agent, its Conversation, the MCP registry and provider credentials on the Agent Daemon. The daemon owns HTTP MCP connections and dispatches desktop tool calls over the authenticated connection of the device named for the work. The user describes the operation, target device when applicable, and any file or folder in the Conversation. The requested scope belongs to the individual work and replaces the Chat directory picker. Daemon-host tools use the configured Agent Workspace and Bot approval. All Bots on the daemon share that workspace. Desktop-managed and standalone launch use the same workspace rules under [ADR 0021](0021-simplify-daemon-home-and-startup.md). [ADR 0036](0036-name-the-execution-target-in-every-operation.md) replaces the separate desktop tool names with one set of operations that name their **Execution Target**. Every target uses automatic review and **Bot Approval Rules**. Credential delivery keeps the additional safeguards in [ADR 0022](0022-credential-vault-boundaries.md).

Per-device execution inside the existing Conversation makes the same workflow possible with a local or remote daemon. It also lets a single request use both desktop tools and shared MCP Connections. Moving the Agent itself to the target device would require distributing runtime state and model access. A desktop-side MCP client can extend reachability later. The first release can route desktop tools and use MCP servers already reachable by the daemon.
