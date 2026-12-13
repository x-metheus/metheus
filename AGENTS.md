# Metheus agent instructions

- Answer direct user questions before making edits or running implementation commands; when responding to an explicit user assessment, state whether you agree before describing changes.
- Before designing a fix, inspect sibling implementations and follow the established pattern (or state why you deviate). Preserve existing caller behavior unless a breaking change is approved.
- Before adding or changing Rig integration, check docs/source for the locked Rig version in `Cargo.lock`.
- Verification commands live in [mise.toml](mise.toml). Run fast deterministic checks during issue work; reserve `mise run dev`, Linux Docker graphical runs, and container image builds for tasks touching those paths or pre-merge verification (using the ephemeral `mise` tasks so containers and temp images clean up automatically), and release scripts for explicit release tasks.
- Workspace lifecycle: follow [docs/agents/workspace-lifecycle.md](docs/agents/workspace-lifecycle.md) whenever delegating subtasks or using isolated worktrees, clones, containers, or ephemeral experiments—own every resource you create or delegate, confirm safe reclamation before finishing, and never run indiscriminate cleanup (`git reset --hard`, `git clean -fdx`, or force-removing dirty worktrees).
- Domain references (open only when relevant): [CODING_STANDARDS.md](CODING_STANDARDS.md), [GLOSSARY.md](GLOSSARY.md), [docs/i18n.md](docs/i18n.md), [docs/agents/adr/](docs/agents/adr/), and [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md) (`x-metheus/metheus`).
