# Bot background work

Proposed extension to Bot Scheduled Tasks. The terms Trigger, Precheck, Action, and Run follow the Metheus glossary. [Bot Scheduled Tasks](scheduled-tasks.md) · [Metheus glossary](../../GLOSSARY.md#language)

## Scheduled Tasks

A Run is one execution of a Scheduled Task. The optional Precheck runs under the task's existing permissions without a model. When it finds a change, the Bot decides what to do. For example, a version check can stay quiet until it sees a new release. The Bot then receives the version change and decides whether to investigate or report it. Task timing, controls, and reporting are specified in [Bot Scheduled Tasks](scheduled-tasks.md#implementation-decisions). [Run lifecycle decision](../agents/adr/0020-pass-precheck-findings-to-the-bot.md)

A Bot can create read-only tasks from its saved duties when autonomous creation is enabled. Those tasks use the same drawer and controls as other Scheduled Tasks. Turning off autonomous creation only stops new autonomous tasks. The Bot can still edit or delete saved tasks through the usual controls.

Read-only tasks can access the public Web, files readable under the Agent Workspace policy, and verified MCP reads. Background tools use the current tool and account permissions and existing approval settings. Review uses the user's request or the duties that authorized the task. Approval rules remain user-managed.

## Web tools

The daemon exposes built-in Web search and page fetch for Bot work on the public Web. Both use the existing automatic review for verified reads. Search supports multiple configurable providers in the first release. Page fetch can read a public URL independently and follows redirects within the public Web. Private account data is available through the relevant authorized MCP Connection. [MCP permissions and authorization](mcp-and-cross-device-execution.md#mcp-tool-permissions-and-bot-approval-rules)

## Conversation sync

The Agent Daemon saves each published message once in the Bot's Message History. A paired client starts Conversation Sync as soon as it connects to the Agent Daemon at startup or after a disconnect. It catches up on missed messages and receives new messages for all Conversations, regardless of which Conversation is open. At least one client receives each published message through live sync or catch-up. When all clients are offline, the message stays in history until a client connects.

For example, A is viewing a different Bot when a task publishes a result, and B is offline. A receives the result live. When B starts the app and connects, it receives the missed result during sync. When A and B open the task's Conversation, both show the result once in the same ordered history. [Current Conversation API](../../apps/agent-daemon/README.md#http-behavior)

## Device notifications

Send new Device Notifications to all online devices for published background results, failures that need attention, and operations awaiting user approval. History catch-up on startup or reconnect is silent.

With two devices connected and one viewing a different Bot, publish a background result and verify both devices receive one system notification for it. Then disconnect one device, publish another result, and verify that the returning device syncs the missed result without a system notification.

## Delivery order

1. Add Precheck and reporting only new findings to time-based tasks.
2. Add event triggers and autonomous task creation.
