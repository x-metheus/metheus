# Name the Execution Target in every operation

## Status

Accepted. Extends [ADR 0018](0018-route-tools-through-agent-daemon.md).

## Decision

A **Bot** uses whatever the machine running its operation provides. The **Agent Daemon** does not choose tools by where it runs. The user names the **Execution Target**. File and command operations form one set (`read`, `edit`, `write`, `shell`), and every call requires a `target` argument: `host` for the **Agent Daemon** host, or a paired **Target Device**. The daemon validates the target and keeps per-target rules behind it: the **Agent Workspace** scope on the host, and device presence, the Scheduled Task shell ban and credential delivery on a device. When the target is unclear, the **Bot** asks the user. The daemon never guesses from the wording of the request. Every target uses the same automatic review and **Bot Approval Rules**, without an additional mandatory confirmation on the device. An explicit instruction such as “find the contract on my Mac mini” already authorizes the operation.

The host target is available by default. A daemon without the Bot Screen executor, such as a native macOS or Windows daemon, ships no browser. A **Bot** there uses the programs installed on that machine, through `shell` like any other command.

A **Bot Computer** is a Linux environment that belongs to its **Bots** and hosts the **Agent Daemon** with the Bot Screen executor. A container and a directly installed Linux host provide the same **Bot Computer**. It adds **Bot Screens** and browser tools on the host target, with no separate file or command tools. Each **Bot** runs its own Chromium on its own screen with its own sign-ins. The number of **Bot Screens** is unlimited, and idle screens are reclaimed. **Bots** must be able to work in parallel without waiting for capacity, and a viewer is rarely open.

## Considered Options

- **Separate tool sets per target (`read` vs `desktop_read`) with keyword routing.** Dropped. The operations were identical, and choosing between the sets required about 900 lines of Chinese and English phrase matching that guessed the target from the request.
- **A browser bundled with every daemon, or a headless browser on native hosts.** Rejected. Nobody could take over a browser without a screen, and browser work is no different from other programs on the user's machine.
- **Shared browser sign-ins across Bots.** Rejected. Chromium allows one process per profile and one X display per process, so sharing requires either one shared screen or a Metheus-built browser interface. No product we surveyed shares sign-ins while isolating each desktop.
- **A default limit of two Bot Screens.** Dropped. Queued or refused screens delay or fail work that no one is watching.

## Consequences

Tool names change without migration. Approval and recovery records that reference the removed names become invalid on upgrade. Sign-in to a website is repeated once per **Bot** that uses it. Shell commands running as the same OS user can still read every **Bot**'s files and browser profiles.
