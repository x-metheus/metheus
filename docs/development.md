# Development workflow

Start with the [project instructions](../AGENTS.md). Locate the affected source and tests using the [code map](README.md#code-map). For desktop frontend changes, follow the [frontend instructions](../apps/metheus/AGENTS.md).

## Workflow selection

Choose the skill that matches the task and read its `SKILL.md`. Reuse accepted specifications and decisions. For non-trivial work, state assumptions and acceptance criteria and resolve open questions before implementation.

| Task | Skill |
| --- | --- |
| Clarify a design against the codebase | [grill-with-docs](../.agents/skills/grill-with-docs/SKILL.md) |
| Publish a specification from a discussion | [to-spec](../.agents/skills/to-spec/SKILL.md) |
| Split a plan into tickets and record their dependencies | [to-tickets](../.agents/skills/to-tickets/SKILL.md) |
| Evaluate incoming GitHub issues | [triage](../.agents/skills/triage/SKILL.md) |
| Implement work described by a spec or ticket | [implement](../.agents/skills/implement/SKILL.md) |
| Deliver a spec and its linked tickets on one integration branch | [implement-spec](../.agents/skills/implement-spec/SKILL.md) |
| Diagnose a bug or performance regression | [diagnosing-bugs](../.agents/skills/diagnosing-bugs/SKILL.md) |
| Develop a behavior test-first | [tdd](../.agents/skills/tdd/SKILL.md) |
| Review changes against the project standards and originating spec | [code-review](../.agents/skills/code-review/SKILL.md) |

For Rust implementation, porting, and review, use [rust-best-practices](../.agents/skills/rust-best-practices/SKILL.md), [rust-port](../.agents/skills/rust-port/SKILL.md), and [rust-review](../.agents/skills/rust-review/SKILL.md) respectively.

## Project artifacts

`/to-spec` publishes the specification as a GitHub issue in `x-metheus/metheus`. `/to-tickets` takes a plan, spec, or discussion and publishes one issue per approved ticket. Each ticket carries its acceptance criteria and blocking dependencies. When the source is a spec issue, the tickets become its sub-issues. See the [issue tracker guide](agents/issue-tracker.md) and [triage label mapping](agents/triage-labels.md).

| Repository reference | Location | Contents |
| --- | --- | --- |
| Feature specification, when maintained in the repo | `docs/specs/<feature>.md` | Scope, decisions, and acceptance criteria. Link the file from its spec issue. |
| Quality requirements | `docs/CONSTRAINTS.md`, when present | Agreed requirements and the commands that check them |
| Domain terminology and architecture decisions | Root `GLOSSARY.md` when present and shared ADRs, as described in the [domain guide](agents/domain.md) | Agreed terms, design decisions, and their rationale |

## Stack and verification

- The root Cargo workspace contains the standalone Agent Daemon, the Tauri native crate, and the shared logging, protocol, and daemon-instance crates. All members share the root lockfile, toolchain, `[workspace.dependencies]`, and `[profile.*]` configuration. Intermediate build artifacts live under `{cargo-cache-home}/build/metheus/{workspace-path-hash}` via [Cargo config](../.cargo/config.toml) (overridable with `CARGO_BUILD_BUILD_DIR`), isolating concurrent git worktrees so parallel builds never overwrite another branch's build scripts or workspace crates while keeping final binaries in each worktree's `target/`. Development and test builds emit `line-tables-only` debug info for workspace crates and omit DWARF for third-party dependencies; use `--profile dev-debug` when attaching an interactive debugger. For heavy multi-worktree development on laptops, configure user-global `~/.cargo/config.toml` with `rustc-wrapper = "sccache"` (with a bounded LRU disk cache such as `20 GiB`) to share third-party crate compilations safely across worktrees, cap `build.jobs` (for example `jobs = 4`) to prevent CPU starvation under concurrent agents, set `CARGO_INCREMENTAL=0` for one-shot verification runs to avoid `incremental/` disk I/O bloat, and prune old caches with `mise run clean-build-cache`. The daemon integration tests use temporary Daemon Homes and scripted providers. [Workspace manifest](../Cargo.toml) · [Agent Daemon guide](../apps/agent-daemon/README.md#checks)
- mise pins the development tools. Desktop frontend, site, and release tooling use their own Bun manifests and lockfiles. [mise configuration](../mise.toml)

Run these commands from the repository root. With mise activated in your shell, run Cargo and Bun directly. Otherwise prefix them with `mise exec --`.

| Command | Purpose |
| --- | --- |
| `mise install` | Install the pinned Rust and Bun versions |
| `cargo test --workspace --locked` | Test the native workspace |
| `cargo test -p metheus-agent-daemon --locked --test conversation` | Run the daemon protocol suite |
| `mise run test-daemon-unit` | Run Agent Daemon unit tests only |
| `mise run test-daemon-fast` | Run Agent Daemon tests without compiling the local Recall ML stack |
| `mise run check-rust` | Check formatting, Clippy across default, all-feature, and no-default-feature targets, and workspace rustdoc with warnings denied |
| `mise run verify-pr` | Install missing Bun dependencies, check Rig/Bevy boundaries and generated contracts, then run Rust checks, workspace tests, and desktop and release typechecks and tests |
| `mise run test-rig-acl` | Check the locked Rig/Bevy dependency boundaries and the reachable `metheus-agent` public API for the host platform |
| `mise run gen-types` | Regenerate the checked-in `bindings.ts` and `daemonApi.ts` snapshots |
| `mise run clean-build-cache` | Prune stale per-worktree Cargo `build-dir` caches older than `DAYS=7` (`DAYS=0` removes all) |
| `bun --cwd=apps/metheus install --frozen-lockfile` | Install the desktop's locked dependencies |
| `mise run daemon` | Build and start the standalone Agent Daemon |
| `mise run dev` | Pre-build the Agent Daemon and open the native Tauri development window (pre-merge verification) |
| `bun --cwd=apps/metheus run typecheck` | Check desktop TypeScript types (covers both `src/` and `tests/` per `apps/metheus/tsconfig.json`) |
| `bun --cwd=apps/metheus run test` | Run the desktop's Bun tests |
| `bun --cwd=tools/release run typecheck` | Check standalone release-tool TypeScript types |

The Rig/Bevy boundary tests use Python 3 and the pinned rustdoc JSON toolchain from the [checks workflow](../.github/workflows/checks.yml). Install that toolchain with `rustup toolchain install nightly-2026-07-03 --profile minimal`. The gates resolve Linux, macOS, and Windows dependency graphs on every host. CI runs the public API check natively on each of those platforms.

The Cargo tests behind `mise run gen-types` also refresh the `conversation-snapshot-wire.ts` fixture. The desktop typecheck includes `tests/`, so keep test fixtures aligned with wire changes.

### Protocol compatibility

An additive change raises only the shared protocol version. Bump it at most once per release. A breaking change also raises the applicable minimum peer version. To remove a value, first stop writing it and keep reading it. Drop the reader in a later release that raises the applicable minimum. An approved pre-1.0 direct protocol cut skips the dual-format compatibility shim. Keep `/health` and the `protocol_version_mismatch` response body frozen. [ADR 0029](agents/adr/0029-minimum-protocol-version.md)


### Standalone daemon

Run `mise run daemon` from the repository root to start the daemon in the foreground. It initializes missing state in the running account’s `~/.metheus` **Daemon Home** and prints its loopback address when ready. Tests that spawn a daemon pass an absolute temporary account home in `HOME` on Unix or `USERPROFILE` on Windows. In-process tests construct a temporary Daemon Home directly. [Standalone daemon setup](../apps/agent-daemon/README.md#headless-startup)

### Desktop project layout

`apps/metheus` contains the Bun manifest, Vite config and frontend sources alongside `src-tauri`. The project is based on the official Bun, React TypeScript, Tauri 2 scaffold. To reproduce the starting scaffold in an empty directory, run `bunx create-tauri-app@4.7.5 metheus --manager bun --template react-ts --tauri-version 2 --identifier com.metheus.desktop --yes`. See the [Tauri project guide](https://v2.tauri.app/start/create-project/) and [Vite integration guide](https://v2.tauri.app/start/frontend/vite/).

Install the [Tauri system prerequisites](https://v2.tauri.app/start/prerequisites/). Run `mise run dev` from the repository root or `bun run tauri dev` from `apps/metheus`. Tauri builds the Agent Daemon, starts Vite at `http://127.0.0.1:7322`, and compiles the debug App in the Cargo workspace. The App attaches to an already running local Agent Daemon. Restart that daemon after rebuilding it to load the new binary with the same Daemon Home. For native interactions, exercise the behavior in the App window. Set `METHEUS_AGENT_DAEMON_BIN` to use a specific daemon executable. [Standalone daemon setup](../apps/agent-daemon/README.md#headless-startup)

Implement and verify one increment at a time. During single-issue development, rely on fast deterministic checks (unit tests, scripted/mocked integration tests, typechecks, and Clippy) rather than live native-window or live external API runs. Defer native `mise run dev` window checks and live external API verification to pre-merge PR verification on the integrated branch. For documentation, check links, paths, commands, and the diff. Preserve existing checks and report results and unresolved blockers.

### Multi-ticket spec execution

When running `/to-tickets` and `/implement-spec` for a multi-ticket specification on one integration branch (keeping vendor skill files in `.agents/skills/` unmodified):

- **Shared exploration pass**: For specs with 5+ tickets touching shared core modules, run `/implement-spec` Step 2's read-only exploration subagent first to write shared module signatures, lock boundaries, Rig constraints, and test-fixture notes outside the repo before launching Wave 1 implementers.
- **Tiered per-ticket verification**: Declare each ticket's verification tier in `/to-tickets` so `/implement-spec` implementers follow it directly without manual reminders:
  - **Tier 1 (Pure frontend / TS, no regenerated bindings needed)**: run focused `bun --cwd=apps/metheus test <file>` and `bun --cwd=apps/metheus run typecheck` inside the ticket.
  - **Tier 2 (Isolated Rust unit logic, no wire or binding changes)**: run `CARGO_INCREMENTAL=0 mise run test-daemon-unit -- <filter>` as needed without compiling integration or Tauri binaries.
  - **Tier 3 (Cross-protocol, schema migration, or binding-dependent changes)**: update code and deterministic test source by inspection only; defer compilation, binding regeneration, and test execution to the pre-PR gate.
- After intermediate merges, run `CARGO_INCREMENTAL=0 cargo check --locked --bins --tests --no-default-features` to catch integration errors before the full suite. When extracting binary modules into libraries, audit `#[cfg(target_os = ...)]` public signatures and enum payloads on each supported OS for visibility mismatches.
- The final ticket runs `mise run verify-pr` before opening the PR and `mise run dev` once on the integrated branch before merge.
- Before `/code-review` or opening the integration PR, run `git fetch origin main` and use `origin/main` for the diff and merge. After the PR merges, archive child workspaces and subagents and remove `ready-for-agent` from closed tickets.

### Desktop releases

Run App production builds, packaging, and cross-platform package checks only for explicit release tasks.

| Command | Purpose |
| --- | --- |
| `bun --cwd=apps/metheus run build:frontend` | Build the production desktop frontend |
| `bash tools/release/linux-app/build.sh` | Package the desktop app and standalone daemon on Linux |
| `bash tools/release/macos-app/build.sh` | Build the unsigned macOS package on a native Mac |
| `./tools/release/windows-app/build.ps1` | Build the Windows x64 preview package in PowerShell |

The platform release scripts stage the daemon and verified Recall model, then invoke `tauri build` with the overlay generated by `tools/release/build-config.ts`. All three platforms use `TAURI_UPDATER_PUBKEY` to supply the updater public key. See the [Linux](../tools/release/linux-app/README.md), [macOS](../tools/release/macos-app/README.md), and [Windows](../tools/release/windows-app/README.md) guides and the [release workflow](../.github/workflows/app-release.yml).

## Skill resources and maintenance

The engineering workflows come from `mattpocock/skills` and the Rust workflows from `morganlinton/BeautifulRust`. Each skill has a `SKILL.md` and any supporting files in the [installed skills directory](../.agents/skills/). The source repository, commit, upstream path, and content hash are recorded in [skills-lock.json](../skills-lock.json).

When refreshing skills, update the installed directories and lockfile together through the installer. Verify that the skill links in this guide resolve after the update. Keep the repository’s tracker, triage, and domain conventions in [docs/agents/](agents/).
