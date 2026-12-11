# Bot Scheduled Tasks

The original implementation was approved in [GitHub issue #42](https://github.com/x-metheus/metheus/issues/42). This specification includes the proposed changes to Scheduled Tasks from [Bot background work](bot-background-work.md). It uses the [Metheus glossary](../../GLOSSARY.md#language) and extends the [Bot execution requirements](https://github.com/x-metheus/metheus/issues/13).

## Problem Statement

Users want a Bot to carry out work at a future time, on a recurring schedule, or when an event occurs, including when the desktop is closed. They want to keep chatting while lengthy work runs, receive reports in the same Conversation, and control the plan or execution without interrupting unrelated work. For ongoing checks, they want the Bot to report meaningful changes without sending the same finding repeatedly.

## Solution

Users schedule work in chat and see the current Bot’s Scheduled Tasks in a right-side drawer. A Bot can also create tasks based on its saved duties when autonomous creation is enabled. A Trigger starts a Run. An optional Precheck detects changes before the Bot decides what to do. The Bot can delegate work to Subagents and remain available for conversation. Reports appear in the same Conversation. Users can change future instructions, correct or stop an active Run, or manage plans in the drawer.

## User Stories

1. As a Bot user, I want my Agent to choose between calling a tool and delegating, so that I can describe the outcome I need.
2. As a Bot user, I want to continue chatting during delegated work, so that a long task leaves me free to ask another question.
3. As a Bot user, I want to schedule a one-time task in chat, so that I can arrange future work in the Conversation where I discussed it.
4. As a Bot user, I want to schedule work daily, on selected weekdays, or on a day of the month, so that it fits my calendar.
5. As a Bot user, I want to schedule fixed elapsed intervals from creation, so that the timing is predictable.
6. As a Bot user, I want to specify a time zone or use my saved default, so that my schedule means the same thing on a remote Daemon.
7. As a Bot user, I want the Bot to ask when it lacks a usable time zone, so that I can give it the right one.
8. As a Bot user, I want to see the time zone and next occurrence on creation, so that I can verify my instruction.
9. As a Bot user, I want a saved plan to keep its selected time zone, so that changing my default does not move existing plans.
10. As a Bot user, I want to list plans in chat and see them in the current Bot’s drawer, so that I can find the one I need.
11. As a desktop user, I want to close the drawer independently, so that I can make more room for chat.
12. As a Bot user, I want to edit future timing or instructions while a Run is active, so that I can change the routine separately.
13. As a Bot user, I want to ask for progress and correct an active Run, so that I can help it finish with the right result.
14. As a Bot user, I want to stop just one recurring Run, so that future occurrences can proceed.
15. As a Bot user, I want the Bot to clarify ambiguous targets, so that it changes the intended plan or Run.
16. As a Bot user, I want to disable a recurring plan and stop any active Run, so that I can stop the work with one action.
17. As a Bot user, I want re-enabling a recurring plan to start at its next future occurrence, so that I can resume its original cadence.
18. As a Bot user, I want to cancel a one-time task and have it removed, so that I can tidy the list and stop the work if it already started.
19. As a Bot user, I want Triggers that arrive during a Run to be kept for one following Run, so that the Bot handles the latest time, file, or MCP resource Trigger or receives every accepted webhook payload in order.
20. As a Bot user, I want published results to appear automatically in the original Conversation, so that I can see them while discussing something else.
21. As a Bot user, I want reconnecting to stay silent and committed results to load when I open their Conversation, so that I can catch up when I choose.
22. As a Bot user, I want to see terminal Run failures and relevant Settings shortcuts in the Scheduled Tasks drawer, including failures of removed one-time plans.
23. As a Bot user, I want completed one-time plans removed from the drawer, so that it stays focused on scheduled work.
24. As a self-hosting user, I want future schedules to work after a Daemon restart before I send any chat message, so that unattended operation works.
25. As a self-hosting user, I want started Runs to rerun once after a restart and missed occurrences to be skipped, so unattended work can finish without catching up on downtime.
26. As a Bot user, I want transient Action failures to retry automatically and completed external writes to require fresh confirmation before they can repeat.
27. As a desktop user, I want a warning before changing the active provider or model while any Bot is working, so that I can decide whether to accept the risk of interrupting that work.
28. As a Bot user, I want a Precheck to pass changes to the Bot so it can decide whether to investigate or report.
29. As a Bot user, I want ongoing tasks to report only new findings, so that repeat checks can stay quiet.
30. As a Bot user, I want a Bot to create read-only tasks based on its duties and let me turn off further autonomous creation.

## Implementation Decisions

### Chat and delegation

- The Agent decides whether to call tools directly or delegate to a Subagent. It may delegate long or separable work without asking first. After delegating background work, it acknowledges the request and lets the user continue chatting while the work runs. Reports return to the same Conversation.
- A Bot can create a Scheduled Task at the user's request. It confirms the name and Trigger after saving, including the time zone and next occurrence for time-based tasks. In chat, the user can ask the Bot to list, edit, or delete tasks and ask about, correct, or stop an active Run. The Bot asks for clarification if it cannot identify the target.
- Each Bot has an **Allow autonomous task creation** setting, enabled by default. An enabled Bot can create Scheduled Tasks based on its saved duties. A task created this way uses read-only permissions, reports only new findings, and counts toward task and token budgets. Turning the setting off prevents new autonomous creation. Existing tasks remain subject to their own controls, and the Bot can still edit or delete them through the usual task controls.
- A change to the saved instructions applies to future Runs. A correction to an active Run applies to that Run. Stopping only a Run leaves its recurring schedule enabled.

### Scheduling

- Support one-time execution, daily times, selected weekdays, monthly dates, and fixed elapsed intervals. A fixed interval starts at task creation, with the first occurrence one interval later. Re-enabling selects the next future occurrence from that same sequence. Calendar rules use the saved local time zone. A monthly rule skips a month that lacks the specified date. A nonexistent local time produces no occurrence. During a fall-back transition, use the first occurrence of a repeated local time.
- Resolve the time zone from the current request, then from the saved `profile.time_zone` value in [UserMemory](../../crates/daemon-core/src/user_memory.rs). Ask when neither supplies a usable zone. Validate the zone against the IANA database and save it with the plan. Later changes to the user's default zone leave saved plans on their selected zones.
- A Trigger can also be a webhook, an MCP resource subscription update, or a file change. Use the existing scheduler for time Triggers. The Agent Daemon admits one active Run per task, including both Precheck and Action. Overlapping webhook Triggers are saved in arrival order. A time, file, or MCP resource task holds one pending Trigger, and a newer Trigger replaces it.
- Each task can hold up to 64 KiB of pending webhook payloads, measured in stored JSON bytes. If a delivery would exceed the limit, return `429 webhook_pending_full` with `Retry-After: 60` and leave the pending entries as they were. Stopping a Run preserves pending Triggers for its successor. Disabling or deleting the task, or changing its Trigger (including its time rule), clears them in the same transaction.
- A file-change Trigger watches one regular file by its relative Agent Workspace path when Daemon-host file tools are enabled. It samples metadata for creation, modification, and removal, and changes between samples can coalesce. Re-enabling a Trigger or restarting the Daemon establishes a fresh baseline from the workspace.
- To configure an MCP resource Trigger, ask the Bot to list resources from the intended MCP Connection and choose a resource in the Conversation. The drawer shows its URI. The Agent Daemon accepts updates for that URI under the current authorization. Reconnecting the same account at the same endpoint renews the subscription. Changing the endpoint or account requires selecting the resource again. Updates that occur while the subscription is offline are skipped.
- After a process restart, arm only future time occurrences and discard expired one-time plans that never started. An interrupted Run reruns once under a new Run ID with its persisted Trigger input and the task's current instructions and permissions. Transfer completed effect receipts to the new Run before dispatch. The brief tells the Bot it is rerunning interrupted work and how many completed effects are recorded. A second interruption settles as a terminal failure.
- Keep a one-time plan through its rerun. Remove it when execution ends, including when the Precheck ends quietly or the rerun is interrupted. Published Bot replies remain in the Conversation. Terminal failures remain in the Scheduled Tasks drawer after plan removal.

### Precheck, Action, and reporting

- Start Runs in the background. If the task has a Precheck, run the Bot-written check without a model under the task's existing permissions. For example, a release check can compare the latest published version with the previous version. The same version ends the Run quietly. A change passes the old and new versions to the Bot. A task without a Precheck passes its Trigger directly to the Bot.
- In Action, the Bot uses the finding or Trigger, the task instructions, and its duties to decide whether to investigate further and what to report. The task may leave follow-up entirely to the Bot. A task uses normal or read-only permissions for its Precheck, Action, delegated work, and retries. In read-only mode, the Agent Daemon allows permitted reads and blocks changes to the files and services the task works with. The task can record check results and report findings in the Conversation, including suggesting a write. Tasks created autonomously keep read-only mode when edited through the usual task controls.
- User-requested tasks report each completed Action by default and can opt into reporting only new findings. In that mode, finish quietly when there is nothing new and report each finding once per task. For example, two checks seeing the same release should produce a single report even if the Bot describes the release differently the second time.
- Publish eligible Bot replies in the original Conversation without an added heading as soon as the Run settles, even during an unrelated chat Turn. Online clients receive live Device Notifications for eligible results. Reconnecting stays silent, and the result loads from the Timeline when the client opens its Conversation. [Conversation Sync](bot-background-work.md#conversation-sync)

### Failures and recovery

- If Precheck fails, the Agent Daemon saves a failure finding with its code and safe details and passes it to the Bot for Action. Every failed check reaches the Bot, even if it repeats. The Bot reports the failure in its own words in the Conversation's language. The last successful observation stays the baseline. A failed check creates no tool or Retry row. [ADR 0020](../agents/adr/0020-pass-precheck-findings-to-the-bot.md)
- Allow up to two additional Action attempts within the same Run for transient model provider or network failures, after Rig's own model-call retries. Allow one corrective Action attempt for an invalid findings report. Brief each new attempt with the original Action input and the number of completed external operations recorded for the Run. A repeated external operation matching a completed receipt requires fresh confirmation. Outstanding or ambiguous operations remain subject to the side-effect guard. [Autonomous Retry, Side-Effect Guards, Effect Receipts, and Context Compaction](conversational-timeline-and-status.md#autonomous-retry-side-effect-guards-effect-receipts-and-context-compaction)
- A terminal Action failure, including an unattended credential refusal, invalid findings after correction, exhausted retries, or a second restart interruption, adds no message or tool item to the Conversation Timeline. In the same settlement transaction, retain the failed Run, append a `scheduled_tasks` refresh event, and queue an `actionable_failure` Device Notification with `destination: "scheduled_tasks"`. Clicking the notification selects the Bot and opens its Scheduled Tasks drawer. Chat infrastructure failures use `destination: "conversation"`. Offline desktops reconnect silently and load retained failures when the drawer opens.
- Retain the newest ten terminal failures per Bot, including failures of deleted one-time plans. `GET /bots/{botId}/scheduled-tasks` returns `{ plans, failures }`. Each failure has `task`, `run`, `taskName`, a coded `problem`, `failedAt` in Unix milliseconds, `deletedOneTimePlan`, and a nullable `settingsShortcut` value (`providers`, `credentials`, or `mcp`). A subsequent successful Run of an ongoing task clears its prior failures. `DELETE /bots/{botId}/scheduled-tasks/failures/{runId}` dismisses only the specified Run's failure. A successful dismissal emits `scheduled_tasks` so paired desktops refresh. Repeating the request for an already dismissed Run returns `204`.

### Desktop controls

- Provide a right-side drawer in the chat view. It shows the selected Bot's plans with their name, Trigger, and next occurrence when applicable. Ongoing tasks have an enable switch and a delete action. A one-time task has a cancel action. Retained failures show the task name, time when available, problem copy in the Display Language, a Settings shortcut when available, and a Run-scoped dismiss action. The user can close the drawer independently of any task.
- Turning off an ongoing task cancels future triggers and requests an immediate stop for its active Run. Re-enabling starts at the next eligible trigger. Apply the same behavior when the user disables or enables the plan in chat.
- Deleting a task or cancelling a one-time task removes the plan and requests an immediate stop if its Run has started. External actions that have already completed remain effective.

### Rig integration

- Use Rig 0.47.1 `WakeAt` and `Due` for the next deadline. During machine sleep, an alarm in a surviving Daemon process becomes due on its next update if its deadline passed. Process exit discards in-memory alarms. At startup, reload saved plans and arm future deadlines. Follow Rig's default Turn policy. Normal exit stops active Turns, and unfinished Turns do not resume after restart. The Daemon admits a fresh attempt for each eligible interrupted Run before handling that task's pending Triggers. An enabled task with pending Triggers and no rerun starts a Run for them at startup. [Rig Clock](https://docs.rs/rig-harness/0.47.1/rig_harness/clock/) · [Rig exit source](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-ecs/src/turn.rs#L1003) · [Rig restore](https://docs.rs/rig-ecs/0.47.1/rig_ecs/restore/)
- For an Action, reuse the Bot's root Agent and restore it from its Conversation if needed. Start the Action with `SpawnSubagent::task` using the current saved instructions and the Trigger or Precheck finding. Associate the Subagent with the existing Run. After a restart, rerun an unfinished Precheck or restart its Action with the finding rebuilt from the saved baseline and observation. A rerun uses normal dispatch, including the failure when an Action has no configured provider. Reuse Inbox `Steer` for an active Action correction and `StopTurn` for a stop. [Rig Subagents](https://docs.rs/rig-basics/0.47.1/rig_basics/subagents/) · [Rig Inbox](https://docs.rs/rig-ecs/0.47.1/rig_ecs/inbox/enum.DeliveryMode.html) · [Rig StopTurn](https://docs.rs/rig-ecs/0.47.1/rig_ecs/agent/struct.StopTurn.html)
- For an admitted scheduled Subagent, use its final Rig Report as the completion signal. Rig puts a Subagent whose Turn has ended but that still awaits delegated work into `Lifecycle::WaitingOn`. It emits the final Report on `Lifecycle::Finished`. Commit the eligible Report through the existing Conversation writer and event stream before model delivery of that Report. Route it through a single publication path so the result is available during an unrelated Turn. Evaluate automatic Action retry or terminal failure before deciding whether to publish the Report. [Rig report lifecycle](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-basics/src/subagents/lifecycle.rs#L304) · [Rig upstream lifecycle test](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-basics/src/subagents/tests.rs#L1415)
- When a Run completes, fails, or stops, admit one Run for its pending Triggers and remove those entries in the same SQLite transaction. If a time occurrence is already due when the active Run ends, save it as the pending Trigger and arm the next future occurrence. Use the current saved instructions and permissions. If configured, run Precheck once. Include all pending webhook payloads in arrival order as untrusted data in the Action brief.
- Check task eligibility when admitting a Trigger and check that the Run is still active before starting an Action or publishing a result. A stop, disable, or deletion that takes effect first discards a later Precheck or Action result. A result already committed stays in the Conversation.

### Active provider or model changes

- Before applying a change to the active provider or model, check for active chat Turns and task executions across the Agent Daemon's Bots, including work awaiting a delegated Report. When there is active work, show a warning that switching can interrupt it and require explicit confirmation. Cancelling the dialog leaves the active selection and work as they were. Saving an inactive provider configuration does not switch the active selection.
- After confirmation, apply the switch using the existing provider selection behavior. New executions use the new selection. An admitted execution keeps its existing connection while it remains usable. If the switch interrupts work, settle it through the existing execution outcome. [Provider selection behavior](provider-settings.md#save-and-activate)

## Testing Decisions

Use the existing client-to-Daemon protocol boundary as the primary test seam. Exercise the Bot Conversation, scheduled task controls, and durable events with a test Daemon, temporary SQLite database, controlled time, and scripted provider. Assert externally visible task state, messages, and execution effects. Follow the existing Conversation tests for targeted corrections, cancellation, live updates, and restart. Verify the drawer and continued chat in the Tauri development window.

### Acceptance cases

1. Hold a delegated task open, send an unrelated chat message, and receive the reply while the Subagent is still active. Release the task and receive its report in the same Conversation.
2. Create a one-time task and a recurring task in chat. Verify the next occurrence in the selected time zone, including a fall-back repeat and a monthly date absent from the next month.
3. Update a recurring task's instructions while it runs. Correct the active Run separately. Verify the correction applies to the active Run and the next scheduled Run starts with the updated saved instructions.
4. Disable an active recurring task in the drawer and verify the active Run stops and the next occurrence does not start. Enable the task and verify it starts at the next future occurrence. Close the drawer and verify it has no effect on execution.
5. Cancel a one-time task before it starts and verify its plan is deleted and the Run never starts. Cancel another after it starts and verify its plan is deleted, the Run stops, and a late result is discarded.
6. Hold a recurring Run past the next occurrence, then stop the Daemon before another occurrence and restart it after that time. Verify the interrupted occurrence reruns before a Run handles the saved pending occurrence. The occurrence missed while the Daemon was stopped is skipped. Without opening the chat or sending a message, verify the next future occurrence restores the Bot's root Agent if needed and runs once.
7. Complete a Run while one paired client is viewing a different Bot and a second client is offline. Verify the first client receives a live Device Notification and reconnecting the second client stays silent. Open the originating Conversation on both clients and verify the same result loads once in the same message order. Repeat with both clients offline at publication and verify each loads the result when it opens the Conversation after a silent reconnect. Also complete a Run while an unrelated root Turn is held open and verify the result is published before that Turn settles.
8. Miss a one-time task while the Daemon is stopped and verify startup removes the expired plan without starting a Run. Restart during an active one-time Run after a completed external write. Verify the new Run retains the original Trigger input and requires confirmation before repeating that write. Restart again during the rerun and verify the plan is removed and its failed Run remains in the drawer. Verify the restart settlement emits a Scheduled Tasks notification and adds no Timeline item.
9. Create a six-hour interval at 10:15 and verify the first occurrence is at 16:15. Disable it past one occurrence, re-enable it, and verify it keeps the original cadence.
10. End a scheduled Subagent's Turn while it is awaiting work it delegated. Verify the Run remains active and publishes once when Rig sends the final Report.
11. Fail an Action transiently and verify it retries under the same Run ID. Exhaust the retry budget and verify the failure is retained and clicking the live Device Notification opens the originating Bot's Scheduled Tasks drawer. Verify an offline desktop loads the failure silently on reconnect. Dismiss an old Run and verify neither a newer failure nor another Bot's failure is removed. Show that a successful occurrence clears the remaining failures for its recurring task.
12. With an active chat Turn or task in another Bot, request an active provider or model switch. Verify the warning appears, cancellation preserves the selection, and explicit confirmation applies the switch. Verify a subsequent execution uses the new selection and interrupted work does not restart by itself.
13. Check for a new release. Verify an unchanged version skips the model and produces no report. Make the check fail and verify the Bot receives a failure finding and reports it in its own words, with no tool Retry row. Publish a new version and verify the next occurrence delivers the finding. Verify repeated observations of that release produce one report under the new-findings policy. Stop a Run during Precheck and verify a late finding does not start an Action.
14. Let a Bot create a task based on its duties. Verify the task uses the same drawer controls as other tasks and its Precheck, Action, and delegated work are read-only, including after editing the task or retrying a failed operation. Turn off autonomous creation and verify the saved task can still run and the Bot can still edit or delete it through the usual controls.

## Out of Scope

- Automatic catch-up for occurrences missed while the Daemon process was stopped.
- Automatic reruns for interrupted Conversation Turns.
- A separate Run history or task maintenance screen.
- A separate scheduler or Agent runtime in place of the existing Rig integration.

## Further Notes

This specification extends [the Rig Agent Daemon requirements](https://github.com/x-metheus/metheus/issues/13). The Agent Daemon remains the authority for saved plans and Conversation delivery whether it runs locally or remotely.
