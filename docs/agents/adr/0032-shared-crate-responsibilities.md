# Assign responsibilities to shared Rust crates

## Status

Accepted. Refines [ADR 0021](0021-simplify-daemon-home-and-startup.md).

## Decision

Keep each contract in the crate shared by its readers and writers. The desktop can attach to a local **Agent Daemon** running a newer release because it reads `listen_port` and tolerates additional configuration keys. The daemon owns strict startup configuration, workspace resolution, and database preparation and backups.

- `metheus-protocol` owns shared wire types, including the frozen health response, and protocol version compatibility.
- `metheus-local-tools` owns the shared `read`, `edit`, `write`, and `shell` implementations used by the desktop and the Agent Daemon host. It uses `metheus-private-fs` and `metheus-credential-redaction` for filesystem access and credential scrubbing. Outbound HTTP checks belong to `metheus-egress`.
- `metheus-daemon-core` owns Rig-free and Bevy-free Agent Daemon persistence, the Conversation Writer, runtime ports, domain services, Credential Vault and platform keychain integration, and shutdown coordination. The daemon binary owns HTTP and SSE transport. Core enables Recall and Specta bindings through opt-in Cargo features.
- `metheus-agent` is the sole Rig and Bevy Anti-Corruption Layer. It owns provider integration, model execution, and ECS scheduling, and translates framework types at the boundary. Its entire reachable public API is Rig-free and Bevy-free. CI checks these boundaries with `mise run test-rig-acl`. [#322](https://github.com/x-metheus/metheus/issues/322)
- `metheus-daemon-instance` owns the **Daemon Home** and **Managed Agent Daemon** session contracts. The same types describe the files the daemon writes and the desktop reads, and the authenticated managed-session response.
- `metheus-egress` owns public address and host-name checks, DNS pinning for public requests, and bounded response reads. [#311](https://github.com/x-metheus/metheus/issues/311)
- `metheus-private-fs` owns private directory creation, alias-free directory traversal, singly linked regular file checks, and credential file leases. [#310](https://github.com/x-metheus/metheus/issues/310)
- `metheus-credential-redaction` owns secret scrubbing and `PROVIDER_CREDENTIAL_ENV`, the list of provider credential variables excluded from Shell processes. [#311](https://github.com/x-metheus/metheus/issues/311)
- `metheus-logging` owns logging, diagnostics, and OS version lookup.
