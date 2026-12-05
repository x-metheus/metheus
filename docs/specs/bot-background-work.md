# Bot background work

Proposed extension to Bot Scheduled Tasks. The terms Trigger, Precheck, Action, and Run follow the Metheus glossary. [Bot Scheduled Tasks](scheduled-tasks.md) · [Metheus glossary](../../GLOSSARY.md#language)

## Scheduled Tasks

A Run is one execution of a Scheduled Task. The optional Precheck runs under the task's existing permissions without a model. When it finds a change, the Bot decides what to do. For example, a version check can stay quiet until it sees a new release. The Bot then receives the version change and decides whether to investigate or report it. Task timing, controls, and reporting are specified in [Bot Scheduled Tasks](scheduled-tasks.md#implementation-decisions). [Run lifecycle decision](../agents/adr/0020-pass-precheck-findings-to-the-bot.md)

A Bot can create read-only tasks from its saved duties when autonomous creation is enabled. Those tasks use the same drawer and controls as other Scheduled Tasks. Turning off autonomous creation only stops new autonomous tasks. The Bot can still edit or delete saved tasks through the usual controls.

Read-only tasks can access the public Web, files readable under the Agent Workspace policy, and verified MCP reads. Background tools use the current tool and account permissions and existing approval settings. Review uses the user's request or the duties that authorized the task. Approval rules remain user-managed.

## Web tools

The daemon exposes built-in Web search and page fetch for Bot work on the public Web. Both use the existing automatic review for verified reads. Search supports multiple configurable providers in the first release. Page fetch can read a public URL independently and follows redirects within the public Web. Private account data is available through the relevant authorized MCP Connection. [MCP permissions and authorization](mcp-and-cross-device-execution.md#mcp-tool-permissions-and-bot-approval-rules)

## Conversation Sync

The Agent Daemon saves each published message once in the Bot's Conversation Timeline. Conversation Sync starts at the current position on launch or reconnect. It sends an empty `caught_up` marker followed by live Device Notifications and Credential Request status. When a paired client opens a Conversation, it loads the Bot's Conversation Snapshot and follows live item updates on the Bot stream. Older results are available through Timeline paging. [Current Conversation API](../../apps/agent-daemon/README.md#http-behavior)

## Device notifications

Send new Device Notifications to all online devices for published background results, failures that need attention, and operations awaiting user approval. Alerts are silent on startup and reconnect for events that occurred while the device was offline.

With two devices connected and one viewing a different Bot, publish a background result and verify both devices receive one system notification for it. Then disconnect one device and publish another result. Reconnect the device and verify it stays silent. Open the task's Conversation and check that the result appears in its Timeline.

## Delivery order

1. Add Precheck and reporting only new findings to time-based tasks.
2. Add event triggers and autonomous task creation.
