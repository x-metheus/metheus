# Pass Precheck findings to the Bot

A Scheduled Task uses one Run from Trigger admission through Precheck and the Bot's decision. Precheck detects changes without a model and forwards the finding to the Bot, which can decide how to respond even when the task has no prescribed follow-up. This lets unchanged checks finish without a model call while keeping decisions with the Bot and giving users one Run to track or stop.

A failed Precheck, such as an unreachable source, is forwarded to the Bot the same way, as a failure finding with its error code and details. The Bot then tells the user in its own words and in the Conversation's language. The Agent Daemon never writes a message in the Bot's voice. When the Action reaches terminal failure, the Agent Daemon records a coded problem on the Run, refreshes the Scheduled Tasks drawer, and sends a Device Notification that opens the drawer. It adds no item to the Conversation Timeline. A daemon-written message would have to pick a language, and the Display Language belongs to each desktop. A model-written report would fail for the same reason the Action did.

> Amended by [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md): failed **Scheduled Task** **Actions** no longer write tool/retry rows into **Conversation** activity; after bounded transient auto-retries, terminal failures are recorded on the **Scheduled Task** **Run** for the **Scheduled Tasks** drawer and announced via **Device Notification**, while failed **Prechecks** continue to be forwarded to the **Bot**.

[Bot background work proposal](../../specs/bot-background-work.md)
