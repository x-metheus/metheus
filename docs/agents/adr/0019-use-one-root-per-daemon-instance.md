# Use one root per Metheus Daemon instance

## Status

Superseded by [ADR 0021](0021-simplify-daemon-home-and-startup.md).

## Decision

Use one instance root on the Agent Daemon host. Resolve the default from the daemon process account's local application data directory or accept an absolute `--instance-root` override. Desktop-managed and standalone launch share that resolver. The root contains operator configuration, durable data, bootstrap secrets, a default shared Agent Workspace, and disposable cache and log directories. An operator can configure an external Workspace in the instance configuration.

A single root provides one way to locate, provision, and restore an instance across desktop and service deployment. Platform-native splits for each category integrate with OS-specific retention tooling, but require coordinating several paths for the same instance. The chosen layout assigns explicit backup and cleanup rules by directory. Chat task paths remain scoped to the operation.

[Directory layout contract](../../specs/daemon-directory-layout.md) · [Research and alternatives](../../research/daemon-directory-contract.md)
