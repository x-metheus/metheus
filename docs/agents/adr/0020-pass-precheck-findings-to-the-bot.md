# Pass Precheck findings to the Bot

A Scheduled Task uses one Run from Trigger admission through Precheck and the Bot's decision. Precheck detects changes without a model and forwards the finding to the Bot, which can decide how to respond even when the task has no prescribed follow-up. This lets unchanged checks finish without a model call while keeping decisions with the Bot and giving users one Run to track or stop.

[Bot background work proposal](../../specs/bot-background-work.md)
