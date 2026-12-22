# Developing Metheus

Technical reference for contributors and coding agents. For the product overview, see the [README](README.md).

## Architecture

Metheus is a Tauri desktop app paired with a standalone Rust Agent Daemon that runs Bots through Rig. The daemon can run on the same computer as the desktop or on another machine. See the [Glossary](GLOSSARY.md) for project terms and the [ADRs](docs/agents/adr/) for recorded decisions.

| Path | Contents |
| :--- | :--- |
| [apps/metheus](apps/metheus) | Desktop app frontend (React, Vite, Tailwind) |
| [apps/metheus/src-tauri](apps/metheus/src-tauri) | Desktop app native shell (Tauri) |
| [apps/agent-daemon](apps/agent-daemon) | Standalone Agent Daemon ([guide](apps/agent-daemon/README.md)) |
| [crates/agent](crates/agent) | Agent runtime and provider discovery backed by Rig and Bevy |
| [crates/daemon-core](crates/daemon-core) | Agent Daemon persistence, domain services, and runtime and HTTP ports |
| [crates/daemon-instance](crates/daemon-instance) | Daemon Home and Managed Agent Daemon session contracts shared with the desktop |
| [crates/protocol](crates/protocol) | Shared wire types for clients and the Agent Daemon |
| [crates/local-tools](crates/local-tools) | Filesystem and shell tools for the daemon host and Target Device |
| [crates/egress](crates/egress) | Public destination checks, DNS pinning, and bounded HTTP reads |
| [crates/credential-redaction](crates/credential-redaction) | Output redaction for credential-bearing tool calls |
| [crates/private-fs](crates/private-fs) | Private filesystem primitives for approved shell executions |
| [crates/logging](crates/logging) | Shared log output for the App and Agent Daemon |
| [tools](tools) | Release scripts, repository invariant checks, Rig boundary checks, and memory evals |

## Quick start

Install [mise](https://mise.jdx.dev/getting-started.html) and the [Tauri system prerequisites](https://v2.tauri.app/start/prerequisites/). Run these commands from the repository root.

```sh
mise install
mise exec -- bun --cwd=apps/metheus install --frozen-lockfile
mise run dev
```

`mise run dev` builds the local Agent Daemon, then runs `bun run tauri dev` in the desktop project. Tauri starts Vite and compiles the Rust debug target as needed. The desktop can start the daemon it finds next to its executable, or connect to a running one. Set `METHEUS_AGENT_DAEMON_BIN` to an absolute executable path to override the daemon used for desktop-managed startup.

To run the daemon on its own, use `mise run daemon`. See the [Agent Daemon guide](apps/agent-daemon/README.md#headless-startup) for its startup, Daemon Home, and pairing.

On first launch, connect to an Agent Daemon with its address and one-time pairing code. The desktop stores its credential in the OS keychain. Provision a model in desktop Settings after pairing. For a remote connection, enable the Agent Daemon's native HTTPS listener on a private network and use an address covered by its certificate.

## Checks

All verification tasks live in [mise.toml](mise.toml). Run `mise tasks` to list them.

| Task | What it runs |
| :--- | :--- |
| `mise run test-daemon-unit` | Agent Daemon unit tests, without integration test binaries |
| `mise run test-daemon-fast` | Agent Daemon unit and integration tests, without the local Recall ML engine |
| `mise run test-execution-targets` | Focused host, device, transfer, discovery, scheduling and recovery tests in one Cargo invocation |
| `mise run check-changed -- --base origin/main --dry-run` | Preview [focused local checks](tools/verify-daemon/README.md) for committed and working changes. Omit `--dry-run` to run them. |
| `mise run test-stress -- --repeat N …` | [Repeat a test](tools/verify-daemon/README.md#repeat-a-test) with separate logs and a nonzero exit on any failure |
| `mise run test-linux-graphical` | Executor Clippy, real Chromium and daemon Takeover restart in ephemeral Docker, shared with Linux CI |
| `mise run check-rust-headless` | Rust formatting, headless workspace Clippy, and headless documentation without WebKitGTK |
| `mise run check-rust` | Rust formatting, Clippy, and documentation |
| `mise run check-invariants` | Workspace lint inheritance, Specta pinning, crate boundaries, Debug redaction, and doc links (`--group static\|cargo` available on [check.py](tools/repo-invariants/check.py)) |
| `mise run test-rig-acl` | Rig and Bevy dependency graphs and the `metheus-agent` public API |
| `mise run gen-types` | Regenerates the checked-in Tauri and daemon API TypeScript bindings |
| `mise run verify-daemon` | Daemon feature combinations, isolated recovery, lint, docs, invariants and Rig checks |
| `mise run verify-pr` | Rig, invariants, Rust checks, workspace tests including binding generation, generated diff, isolated Unix recovery, offline product checks, desktop and release typechecks and tests |

Choose a focused check during development and match final local verification to the files changed:

- **Docs-only or downloaded-skills-only PRs**: run `python3 tools/repo-invariants/check.py --group static` (no `verify-pr`).
- **Frontend-only PRs** (`apps/metheus/**`, excluding `apps/metheus/src-tauri/**` and generated contract files `apps/metheus/src/lib/generated/**` and `apps/metheus/tests/helpers/conversation-snapshot-wire.ts`): run `bun --cwd=apps/metheus run typecheck`, `bun test` in `apps/metheus` (at most once per final commit), `bun --cwd=apps/metheus run build:frontend` if build config or bundling is affected, and `python3 tools/repo-invariants/check.py --group static` (no full Rust `verify-pr`).
- **Avatar-only PRs** (`packages/avatar/**`, `apps/metheus-avatars/**`, `apps/avatar-playground/**`): run the affected Avatar build/tests and desktop frontend checks (no full Rust `verify-pr`).
- **Rust, protocol, generated contracts, persistence, or cross-module integration PRs**: run `mise run verify-pr` once on the clean integrated commit (after review edits settle, not on intermediate commits). It already runs the binding tests, so a separate `gen-types` pass is only needed to refresh snapshots independently. Run `mise run test-linux-graphical` separately for affected changes.

Run `mise run verify-preflight` to check the selected Python 3.11+ interpreter, SQLite grammar and temporary storage, build directory access and Linux isolation. `verify-pr` runs this automatically before taking the Cargo lock. If macOS selects an older system Python, put a supported interpreter first on `PATH` (for example `export PATH="$(dirname "$(uv python find --managed-python 3.13)"):$PATH"` with a managed Python 3.13 already installed).

`verify-pr` continues independent checks after a failure and marks dependent checks `blocked`. Exit 1 means a failure or changed checkout. Exit 2 with an `incomplete` report means required coverage was unavailable. Only full success exits 0. Linux CI runs the offline replay and repeats the tool tests with its built Daemon, including the Linux parent-death tests. Use `mise run verify-status` for progress, logs and retry candidates. See [verification status](tools/verify-daemon/README.md#verification-status) for matching CI observations to a local run.

For independent audit, [retain a private PR archive](tools/product-eval/acceptance.md#retain-and-recheck-a-private-archive) with `mise run verify-pr -- --evidence-dir /private/new-run`. To exercise the CI verifier on its own, use `mise run test-verifier-loopback`.

The verification plans, Daemon integration and recovery tasks, `eval-offline`, `test-verifier-loopback`, `check-changed` and `test-stress` share an advisory lock per Cargo target. A conflict reports the owning task, PID and checkout. Wait for it or use another worktree with its own target. Raw Cargo commands, direct tool invocations and development builds can still replace binaries. Keep them separate from verification. The OS releases the lock on process exit. Leave the lock file in place.

`verify-pr`, `verify-daemon` and `test-execution-targets` print the path to `target/verify-{pr,daemon,targets}/<commit>/<run>/summary.json`. Each report records stage logs, test counts and the initial and final Git revision and dirty state. Only a passing report with both dirty flags false and both revisions matching the current HEAD verifies a commit. A dirty run is useful while editing.

To retry a failed stage with unchanged dependencies, toolchain and environment, use `mise run verify-pr -- --resume`. It reuses passing stages with existing logs from the latest completed run on that same clean commit and records their original log paths. Keep those logs while using the report. Run without `--resume` after environment changes or to repeat a flaky test. Project tasks disable automatic pruning of installed mise tool versions.

### Offline product checks

Use Python 3.11 or newer. `mise run eval-check` runs the public catalog, synthetic accounting and other offline tool tests. Loopback tests use an existing debug Daemon when available. No credentials, live inference or Inspect installation are required.

```sh
cargo build --locked -p metheus-agent-daemon
mise run eval-offline -- --case conversation.feeling --case conversation.expert-advice
mise run eval-offline -- --group conversation
mise run eval-offline
```

The full suite includes [confined tool cases](tools/product-eval/cases.md) that require Linux, `/usr/bin/bwrap` with working private namespaces, system Python 3.11+ and a CA bundle. If isolation is unavailable, those trials report `unavailable` and the full run is incomplete. You can still run individual groups such as `conversation`.

Choose [cases by impact](docs/specs/product-behavior-evaluations.md#select-checks-by-impact). Explicit selections require every requested case. The default runs all current Core revisions, the separate Delegation and [Collaboration controls](tools/product-eval/collaboration.md) and both historical permanent-language-change revisions. Selecting `memory.reply-language.temporary-override` also runs both original revisions. A historical failure blocks merge even when current Core passes. Missing executors or required observations leave the full suite incomplete. See [offline acceptance and review](tools/product-eval/acceptance.md) for counts, limitations and retained proof. Set `METHEUS_EVAL_DAEMON` to select another local build of the same sources. Pass `--issue` and `--base` or set `METHEUS_EVAL_ISSUE` and `METHEUS_EVAL_BASE` for verification. Defaults are the evaluation spec #491 and the first parent of HEAD. The [product evaluation workflow](.github/workflows/ci-product-eval.yml) runs lightweight validation and clean offline replay even on case-only drafts. It checks the merge commit against the PR event’s base SHA. Manual dispatch uses the selected commit as its own baseline. When that baseline includes a public catalog, the runner rejects edits to prior pins and history before launching the Daemon.

Each run prints the path to a fresh private `summary.json` outside the checkout. Use `--out` for a new directory you control. Each case subdirectory holds the pinned manifest, events and judgments. Exit 1 indicates a decisive failure and 2 indicates invalid inputs or incomplete evidence. Inspect both `failed` and `complete` because a partial run can reveal a violation. Scripted replay leaves live qualities unmeasured.

`verify-pr` uses the executable path from Cargo's build output and pins its SHA-256 through execution and retry. It ignores `METHEUS_EVAL_DAEMON` for these stages and links the full clean run and evidence digests from `eval-offline`. Keep the private directory and stage logs for retry. Changed or missing proof requires a new run. Remove the private directory after review when you no longer need the evidence.

Use `mise run eval-rescore -- --run "$CASE_DIRECTORY" --rubric 2` on a [compatible saved trial](tools/product-eval/cases.md#rescore-without-dispatch). `mise run eval-plan -- --profile tools/product-eval/fixtures/study.json --group conversation` previews a study without dispatch or approval.

## Build directory and caching

Cargo uses its default workspace-local `target/` directory so all intermediate artifacts (`deps/`, `build/`, `incremental/`, `.fingerprint/`) and final binaries live inside each Git worktree.

- **Per-worktree isolation and automatic reclamation:** Keeping `target/` inside each worktree prevents parallel builds across worktrees from colliding and ensures deleting a worktree reclaims its entire Rust build footprint. Do not share a single `target/` across worktrees, and do not point Cargo `build-dir` or `CARGO_TARGET_DIR` outside the worktree (which leaks orphaned caches whenever ephemeral worktrees are removed).
- **Cross-worktree acceleration:** Use a size-bounded compiler cache such as `sccache` in your personal `~/.cargo/config.toml` (`[build] rustc-wrapper = "sccache"`) instead of an unbounded external Cargo build directory.
- **Release and CI lanes:** Packaging scripts intentionally override `CARGO_TARGET_DIR` inside `.lane/` (still within the worktree) to isolate release artifacts.
- **One-time cleanup of legacy external caches:** Branches based on `main` from `5a06350c` until PR #434 stored intermediate build artifacts under `${CARGO_HOME:-$HOME/.cargo}/build/metheus` (or `%CARGO_HOME%\build\metheus` / `%USERPROFILE%\.cargo\build\metheus` on Windows). Once no active worktrees remain on those commits, inspect and remove the legacy directory manually:

```sh
# macOS / Linux
du -sh "${CARGO_HOME:-$HOME/.cargo}/build/metheus"
rm -rf "${CARGO_HOME:-$HOME/.cargo}/build/metheus"
```

```powershell
# Windows (PowerShell)
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
Remove-Item -Recurse -Force (Join-Path $cargoHome 'build\metheus')
```

## Logs

The desktop App writes `metheus.log` in the platform directory below. A desktop-managed Agent Daemon writes `~/.metheus/logs/agent-daemon.log`.

| Platform | Log directory |
| --- | --- |
| Linux | `~/.local/share/com.metheus.desktop/logs` or `$XDG_DATA_HOME/com.metheus.desktop/logs` |
| macOS | `~/Library/Logs/com.metheus.desktop` |
| Windows | `%LOCALAPPDATA%\com.metheus.desktop\logs` |

Each log rotates at 5 MiB and keeps three numbered archives. The App also logs to stderr. A standalone Agent Daemon sends diagnostics to stderr and prints its `LISTENING` readiness line on stdout. A managed daemon uses the stderr stream inherited from the App when its log file is unavailable. The default level is `INFO`. Set `RUST_LOG=debug` or `RUST_LOG=metheus_agent_daemon=trace,metheus_daemon_core=trace` to increase first-party verbosity.

## Releases

The desktop application ID is `com.metheus.desktop`. When switching from an installation with the previous ID, install the new desktop and pair it again. Desktop preferences and credentials are scoped to the application ID. Update both the desktop and the daemon for local pairing.

The tag-triggered [release workflow](.github/workflows/app-release.yml) builds desktop installers, signed updater artifacts, and standalone daemon archives. See the [Linux](tools/release/linux-app/README.md), [macOS](tools/release/macos-app/README.md), and [Windows](tools/release/windows-app/README.md) guides for manual workflows and native packaging commands.

Before tagging, run the [regression workflow](.github/workflows/regression.yml) on the release commit with `gh workflow run regression.yml --ref main` and wait for it to pass.

Run `metheus-agent-daemon --notices` on a packaged daemon to print third-party licenses without opening the Daemon Home. Desktop releases include `THIRD-PARTY-NOTICES.txt` in the app’s resources. Both carry the native Rust dependency inventory for that platform, generated by `cargo-about` from the locked workspace. The desktop file also covers the frontend packages, fonts and icons. If a dependency changes licensing, review its terms before updating [the accepted licenses](tools/release/about.toml).

## Project conventions

| Start here | What it defines |
| :--- | :--- |
| [Agent instructions](AGENTS.md) | Starting instructions for coding agents |
| [Coding standards](CODING_STANDARDS.md) | Judgment-call invariants |
| [Glossary](GLOSSARY.md) | Project terminology |
| [Desktop translations](docs/i18n.md) | Translation scope and terminology |
| [Architecture decisions](docs/agents/adr/) | Recorded design decisions |
| [Workspace lifecycle](docs/agents/workspace-lifecycle.md) | Tool-agnostic ownership, isolation, and cleanup for agent workspaces and build artifacts |
| [Issue tracker](docs/agents/issue-tracker.md) | Publishing specifications and tickets in GitHub Issues |

## Brand assets

The logo lives in [docs/assets](docs/assets): [metheus-icon.svg](docs/assets/metheus-icon.svg) for light backgrounds, [metheus-icon-dark.svg](docs/assets/metheus-icon-dark.svg) for dark backgrounds, and [social-preview.png](docs/assets/social-preview.png) (1280×640) for the GitHub repository social preview.
