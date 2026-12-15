# Spec: Move the Metheus desktop to Electron and TypeScript

[Metheus glossary](../../GLOSSARY.md#language) · [Desktop IPC](../agents/adr/0027-proxy-daemon-traffic-through-tauri-ipc.md) · [Local lifecycle](../agents/adr/0026-local-daemon-lifecycle-modes.md) · [Protocol compatibility](../agents/adr/0029-minimum-protocol-version.md)

Baseline `d2ecc312`. This specification covers the desktop client. The Rust **Agent Daemon** remains independently deployable. Replacing the shipping client depends on the evidence under Testing Decisions.

## Problem Statement

When I switch between a Mac, a Linux computer and a Windows PC, I expect the same Conversation to keep its place, the composer to fit my text and the controls to work the same way. Metheus currently has to account for different browser engines when handling scrolling, clipboard access and gestures. A desktop change can also require work in React, generated Tauri bindings and a Rust desktop application, even when my Agent Daemon runs elsewhere.

Changing the desktop runtime puts more than the window at risk. I could lose a pairing, submit a decision twice, leave a command running after I cancel it or interrupt work on a computer I manage separately. I need to be able to upgrade without rediscovering which computer holds my data or controls a task.

## Solution

Ship one Electron desktop for Linux, macOS and Windows. Keep the current React interface and use TypeScript for all Metheus desktop behavior. Keep the Rust Agent Daemon local or remote, as the user chooses. A desktop developer can run the client against an existing remote Agent Daemon without a Rust build.

An existing user opens the upgraded application with the same trusted pairing, preferences and work. A new user can still connect remotely without setting up a local Agent Daemon. The desktop identifies where an operation will run, obtains the required approvals and honors the user's local startup policy. Keep the current desktop available until the replacement passes the same installed-app journeys and upgrade checks.

## User Stories

### Installing and connecting

1. As a new user, I want to choose a local or remote Agent Daemon so that I can work on the computer I intended.
2. As a remote user, I want to start and reconnect without creating a local Daemon Home so that my desktop stays a client only.
3. As a returning user, I want an upgrade to keep my existing pairing so that I can resume without retrieving another pairing code.
4. As a user opening a pairing link, I want to see and confirm a change of server so that an unexpected link cannot redirect my work.
5. As a user with a private-network deployment, I want to keep using my existing endpoint and see which transport it uses so that I know when traffic is unencrypted.
6. As a user switching connections, I want old results, prompts, attachments and screen contents cleared so that another pairing cannot inherit them, even at the same address.
7. As a user connecting to an incompatible peer, I want to know which side needs an update so that I can recover without discarding my pairing.
8. As a user whose secure storage is unavailable, I want a clear error and a retry so that my credentials remain protected.

### Continuing work across the upgrade

9. As a returning user, I want my Display Language, appearance, motion, update preferences and local startup mode retained so that the desktop behaves as I configured it.
10. As a user of several Bots, I want to return to my selected Space, Bot and read positions so that I can see what changed while I was away.
11. As a Bot Card user, I want my local edits and pending decisions retained for the same pairing so that I can finish or retry a decision without submitting it twice.
12. As a reader, I want loading earlier messages to keep the visible message in place so that I can follow a long Conversation.
13. As a writer, I want typing, input methods, paste, line wrapping and keyboard shortcuts to preserve my draft and focus so that I can edit comfortably on each platform.
14. As a user waiting for a Bot, I want Activity Status and complete messages to resume after a reconnect so that I see progress without partial or duplicate replies.
15. As a user working with attachments, I want to preview and save the expected bytes without overwriting another file so that I can use the result locally.
16. As a user opening a Device Notification, I want the intended Conversation to open in the current pairing so that a stale notification cannot take me to unrelated work.
17. As a user connecting a service, I want authorization to return to the initiating Connector so that cancellation or a late browser callback cannot configure a different account.
18. As a user asking for help, I want to copy a Diagnostics Report without exposing my files, messages or credentials so that I can share it safely.

### Devices, approvals and screens

19. As a user asking a Bot to work on this computer, I want the request to name the correct Execution Target so that the operation runs on the intended device.
20. As a Target Device owner, I want to disable desktop tools or deny an operation locally so that no change happens on my device without the required permission.
21. As a user approving a file edit, I want it confined to the approved scope and version so that a changed file or a redirected path does not affect another document.
22. As a user sharing a Vault Credential or Ephemeral Secret with a command, I want to approve each disclosure locally so that a general Bot Approval Rule cannot authorize it for me.
23. As a user cancelling work, I want the command and its child processes stopped and private temporary files removed so that the operation cannot continue after cancellation.
24. As a Bot Screen viewer, I want to watch live work without interrupting the Bot so that I can decide when to intervene.
25. As a user taking control, I want Takeover to survive a disconnect until I hand control back so that the Bot cannot interrupt my input and other Bots can keep working.

### Background operation and updates

26. As a user running Scheduled Tasks, I want background mode to start at login without a window and continue after I quit so that my tasks keep running.
27. As a user who selected Run with app, I want quitting to stop only the Managed Agent Daemon so that independently started work stays available.
28. As a user who selected Manual, I want reconnect and retry to leave startup under my control so that opening the app does not launch a process unexpectedly.
29. As a user reopening the desktop, I want it to recognize an existing Managed Agent Daemon so that I do not get duplicate processes or an unsafe shutdown.
30. As a user installing an update, I want the desktop to verify the release and recover from interruption so that I can resume with a working version and my existing data.
31. As an operator of a standalone Agent Daemon, I want to update it independently so that upgrading one desktop does not force a coordinated rollout.
32. As a desktop contributor, I want to run, typecheck and test the client with a remote Agent Daemon and a TypeScript toolchain so that desktop-only changes do not require a Rust desktop build.

## Implementation Decisions

### Runtime and ownership

- Retain React, Vite, the existing components, translations, interaction behavior and noVNC. Ship the same pinned, supported Electron release on each desktop platform. The renderer, preload and main process use TypeScript. No Metheus desktop Rust executable, Rust helper, Rust native add-on or Tauri runtime remains in the final product. The optional local Agent Daemon and its dependencies are the Rust side of the boundary.
- The main process owns single-instance routing, windows, menus, shortcuts, file dialogs, deep links, Device Notifications, browser callbacks, diagnostics, updates, active connection state, device tools and local lifecycle. Keep platform-specific window controls and drag behavior. Only open approved external destinations in the system browser. Keep sensitive work and blocking operations out of the renderer.
- Preload exposes a typed operation-by-operation interface and scoped subscriptions. The renderer owns presentation, local interaction state and user intent. Keep the current semantic commands, event payloads, error codes and cancellation behavior. Audit the baseline's 37 commands and five events against their callers before retiring the old bindings. The number and names of IPC channels are implementation details.
- The Agent Daemon remains authoritative for Bots, Spaces, Conversations, memory, Provider Configuration, Credential Vault, scheduling, execution policy and Takeover. Keep the Rust protocol definitions as the source of shared wire types, including notification destinations and problem bodies. Generate them independently of desktop bindings and check for drift in CI. TypeScript owns the desktop-only contract and runtime validation. Keep the shared Connector catalog and Bot Card definitions available to the frontend build without compiling Rust.

### Trust and compatibility

- **Proposed change to ADR 0027.** Replace its Tauri transport and Rust-only desktop device-token handling with an isolated Electron main process. Record the replacement decision before moving real credentials. The main process may decrypt and use the device token in memory. Never expose it to preload, the renderer, browser storage, logs, command arguments or diagnostics. This proposal does not authorize moving Provider or Vault storage to the desktop. If the change cannot be accepted, stop before real pairing and keep the current client.
- Use a trusted application origin, sandboxed renderers, context isolation, disabled renderer Node integration, a restrictive content security policy and navigation restrictions. Check the originating main frame, sender, arguments, connection and permissions on every privileged call. Give the renderer no generic IPC, filesystem, process, credential-store or arbitrary network access. Reject unknown operations. Keep internal shutdown outside the renderer contract.
- The main process exchanges single-use pairing codes, checks the selected origin and local instance, attaches the correct protocol and authorization headers and limits methods, routes, sizes and redirects. A candidate origin never receives the current token. Preserve native certificate verification and [ADR 0037](../agents/adr/0037-allow-plain-http-on-private-networks.md) private-network rules, including HTTPS for public IPs and for credential delivery to a Target Device.
- Bind requests, responses, pending approvals, OAuth callbacks, notifications, streams and cancellation to the active connection generation. Retire the previous generation before activating its replacement. A late authorization failure or protocol error cannot invalidate a new pairing. Explicitly cancel old work, close outstanding dialogs and discard old pixels. Use bounded delivery with ordered acknowledgements for Conversation events and binary screen data. Preserve [whole Bot messages](../agents/adr/0040-send-bot-messages-whole.md) and the existing Conversation Sync recovery behavior.
- Preserve the protocol, frozen health and mismatch responses and feature checks under ADR 0029. At this baseline both peers advertise version 18 and accept peers from 15, subject to each feature's minimum. Keep compatible Tauri and Electron clients able to share one Agent Daemon during rollout. Switching desktop runtimes alone requires no protocol bump, data schema change or forced remote update.

### Installed data, tools and processes

- Keep the desktop identity `com.metheus.desktop` and existing pairing-link scheme. Preserve existing OS-protected credentials or migrate them through a verified, platform-protected handoff. Reject plaintext or weak fallback storage. A locked store prompts a retry. Never silently clear an existing pairing or accept a replacement at the same address.
- Before the first replacement, support a repeatable transfer of desktop preferences, Display Language, lifecycle and update state, selected Space and Bot, local read positions, saved Bot Card edits and pending request identities. Validate the surviving pairing before restoring scoped data. Never replay a pending decision automatically. A new pairing does not inherit the previous pairing's drafts. A different browser engine cannot assume access to the old WebView's storage. If an export by the old client is needed, ship that transition before switching the installer. Block replacement on an unsafe transfer and keep the source usable for retry.
- Keep Daemon Home, existing Conversations, Recall, credentials, database and standalone installations intact. Rebuild disposable timeline caches from the Agent Daemon. Discard obsolete IPC handles and transient grants. Retain the original user data for recovery, protect temporary transfer data and clean it up after successful import or cancellation. Recovery must not resurrect a revoked device or resubmit an operation.
- Reimplement Target Device operations in TypeScript with the existing [Execution Target](../agents/adr/0036-name-the-execution-target-in-every-operation.md) and [credential delivery](../agents/adr/0022-credential-vault-boundaries.md) contracts. Preserve explicit local consent, file scope and version checks, timeouts, bounded output, redaction and cancellation of descendants. Deliver command credentials only after required local approval, through private temporary files with cleanup on completion, failure, cancellation and restart. Preserve the desktop tools switch. Keep host execution with the Agent Daemon.
- Preserve the [Bot Screen relay](../agents/adr/0038-stream-bot-screens-over-vnc.md) and [Takeover](../agents/adr/0034-pause-bot-computer-automation-during-takeover.md) rules. Only the current holder can send input once automation is paused. Reconnecting must obtain current authority before enabling controls. Keep other Bots independent.
- Preserve all three lifecycle modes and legacy defaults under ADR 0026. Unpaired and remote-only startup must not inspect or initialize Daemon Home. Disable future local login startup when switching to remote without stopping an already running Agent Daemon. Concurrent launchers converge on one instance. Check the specific managed boot before requesting shutdown and wait for that process to exit. An address, process ID or persistent instance identity alone cannot establish ownership. Leave standalone instances running and tell the user when an instance will remain active.

### Distribution and transition

- Keep Linux x64 AppImage, macOS Intel and Apple Silicon signed and notarized distributions, and the Windows x64 per-user installer, including current platform support and signing requirements. Preserve the application identity, protocol registration, packaged Agent Daemon, offline Recall assets, notices and independently signed standalone archives. Retain [standalone self-update](../agents/adr/0030-agent-daemon-self-update.md) and its compatible release feed.
- Provide a verified path from the last supported Tauri build to Electron and from one Electron release to the next on every platform. Verify payload authenticity, platform and version before installation. Linux needs explicit updater support. Never silently downgrade. Coordinate install records and startup exclusion, stop only a verified Managed Agent Daemon for installation in any mode, and abort if a required stop fails. Retain the ADR 0026 restart and retry behavior, including Windows handoff failure and the explicit Manual-mode start offer.
- Deliver in stages. First prove remote pairing, secure storage migration and Target Device cancellation. Then validate local ownership, Conversation Sync, attachments, screens and native integration. Rehearse installation, upgrade and recovery with the same release candidates. Keep Tauri as the shipping and recovery path while gates remain open. After acceptance, retire the desktop Rust crate, Tauri dependencies, bindings, drivers and build steps together with replacement CI, development instructions and release checks. Preserve equivalent security and compatibility checks in the new tooling.

## Testing Decisions

**Primary test boundary.** Drive the installed desktop as a user against a real Agent Daemon. Assert what the user sees and what actually changed on the selected computer. Reuse the existing Linux and Windows package journeys, the macOS two-architecture checklist and a deterministic provider fixture. Run the same scenarios against the current and replacement clients with disposable profiles. Keep test expectations independent of IPC channel names, component internals and the number of helper processes Electron itself uses.

**Controlled failures.** Reuse the existing pairing, proxy, desktop tool and updater fixtures where the installed journey cannot reliably induce races or failures. Inject at the peer, operating-system or distribution boundary. Keep a single set of expected outcomes for the desktop journeys and the focused regressions. Migrate the behavioral coverage of the current native tests before retiring them.

| Area | Observable acceptance criteria |
| --- | --- |
| Install and upgrade | On all four platform builds, exercise fresh install, a populated Tauri upgrade, a second launch, interrupted transfer, recovery, and an Electron-to-Electron update. Verify the pairing, settings, read state, edits and pending decision identity survive exactly once. Compare Daemon data and verify a separate paired client still works. |
| Remote client | Run desktop development and tests without a Rust desktop toolchain. Connect to an existing remote Agent Daemon, configure a Provider, chat, disconnect and re-pair at the same address. Confirm local Daemon Home is untouched. Verify private HTTP, trusted HTTPS, certificate failure and unsupported versions on both sides. |
| Isolation | Use synthetic canaries. The renderer cannot retrieve a device token, request arbitrary routes, invoke internal shutdown or authorize a different frame. No canary appears in diagnostics, logs or browser storage. Denied or unavailable secure storage preserves recovery. Late events, errors, downloads, approvals and notifications cannot mutate the new session. |
| Conversation and native UI | Reuse the scroll and composer regressions. Check input methods, keyboard and pointer navigation, zoom, native menus, localized dialogs, links, notification navigation and Connector callback cancellation. Disconnect during sync and verify complete messages, stable scroll position, single decisions, correct attachments and no partial saved file. |
| Target Device | Exercise allow, deny, disabled tools, changed files, redirected paths, wrong identity, credential refusal over plain HTTP, timeout and cancellation during a child command. Check effects on both machines and confirm descendants and private files are gone after exit, connection switch and recovery. |
| Bot Screen | Repeat the remote HTTPS journey from [#433](https://github.com/x-metheus/metheus/issues/433) with the candidate. Check live viewing, UTF-8 input, explicit handback, disconnect during Takeover, a second Bot, slow consumers and switching to a peer without screens. No old pixels, decisions or controls survive. |
| Lifecycle | Exercise all three modes, simultaneous login and interactive launch, reconnect after desktop restart, standalone and stale sessions, switching to remote, Scheduled Tasks after quit and a failed managed stop. Confirm the correct process remains or exits and the correct notice appears. |
| Release and recovery | Test corrupt signatures and payloads, stale versions, an interrupted Windows handoff, a locked install, and restart in each mode. Reject invalid artifacts before replacement. Verify independent standalone update, signed release metadata, native credential access after upgrade and offline Recall. Reuse the [release checklist](https://github.com/x-metheus/metheus/issues/31). |

Before switching the default, record the revision, package identity, OS and architecture, peer versions, results and unresolved deviations for every supported build. Agree on resource budgets before comparing equivalent release builds on the same hardware and workload. Report download and installed size, cold launch to usable input, idle and active CPU and memory for the desktop process tree, energy where available and Takeover latency. Account separately for the Agent Daemon. Require passing functional and recovery journeys, an accepted credential decision and results within the agreed budgets before retiring Tauri. If a gate fails, retain the current distribution and record the failing scenario against the candidate revision.

## Out of Scope

- Rewriting the Agent Daemon, its Rust dependencies, the Bot Computer or its screen executor. Changing model execution, memory semantics, the wire protocol or the remote deployment model.
- Shipping a Rust desktop helper or native Rust add-on, maintaining two permanent clients, replacing noVNC with a video protocol, or introducing web or mobile clients.
- Redesigning the interface, changing approval policy, requiring cloud accounts or resetting existing users' data. No new platform support or release is authorized by this specification.

## Further Notes

The macOS Apple Silicon probe ran the existing Conversation layout checks three times in both Electron 45.7.0 and WKWebView. Both passed. With simulated binary traffic the Electron adapter acknowledged 64 blocks in order and dropped a stale block after the pairing generation changed. These results establish component reuse only. Real pairing, credentials, device operations, native installers, other platforms and comparative performance remain unverified.

This specification preserves the Agent Daemon and remote verification work in [#420](https://github.com/x-metheus/metheus/issues/420) and [#433](https://github.com/x-metheus/metheus/issues/433). Their acceptance criteria and status remain independent. The project still needs a recorded decision replacing the desktop-specific parts of ADR 0027 and measured release budgets before cutover.
