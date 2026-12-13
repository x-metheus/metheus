# Name the Execution Target in every operation

## Status

Accepted. Extends [ADR 0018](0018-route-tools-through-agent-daemon.md).

## Decision

A **Bot** uses whatever the machine running its operation provides. The **Agent Daemon** does not select tools by where it runs. File and command operations form one set (`read`, `edit`, `write`, `shell`), and every call names its **Execution Target**: `host` for the **Agent Daemon** host, or a **Target Device**. The daemon validates the target and dispatches to one of two adapters. Differences between them stay inside each adapter: the **Agent Workspace** scope for the host; device presence, the Scheduled Task shell ban and credential delivery for a device. An unclear target is resolved by asking the user, never by guessing from the wording of the request. The same automatic review and **Bot Approval Rules** apply to every target. An explicit instruction such as “find the contract on my Mac mini” already authorizes the operation.

The host target is available by default, including on a native daemon. Metheus ships no browser with a native daemon. A **Bot** there uses the programs the user has installed, through `shell` like any other command.

A **Bot Computer** is a Linux environment that belongs to its **Bots** and hosts the **Agent Daemon**. Running the daemon in the container image or directly on a Linux host produces the same **Bot Computer**. It adds **Bot Screens** and browser tools on that machine without separate file or command tools. Each **Bot** runs its own Chromium on its own screen with its own sign-ins. The number of **Bot Screens** is unlimited; idle screens are reclaimed. Bots must be able to work in parallel without waiting for capacity, and a viewer is rarely open.

## Considered Options

- **Separate tool sets per target (`read` vs `desktop_read`) with keyword routing.** Dropped. The operations were identical, and choosing between the sets required about 900 lines of Chinese and English phrase matching that guessed the target from the request.
- **A browser bundled with every daemon, or a headless browser on native hosts.** Rejected. Nobody could take over a browser without a screen, and browser work is no different from other programs on the user's machine.
- **Shared browser sign-ins across Bots.** Rejected. Chromium allows one process per profile and one X display per process, so sharing requires either one shared screen or a Metheus-built browser interface. No product we surveyed shares sign-ins while isolating each desktop.
- **A default limit of two Bot Screens.** Dropped. Queued or refused screens delay or fail work that no one is watching.

## Consequences

Tool names change without migration. Approval and recovery records that reference the removed names become invalid on upgrade. Sign-in to a website is repeated once per **Bot** that uses it. Shell commands running as the same OS user can still read every **Bot**'s files and browser profiles.
