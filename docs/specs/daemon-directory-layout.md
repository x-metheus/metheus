# Metheus Daemon directory layout

The Metheus Agent Daemon uses one instance root on its host. Desktop-managed and standalone Daemons use the same resolver and file ownership rules. A remote desktop uses the instance on the daemon host. Each instance has one Agent Workspace shared by all its Bots.

## Instance root

An absolute `--instance-root <path>` selects the instance. Without it, resolve the default from the daemon process account's local application data directory.

| Platform | Default instance root |
| --- | --- |
| Linux | `$XDG_DATA_HOME/metheus/daemon/default`, with `~/.local/share` as the fallback data base |
| macOS | `~/Library/Application Support/Metheus/Daemon/default` |
| Windows | The Local AppData Known Folder followed by `Metheus\Daemon\default` |

Resolve platform paths on the daemon host. Use an absolute XDG data base when supplied. On Windows use the operating system's Known Folder resolution. A service without a usable account data directory supplies an explicit root. For example, a Linux system service can select `/var/lib/metheus/research`. The process working directory, binary installation path, and desktop profile have no role in root selection.

The root identifies a writable instance for startup. Its stored instance identity survives an offline move or restore. Run one daemon per root. A separate instance uses a separate root, workspace, and reachable listener endpoint. A desktop launcher uses the same root selection as a standalone launch. Before the desktop attaches to an existing local listener or sends the selected instance’s operator token, verify a fresh challenge response bound to the selected instance ID and authenticated by the selected instance’s operator credential. A reported instance ID alone is insufficient. Remote pairing uses the existing paired connection flow and does not initialize or reconfigure a local instance.

## Directory layout

```text
<instance-root>/
  config.toml
  data/
    metheus.sqlite3
  secrets/
    master.key
    settings-token
  workspace/
  cache/
  logs/
```

| Path | Owner and contents |
| --- | --- |
| `config.toml` | Operator-owned startup settings. Read at startup and apply changes on restart. |
| `data/metheus.sqlite3` | Daemon-owned durable state, including instance identity, Bots, Conversations, attachments, work, schedules, pairing records and Settings. Settings include Provider and MCP connections, encrypted credentials, and Bot approval rules. SQLite may create recovery files alongside the database. |
| `secrets/master.key` | The key required to decrypt credentials held in the database. |
| `secrets/settings-token` | The operator authentication token. It can rotate independently of the master key. |
| `workspace/` | Default Agent Workspace. Contains user files shared by all Bots on the instance. |
| `cache/` | Rebuildable data, such as downloaded model assets. Create on demand. |
| `logs/` | Optional Daemon file logs. Create on demand. A service can collect stderr instead. |

The daemon process owns its data writes. The desktop sends authenticated Settings requests to the daemon and stores client preferences and device credentials on the client. Package resources are read from the installation. Temporary files use a private temp location. A Bot rename or deletion affects Bot state. Workspace files follow the user's file operations and backup policy.

## Configuration and Workspace

The root override is resolved before loading `config.toml`. Startup reads that file and applies defaults for omitted fields. The operator edits `config.toml`. The daemon commits application Settings to SQLite. Store credential values in the designated secret files or as encrypted records in SQLite. The initial configuration includes these fields:

```toml
layout_version = 1
listen_port = 8765
workspace = "workspace"
host_tools_enabled = false
```

Both launch modes use the same initialization operation to create the config, database, secrets, and default Workspace in an empty root. Invoke initialization when creating a new instance. Ordinary startup requires an initialized root and validates the instance before serving. An incomplete or damaged instance requires recovery.

Relative configuration paths resolve from the instance root, with `workspace/` as the in-root Workspace. An external Workspace uses an absolute path on the daemon host. Its resolved directory must be disjoint from the instance root. Validate path identities at startup, including aliases. The operator provisions any external Workspace.

The initial default for `host_tools_enabled` is `false` in both launch modes. When enabled, Daemon-host tools require authenticated requests and use Bot approval. Host file operations resolve relative task paths from the Agent Workspace and enforce the workspace boundary. Chat supplies a target and file scope for an individual operation. On paired devices, paths resolve there and desktop tool approval occurs there. The Workspace is a file-tool root. The operating system controls the full access of a launched shell process. [Tool and approval behavior](mcp-and-cross-device-execution.md)

## Clean initialization and recovery

This release starts with a fresh instance. Remove the legacy startup inputs. When replacing an older instance, the operator stops it, explicitly removes its instance data, and initializes an empty root. Initialization generates a new instance identity and credentials. Set up Providers, MCP Connections, and device pairing again. Startup reads only the current layout, and initialization refuses to overwrite an occupied root. An external Workspace is user-managed content.

For instances created under this layout, back up `config.toml`, a consistent SQLite snapshot, the matching master key in protected storage, and the Workspace, including an external Workspace. Keep or rotate the operator token according to restore policy. Logs, caches, package resources, and temporary files can be recovered or recreated separately. Restore a copy of the same instance at an inactive destination. Before starting it or enabling work and schedules, confirm that the original deployment is stopped and cannot restart. Only one deployment of that instance may be active. A user-facing content export has its own scope and excludes daemon credentials.

## Long-term contract

The root selection, platform defaults, configuration path and path interpretation, directory purposes, and backup requirements are stable. New configuration fields can extend the versioned schema. Cache contents, log rotation, temporary paths, locking implementation and the internal database schema can evolve while preserving the directory and recovery contract.

## Development acceptance

Run these checks on the development platform with a local Daemon. Defer native permission checks on other platforms and remote Daemon verification.

1. Under the same OS account, start desktop-managed and standalone Daemons and verify that they resolve the same default root, config, and Workspace from different process working directories. Verify an explicit absolute root, rejection of a relative root, and headless startup with an explicit root. Verify path resolution and permissions on the development platform.
2. Check same-root contention and disjoint instances. Verify that a listener that reports the expected instance ID but fails the ownership challenge cannot be attached and receives no operator token. Verify that an incomplete instance or a missing or mismatched key produces an error before serving.
3. In both launch modes, verify the same default host-tool behavior and enable host tools through the same configuration key. Verify that two Bots can read the same Workspace file from a request in Chat, accept an external Workspace, and reject file operations that resolve outside it. Run the separate cross-device text and local approval scenario from the [MCP specification](mcp-and-cross-device-execution.md).
4. Verify clean initialization of both desktop-managed and standalone instances, including initialization after explicitly removing an old instance. Verify that an occupied root is rejected and that the new instance has a fresh identity, key, token, and empty application data. Restore a current-layout snapshot at a new root. Keep the destination inactive until the source is stopped and prevented from restarting. Then verify the preserved instance ID, data, and credentials, and verify that a scheduled action runs only from the restored deployment. Purge cache and file logs and verify that durable data remains available.

[Architecture decision](../agents/adr/0019-use-one-root-per-daemon-instance.md) · [Research and platform sources](../research/daemon-directory-contract.md)
