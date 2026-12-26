# Name the Execution Target in every operation

## Status

Accepted. Extends [ADR 0018](0018-route-tools-through-agent-daemon.md).

## Decision

A **Bot** uses whatever the machine running its operation provides. The **Agent Daemon** does not choose tools by where it runs. The user names the **Execution Target**. File and command operations form one set (`read`, `edit`, `write`, `shell`), and every call requires a `target` argument: `host` for the **Agent Daemon** host, or a paired **Target Device**. The daemon validates the target and keeps per-target rules behind it: the **Agent Workspace** scope on the host, and device presence, the Scheduled Task shell ban and credential delivery on a device. When the target is unclear, the **Bot** asks the user. The daemon never guesses from the wording of the request. Every target uses the same automatic review and **Bot Approval Rules**, without an additional mandatory confirmation on the device. An explicit instruction such as “find the contract on my Mac mini” already authorizes the operation.

The host target is available by default. A **Bot** uses the programs installed on that machine through `shell` like any other command.

## Considered Options

- **Separate tool sets per target (`read` vs `desktop_read`) with keyword routing.** Dropped. The operations were identical, and choosing between the sets required about 900 lines of Chinese and English phrase matching that guessed the target from the request.

## Consequences

Tool names change without migration. Approval and recovery records that reference the removed names become invalid on upgrade. Shell commands running as the same OS user can read every **Bot**'s files on the host.
