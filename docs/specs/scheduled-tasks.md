# Bot Scheduled Tasks

Approved for implementation. The published specification is tracked in [GitHub issue #42](https://github.com/x-metheus/metheus/issues/42). Uses the [Metheus glossary](../../GLOSSARY.md#language) and extends the [Bot execution requirements](https://github.com/x-metheus/metheus/issues/13).

## Problem Statement

Users want a Bot to carry out work at a future time or on a recurring schedule, including when the desktop is closed. They also want to keep chatting while lengthy work runs, receive the result in the same Conversation, and control the intended plan or execution without interrupting unrelated work.

## Solution

Users schedule work in chat and see the current Bot’s Scheduled Tasks in a right-side drawer. The Bot can delegate work to Subagents and remain available for conversation. The Agent Daemon runs scheduled work and delivers outcomes to the same Conversation. Users can change future instructions, correct or stop an active Run, cancel a one-time plan, or toggle a recurring plan.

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
19. As a Bot user, I want lengthy recurring executions to skip overlapping occurrences, so that the same task does not stack up.
20. As a Bot user, I want the result to appear automatically in the original Conversation, so that I can see it while discussing something else.
21. As a Bot user, I want to receive committed results when I reconnect, so that I can catch up after closing the desktop.
22. As a Bot user, I want execution failures to explain what happened and offer a retry, so that I can decide whether to try again.
23. As a Bot user, I want completed one-time plans removed from the drawer, so that it stays focused on scheduled work.
24. As a self-hosting user, I want future schedules to work after a Daemon restart before I send any chat message, so that unattended operation works.
25. As a self-hosting user, I want missed occurrences skipped and started work handled as interrupted after a restart, so that the Daemon does not replay past work on its own.
26. As a Bot user, I want to retry a specific failed tool call or Subagent operation, so that I can recover the affected work without repeating successful operations.
27. As a desktop user, I want a warning before changing the active provider or model while any Bot is working, so that I can decide whether to accept the risk of interrupting that work.

## Implementation Decisions

### Chat and delegation

- The Agent decides whether to call tools directly or delegate to a Subagent. It may delegate long or separable work without asking first. After delegating background work, it acknowledges the request and lets the user continue chatting while the work runs. Reports return to the same Conversation.
- A Bot creates a Scheduled Task only when the user explicitly requests a future or recurring execution. It confirms the name, schedule, time zone, and next occurrence after saving. In chat, the user can list plans, edit a plan, and ask about, correct, or stop an active Run. The Bot asks for clarification if it cannot identify the target.
- A change to the saved instructions applies to future Runs. A correction to an active Run applies to that Run. Stopping only a Run leaves its recurring schedule enabled.

### Scheduling

- Support one-time execution, daily times, selected weekdays, monthly dates, and fixed elapsed intervals. A fixed interval starts at task creation, with the first occurrence one interval later. Re-enabling selects the next future occurrence from that same sequence. Calendar rules use the saved local time zone. A monthly rule skips a month that lacks the specified date. A nonexistent local time produces no occurrence. During a fall-back transition, use the first occurrence of a repeated local time.
- Resolve the time zone from the current request, then from the saved `profile.time_zone` value in [UserMemory](../../apps/agent-daemon/src/user_memory.rs). Ask when neither supplies a usable zone. Validate the zone against the IANA database and save it with the plan. Later changes to the user's default zone leave saved plans on their selected zones.
- Start Runs in the background so the Bot remains available for chat. Publish results and failures in the same Conversation as soon as the Run settles, even during an unrelated chat Turn. On failure, give the reason and ask whether to retry. A user who reconnects receives the message through the existing replay behavior. [Conversation events](../../apps/agent-daemon/README.md#http-behavior)
- Allow one active Run per Scheduled Task. Skip a trigger if that task already has an active Run. After a process restart, arm only future occurrences from saved schedules and discard expired one-time plans. Use existing interrupted-work behavior for Runs that had already started.
- Remove a one-time plan when its Run succeeds, fails, or is interrupted. Keep completed results and execution failure notices in the Conversation.

### Retry failed work

- For a failed tool call or Subagent operation, identify the failed operation in the Conversation, explain the failure, and offer an explicit retry. If more than one retry is eligible and the user's reply does not identify one, ask which to retry. Keep the minimal durable information needed to retry after a reconnect, Daemon restart, plan edit, or deletion of a one-time plan. This includes the operation identity, its original tool inputs or the effective Subagent brief, and its owning Bot and Conversation.
- A confirmed tool retry reissues the identified call through normal tool dispatch with its original inputs and current permissions. A confirmed Subagent retry starts a fresh execution of the identified work using the brief in effect for the failed work. A new attempt uses the existing execution path and leaves recurring schedules in place. Each confirmation admits at most one retry. If the failed attempt already dispatched an external action whose outcome is unknown, explain that uncertainty before the user confirms the retry. Keep the existing interrupted-work handling for process restart.

### Desktop controls

- Provide a right-side drawer in the chat view. It lists the selected Bot's Scheduled Tasks, showing their name, timing, and next occurrence. A recurring task has an enable switch. A one-time task has a cancel action. The user can close the drawer independently of any task.
- Turning off a recurring task cancels future triggers and requests an immediate stop for its active Run. Re-enabling starts at the next future occurrence. Apply the same behavior when the user disables or enables the plan in chat.
- Cancelling a one-time task in the drawer or in chat deletes the plan and requests an immediate stop if its Run has started. The user can create a new one-time task if they want to schedule the work again. Stopping a Run does not undo external actions that have already completed.

### Rig integration

- Use Rig 0.47.1 `WakeAt` and `Due` for the next deadline. During machine sleep, an alarm in a surviving Daemon process becomes due on its next update if its deadline passed. Process exit discards in-memory alarms. At startup, reload saved plans and arm future deadlines. Follow Rig's default Turn policy. Normal exit stops active Turns, and unfinished Turns do not resume after restart. Use the Daemon's existing interrupted-work handling and persist only enough occurrence information to prevent duplicate admission. [Rig Clock](https://docs.rs/rig-harness/0.47.1/rig_harness/clock/) · [Rig exit source](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-ecs/src/turn.rs#L1003) · [Rig restore](https://docs.rs/rig-ecs/0.47.1/rig_ecs/restore/)
- Reuse the Bot's root Agent. If the Daemon has no live root for that Bot, restore it from its existing Conversation when the first eligible Run is due. Start the Run with `SpawnSubagent::task` using the current saved instructions as its brief and associate the Run with the resulting Subagent. Reuse Inbox `Steer` for an active Run correction and `StopTurn` for a stop. [Rig Subagents](https://docs.rs/rig-basics/0.47.1/rig_basics/subagents/) · [Rig Inbox](https://docs.rs/rig-ecs/0.47.1/rig_ecs/inbox/enum.DeliveryMode.html) · [Rig StopTurn](https://docs.rs/rig-ecs/0.47.1/rig_ecs/agent/struct.StopTurn.html)
- For an admitted scheduled Subagent, use its final Rig Report as the completion signal. Rig puts a Subagent whose Turn has ended but that still awaits delegated work into `Lifecycle::WaitingOn`. It emits the final Report on `Lifecycle::Finished`. Commit the eligible Report through the existing Conversation writer and event stream before model delivery of that Report. Route it through a single publication path so the result is available during an unrelated Turn. Handle execution failure through the same user-visible failure and retry flow. [Rig report lifecycle](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-basics/src/subagents/lifecycle.rs#L304) · [Rig upstream lifecycle test](https://github.com/0xPlaygrounds/rig/blob/f4d73dacdfabb3d9daa3f1de091efa490a84c601/crates/rig-basics/src/subagents/tests.rs#L1415)
- Check eligibility at admission if cancellation or disablement races with a trigger. Resolve races between cancellation and result publication in commit order. A committed cancellation discards a later result. A result already committed stays in the Conversation.

### Active provider or model changes

- Before applying a change to the active provider or model, check for active chat Turns and task executions across the Agent Daemon's Bots, including work awaiting a delegated Report. When there is active work, show a warning that switching can interrupt it and require explicit confirmation. Cancelling the dialog leaves the active selection and work as they were. Saving an inactive provider configuration does not switch the active selection.
- After confirmation, apply the switch using the existing provider selection behavior. New executions use the new selection. An admitted execution keeps its existing connection while it remains usable. If the switch interrupts work, surface the interruption through the existing execution outcome and leave any retry to the user. [Provider selection behavior](provider-settings.md#save-and-activate)

## Testing Decisions

Use the existing client-to-Daemon protocol boundary as the primary test seam. Exercise the Bot Conversation, scheduled task controls, and durable events with a test Daemon, temporary SQLite database, controlled time, and scripted provider. Assert externally visible task state, messages, and execution effects. Follow the existing Conversation tests for targeted corrections, cancellation, event replay, and restart. Verify the drawer and continued chat in the Tauri development window.

### Acceptance cases

1. Hold a delegated task open, send an unrelated chat message, and receive the reply while the Subagent is still active. Release the task and receive its report in the same Conversation.
2. Create a one-time task and a recurring task in chat. Verify the next occurrence in the selected time zone, including a fall-back repeat and a monthly date absent from the next month.
3. Update a recurring task's instructions while it runs. Correct the active Run separately. Verify the correction applies to the active Run and the next scheduled Run starts with the updated saved instructions.
4. Disable an active recurring task in the drawer and verify the active Run stops and the next occurrence does not start. Enable the task and verify it starts at the next future occurrence. Close the drawer and verify it has no effect on execution.
5. Cancel a one-time task before it starts and verify its plan is deleted and the Run never starts. Cancel another after it starts and verify its plan is deleted, the Run stops, and a late result is discarded.
6. Hold a recurring Run past the next occurrence, then stop the Daemon before another occurrence and restart it after that time. Verify the skipped occurrences do not run later. Without opening the chat or sending a message, verify the next future occurrence restores the Bot's root Agent and runs once.
7. Disconnect the client before a scheduled Run completes. Reconnect and verify the result appears once in the same Conversation. Also complete a Run while an unrelated root Turn is held open and verify the result is published before that Turn settles.
8. Miss a one-time task while the Daemon is stopped and verify startup removes the expired plan without starting a Run. Restart during an active Run and verify it follows existing interrupted-work behavior. Separately, force a Run to fail while the Daemon is up and verify the Conversation shows the reason and offers a retry.
9. Create a six-hour interval at 10:15 and verify the first occurrence is at 16:15. Disable it past one occurrence, re-enable it, and verify it keeps the original cadence.
10. End a scheduled Subagent's Turn while it is awaiting work it delegated. Verify the Run remains active and publishes once when Rig sends the final Report.
11. Fail a tool call and a one-time Subagent Run. Confirm each retry in chat. Verify the tool receives its original inputs and the Subagent receives the failed attempt's effective brief after the plan has been removed. Verify duplicate delivery of a confirmation does not start another attempt.
12. With an active chat Turn or task in another Bot, request an active provider or model switch. Verify the warning appears, cancellation preserves the selection, and explicit confirmation applies the switch. Verify a subsequent execution uses the new selection and interrupted work does not restart by itself.

## Out of Scope

- Automatic catch-up for occurrences missed while the Daemon process was stopped or automatic continuation of interrupted Runs.
- A separate Run history or task maintenance screen.
- A separate scheduler or Agent runtime in place of the existing Rig integration.

## Further Notes

This specification extends [the Rig Agent Daemon requirements](https://github.com/x-metheus/metheus/issues/13). The Agent Daemon remains the authority for saved plans and Conversation delivery whether it runs locally or remotely.
