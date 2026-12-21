# Run the Bot Computer on demand while the Agent Daemon stays available

## Status

Accepted for the design of [Plan B3](../../research/boxlite-external-daemon.md). The shared Box cleanup boundary is amended by [ADR 0048](0048-shared-box-task-scope.md). Amends [ADR 0036](0036-name-the-execution-target-in-every-operation.md) for the new architecture. Plan B replaces the earlier deployment model. It provides no compatibility mode for older clients, daemons or Docker deployments.

## Decision

One **Agent Daemon** can provide one optional **Bot Computer** alongside authorized **Target Devices**. Local and remote deployments use the same model. The daemon runs outside the Linux guest so that conversations, scheduling, and authorized **Agent Workspace** access can continue while the guest is off. The installer supplies the guest image. The first authorized Linux operation or explicit wake creates the persistent guest. Each Bot's first use brings up its own desktop with the guest, including for shell commands. A second Bot uses the same guest and opens its own desktop. Powering it off preserves the computer's identity, installed software, settings and browser profiles. If the original computer cannot be reopened, the daemon reports it unavailable. Creating a fresh guest would hide the loss of the user's environment.

For ordinary work with no device-specific intent, the **Bot** selects its **Bot Computer**. It asks when the intended machine or source file is ambiguous. Every tool call still names its **Execution Target**. Missing targets and unavailable computers never authorize execution elsewhere. Remove `host` as an execution target. Reject `host` requests without translating them into grants for the guest or a device.

### One device identity and one execution account per computer

The **Daemon Host** can execute authorized device operations directly, even on a headless server. A remote device uses its authenticated connection. Both use the same device permission checks, approvals and audit records. The caller selects the device. Local and remote execution describe how the daemon reaches it.

Device operations are available by default when the daemon starts locally or a paired remote Desktop connects. Users can turn off operations for an individual device while keeping the client connected for chat and approvals. This choice survives restarts and reconnections. Each operation still follows the existing approval rules.

Within one daemon, a computer has one stable device ID and at most one active executor. The initial release uses the daemon's operating system account locally and the paired Desktop's account remotely. A local Desktop authenticates independently and refers to the existing device as its sender. Signing in under another account cannot add an executor, switch accounts or transfer grants. If the requested user's files are unavailable, the Bot reports the limitation. Reconnecting, upgrading, renaming or restarting preserves identity. Names, addresses and account names alone cannot establish a match.

Requiring a running Desktop for all device operations would exclude headless machines. Giving the host an additional selector would let two routes address the same account under different permissions. B3 keeps headless execution while removing that ambiguity.

Naming a file on a **Target Device** selects that device for reading, processing and saving the result unless the user explicitly directs a step elsewhere. “This computer” identifies the sender of that instruction. The request determines the intended location. Each operation still needs its own authorization, including shell execution and transfer to another computer.

Approval, dispatch and recovery keep the same target identity. When a device is offline or lacks a required capability, stop dependent work and report what remains. A **Bot** may propose using software on a different device. Changing targets or reducing the requested scope requires a new user decision. Discovering an installed application or an identical path elsewhere never authorizes a fallback.

### Software, network access and credentials

Bots normally run as one ordinary Linux user. They can administer the guest using passwordless `sudo`, install system software and project dependencies, and use outbound internet access through BoxLite. We do not add a separate software approval system or per-Bot network policy. Guest administration grants no special rights on a **Target Device**.

Bots can use selected **Vault Credential** fields in guest commands and through a dedicated browser sign-in operation. Applications may retain sessions across restarts. Scheduled shell commands cannot request new credentials. The daemon retains the **Credential Vault**, database and key under the [storage encryption decision](0031-encrypt-credential-vault-secret-values.md).

### Separate approval, storage and delivery

[ADR 0046](0046-ask-only-when-an-approval-rule-matches.md) defines when an eligible operation needs user approval. The approval module receives the intended operation, verified target and credential requirements without secret values. A confirmation covers the operation and the selected fields together. The treatment of the earlier mandatory plaintext confirmation is an open design question. The Vault checks scope and revision before release. The destination handles delivery and cleanup. A browser sign-in cannot use an approval for a command or a different page.

[ADR 0022](0022-credential-vault-boundaries.md) documents the earlier credential design. B3 adds browser sign-in and removes the host-specific delivery contract. No compatibility adapter or previous transport is required. The [delivery design](../../research/boxlite-vault.md) records current behavior, credential policy choices and outstanding validation.

### Guest lifetime

The daemon owns the shared guest's lifetime. A remote desktop connects to the daemon, which still uses the local SDK on its server. The daemon counts active work across all Bots, including managed background commands, explicit viewing or control, transfers, pending operations and unresolved cleanup. A passive preview never wakes or keeps the guest running. The drawer expresses each Bot Screen's use or sleep without creating a separate shell-only lifetime state.

Every ordinary guest task runs through a formal Guest Task Scope inside the shared Box. The scope starts the task, manages ordinary descendants, handles cancellation, waits for cleanup and returns a structured receipt. Cancellation stops only that task's scope. Only an explicitly requested, managed background service may outlive it. If the daemon cannot confirm cleanup, the task becomes unresolved and prevents idle shutdown. The daemon may stop the shared Box only after all Bot activity references are clear and the idle threshold has elapsed.

## Consequences

- Exiting Desktop ends the client session. Local device operations remain available while the daemon runs unless the user disables them. A command running under the daemon account may read files accessible to that account, including daemon data. Its working directory does not confine it.
- The initial release keeps the existing scheduled device restrictions. Only the **Bot Computer** can run a scheduled shell command. A request naming a real device is rejected without rerouting. Ordinary scheduled file operations keep their existing approval requirements.
- [Guest process tests](../../research/boxlite-local-bundle.md#主进程退出后子进程仍能写盘) show that the main command can exit while a child continues writing. The SDK execution ID alone cannot confirm cleanup.
- [Local SDK experiments](../../research/boxlite-local-bundle.md) show that restarting a persistent guest requires its original local image directory. The installer must keep referenced images available across updates.
- The daemon owns one **Agent Workspace**. The guest mounts only this directory for working files. Each Bot starts in its own stable folder under the shared root. Other device directories stay on their devices. [Workspace Links](0043-share-local-embedding-and-isolate-knowledge-rag.md) remain anchored to the daemon's directory across guest shutdowns. Private **Bot Library** storage, the database and the **Credential Vault** stay outside the guest.
- An attachment starts in the receiving Bot's private Library. Making it available to Linux requires authorized delivery of a selected copy to the shared workspace. Other Bots can access that copy.
- Bots share one Linux user environment. Separate browser profiles and [screen takeover](0034-pause-bot-computer-automation-during-takeover.md) keep interactive sessions independent. Bots with administrative access can modify programs and inspect other profiles. A program that receives a secret can copy it. Removing temporary files cannot recall such copies. This model assumes mutual trust among Bots sharing the computer.
- Removing a Vault entry prevents future delivery from that entry. Existing sessions and copies held by applications may outlive it. Browser profiles are per Bot, while command-line sign-ins can be shared by all Bots.
- Running the whole daemon inside the guest would let us reuse the current image, but stopping it would also stop the scheduler needed to wake it. A separate guest per Bot would require coordinating shared files, software and sign-ins across machines.
