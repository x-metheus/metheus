# Pause a Bot’s computer automation during explicit takeover

A Bot can work in several windows at once. In a [two-window Chromium experiment](../../research/daemon-remote-computer.md), clicking a field in one window redirected part of the user’s typing from another window. Giving the user exclusive input to just the selected window would leave other work by the same Bot free to interrupt them.

Allow concurrent operations on the Bot Computer. Watching a Bot Screen leaves the Bot running. When the user takes control, pause that Bot’s computer automation across all its tasks, including observation. Every other Bot must remain free to use its own screen, including typing and opening dialogs. Taking over one screen must never divert input from another screen or block its operations. Closing the viewer or losing the connection leaves the pause in place until the user explicitly hands control back.

## Consequences

The Agent Daemon must establish that automation has stopped before it accepts user input. On handback the Bot needs to observe the current state and reconcile any pending effects before continuing. A user may already have completed the step. Treating takeover as task cancellation would lose the work to resume.

This decision applies to the official container’s Bot Computer. Routing and approval for a paired Target Device continue to follow [ADR 0018](0018-route-tools-through-agent-daemon.md).
