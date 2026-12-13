# Agent Workspace Lifecycle Management

Tool-agnostic lifecycle standard for all AI coding tools, parent and child agents, parallel workers, automated test agents, and ephemeral CI workspaces operating in this repository.

## Core Principles

- **Resource ownership**: Whoever creates a workspace, branch, temporary file, container, or background process owns its lifecycle.
- **Delegation accountability**: Whoever delegates a task is responsible for confirming final completion, result delivery, and resource reclamation.
- **Deliver before cleanup**: Never discard undelivered valid work or pre-existing user changes to make a workspace look clean.
- **Process exit is not cleanup**: An agent exiting, succeeding, failing, or being cancelled does not mean its workspace or artifacts are clean or safe to delete.
- **Defense in depth**: Do not rely on host-platform auto-cleanup as the sole guarantee.

## Mandatory Safety Rules

Before restoring, deleting, or reclaiming any workspace, file, cache, or container, you MUST verify all of the following:

1. The resource belongs to the current task (or a task explicitly delegated by it).
2. No other agent, user, build, test, or running process is using it.
3. No undelivered valid work or unrecorded evidence remains inside it.
4. No pre-existing user modifications will be overwritten or removed.
5. Shared development environments and other workspaces remain unaffected.

You MUST NOT:

- Force-revert changes of uncertain origin.
- Run indiscriminate cleanup commands (`git reset --hard`, `git clean -fdx`) on a shared or unverified workspace.
- Force-remove a worktree or directory containing unknown uncommitted changes.
- Decide whether source files can be deleted based solely on file modification time (`mtime`).
- Treat a merged Git branch as proof that its worktree has no uncommitted changes.
- Treat an exited agent process as proof that all of its resources are safe to delete.
- Push to a remote, open a PR, or merge branches without explicit authorization.

When ownership or safety cannot be confirmed, **preserve the state in place** and report the path, reason, and recommended next action.

## Workspace Isolation Strategy (Recommended)

Apply minimal necessary isolation. Prefer reusing an existing suitable workspace over redundant checkouts, clones, or nested worktrees, without sacrificing concurrency isolation or test reliability.

**Default to the current workspace (no isolated worktree):**
- Code reading, search, architecture analysis, technical research, code review, static analysis, and read-only verification.
- Tests that neither mutate tracked files nor conflict with concurrent tasks.

**Use an isolated worktree, clone, temporary directory, or container when needed for:**
- Parallel feature development or independent source edits.
- Concurrent tests with write/port/state contention, or destructive tests.
- Regression comparisons, multi-option prototypes, ablation runs, or isolated dependency/build environments.

## Task Lifecycle Classes

Classify every task at start or delegation:

### `Read-only` (analysis, review, search, research)
- Make no repository edits and leave no temporary reports or scripts inside the repo.
- Deliver findings through the task response (or a host-scoped scratch area outside the repo).
- Avoid creating persistent isolated workspaces.

### `Ephemeral` (verification, experiments, prototypes, option exploration)
- Record initial workspace state before making temporary edits; place scratch scripts, logs, and temp outputs in a dedicated temporary directory with a clear lifetime.
- Deliver test results, findings, and required evidence before cleanup.
- If an experiment produces work worth keeping, convert it into a formal deliverable (or recoverable archive/patch/branch) **before** cleanup.
- Restore task-only edits, remove task-created temporary resources, verify the workspace matches its initial state, and reclaim any dedicated workspace no longer needed.

### `Deliverable` (features, bug fixes, refactors, formal tests, docs)
- Deliver retained changes cleanly per workflow and authorization (commit, branch, patch, or parent integration) so work is traceable and recoverable.
- Do not create meaningless commits solely to make `git status` clean.
- Remove temporary files and ad-hoc verification artifacts unrelated to the deliverable.
- Reclaim dedicated workspaces only after confirming the deliverable has been received.

## Testing & Experiment Hygiene (Recommended)

- Separate temporary verification scripts from formal regression tests; do not drop ad-hoc scripts into production source directories.
- Give temporary logs, screenshots, fixtures, profiles, benchmarks, and experiment notes an explicit retention boundary and clean them up when the task ends; retain formal regression tests as deliverables.
- After multi-option parallel experiments, the parent agent selects the winning approach, preserves needed comparison evidence, and reclaims unselected experiment workspaces and temporary branches rather than accumulating them permanently.

## Build Artifacts & Caches

- Keep per-workspace build artifacts inside their own workspace by default (Rust uses each workspace's `target/`; JS/TS packages use their workspace-local `node_modules/`), so removing a workspace reclaims its artifacts synchronously.
- Avoid creating uncollected per-workspace build directories outside the workspace; any shared build cache must have an explicit size bound or eviction policy.
- Treat regenerable build artifacts as disposable, never as long-term deliverables. For retained but idle source workspaces, regenerable artifacts may be cleaned independently only after confirming no active process uses them.
- Never disrupt active builds/tests in other workspaces, and never delete user-level shared dependency caches or global toolchains indiscriminately.

## Parent Agent Responsibilities

When delegating any child task, specify:
1. Task class (`Read-only`, `Ephemeral`, or `Deliverable`).
2. Whether an isolated workspace is required.
3. Allowed edit scope.
4. Expected deliverable format.
5. Handling of temporary files, containers, and processes.
6. Final workspace disposition.

Before completing the parent task, audit:
- Every child task is finished, cancelled, or explicitly handed off—including failed, timed-out, interrupted, or crashed children.
- All retained deliverables are captured and verified.
- All temporary experiments are closed out and reverted or promoted.
- No unowned uncommitted edits, unneeded isolated workspaces, orphaned temp files/build dirs, ephemeral containers/images, or stray background processes remain.

## Platform Compatibility

- Keep lifecycle workflows independent of any specific agent product, internal database, private API, or machine-specific absolute path.
- Apply the same rules uniformly across Git worktrees, independent clones, temporary directories, containers, and other isolation mechanisms.
- **Host-managed workspaces**: Follow the host platform's lifecycle controls. When the host provides automatic cleanup, avoid redundant manual deletion, but still verify the workspace satisfies the safety and delivery conditions above.
- **Agent-created workspaces**: The creating or delegating agent is directly responsible for reclamation.

## Definition of Done

A task is complete only when all of the following hold:

1. The requested implementation, verification, or analysis is complete.
2. Required checks and tests have passed.
3. All retained deliverables are saved and traceable.
4. Task-only temporary edits are reverted or explicitly promoted.
5. Task-created temporary resources are reclaimed or explicitly handed off.
6. No unowned child tasks or temporary workspaces remain.
7. Any resource left uncleaned has an explicit reason and recommended follow-up.

**Reporting**: Include a brief resource-disposition summary in the final response **only** when the task used isolated workspaces, created temporary resources, or left unresolved anomalies—avoid adding boilerplate to ordinary single-workspace tasks.
