# Run Bots in a standalone Rig Agent Daemon

## Status

Accepted.

## Decision

Run Bots through Rig in a standalone Rust Agent Daemon. Rig's headless harness, Inbox, and Subagents handle concurrent work and targeted corrections within one continuous Conversation per Bot. The daemon owns durable messages, events, work state, Bot profiles, and memory. This lets the daemon continue running independently of the Tauri desktop and lets a reconnecting client resume events against the same Conversation.

Paired desktop clients connect to a local daemon or a remote daemon, over plain HTTP on private networks or HTTPS ([ADR 0037](0037-allow-plain-http-on-private-networks.md)). Provider credentials belong to the daemon that makes model requests. Every file and command operation names its **Execution Target** and follows the same approval rules ([ADR 0036](0036-name-the-execution-target-in-every-operation.md)).

Unstarted work can resume after a restart. The daemon reruns an interrupted Scheduled Task Run once automatically. Other started work is marked interrupted and requires an explicit retry. Original messages remain available alongside background Observational Memory and on-demand Recall. Verified UserMemory is shared by Bots on the same daemon and survives deletion of its source Bot.

[Approved Rig requirements](https://github.com/x-metheus/metheus/issues/13) · [Agent Daemon guide](../../../apps/agent-daemon/README.md)
