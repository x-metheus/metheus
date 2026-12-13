# Metheus agent instructions

- Answer direct user questions before making edits or running implementation commands; when responding to an explicit user assessment, state whether you agree before describing changes.
- Before designing a fix, inspect sibling implementations and follow the established pattern (or state why you deviate). Preserve existing caller behavior unless a breaking change is approved.
- Before adding or changing Rig integration, check docs/source for the locked Rig version in `Cargo.lock`.
- Verification commands live in [mise.toml](mise.toml). Run fast deterministic checks during issue work; reserve `mise run dev` for pre-merge native verification and release scripts for explicit release tasks.
- Keep Cargo build artifacts inside the worktree (default `target/` or `.lane/` for isolated release lanes); never configure a shared or external `build-dir` outside the worktree (see [DEVELOPMENT.md](DEVELOPMENT.md#build-directory-and-caching)).
- Domain references (open only when relevant): [CODING_STANDARDS.md](CODING_STANDARDS.md), [GLOSSARY.md](GLOSSARY.md), [docs/i18n.md](docs/i18n.md), [docs/agents/adr/](docs/agents/adr/), and [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md) (`x-metheus/metheus`).
