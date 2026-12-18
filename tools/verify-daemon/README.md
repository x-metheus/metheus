# Focused local checks

Run from the repository root with Python 3.11+ and the usual project dependencies installed.

## Verification status

```sh
mise run verify-preflight
mise run verify-status
mise run verify-status -- --plan daemon --json
mise run verify-status -- --report path/to/summary.json --ci-json path/to/checks.json
```

Preflight returns 0 on a capable host, 1 for prerequisites that prevent starting, and 2 for partial coverage. It probes the ordered JSON aggregate used in migrations, SQLite WAL and lock handoff in the temporary directory, and the isolated system runtime on Linux. A successful smoke test cannot rule out later filesystem contention. If storage fails, choose a writable local `TMPDIR`. Full replay needs Linux with private namespaces. Keep isolation enabled.

The PR plan runs executor unit tests and both snapshot generators in `test-workspace`. The separate Linux graphical stage requires TigerVNC, Openbox, X11 utilities and Chromium with the repository's managed policy. Missing prerequisites leave `generated-diff` runnable and the report `incomplete`. The `bot-screen-executor` CI job covers that stage. Use `mise run verify-preflight -- --eval-only` for evaluation prerequisites alone.

The PR plan builds the Daemon once and supplies Cargo's resolved executable to both evaluations. A failed build blocks both consumers. On hosts without offline isolation the tool tests still run against that build. On fully provisioned Linux, `eval_check.py` runs the same discovery and rejects every skip except the explicit study acceptance and pinned Inspect opt-ins. The standalone `mise run eval-check` remains usable without a build.

Status inspects the latest `pr`, `daemon` or `targets` report for HEAD, falling back to the most recent older run when needed. It shows the recorded checkout, active stage, failures and log paths. The command exits 0 when it can display a report, including failed reports. Check `status` and `clean_match` in JSON before using a result. A released run lock leaves an `interrupted` report. Older reports without a lock cannot establish liveness. Resume candidates still require unchanged dependencies and a matching preflight on `mise run verify-pr -- --resume`.

Supply a PR checks snapshot with `headSha` and a `checkRuns` array of objects containing `name`, `status` and optional `url`. Use `--ci-json -` for stdin. The commit must match the report. The Linux `eval-offline` job covers the full replay and runs `eval-check` with the built Daemon. Unix recovery runs in `rust-daemon`. Missing observations remain unconfirmed. CI observations never change the local verdict, enable reuse or qualify an incomplete run for archival.

## Repeat a test

```sh
mise run test-stress -- --repeat 10 -p metheus-protocol --test shell_problem --exact health_and_protocol_version_contracts_stay_frozen
mise run test-stress -- --repeat 5 -- bun test --cwd=apps/metheus ./tests/bot-drop.test.ts
```

`python3 -B tools/verify-daemon/stress.py` takes the same arguments after the first `--`. Choose a Cargo package, one of `--lib`, `--bin NAME`, `--test TARGET` and an exact test name including module prefixes. Optional flags include `--features LIST`, `--no-default-features` and `--ignored`. Cargo builds once with `--locked`. Each attempt runs the native test binary in its package directory and requires exactly one pass. This bypasses custom Cargo runners.

For other commands, put an executable and separate arguments after `--`. This mode trusts the process exit code and hashes the launched executable, which may be an interpreter. Every attempt runs in a fresh process. Any failure makes the command fail even if later attempts pass.

The printed `target/test-stress/<run>/summary.json` records timing, exit codes, executable SHA-256, log paths and selected environment values. Children inherit the environment with `RUST_BACKTRACE=1` or `full`. Logs and arguments may contain private data. Keep the run directory local and remove it when finished.

## Check changed files

```sh
mise run check-changed -- --dry-run
mise run check-changed -- --base origin/main
```

`python3 -B tools/verify-daemon/changed.py` also accepts `--dry-run` and `--base REV`. The default base is `HEAD`. The command combines commits since the merge base with staged, unstaged and non-ignored untracked paths. Dry runs only print commands. Execution stops at the first failure.

All changes select static invariants. Desktop and release edits select typechecking and changed Bun tests or tests directly referencing changed paths. This misses transitive imports. Avatar edits select the package build, matching Bun tests and desktop typechecking. Playground edits select its build or changed Playwright specs, which build on startup. Rust edits select the owning package's unit or integration targets. Shared test fixtures can select all package tests and root Cargo changes select a workspace check. Protocol, binding test and generated contract edits select snapshot checks plus a generated diff against `HEAD`, so uncommitted tracked snapshot edits fail. Update flags are cleared. Evaluation tools, workflows, mise and verifier edits select the corresponding local tool tests.

These quick checks supplement the repository's [verification guidance](../../DEVELOPMENT.md#checks). They never invoke `verify-pr` or run a live evaluation.
