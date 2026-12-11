#!/usr/bin/env python3
"""Verify the Rig/Bevy boundary using locked Cargo metadata and rustdoc JSON."""

from collections import deque
from functools import lru_cache
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest


ROOT = Path(__file__).resolve().parents[2]
NIGHTLY = "nightly-2026-07-03"
RUSTDOC_FLAGS = (
    "-Z", "unstable-options", "--output-format", "json",
    "--document-private-items", "--document-hidden-items",
)
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
)
FEATURE_MODES = ((), ("--no-default-features",), ("--all-features",))
AGENT = "metheus-agent"
DAEMON = "metheus-agent-daemon"
CORE = "metheus-daemon-core"
LOCAL_TOOLS = "metheus-local-tools"
RECALL = {"fastembed", "ort", "ort-sys", "rig-fastembed"}
KEYCHAIN = {"keyring", "security-framework", "security-framework-sys", "core-foundation"}
LIBRARY_KINDS = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}


def is_framework(package):
    return package == "bevy" or package.startswith(("rig-", "bevy_"))


@lru_cache(maxsize=None)
def cargo_metadata(features, target=None):
    platform = ["--filter-platform", target] if target else []
    return json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", *features, *platform],
        cwd=ROOT,
    ))


def workspace_packages(metadata):
    members = set(metadata["workspace_members"])
    return {package["name"]: package for package in metadata["packages"]
            if package["id"] in members}


def forbidden_paths(metadata, root_id, forbidden):
    names = {package["id"]: package["name"] for package in metadata["packages"]}
    edges = {node["id"]: [dep["pkg"] for dep in node["deps"]]
             for node in metadata["resolve"]["nodes"]}
    visited = {root_id}
    pending = deque([(root_id, [names[root_id]])])
    while pending:
        package_id, path = pending.popleft()
        if forbidden(names[package_id]):
            yield " -> ".join(path)
        # Keep Cargo's normal, dev, and build edges, regardless of alias or kind.
        for dependency in edges[package_id]:
            if dependency not in visited:
                visited.add(dependency)
                pending.append((dependency, [*path, names[dependency]]))


def nightly_tool(tool):
    return ["rustup", "run", NIGHTLY, tool]


def path_ids(value):
    """Find resolved paths anywhere in a signature, including nested bounds and projections."""
    if isinstance(value, dict):
        if value.get("id") is not None:
            yield value["id"]
        for child in value.values():
            yield from path_ids(child)
    elif isinstance(value, list):
        for child in value:
            yield from path_ids(child)


def field_ids(shape):
    if shape == "unit" or shape == "plain":
        return []
    if "tuple" in shape:
        return [field for field in shape["tuple"] if field is not None]
    return next(iter(shape.values()))["fields"]


def public_api_leaks(document, forbidden_crates, forbidden_extern_names):
    if document["format_version"] != 60 or not document["includes_private"]:
        raise ValueError("Gate C requires rustdoc JSON format 60 with private items included")

    index = {int(item_id): item for item_id, item in document["index"].items()}
    paths = {int(item_id): path for item_id, path in document["paths"].items()}
    external = {int(crate_id): crate["name"]
                for crate_id, crate in document["external_crates"].items()}

    def crate_id(item_id):
        return (index.get(item_id) or paths.get(item_id) or {}).get("crate_id")

    def public(items):
        return [item_id for item_id in items if index[item_id]["visibility"] == "public"]

    pending = [document["root"]]
    visited = set()
    deferred_impls = {}
    leaks = set()

    def consider_impls(impl_ids, from_trait=False):
        for impl_id in impl_ids:
            item = index[impl_id]
            impl = item["inner"]["impl"]
            # Rustdoc attaches blanket and auto impls supplied by dependencies.
            if item["crate_id"] != 0 or impl["is_synthetic"] or impl["blanket_impl"] is not None:
                continue
            required = set(path_ids(impl["trait"]))
            if from_trait:
                # A public trait alone does not expose its impl for a private type.
                required.update(path_ids(impl["for"]))
            required = {item_id for item_id in required if crate_id(item_id) == 0}
            # Rustdoc lists the same impl under its type and its trait.
            deferred_impls.setdefault(impl_id, required).intersection_update(required)

    while pending:
        item_id = pending.pop()
        if item_id in visited:
            continue
        visited.add(item_id)
        item = index[item_id]
        kind, inner = next(iter(item["inner"].items()))
        dependencies = set()
        for reference in set(path_ids(inner)):
            owner = crate_id(reference)
            if owner == 0:
                pending.append(reference)
            elif owner is None:
                raise ValueError(f"rustdoc did not resolve public reference {reference} in {item_id}")
            elif external[owner] in forbidden_crates:
                dependencies.add(external[owner])
        if kind == "extern_crate":
            # This rustdoc item records the Cargo extern name in place of an ID.
            extern_name = inner["rename"] or inner["name"]
            if extern_name in forbidden_extern_names:
                dependencies.add(extern_name)
        if dependencies:
            span = item["span"]
            location = f"{span['filename']}:{span['begin'][0]}" if span else "<generated>"
            name = item["name"] or inner.get("name", kind)
            leaks.update((location, name, dependency) for dependency in dependencies)

        if kind == "module":
            pending.extend(public(inner["items"]))
        elif kind == "struct":
            pending.extend(public(field_ids(inner["kind"])))
        elif kind == "union":
            pending.extend(public(inner["fields"]))
        elif kind == "enum":
            pending.extend(inner["variants"])
        elif kind == "variant":
            pending.extend(field_ids(inner["kind"]))
        elif kind == "trait":
            pending.extend(inner["items"])
            consider_impls(inner["implementations"], from_trait=True)
        elif kind == "impl":
            members = inner["items"] if inner["trait"] else public(inner["items"])
            pending.extend(members)
        consider_impls(inner.get("impls", []) if isinstance(inner, dict) else [])

        for impl_id, required in list(deferred_impls.items()):
            if required <= visited:
                pending.append(impl_id)
                del deferred_impls[impl_id]

    return sorted(leaks)


def read_document(path):
    return json.loads(path.read_text(encoding="utf-8"))


class RigAclGates(unittest.TestCase):
    def test_gate_a_direct_dependencies(self):
        packages = workspace_packages(cargo_metadata(("--all-features",)))
        self.assertIn(DAEMON, packages)
        agent_dependencies = packages[AGENT]["dependencies"]
        for name, package in packages.items():
            if name != AGENT:
                with self.subTest(package=name):
                    direct = {dep["name"] for dep in package["dependencies"]}
                    self.assertEqual(sorted(filter(is_framework, direct)), [])

        core_edges = [dep for dep in agent_dependencies if dep["name"] == CORE]
        self.assertTrue(core_edges, f"{AGENT} must depend on {CORE}")
        for edge in core_edges:
            self.assertFalse(edge["uses_default_features"], edge)
        direct = {dep["name"] for dep in agent_dependencies}
        self.assertEqual(sorted(direct & KEYCHAIN), [])

    def test_gate_b_resolved_dependencies(self):
        for target in TARGETS:
            for features in FEATURE_MODES:
                metadata = cargo_metadata(features, target)
                packages = workspace_packages(metadata)
                roots = {"metheus", "metheus-protocol", CORE, LOCAL_TOOLS}
                roots.update(
                    name for name, package in packages.items()
                    if name != AGENT and any(LIBRARY_KINDS.intersection(item["kind"])
                                             for item in package["targets"])
                )
                for name in sorted(roots):
                    with self.subTest(target=target, features=features or "default", root=name):
                        forbidden = {"metheus-egress"} if name == LOCAL_TOOLS else set()
                        self.assertEqual(sorted(forbidden_paths(
                            metadata, packages[name]["id"],
                            lambda dependency: is_framework(dependency) or dependency in forbidden,
                        )), [])
                if features == ("--no-default-features",):
                    with self.subTest(target=target, features=features, root=DAEMON):
                        self.assertEqual(sorted(forbidden_paths(
                            metadata, packages[DAEMON]["id"], RECALL.__contains__,
                        )), [])

    def test_gate_c_public_api(self):
        metadata = cargo_metadata(("--all-features",))
        agent = workspace_packages(metadata)[AGENT]
        framework_libraries = {
            (package["name"], target["name"])
            for package in metadata["packages"] if is_framework(package["name"])
            for target in package["targets"] if LIBRARY_KINDS.intersection(target["kind"])
        }
        forbidden_crates = {library for _, library in framework_libraries}
        forbidden_extern_names = {
            dep["rename"] or library
            for dep in agent["dependencies"]
            for package, library in framework_libraries if package == dep["name"]
        }
        # With no agent features, each mode describes the same public API.
        for features in FEATURE_MODES if agent["features"] else ((),):
            with self.subTest(features=features or "default"):
                target_dir = ROOT / "target" / "rig-acl"
                subprocess.run([
                    *nightly_tool("cargo"), "rustdoc", "--locked", "-p", AGENT, "--lib",
                    "--target-dir", target_dir, *features, "--", *RUSTDOC_FLAGS,
                ], check=True, cwd=ROOT)
                document = read_document(target_dir / "doc" / "metheus_agent.json")
                leaks = public_api_leaks(document, forbidden_crates, forbidden_extern_names)
                self.assertFalse(leaks, "\n".join(
                    f"{location}: public {name} exposes {dependency}"
                    for location, name, dependency in leaks
                ))

    def test_gate_c_rejects_public_leaks(self):
        with TemporaryDirectory() as directory:
            directory = Path(directory)
            for crate in ("rig_fixture", "bevy_fixture"):
                dependency = directory / f"{crate}.rs"
                dependency.write_text("pub struct Foreign; pub trait ForeignBound {}", encoding="utf-8")
                subprocess.run(
                    [*nightly_tool("rustc"), "--crate-type=rlib", "--out-dir", directory, dependency],
                    check=True,
                )
            source = directory / "fixture.rs"
            source.write_text("""
                use alternative::Foreign as Internal;

                mod private {
                    use super::Internal;
                    pub struct Hidden { pub field: Internal }
                    impl Hidden { pub fn method() -> Internal { Internal } }
                    pub struct Unreachable(pub Internal);
                    pub struct Wrapper(Internal);
                    impl Wrapper { fn private_method() -> Internal { Internal } }
                    pub use alternative::Foreign as Renamed;
                }

                pub use private::Wrapper;
                pub fn safe() -> Wrapper { todo!() }

                #[cfg(leak)]
                pub mod exposed {
                    use super::Internal;
                    pub extern crate alternative as framework;
                    pub use super::private::Renamed;
                    pub mod glob { pub use alternative::*; }

                    pub type Alias = Internal;
                    pub const CONSTANT: Internal = Internal;
                    pub static STATIC: Internal = Internal;
                    pub enum Choice { Tuple(Internal), Named { component: bevy_fixture::Foreign } }
                    pub trait Port: bevy_fixture::ForeignBound {
                        fn dispatch(&self) -> Internal;
                        type Response;
                    }
                    impl bevy_fixture::ForeignBound for super::Wrapper {}
                    impl Port for super::Wrapper {
                        fn dispatch(&self) -> Internal { Internal }
                        type Response = Internal;
                    }
                    // The return type is reachable through this function only.
                    #[doc(hidden)]
                    pub fn indirect() -> super::private::Hidden { todo!() }
                }
            """, encoding="utf-8")

            for cfg in ([], ["--cfg", "leak"]):
                subprocess.run([
                    *nightly_tool("rustdoc"), "--edition=2024", *RUSTDOC_FLAGS, *cfg,
                    "--extern", f"alternative={directory / 'librig_fixture.rlib'}",
                    "--extern", f"bevy_fixture={directory / 'libbevy_fixture.rlib'}",
                    "--out-dir", directory, source,
                ], check=True)
                document = read_document(directory / "fixture.json")
                leaks = public_api_leaks(document, {"rig_fixture", "bevy_fixture"}, {"alternative"})
                if cfg:
                    expected = {
                        "Renamed", "framework", "alternative", "Alias", "CONSTANT", "STATIC", "0",
                        "field", "method", "dispatch", "Response", "Port", "component", "impl",
                    }
                    self.assertEqual(expected, {name for _, name, _ in leaks})
                else:
                    self.assertEqual(leaks, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
