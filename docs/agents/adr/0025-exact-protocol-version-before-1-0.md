# Require an exact protocol version match before 1.0

## Status

Superseded by [ADR 0029](0029-minimum-protocol-version.md).

## Decision

Until 1.0, the desktop and the **Agent Daemon** each declare one integer protocol version and connect only when the two are equal. A release bumps the version at most once, so several incompatible changes in one development cycle share a single bump. Because the versions always match, neither side handles unknown fields, **Conversation Timeline** items, or error codes. The `/health` response and the `protocol_version_mismatch` error body are frozen across all versions, because every build must be able to read them.

Before 1.0 the protocol changes almost weekly. Accepting a range of versions would mean every new error code, item kind, and card needs a fallback on the older side. VS Code Remote makes the same choice: its server must match the client exactly, and the client installs the matching server.

## Considered Options

- **A supported version range with tolerant readers**, as in Docker's API version negotiation and kubectl's version skew policy: planned for 1.0. At that point, restore a fallback for unknown error codes on the desktop; the existing degraded rendering for older **Bot Card** catalogs is the model.
- **An Agent Daemon that serves both N and N−1**: this needs adapters for the old version and still blocks a desktop that is newer than its **Agent Daemon**.

## Consequences

- A user with a remote **Agent Daemon** and several desktops must upgrade all of them together. Upgrading a remote **Agent Daemon** with one click from the desktop is tracked as separate work.
