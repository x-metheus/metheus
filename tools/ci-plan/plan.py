#!/usr/bin/env python3
"""Plan and verify GitHub Actions check jobs from changed paths, event type, and draft state."""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
import json
from pathlib import Path
import re
import subprocess
import sys
from typing import Any

ALL_RIG_OS = ("ubuntu-24.04", "macos-15", "windows-latest")
LINUX_ONLY_OS = ("ubuntu-24.04",)

ROOT_CARGO_FILES = frozenset({"Cargo.toml", "Cargo.lock", "rust-toolchain.toml"})
WORKSPACE_MANIFEST_RE = re.compile(
    r"^(?:Cargo\.toml|(?:apps|crates)/[^/]+/Cargo\.toml|apps/metheus/src-tauri/Cargo\.toml)$"
)

# Direct & transitive workspace crate dependencies of apps/metheus/src-tauri.
DESKTOP_NATIVE_CRATES = (
    "crates/credential-redaction/",
    "crates/daemon-instance/",
    "crates/egress/",
    "crates/local-tools/",
    "crates/logging/",
    "crates/private-fs/",
    "crates/protocol/",
)

# Generated contract files checked into the frontend tree that must stay in sync with Rust.
TAURI_GENERATED_FILES = frozenset({"apps/metheus/src/lib/generated/bindings.ts"})
DAEMON_GENERATED_FILES = frozenset(
    {
        "apps/metheus/src/lib/generated/daemonApi.ts",
        "apps/metheus/tests/helpers/conversation-snapshot-wire.ts",
    }
)

# Crates and app trees with cross-platform Windows/macOS compilation or OS-specific behavior.
NATIVE_PLATFORM_PREFIXES = (
    "apps/metheus/src-tauri/",
    "apps/agent-daemon/",
    "crates/agent/",
    "crates/daemon-core/",
    "crates/daemon-instance/",
    "crates/local-tools/",
    "crates/private-fs/",
    "crates/logging/",
    "crates/egress/",
    "crates/protocol/",
    "crates/credential-redaction/",
)

# Narrowed triggers for real OS keychain / DPAPI Vault integration tests.
NATIVE_VAULT_EXACT = frozenset(
    {
        "crates/daemon-core/src/store/vault.rs",
        "crates/daemon-core/src/store/schema.rs",
        "crates/daemon-core/src/store/schema/tests/vault.rs",
        "crates/daemon-core/src/config.rs",
        "apps/agent-daemon/src/startup.rs",
        "apps/agent-daemon/src/main.rs",
        "apps/agent-daemon/src/api/vault.rs",
        "apps/agent-daemon/tests/conversation.rs",
        "apps/agent-daemon/tests/instance.rs",
    }
)
NATIVE_VAULT_PREFIXES = (
    "crates/daemon-core/src/store/vault/",
    "apps/agent-daemon/tests/conversation/vault",
    "crates/daemon-instance/",
    "crates/private-fs/",
)

BOT_SCREEN_EXECUTOR_EXACT = frozenset(
    {
        "crates/daemon-core/src/bot_computer.rs",
        "crates/daemon-core/tests/takeover.rs",
        "deploy/agent-daemon/browser-seccomp.json",
        "tools/verify-daemon/test-ignored.sh",
    }
)
BOT_SCREEN_EXECUTOR_PREFIXES = (
    "apps/bot-screen-executor/",
    "crates/bot-screen-protocol/",
    "crates/daemon-core/src/bot_computer/",
)

AGENT_DAEMON_IMAGE_EXACT = frozenset({"apps/bot-screen-executor/chromium-policy.json"})
AGENT_DAEMON_IMAGE_PREFIXES = ("deploy/agent-daemon/",)

AVATAR_PREFIXES = (
    "packages/avatar/",
    "apps/metheus-avatars/",
    "apps/avatar-playground/",
)
AVATAR_CONSUMER_PREFIXES = (
    "packages/avatar/",
    "apps/metheus-avatars/",
)

PYTHON_TOOL_PREFIXES = (
    "tools/ci-plan/",
    "tools/reply-baseline/",
    "tools/memory-eval/",
    "tools/verify-daemon/",
    "tools/bot-screen-probe/",
)

# Mapping from GitHub Actions job ID to its boolean output key from `changes`.
PLANNED_JOBS: tuple[tuple[str, str], ...] = (
    ("static-invariants", "static_invariants"),
    ("cargo-invariants", "cargo_invariants"),
    ("frontend", "frontend"),
    ("avatar", "avatar"),
    ("rust-headless", "rust_headless"),
    ("desktop-native", "desktop_native"),
    ("agent-daemon", "agent_daemon"),
    ("rig-acl", "rig_acl"),
    ("windows-native", "windows_native"),
    ("macos-native", "macos_native"),
    ("bot-screen-executor", "bot_screen_executor"),
    ("agent-daemon-image", "agent_daemon_image"),
    ("tools-release", "tools_release"),
    ("tools-python", "tools_python"),
)


@dataclass(frozen=True)
class CiPlan:
    static_invariants: bool = True
    cargo_invariants: bool = False
    frontend: bool = False
    avatar: bool = False
    rust_headless: bool = False
    desktop_native: bool = False
    agent_daemon: bool = False
    rig_acl_matrix: tuple[str, ...] = ()
    windows_native: bool = False
    macos_native: bool = False
    native_vault: bool = False
    bot_screen_executor: bool = False
    agent_daemon_image: bool = False
    tools_release: bool = False
    tools_python: bool = False
    deferred_for_draft: tuple[str, ...] = field(default_factory=tuple)

    def to_github_outputs(self) -> dict[str, str]:
        return {
            "static_invariants": _bool_str(self.static_invariants),
            "cargo_invariants": _bool_str(self.cargo_invariants),
            "frontend": _bool_str(self.frontend),
            "avatar": _bool_str(self.avatar),
            "rust_headless": _bool_str(self.rust_headless),
            "desktop_native": _bool_str(self.desktop_native),
            "agent_daemon": _bool_str(self.agent_daemon),
            "rig_acl": _bool_str(bool(self.rig_acl_matrix)),
            "rig_acl_matrix": json.dumps(list(self.rig_acl_matrix)),
            "windows_native": _bool_str(self.windows_native),
            "macos_native": _bool_str(self.macos_native),
            "native_vault": _bool_str(self.native_vault),
            "bot_screen_executor": _bool_str(self.bot_screen_executor),
            "agent_daemon_image": _bool_str(self.agent_daemon_image),
            "tools_release": _bool_str(self.tools_release),
            "tools_python": _bool_str(self.tools_python),
            "deferred_for_draft": json.dumps(list(self.deferred_for_draft)),
        }


def _bool_str(value: bool) -> str:
    return "true" if value else "false"


def _normalize_path(path: str) -> str:
    normalized = path.replace("\\", "/")
    while normalized.startswith("./"):
        normalized = normalized[2:]
    return normalized.lstrip("/")


def _matches_any(
    paths: list[str], *, exact: frozenset[str] = frozenset(), prefixes: tuple[str, ...] = ()
) -> bool:
    return any(p in exact or p.startswith(prefixes) for p in paths)


def parse_git_name_status_z(payload: bytes) -> list[str]:
    """Parse `git diff --name-status -z` output, retaining both old and new paths for renames/copies."""
    if not payload:
        return []
    tokens = payload.decode("utf-8", errors="surrogateescape").split("\0")
    if tokens and tokens[-1] == "":
        tokens.pop()
    changed: list[str] = []
    index = 0
    while index < len(tokens):
        status = tokens[index]
        index += 1
        if not status:
            continue
        code = status[0]
        if code in ("R", "C"):
            if index + 1 >= len(tokens):
                raise ValueError(f"Truncated rename/copy entry in git diff output for status {status!r}")
            changed.append(_normalize_path(tokens[index]))
            changed.append(_normalize_path(tokens[index + 1]))
            index += 2
        else:
            if index >= len(tokens):
                raise ValueError(f"Truncated path entry in git diff output for status {status!r}")
            changed.append(_normalize_path(tokens[index]))
            index += 1
    return changed


def plan(
    changed_files: Iterable[str],
    event_name: str,
    *,
    is_draft: bool = False,
    dispatch_inputs: Mapping[str, bool] | None = None,
) -> CiPlan:
    """Compute which CI jobs must run for a change set."""
    inputs = dispatch_inputs or {}
    if event_name == "workflow_dispatch":
        return CiPlan(
            static_invariants=True,
            cargo_invariants=True,
            frontend=True,
            avatar=True,
            rust_headless=True,
            desktop_native=True,
            agent_daemon=True,
            rig_acl_matrix=ALL_RIG_OS,
            windows_native=True,
            macos_native=True,
            native_vault=True,
            bot_screen_executor=bool(inputs.get("run_graphical", False)),
            agent_daemon_image=bool(inputs.get("run_container_image", False)),
            tools_release=True,
            tools_python=True,
        )

    paths = [_normalize_path(p) for p in changed_files if p]

    ci_self = any(p == ".github/workflows/checks.yml" or p.startswith("tools/ci-plan/") for p in paths)
    mise_changed = "mise.toml" in paths
    root_cargo = _matches_any(paths, exact=ROOT_CARGO_FILES)
    clippy_changed = "clippy.toml" in paths
    any_workspace_manifest = any(WORKSPACE_MANIFEST_RE.match(p) for p in paths)

    cargo_invariants = (
        ci_self
        or mise_changed
        or root_cargo
        or any_workspace_manifest
        or _matches_any(paths, prefixes=("tools/repo-invariants/",))
    )

    # Desktop frontend excludes apps/metheus/src-tauri/, while consuming local avatar packages.
    frontend = (
        ci_self
        or mise_changed
        or any(p.startswith("apps/metheus/") and not p.startswith("apps/metheus/src-tauri/") for p in paths)
        or _matches_any(paths, prefixes=AVATAR_CONSUMER_PREFIXES)
    )

    avatar = (
        ci_self
        or mise_changed
        or _matches_any(paths, prefixes=AVATAR_PREFIXES)
    )

    # Headless Rust checks cover all non-Tauri workspace members without needing WebKitGTK.
    rust_headless = (
        ci_self
        or mise_changed
        or root_cargo
        or clippy_changed
        or _matches_any(paths, prefixes=("apps/agent-daemon/", "apps/bot-screen-executor/", "crates/"))
    )

    # Desktop native checks need WebKitGTK and verify bindings.ts bidirectionally.
    desktop_native = (
        ci_self
        or mise_changed
        or root_cargo
        or clippy_changed
        or _matches_any(
            paths,
            exact=TAURI_GENERATED_FILES,
            prefixes=("apps/metheus/src-tauri/", *DESKTOP_NATIVE_CRATES),
        )
    )

    # Agent daemon tests cover daemon + all crates and verify daemonApi/snapshot contracts bidirectionally.
    agent_daemon = (
        ci_self
        or mise_changed
        or root_cargo
        or clippy_changed
        or _matches_any(
            paths,
            exact=DAEMON_GENERATED_FILES,
            prefixes=("apps/agent-daemon/", "crates/"),
        )
    )

    # Rig ACL: Gate A/B check workspace manifests; Gate C runs host rustdoc JSON.
    rig_acl_needs_matrix = (
        ci_self
        or root_cargo
        or _matches_any(
            paths,
            exact=frozenset({"crates/agent/Cargo.toml", "crates/agent/src/lib.rs"}),
            prefixes=("tools/rig-acl/",),
        )
    )
    rig_acl_needs_linux = (
        rig_acl_needs_matrix
        or any_workspace_manifest
        or _matches_any(paths, prefixes=("crates/agent/",))
    )
    rig_acl_matrix: tuple[str, ...] = (
        ALL_RIG_OS if rig_acl_needs_matrix else (LINUX_ONLY_OS if rig_acl_needs_linux else ())
    )

    # Native OS checks: separate compilation/OS behavior from narrower native Vault integration tests.
    native_vault = (
        ci_self
        or root_cargo
        or _matches_any(paths, exact=NATIVE_VAULT_EXACT, prefixes=NATIVE_VAULT_PREFIXES)
    )
    native_platform = (
        ci_self
        or root_cargo
        or native_vault
        or _matches_any(paths, prefixes=NATIVE_PLATFORM_PREFIXES)
    )
    windows_native = native_platform
    macos_native = native_platform

    bot_screen_executor = (
        ci_self
        or mise_changed
        or _matches_any(paths, exact=BOT_SCREEN_EXECUTOR_EXACT, prefixes=BOT_SCREEN_EXECUTOR_PREFIXES)
    )
    agent_daemon_image = _matches_any(
        paths, exact=AGENT_DAEMON_IMAGE_EXACT, prefixes=AGENT_DAEMON_IMAGE_PREFIXES
    )

    tools_release = (
        ci_self
        or mise_changed
        or _matches_any(
            paths,
            exact=frozenset({"crates/protocol/src/lib.rs"}),
            prefixes=("tools/release/",),
        )
    )

    tools_python = (
        ci_self
        or mise_changed
        or _matches_any(paths, prefixes=PYTHON_TOOL_PREFIXES)
    )

    deferred: list[str] = []
    if is_draft:
        if rig_acl_matrix == ALL_RIG_OS:
            rig_acl_matrix = LINUX_ONLY_OS
            deferred.append("rig-acl (macos-15, windows-latest)")
        if windows_native:
            windows_native = False
            deferred.append("windows-native")
        if macos_native:
            macos_native = False
            deferred.append("macos-native")
        if native_vault:
            native_vault = False
            deferred.append("native-vault")
        if bot_screen_executor:
            bot_screen_executor = False
            deferred.append("bot-screen-executor")
        if agent_daemon_image:
            agent_daemon_image = False
            deferred.append("agent-daemon-image")

    return CiPlan(
        static_invariants=True,
        cargo_invariants=cargo_invariants,
        frontend=frontend,
        avatar=avatar,
        rust_headless=rust_headless,
        desktop_native=desktop_native,
        agent_daemon=agent_daemon,
        rig_acl_matrix=rig_acl_matrix,
        windows_native=windows_native,
        macos_native=macos_native,
        native_vault=native_vault,
        bot_screen_executor=bot_screen_executor,
        agent_daemon_image=agent_daemon_image,
        tools_release=tools_release,
        tools_python=tools_python,
        deferred_for_draft=tuple(deferred),
    )


def verify_results(needs: Mapping[str, Mapping[str, Any]]) -> tuple[list[str], str]:
    """Verify every planned job ran and succeeded; distinguish intentional skips from errors."""
    errors: list[str] = []
    changes = needs.get("changes")
    if not changes or changes.get("result") != "success":
        actual = changes.get("result") if changes else "missing"
        errors.append(f"Planning job `changes` did not succeed (result={actual!r}).")
        return errors, "### CI Summary\n\nPlanning job `changes` failed.\n"

    outputs = changes.get("outputs") or {}
    lines = [
        "### CI Summary",
        "",
        "| Job | Planned | Result |",
        "| :--- | :--- | :--- |",
    ]
    for job_id, output_key in PLANNED_JOBS:
        planned_raw = outputs.get(output_key)
        if planned_raw not in ("true", "false"):
            errors.append(f"Missing or invalid plan output `{output_key}` for job `{job_id}`: {planned_raw!r}")
            lines.append(f"| `{job_id}` | `{planned_raw}` | `invalid-plan` |")
            continue
        planned = planned_raw == "true"
        job = needs.get(job_id)
        result = job.get("result") if job else "missing"
        lines.append(f"| `{job_id}` | `{planned_raw}` | `{result}` |")
        if planned and result != "success":
            errors.append(f"Planned job `{job_id}` did not succeed (result={result!r}).")
        elif not planned and result not in ("skipped", "success"):
            errors.append(f"Unplanned job `{job_id}` ended with unexpected result {result!r}.")

    deferred_raw = outputs.get("deferred_for_draft", "[]")
    try:
        deferred = json.loads(deferred_raw)
    except json.JSONDecodeError:
        deferred = []
    if deferred:
        lines.extend(
            [
                "",
                "**Deferred on Draft PR (runs automatically on `ready_for_review`):** "
                + ", ".join(f"`{item}`" for item in deferred),
            ]
        )

    return errors, "\n".join(lines) + "\n"


def format_plan_summary(
    ci_plan: CiPlan, *, event_name: str, is_draft: bool, changed_count: int
) -> str:
    outputs = ci_plan.to_github_outputs()
    lines = [
        "### CI Plan",
        "",
        f"- **Event**: `{event_name}` (draft: `{_bool_str(is_draft)}`, changed paths: `{changed_count}`)",
        "",
        "| Check | Scheduled |",
        "| :--- | :--- |",
    ]
    rows = [
        ("static-invariants", outputs["static_invariants"]),
        ("cargo-invariants", outputs["cargo_invariants"]),
        ("frontend", outputs["frontend"]),
        ("avatar", outputs["avatar"]),
        ("rust-headless", outputs["rust_headless"]),
        ("desktop-native", outputs["desktop_native"]),
        ("agent-daemon", outputs["agent_daemon"]),
        ("rig-acl", ", ".join(ci_plan.rig_acl_matrix) or "skipped"),
        ("windows-native", outputs["windows_native"]),
        ("macos-native", outputs["macos_native"]),
        ("native-vault (step)", outputs["native_vault"]),
        ("bot-screen-executor", outputs["bot_screen_executor"]),
        ("agent-daemon-image", outputs["agent_daemon_image"]),
        ("tools-release", outputs["tools_release"]),
        ("tools-python", outputs["tools_python"]),
    ]
    for name, value in rows:
        lines.append(f"| `{name}` | `{value}` |")
    if ci_plan.deferred_for_draft:
        lines.extend(
            [
                "",
                "**Deferred until ready for review:** "
                + ", ".join(f"`{item}`" for item in ci_plan.deferred_for_draft),
            ]
        )
    return "\n".join(lines) + "\n"


def _parse_bool(value: str) -> bool:
    normalized = value.strip().lower()
    if normalized in ("true", "1", "yes"):
        return True
    if normalized in ("false", "0", "no", ""):
        return False
    raise argparse.ArgumentTypeError(f"Expected boolean string, got {value!r}")


def _read_git_changed_files(base: str, head: str) -> list[str]:
    payload = subprocess.check_output(
        ["git", "diff", "--name-status", "-z", f"{base}...{head}"],
    )
    return parse_git_name_status_z(payload)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    plan_parser = subparsers.add_parser("plan", help="Compute job matrix from changed paths")
    plan_parser.add_argument("--event", required=True)
    plan_parser.add_argument("--base", default="")
    plan_parser.add_argument("--head", default="")
    plan_parser.add_argument("--draft", type=_parse_bool, default=False)
    plan_parser.add_argument("--run-graphical", type=_parse_bool, default=False)
    plan_parser.add_argument("--run-container-image", type=_parse_bool, default=False)
    plan_parser.add_argument("--github-output", default="")
    plan_parser.add_argument("--github-summary", default="")

    verify_parser = subparsers.add_parser("verify", help="Verify GitHub Actions needs results against plan")
    verify_parser.add_argument("--needs-json", required=True)
    verify_parser.add_argument("--github-summary", default="")

    args = parser.parse_args(argv)

    if args.command == "verify":
        needs = json.loads(args.needs_json)
        errors, summary = verify_results(needs)
        if args.github_summary:
            with Path(args.github_summary).open("a", encoding="utf-8") as handle:
                handle.write(summary)
        print(summary)
        if errors:
            for error in errors:
                print(f"::error::{error}", file=sys.stderr)
            return 1
        return 0

    changed: list[str] = []
    if args.event != "workflow_dispatch":
        if not args.base or not args.head:
            parser.error("--base and --head are required for non-dispatch events")
        changed = _read_git_changed_files(args.base, args.head)

    result = plan(
        changed,
        args.event,
        is_draft=args.draft,
        dispatch_inputs={
            "run_graphical": args.run_graphical,
            "run_container_image": args.run_container_image,
        },
    )
    outputs = result.to_github_outputs()

    if args.github_output:
        with Path(args.github_output).open("a", encoding="utf-8") as handle:
            for key, value in outputs.items():
                handle.write(f"{key}={value}\n")

    summary = format_plan_summary(
        result,
        event_name=args.event,
        is_draft=args.draft,
        changed_count=len(changed),
    )
    if args.github_summary:
        with Path(args.github_summary).open("a", encoding="utf-8") as handle:
            handle.write(summary)

    print(json.dumps(outputs, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
