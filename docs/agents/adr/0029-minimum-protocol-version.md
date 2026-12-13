# Accept peers from a minimum protocol version instead of an exact match

## Status

Accepted. Supersedes ADR 0025.

## Decision

The desktop and the **Agent Daemon** keep one integer protocol version, raised at most once per release when the protocol changes. Each side also declares the oldest peer it accepts. The **Agent Daemon** rejects paired-device requests below its minimum client version with the existing `protocol_version_mismatch` body, and the desktop refuses an **Agent Daemon** whose `/health` protocol version is below its minimum daemon version. An additive change raises only the protocol version. A breaking change, such as removing a field, route, or item kind or changing what a field means, also raises a minimum.

A feature that needs a newer **Agent Daemon** compares the `/health` protocol version once, in one place. When the daemon is too old, the desktop asks the user to update the **Agent Daemon** and offers no degraded version of the feature. Readers tolerate additive changes: the desktop skips **Conversation Timeline** items and **Bot Cards** of kinds it does not know and renders unknown error codes with generic text. A removal first stops writing the value and keeps reading it until a later release raises the minimum. The `/health` response and the `protocol_version_mismatch` body stay frozen across all versions.

Several desktops, and later mobile clients, pair with one **Agent Daemon**, and a remote **Agent Daemon** is upgraded separately from its clients. With an exact match, every release that changes the protocol locks out whichever side has not updated yet. T3 Code, Orca, and Paseo all accept version drift between clients and their server. No App release has shipped, so switching now costs no migration.

## Considered Options

- **An exact protocol version match until 1.0** (ADR 0025): dropped. It avoided tolerant readers, but forced a remote **Agent Daemon** and all its desktops to upgrade together. Its precedent, VS Code Remote, pushes its server over SSH to one client at a time, which does not fit an **Agent Daemon** reached over HTTPS by several clients.
- **A protocol that is always compatible in both directions**, as in Paseo: rejected while the protocol changes almost weekly before 1.0, because every schema change would need a manual check in both directions.
- **Named capability flags**, as in Orca and T3 Code: rejected because they need a new handshake field while `/health` is frozen. With a single release line, comparing the integer version is enough.

## Consequences

- The desktop needs the fallback for unknown error codes that ADR 0023 deferred to 1.0.
- A release that raises the minimum client version still locks out desktops that have not updated. Raise a minimum only when keeping the old shape costs more than that.
- **Direct-cut exception (protocol 11 → 12)**. The Bot Computer replacement in [#420](https://github.com/x-metheus/metheus/issues/420) removes queue fields, queued states, and tool approval variants together. Both minimums rise to 12 because the old queue and execution model cannot be honored. Historical approvals remain readable. Health and mismatch responses stay frozen.
- **Direct-cut exception (protocol 8 → 9)**: While isolating Rig behind `metheus-agent` before 1.0 ([#322](https://github.com/x-metheus/metheus/issues/322)), the native **Target Device** tool wire contract cut directly from Rig-serialized payloads to typed `metheus-protocol` DTOs by raising `PROTOCOL_VERSION`, `MIN_CLIENT_PROTOCOL_VERSION`, and `MIN_DAEMON_PROTOCOL_VERSION` from 8 to 9 together with no dual-format v8 compatibility adapter.
