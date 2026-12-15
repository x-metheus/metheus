#!/usr/bin/env python3
"""Verify mechanical repository invariants replaced from agent-facing prose."""

import argparse
from collections import deque
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[2]
EXCLUDED_DIRS = {".git", "node_modules", "target"}
SPECTA_CRATES = {
    "specta",
    "specta-serde",
    "specta-typescript",
    "specta-util",
    "tauri-specta",
}
DAEMON_INSTANCE_FORBIDDEN = {"rusqlite", "dirs", "same-file", "windows-sys"}
LEAF_CRATES = {
    "metheus-bot-screen-protocol",
    "metheus-credential-redaction",
    "metheus-egress",
    "metheus-private-fs",
    "metheus-protocol",
}
SENSITIVE_FIELD_RE = re.compile(
    r"\b(?:token|secret|password|api_key|bearer|private_key|master_key|shutdown_token|native_credential)\b",
    re.I,
)
RAW_SECRET_TYPE_RE = re.compile(
    r"^(?:Option<\s*)?(?:String|Vec<u8>|&(?:static\s+)?str|Cow<[^>]*str>)\s*>?$"
)


@lru_cache(maxsize=None)
def cargo_metadata():
    return json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            cwd=ROOT,
        )
    )


def workspace_manifests():
    metadata = cargo_metadata()
    members = set(metadata["workspace_members"])
    return [
        Path(pkg["manifest_path"])
        for pkg in metadata["packages"]
        if pkg["id"] in members
    ]


def transitive_dependencies(metadata, root_id):
    names = {pkg["id"]: pkg["name"] for pkg in metadata["packages"]}
    edges = {
        node["id"]: [dep["pkg"] for dep in node["deps"]]
        for node in metadata["resolve"]["nodes"]
    }
    visited = {root_id}
    pending = deque([root_id])
    found = set()
    while pending:
        current = pending.popleft()
        for dep in edges[current]:
            if dep not in visited:
                visited.add(dep)
                found.add(names[dep])
                pending.append(dep)
    return found


def repo_markdown_files():
    results = []
    for path in sorted(ROOT.rglob("*.md")):
        rel = path.relative_to(ROOT)
        parts = rel.parts
        if any(part in EXCLUDED_DIRS for part in parts):
            continue
        if len(parts) >= 2 and parts[0] in (".agents", ".claude") and parts[1] == "skills":
            continue
        results.append(path)
    return results


def strip_cfg_test_blocks(source):
    """Remove #[cfg(test)] mod ... { ... } blocks and trailing test modules."""
    out = []
    lines = source.splitlines(keepends=True)
    index = 0
    while index < len(lines):
        if re.match(r"^\s*#\[cfg\(test\)\]", lines[index]):
            index += 1
            depth = 0
            saw_brace = False
            while index < len(lines):
                line = lines[index]
                depth += line.count("{") - line.count("}")
                if "{" in line:
                    saw_brace = True
                index += 1
                if saw_brace and depth <= 0:
                    break
                if not saw_brace and ";" in line:
                    break
            continue
        out.append(lines[index])
        index += 1
    return "".join(out)


class StaticRepoInvariants(unittest.TestCase):
    def test_downloaded_skills_match_lockfile(self):
        lock = json.loads((ROOT / "skills-lock.json").read_text(encoding="utf-8"))
        self.assertEqual(lock["version"], 2, "Review the skills CLI hash format before upgrading")
        for name, entry in lock["skills"].items():
            with self.subTest(skill=name):
                root = ROOT / ".agents/skills" / name
                self.assertTrue((root / "SKILL.md").is_file())
                # skills CLI 1.10.1 hashSkillFiles uses sorted UTF-8 paths and byte lengths.
                digest = hashlib.sha256()
                excluded = {".git", "__pycache__", "__pypackages__", "metadata.json"}
                files = (p.relative_to(root) for p in root.rglob("*") if p.is_file())
                for path in sorted(files, key=Path.as_posix):
                    if excluded.intersection(path.parts):
                        continue
                    data = (root / path).read_bytes()
                    if b"\0" not in data:
                        data = data.replace(b"\r\n", b"\n")
                    digest.update(path.as_posix().encode() + b"\0" + str(len(data)).encode() + b"\0" + data)
                self.assertEqual(
                    digest.hexdigest(), entry["computedHash"],
                    f"{name} differs from skills-lock.json. Put local rules in docs/agents/workflow.md "
                    "or update via the skills CLI.",
                )

    def test_store_connection_is_never_exposed_in_ipc_or_capabilities(self):
        tauri_conf = (ROOT / "apps/metheus/src-tauri/tauri.conf.json").read_text(encoding="utf-8")
        bindings = (ROOT / "apps/metheus/src/lib/generated/bindings.ts").read_text(encoding="utf-8")
        self.assertNotIn("store-connection", tauri_conf)
        self.assertNotIn("store_connection", bindings)

    def test_no_derived_debug_on_unwrapped_secret_fields(self):
        violations = []
        roots = [ROOT / "crates", ROOT / "apps/agent-daemon/src", ROOT / "apps/metheus/src-tauri/src"]
        for base in roots:
            for path in sorted(base.rglob("*.rs")):
                rel = path.relative_to(ROOT)
                name = path.name
                if "tests" in rel.parts or name == "tests.rs" or name.endswith("_tests.rs"):
                    continue
                source = strip_cfg_test_blocks(path.read_text(encoding="utf-8"))
                for match in re.finditer(
                    r"#\[derive\([^\]]*\bDebug\b[^\]]*\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?struct\s+(\w+)\s*\{([^}]*)\}",
                    source,
                ):
                    struct_name, body = match.group(1), match.group(2)
                    for field_match in re.finditer(r"(?:pub(?:\([^)]*\))?\s+)?(\w+)\s*:\s*([^,\n]+)", body):
                        field_name, field_type = field_match.group(1), field_match.group(2).strip()
                        if field_name.endswith("_env"):
                            continue
                        if SENSITIVE_FIELD_RE.search(field_name) and RAW_SECRET_TYPE_RE.match(field_type):
                            violations.append(
                                f"{rel}: struct {struct_name}.{field_name}: {field_type} derives Debug on a raw secret type"
                            )
        self.assertEqual(violations, [], "\n".join(violations))

    def test_adr_numbering_is_unique(self):
        adr_dir = ROOT / "docs/agents/adr"
        if not adr_dir.exists():
            return
        seen = {}
        duplicates = []
        for path in sorted(adr_dir.glob("*.md")):
            match = re.match(r"^(\d+)-", path.name)
            if not match:
                continue
            number = match.group(1)
            if number in seen:
                duplicates.append(f"{number}: {seen[number]} and {path.name}")
            else:
                seen[number] = path.name
        self.assertEqual(duplicates, [], f"Duplicate ADR numbers: {duplicates}")

    def test_markdown_relative_links_and_code_map_resolve(self):
        broken = []
        for path in repo_markdown_files():
            text = path.read_text(encoding="utf-8")
            # Ignore fenced code blocks when scanning for links.
            text = re.sub(r"```[\s\S]*?```", "", text)
            for match in re.finditer(r"\[[^\]]*\]\(([^)]+)\)", text):
                target = match.group(1).strip()
                if target.startswith(("http://", "https://", "mailto:", "#")):
                    continue
                path_part = target.split("#", 1)[0]
                if not path_part:
                    continue
                resolved = (path.parent / path_part).resolve()
                if not resolved.exists():
                    broken.append(f"{path.relative_to(ROOT)} -> {target}")
        code_map = ROOT / "docs/README.md"
        if code_map.exists():
            text = code_map.read_text(encoding="utf-8")
            for match in re.finditer(r"`([^`]+)`", text):
                candidate = match.group(1)
                if "/" in candidate and not candidate.startswith("http") and " " not in candidate:
                    if not (ROOT / candidate).exists():
                        broken.append(f"docs/README.md code map -> {candidate}")
        self.assertEqual(broken, [], "Broken doc links or code-map paths:\n" + "\n".join(broken))

    def test_docker_scripts_clean_up_containers(self):
        violations = []
        for folder in ("deploy", "tools"):
            base = ROOT / folder
            if not base.exists():
                continue
            for path in sorted(base.rglob("*.sh")):
                rel = path.relative_to(ROOT)
                if any(part in EXCLUDED_DIRS for part in rel.parts):
                    continue
                text = path.read_text(encoding="utf-8")
                code_lines = [
                    line for line in text.splitlines()
                    if not line.lstrip().startswith("#")
                ]
                code = "\n".join(code_lines)
                creates_persistent = bool(re.search(r"\bdocker\s+create\b", code))
                for match in re.finditer(r"\bdocker\s+run\b([^\n\\]*(?:\\\n[^\n\\]*)*)", code):
                    if "--rm" not in match.group(1):
                        creates_persistent = True
                        break
                if not creates_persistent:
                    continue
                has_exit_trap = bool(re.search(r"\btrap\b[^\n]*\bEXIT\b", code))
                has_int_trap = bool(re.search(r"\btrap\b[^\n]*\bINT\b", code))
                has_term_trap = bool(re.search(r"\btrap\b[^\n]*\bTERM\b", code))
                has_docker_rm = bool(re.search(r"\bdocker\s+rm\b", code))
                if not (has_exit_trap and has_int_trap and has_term_trap and has_docker_rm):
                    violations.append(
                        f"{rel}: creates non---rm Docker container without EXIT/INT/TERM traps and docker rm cleanup"
                    )
        self.assertEqual(violations, [], "\n".join(violations))

    def test_bot_computer_library_reads_no_metheus_env_vars(self):
        violations = []
        base = ROOT / "crates/daemon-core/src/bot_computer"
        if not base.exists():
            return
        for path in sorted(base.rglob("*.rs")):
            rel = path.relative_to(ROOT)
            if path.name == "tests.rs" or path.name.endswith("_tests.rs"):
                continue
            source = strip_cfg_test_blocks(path.read_text(encoding="utf-8"))
            for match in re.finditer(r'\benv::var(?:_os)?\s*\(\s*"METHEUS_[^"]*"\s*\)', source):
                violations.append(f"{rel}: direct library config read `{match.group(0)}` (inject from startup)")
        self.assertEqual(violations, [], "\n".join(violations))


    def test_main_regression_runs_every_check_and_owns_rust_caches(self):
        # A PR can only restore caches saved by main. Its own copies evict those.
        workflows = ROOT / ".github/workflows"
        regression = (workflows / "regression.yml").read_text(encoding="utf-8")
        checks = sorted(workflows.glob("ci-*.yml"))
        called = re.findall(r"uses: \./\.github/workflows/(\S+)", regression)
        self.assertEqual(sorted(called), [path.name for path in checks])
        for path in checks:
            with self.subTest(workflow=path.name):
                text = path.read_text(encoding="utf-8")
                self.assertEqual(
                    text.count("uses: Swatinem/rust-cache@"),
                    text.count("save-if: ${{ github.ref == 'refs/heads/main' }}"),
                )


class CargoRepoInvariants(unittest.TestCase):
    def test_workspace_members_inherit_workspace_lints(self):
        missing = []
        for manifest in workspace_manifests():
            text = manifest.read_text(encoding="utf-8")
            if not re.search(r"(?m)^\[lints\]\s*\n\s*workspace\s*=\s*true\b", text):
                missing.append(str(manifest.relative_to(ROOT)))
        self.assertEqual(missing, [], f"Workspace members missing [lints] workspace = true: {missing}")

    def test_specta_crates_exact_pinned_and_no_collect_feature(self):
        violations = []
        manifests = [ROOT / "Cargo.toml", *workspace_manifests()]
        dep_section_re = re.compile(
            r"^\[(?:workspace\.|(?:target\.[^]]+\.))?(?:dev-|build-)?dependencies\]$"
        )
        for manifest in manifests:
            rel = manifest.relative_to(ROOT)
            in_deps = False
            for lineno, line in enumerate(manifest.read_text(encoding="utf-8").splitlines(), 1):
                stripped = line.split("#", 1)[0].strip()
                if stripped.startswith("[") and stripped.endswith("]"):
                    in_deps = bool(dep_section_re.match(stripped))
                    continue
                if not in_deps:
                    continue
                match = re.match(r"^([a-z0-9_-]+)\s*(?:\.workspace\s*=\s*true|=\s*(.+))$", stripped)
                if not match:
                    continue
                crate = match.group(1)
                if crate not in SPECTA_CRATES:
                    continue
                rhs = match.group(2) or ""
                if rhs and "workspace = true" not in rhs:
                    ver_match = re.search(r'version\s*=\s*"([^"]+)"|^"([^"]+)"$', rhs)
                    if not ver_match:
                        violations.append(f"{rel}:{lineno} {crate} has unrecognized version spec")
                    else:
                        version = ver_match.group(1) or ver_match.group(2)
                        if not version.startswith("="):
                            violations.append(f"{rel}:{lineno} {crate} must use exact '=' pin, got {version!r}")
                if re.search(r'"collect"', rhs):
                    violations.append(f"{rel}:{lineno} {crate} must not enable the 'collect' feature")
        self.assertEqual(violations, [], "\n".join(violations))

    def test_daemon_builds_are_headless(self):
        # Resolve each build independently. Workspace metadata also unifies features
        # enabled by the desktop and includes dependencies of test targets.
        graphical = re.compile(
            r"(?:x11.*|xlib|xcb|xkbcommon.*|xkeysym|xtest|wayland.*|smithay.*|"
            r"gtk\d*|gdk\d*|winit|tao|tauri|wry|webkit.*|chromiumoxide.*|"
            r"metheus-(?:bot-screen|graphical-executor|bot-screen-executor))(?:-sys)?$"
        )
        for package in ("metheus-agent-daemon", "metheus-daemon-core"):
            with self.subTest(package=package):
                tree = subprocess.check_output(
                    ["cargo", "tree", "--locked", "-p", package, "--target", "all",
                     "--edges", "normal,build", "--prefix", "none", "--format", "{p}"],
                    cwd=ROOT, text=True,
                )
                crates = {line.split()[0] for line in tree.splitlines() if line.strip()}
                self.assertEqual(sorted(filter(graphical.fullmatch, crates)), [])

    def test_desktop_ci_skips_only_crates_it_does_not_use(self):
        workflow = (ROOT / ".github/workflows/ci-desktop.yml").read_text(encoding="utf-8")
        skipped = {f"metheus-{name}" for name in re.findall(r"'!crates/([^/]+)/", workflow)}
        metadata = cargo_metadata()
        desktop, = (pkg["id"] for pkg in metadata["packages"] if pkg["name"] == "metheus")
        self.assertTrue(skipped)
        self.assertEqual(sorted(skipped & transitive_dependencies(metadata, desktop)), [])

    def test_shared_crate_dependency_boundaries(self):
        metadata = cargo_metadata()
        members = set(metadata["workspace_members"])
        packages = {pkg["name"]: pkg for pkg in metadata["packages"] if pkg["id"] in members}
        workspace_names = set(packages)

        for leaf in sorted(LEAF_CRATES):
            with self.subTest(leaf=leaf):
                normal_workspace_deps = sorted(
                    dep["name"]
                    for dep in packages[leaf]["dependencies"]
                    if dep["kind"] is None and dep["name"] in workspace_names
                )
                self.assertEqual(normal_workspace_deps, [], f"{leaf} must stay a leaf workspace crate")

        daemon_instance_direct = {
            dep["name"]
            for dep in packages["metheus-daemon-instance"]["dependencies"]
            if dep["kind"] is None
        }
        self.assertEqual(
            sorted(daemon_instance_direct & DAEMON_INSTANCE_FORBIDDEN),
            [],
            "metheus-daemon-instance must not directly depend on SQLite/OS-dirs/Windows-sys (ADR 0021)",
        )
        daemon_instance_transitive = transitive_dependencies(
            metadata, packages["metheus-daemon-instance"]["id"]
        )
        self.assertNotIn(
            "rusqlite",
            daemon_instance_transitive,
            "metheus-daemon-instance must stay decoupled from rusqlite (ADR 0021)",
        )

        core_normal_deps = {
            dep["name"]
            for dep in packages["metheus-daemon-core"]["dependencies"]
            if dep["kind"] is None
        }
        self.assertEqual(
            sorted(core_normal_deps & {"tauri", "metheus-agent"}),
            [],
            "metheus-daemon-core must not depend on tauri or metheus-agent",
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--group",
        choices=("all", "static", "cargo"),
        default="all",
        help="Run all repository invariants, only pure-Python static checks, or only Cargo graph checks.",
    )
    args, remaining = parser.parse_known_args()
    if args.group == "all":
        unittest.main(argv=[sys.argv[0], *remaining], verbosity=2)
        return
    loader = unittest.defaultTestLoader
    suite = loader.loadTestsFromTestCase(
        StaticRepoInvariants if args.group == "static" else CargoRepoInvariants
    )
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    sys.exit(0 if result.wasSuccessful() else 1)


if __name__ == "__main__":
    main()
