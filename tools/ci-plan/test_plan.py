import unittest

import plan


class GitDiffParserTest(unittest.TestCase):
    def test_parses_modifications_deletions_special_names_and_both_sides_of_renames(self):
        payload = (
            b"M\x00apps/metheus/src/App.tsx\x00"
            b"D\x00docs/old guide (v1).md\x00"
            b"R100\x00crates/daemon-core/src/store/vault/old.rs\x00crates/agent/src/new.rs\x00"
            b"C090\x00apps/metheus/src/a.ts\x00apps/metheus/src/b.ts\x00"
        )
        self.assertEqual(
            plan.parse_git_name_status_z(payload),
            [
                "apps/metheus/src/App.tsx",
                "docs/old guide (v1).md",
                "crates/daemon-core/src/store/vault/old.rs",
                "crates/agent/src/new.rs",
                "apps/metheus/src/a.ts",
                "apps/metheus/src/b.ts",
            ],
        )

    def test_preserves_hidden_directories_while_stripping_explicit_dot_slash_prefixes(self):
        payload = (
            b"M\x00.github/workflows/checks.yml\x00"
            b"M\x00./.github/workflows/checks.yml\x00"
            b"M\x00././apps/metheus/src/App.tsx\x00"
            b"M\x00.agents/skills/pr/SKILL.md\x00"
        )
        self.assertEqual(
            plan.parse_git_name_status_z(payload),
            [
                ".github/workflows/checks.yml",
                ".github/workflows/checks.yml",
                "apps/metheus/src/App.tsx",
                ".agents/skills/pr/SKILL.md",
            ],
        )

    def test_empty_diff_returns_empty_list(self):
        self.assertEqual(plan.parse_git_name_status_z(b""), [])

    def test_truncated_rename_fails_closed(self):
        with self.assertRaises(ValueError):
            plan.parse_git_name_status_z(b"R100\x00only-old-path\x00")


class CiPlanTest(unittest.TestCase):
    def test_docs_only_runs_only_static_invariants(self):
        result = plan.plan(["docs/agents/workflow.md", "README.md"], "pull_request")
        self.assertEqual(result, plan.CiPlan(static_invariants=True))

    def test_frontend_only_skips_rust_and_native_platforms(self):
        result = plan.plan(
            ["apps/metheus/src/components/AgentDesktop.tsx", "apps/metheus/tests/sidebar.test.tsx"],
            "pull_request",
        )
        self.assertEqual(result, plan.CiPlan(static_invariants=True, frontend=True))

    def test_avatar_package_runs_avatar_and_frontend_consumer(self):
        result = plan.plan(["packages/avatar/src/index.ts"], "pull_request")
        self.assertEqual(result, plan.CiPlan(static_invariants=True, frontend=True, avatar=True))

    def test_avatar_playground_only_runs_avatar(self):
        result = plan.plan(["apps/avatar-playground/src/App.tsx"], "pull_request")
        self.assertEqual(result, plan.CiPlan(static_invariants=True, avatar=True))

    def test_generated_bindings_trigger_both_frontend_and_desktop_native(self):
        result = plan.plan(["apps/metheus/src/lib/generated/bindings.ts"], "pull_request")
        self.assertEqual(
            result,
            plan.CiPlan(static_invariants=True, frontend=True, desktop_native=True),
        )

    def test_generated_daemon_contracts_trigger_both_frontend_and_agent_daemon(self):
        for path in (
            "apps/metheus/src/lib/generated/daemonApi.ts",
            "apps/metheus/tests/helpers/conversation-snapshot-wire.ts",
        ):
            with self.subTest(path=path):
                result = plan.plan([path], "pull_request")
                self.assertEqual(
                    result,
                    plan.CiPlan(static_invariants=True, frontend=True, agent_daemon=True),
                )

    def test_pure_agent_internal_change_runs_headless_daemon_linux_rig_acl_and_native_compile(self):
        result = plan.plan(["crates/agent/src/agent/tool_discovery/search.rs"], "pull_request")
        self.assertEqual(
            result,
            plan.CiPlan(
                static_invariants=True,
                rust_headless=True,
                agent_daemon=True,
                rig_acl_matrix=("ubuntu-24.04",),
                windows_native=True,
                macos_native=True,
            ),
        )

    def test_agent_public_lib_keeps_full_rig_acl_matrix(self):
        result = plan.plan(["crates/agent/src/lib.rs"], "pull_request")
        self.assertEqual(result.rig_acl_matrix, plan.ALL_RIG_OS)

    def test_non_agent_member_cargo_toml_triggers_cargo_invariants_and_linux_rig_acl(self):
        result = plan.plan(["crates/egress/Cargo.toml"], "pull_request")
        self.assertTrue(result.cargo_invariants)
        self.assertTrue(result.desktop_native)
        self.assertTrue(result.agent_daemon)
        self.assertTrue(result.rust_headless)
        self.assertTrue(result.windows_native)
        self.assertTrue(result.macos_native)
        self.assertFalse(result.native_vault)
        self.assertEqual(result.rig_acl_matrix, ("ubuntu-24.04",))

    def test_desktop_tauri_only_skips_headless_rust_and_daemon_but_runs_native_platforms(self):
        result = plan.plan(["apps/metheus/src-tauri/src/notifications.rs"], "pull_request")
        self.assertEqual(
            result,
            plan.CiPlan(
                static_invariants=True,
                desktop_native=True,
                windows_native=True,
                macos_native=True,
            ),
        )

    def test_daemon_core_non_vault_runs_platform_compile_without_native_vault(self):
        result = plan.plan(["crates/daemon-core/src/file_changes.rs"], "pull_request")
        self.assertTrue(result.rust_headless)
        self.assertTrue(result.agent_daemon)
        self.assertTrue(result.windows_native)
        self.assertTrue(result.macos_native)
        self.assertFalse(result.native_vault)
        self.assertFalse(result.desktop_native)
        self.assertFalse(result.bot_screen_executor)

    def test_vault_change_enables_native_vault(self):
        for path in (
            "crates/daemon-core/src/store/vault/key/macos.rs",
            "crates/daemon-core/src/store/schema.rs",
            "crates/daemon-core/src/config.rs",
            "apps/agent-daemon/src/startup.rs",
            "apps/agent-daemon/src/api/vault.rs",
            "apps/agent-daemon/tests/conversation/vault_settings/native.rs",
        ):
            with self.subTest(path=path):
                result = plan.plan([path], "pull_request")
                self.assertTrue(result.windows_native)
                self.assertTrue(result.macos_native)
                self.assertTrue(result.native_vault)

    def test_protocol_version_change_triggers_tools_release_and_consumers(self):
        result = plan.plan(["crates/protocol/src/lib.rs"], "pull_request")
        self.assertTrue(result.tools_release)
        self.assertTrue(result.desktop_native)
        self.assertTrue(result.agent_daemon)
        self.assertTrue(result.rust_headless)
        self.assertTrue(result.windows_native)
        self.assertTrue(result.macos_native)
        self.assertFalse(result.native_vault)

    def test_bot_screen_and_container_image_stay_narrow(self):
        graphical = plan.plan(["crates/daemon-core/src/bot_computer/browser.rs"], "pull_request")
        self.assertTrue(graphical.bot_screen_executor)
        self.assertFalse(graphical.agent_daemon_image)

        image = plan.plan(["deploy/agent-daemon/Dockerfile"], "pull_request")
        self.assertTrue(image.agent_daemon_image)
        self.assertFalse(image.bot_screen_executor)
        self.assertFalse(image.agent_daemon)

    def test_draft_pr_defers_heavy_platform_and_docker_jobs_but_keeps_fast_linux_checks(self):
        changed = [
            "crates/daemon-core/src/store/vault/key.rs",
            "crates/daemon-core/src/bot_computer/browser.rs",
            "deploy/agent-daemon/Dockerfile",
            "crates/agent/src/lib.rs",
            "apps/metheus/src/App.tsx",
        ]
        draft = plan.plan(changed, "pull_request", is_draft=True)
        self.assertTrue(draft.static_invariants)
        self.assertTrue(draft.frontend)
        self.assertTrue(draft.rust_headless)
        self.assertTrue(draft.agent_daemon)
        self.assertEqual(draft.rig_acl_matrix, ("ubuntu-24.04",))
        self.assertFalse(draft.windows_native)
        self.assertFalse(draft.macos_native)
        self.assertFalse(draft.native_vault)
        self.assertFalse(draft.bot_screen_executor)
        self.assertFalse(draft.agent_daemon_image)
        self.assertEqual(
            draft.deferred_for_draft,
            (
                "rig-acl (macos-15, windows-latest)",
                "windows-native",
                "macos-native",
                "native-vault",
                "bot-screen-executor",
                "agent-daemon-image",
            ),
        )

        ready = plan.plan(changed, "pull_request", is_draft=False)
        self.assertEqual(ready.rig_acl_matrix, plan.ALL_RIG_OS)
        self.assertTrue(ready.windows_native)
        self.assertTrue(ready.macos_native)
        self.assertTrue(ready.native_vault)
        self.assertTrue(ready.bot_screen_executor)
        self.assertTrue(ready.agent_daemon_image)
        self.assertEqual(ready.deferred_for_draft, ())

    def test_workflow_dispatch_honors_optional_heavy_toggles(self):
        default_dispatch = plan.plan([], "workflow_dispatch")
        self.assertTrue(default_dispatch.desktop_native)
        self.assertTrue(default_dispatch.windows_native)
        self.assertTrue(default_dispatch.macos_native)
        self.assertTrue(default_dispatch.native_vault)
        self.assertEqual(default_dispatch.rig_acl_matrix, plan.ALL_RIG_OS)
        self.assertFalse(default_dispatch.bot_screen_executor)
        self.assertFalse(default_dispatch.agent_daemon_image)

        full_dispatch = plan.plan(
            [],
            "workflow_dispatch",
            dispatch_inputs={"run_graphical": True, "run_container_image": True},
        )
        self.assertTrue(full_dispatch.bot_screen_executor)
        self.assertTrue(full_dispatch.agent_daemon_image)

    def test_workflow_file_alone_exercises_pr_jobs_without_container_image_build(self):
        changed = plan.parse_git_name_status_z(b"M\x00.github/workflows/checks.yml\x00")
        result = plan.plan(changed, "pull_request")
        self.assertTrue(result.static_invariants)
        self.assertTrue(result.cargo_invariants)
        self.assertTrue(result.frontend)
        self.assertTrue(result.avatar)
        self.assertTrue(result.rust_headless)
        self.assertTrue(result.desktop_native)
        self.assertTrue(result.agent_daemon)
        self.assertEqual(result.rig_acl_matrix, plan.ALL_RIG_OS)
        self.assertTrue(result.windows_native)
        self.assertTrue(result.macos_native)
        self.assertTrue(result.native_vault)
        self.assertTrue(result.bot_screen_executor)
        self.assertTrue(result.tools_release)
        self.assertTrue(result.tools_python)
        self.assertFalse(result.agent_daemon_image)

    def test_planner_self_change_exercises_pr_jobs_without_container_image_build(self):
        result = plan.plan(["tools/ci-plan/plan.py"], "pull_request")
        self.assertTrue(result.static_invariants)
        self.assertTrue(result.cargo_invariants)
        self.assertTrue(result.frontend)
        self.assertTrue(result.avatar)
        self.assertTrue(result.rust_headless)
        self.assertTrue(result.desktop_native)
        self.assertTrue(result.agent_daemon)
        self.assertEqual(result.rig_acl_matrix, plan.ALL_RIG_OS)
        self.assertTrue(result.windows_native)
        self.assertTrue(result.macos_native)
        self.assertTrue(result.native_vault)
        self.assertTrue(result.bot_screen_executor)
        self.assertTrue(result.tools_release)
        self.assertTrue(result.tools_python)
        self.assertFalse(result.agent_daemon_image)

    def test_rename_out_of_vault_still_triggers_vault_via_old_path(self):
        changed = plan.parse_git_name_status_z(
            b"R100\x00crates/daemon-core/src/store/vault/legacy.rs\x00crates/daemon-core/src/misc.rs\x00"
        )
        result = plan.plan(changed, "pull_request")
        self.assertTrue(result.native_vault)


class VerifyResultsTest(unittest.TestCase):
    def _needs_from_plan(self, ci_plan, overrides=None):
        outputs = ci_plan.to_github_outputs()
        needs = {"changes": {"result": "success", "outputs": outputs}}
        for job_id, key in plan.PLANNED_JOBS:
            needs[job_id] = {"result": "success" if outputs[key] == "true" else "skipped"}
        if overrides:
            needs.update(overrides)
        return needs

    def test_passes_when_planned_jobs_succeed_and_unplanned_skip(self):
        ci_plan = plan.plan(["apps/metheus/src/App.tsx"], "pull_request")
        errors, summary = plan.verify_results(self._needs_from_plan(ci_plan))
        self.assertEqual(errors, [])
        self.assertIn("| `frontend` | `true` | `success` |", summary)
        self.assertIn("| `windows-native` | `false` | `skipped` |", summary)

    def test_fails_when_planned_job_is_accidentally_skipped_or_fails(self):
        ci_plan = plan.plan(["apps/metheus/src/App.tsx"], "pull_request")
        needs = self._needs_from_plan(ci_plan, {"frontend": {"result": "skipped"}})
        errors, _ = plan.verify_results(needs)
        self.assertTrue(any("frontend" in err for err in errors))

        needs_failed = self._needs_from_plan(ci_plan, {"frontend": {"result": "failure"}})
        errors_failed, _ = plan.verify_results(needs_failed)
        self.assertTrue(any("frontend" in err for err in errors_failed))

    def test_fails_closed_when_changes_job_fails(self):
        errors, _ = plan.verify_results({"changes": {"result": "failure", "outputs": {}}})
        self.assertTrue(errors)

    def test_includes_deferred_draft_note_in_summary(self):
        ci_plan = plan.plan(["crates/daemon-core/src/file_changes.rs"], "pull_request", is_draft=True)
        errors, summary = plan.verify_results(self._needs_from_plan(ci_plan))
        self.assertEqual(errors, [])
        self.assertIn("Deferred on Draft PR", summary)
        self.assertIn("windows-native", summary)


if __name__ == "__main__":
    unittest.main(verbosity=2)
