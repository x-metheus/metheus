# Update a standalone Agent Daemon in place, installed from a desktop

## Status

Accepted. Follows [ADR 0029](0029-minimum-protocol-version.md). Extends the shutdown contract of [ADR 0026](0026-local-daemon-lifecycle-modes.md).

## Decision

A standalone **Agent Daemon** updates itself the way the desktop does. It checks the App release feed for the latest version, then downloads and verifies the matching daemon archive and its signature in the background. It caches the signed archive itself, not extracted files, and checks the signature again before installing. It installs only when a user on any paired desktop chooses to. It never installs unattended, and it never moves to an older version. Release archives are signed with the App updater key, and the **Agent Daemon** verifies that signature with a public key built into the binary. A checksum published next to the archive is not enough.

To install, the **Agent Daemon** extracts the archive into a temporary directory beside its executable, on the same filesystem, and runs the new binary's `--version` to confirm that it executes on the host. It then renames the current executable and `recall-model` to `.old`, moves the new files into place, drains work with the ordered shutdown from ADR 0026, and `exec`s itself in place. The ordered shutdown is shared by both callers: the managed-only `/internal/shutdown` route and the standalone install. Because the process ID and executable path stay the same, systemd, launchd, tmux, and `nohup` setups all keep working without a separate launcher. The `.old` files are the manual rollback.

Two routes stay frozen across all versions and are exempt from the protocol check, like `/health`. They still require a paired device:

- `GET /update` reports the running version and one update state: idle, downloading, ready with a version, or unavailable with a reason code.
- `POST /update/install` is local-only and installs only the verified cache. Remote `GET /update` reports the running version with `unavailable` and `self_update_disabled`, even when a local update is ready.

After the install, the desktop polls `GET /update` until it reports the target as the running version. `instanceId` survives a restart, and the old process still answers while it drains, so `/health` alone cannot show that the restart happened. The desktop may call these two routes from the protocol block page even after a protocol mismatch. They must ship before the first App release, because an **Agent Daemon** without them can only be updated by hand.

Self-update is unavailable on Windows, when the install directory is not writable, for a **Managed Agent Daemon** (which the App update replaces), and when `self_update = false` in `config.toml`. In these cases the desktop shows manual upgrade instructions. When both updates are ready, the desktop offers one action that updates the **Agent Daemon** first and then the App. Updating the App first could leave it unable to reach a daemon below its new minimum.

## Considered Options

- **Install unattended on a schedule**: rejected. It would interrupt Turns and **Scheduled Task** Runs at arbitrary times, and a release that raises the minimum client version would lock out desktops while no one is watching.
- **Install to the requesting desktop's exact version**: dropped once ADR 0029 removed the exact protocol match. Installing the latest release lets the daemon prepare the download before anyone asks.
- **Versioned runtime directories with a separate launcher**, as in T3 Code, or **transactional activation with rollback**, as in Orca: rejected. Both need a supervisor that a hand-run standalone daemon does not have, and ADR 0026 already rejected writing native service installers.
- **Exit and rely on the service manager to restart the daemon**: rejected, because a daemon started with `nohup` or in tmux would stay down.
- **Have the desktop push the archive to the host**: rejected. The binary bundled with the desktop is built for the desktop's platform, which may not match the host's.

## Consequences

- A new binary that passes the preflight but fails at startup leaves the daemon down until someone renames the `.old` files back on the host. If the new build has already migrated the database, the old binary refuses it. Recovery then also needs the snapshot that startup writes before migrating. There is one, and it is deleted once the migrated daemon serves its API. It isn't kept longer, because restoring it later would lose every write since, and deleted **Bots** would linger in it. All pending migrations share one transaction, so a failed migration changes nothing and needs no snapshot.
- Windows hosts and package-managed installs keep the manual upgrade path.
