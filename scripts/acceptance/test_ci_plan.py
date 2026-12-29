from pathlib import Path
from unittest import TestCase
from unittest.mock import patch

from ci_plan import CASE_RULES, NATIVE_SDK, NATIVE_TERMINAL, changed_paths, plan, rust_scope


class CiPlanTests(TestCase):
    def test_installed_and_native_rules_reference_existing_files(self):
        root = Path(__file__).resolve().parents[2]
        groups = [patterns for patterns, _ in CASE_RULES]
        for patterns in (*groups, *NATIVE_SDK.values(), *NATIVE_TERMINAL.values()):
            for path in patterns:
                if "*" not in path:
                    self.assertTrue((root / path).is_file(), path)

    def test_normal_sdk_pr_needs_neither_installed_program_nor_web_build(self):
        jobs, tooling, verify_web = plan("pull_request", paths=("crates/kuku/src/tool/run_js/recovery.rs",))
        self.assertEqual([], tooling)
        self.assertFalse(verify_web)
        self.assertEqual(1, len(jobs))
        self.assertEqual("workspace", jobs[0]["contract"])
        self.assertEqual("none", jobs[0]["installed"])
        self.assertFalse(jobs[0]["web"])

    def test_shared_or_unknown_inputs_expand_the_rust_scope(self):
        local = ("crates/kuku-tui/src/statusline.rs", "docs/en/index.md", "apps/web/src/main.ts")
        self.assertEqual("terminal", rust_scope(local))
        self.assertEqual("hosts", rust_scope((*local, "crates/kuku-client/src/types.rs")))
        for path in ("crates/kuku/prompts/system.md", "Cargo.lock", "crates/new/src/lib.rs", "build.rs"):
            with self.subTest(path=path):
                self.assertEqual("workspace", rust_scope((*local, path)))

    def test_selector_and_test_changes_skip_unrelated_installed_scenarios(self):
        jobs, tooling, web = plan("pull_request", paths=("scripts/acceptance/ci_plan.py",))
        self.assertEqual(([], ["ubuntu-latest"], False), (jobs, tooling, web))
        self.assertEqual(([], [], True), plan("pull_request", paths=("apps/web/src/api/interactive.test.ts",)))
        jobs, _, _ = plan("pull_request", paths=("crates/kuku-tui/src/interaction/tests.rs",
                                                 "crates/kuku-tui/src/ui/tests/layout.rs",
                                                 "crates/kuku-cli/tests/display_rendering.rs"))
        self.assertEqual([("terminal", "none")], [(job["contract"], job["installed"]) for job in jobs])

    def test_pr_checks_only_the_affected_installed_boundaries(self):
        for path, cases in (
            ("crates/kuku-tui/src/interaction.rs", ("composer-actions", "keyboard-queue")),
            ("crates/kuku-tui/src/statusline.rs", ("statusline",)),
            ("crates/kuku-tui/src/transcript/window.rs", ("reading-activities",)),
            ("crates/kuku-tui/src/transcript/tool/command.rs", ("reading-activities",)),
            ("crates/kuku-tui/src/transcript/agent.rs", ("agent-cards", "reading-activities")),
            ("crates/kuku-tui/src/jobs/search.rs", ("background-job",)),
            ("crates/kuku/src/session/runtime/jobs.rs", ("background-job",)),
            ("crates/kuku/src/session/runtime/driver.rs", ("delegated-json", "agent-cards", "interrupt", "send-status")),
            ("crates/kuku/src/session/runtime/script_permissions.rs", ("permissions",)),
            ("crates/kuku/src/session/runtime/controls.rs", ("permissions", "interrupt", "send-status")),
            ("crates/kuku-cli/src/commands/config.rs", ("remote-and-script",)),
            ("crates/kuku-tui/src/recording.rs", ("ui-lab",)),
            ("locales/en/tui/lab.ftl", ("ui-lab",)),
            ("scripts/acceptance/interactive_rendering.py", ("rendering", "ui-lab")),
        ):
            with self.subTest(path=path):
                jobs, _, web = plan("pull_request", paths=(path,))
                core, = jobs
                self.assertFalse(web or core["web"])
                self.assertEqual("selected", core["installed"])
                self.assertCountEqual(cases, core["cases"].split(","))

    def test_web_and_shared_contract_checks(self):
        jobs, tooling, web = plan("pull_request", paths=("apps/web/src/main.ts",))
        self.assertTrue(web)
        self.assertFalse(tooling)
        browser, = jobs
        self.assertEqual(("none", "browser", True), (browser["contract"], browser["cases"], browser["web"]))

        jobs, _, web = plan("pull_request", paths=("crates/kuku-server/tests/common/fixtures/interactive-protocol.json",))
        self.assertTrue(web)
        self.assertEqual([("hosts", "none")], [(job["contract"], job["installed"]) for job in jobs])

        jobs, _, web = plan("pull_request", paths=("crates/kuku-server/src/routes/events.rs",
                                                  "crates/kuku/src/session/runtime/history.rs"))
        core, = jobs
        self.assertFalse(web)
        self.assertTrue(core["web"] and core["browser"])
        self.assertEqual("workspace", core["contract"])
        self.assertCountEqual(("edit-message", "rewind-files", "browser"), core["cases"].split(","))

    def test_harness_changes_exercise_one_installation_without_unrelated_platforms(self):
        for path in (".github/workflows/ci-platform.yml", "scripts/acceptance/run.py"):
            with self.subTest(path=path):
                jobs, tooling, web = plan("pull_request", paths=(path,))
                self.assertEqual(["ubuntu-latest"], tooling)
                self.assertFalse(web)
                self.assertEqual([("ubuntu-latest", "startup-info")], [(job["os"], job["cases"]) for job in jobs])

    def test_gateway_changes_exercise_streaming_and_batch_tools(self):
        for name in ("fixtures/aimock.mjs", "package.json", "package-lock.json"):
            jobs, _, _ = plan("pull_request", paths=(f"scripts/acceptance/{name}",))
            self.assertEqual(["statusline,reading-activities"], [job["cases"] for job in jobs])

    def test_native_checks_cover_only_affected_platforms_and_boundaries(self):
        for path, expected in (
            ("crates/kuku/src/util/fs_sync.rs", ["windows-latest"]),
            ("crates/kuku/src/util/bound_directory.rs", ["macos-latest"]),
            ("crates/kuku/src/util/process_tree.rs", ["macos-latest", "windows-latest"]),
            ("Cargo.lock", ["macos-latest", "windows-latest"]),
        ):
            with self.subTest(path=path):
                jobs, _, _ = plan("pull_request", paths=(path,))
                self.assertEqual(["ubuntu-latest", *expected], [job["os"] for job in jobs])
                for native in jobs[1:]:
                    self.assertEqual(("sdk", "none"), (native["contract"], native["installed"]))

        jobs, _, _ = plan("pull_request", paths=("crates/kuku-tui/src/terminal.rs",))
        self.assertEqual(["ubuntu-latest", "macos-latest", "windows-latest"], [job["os"] for job in jobs])
        jobs, _, _ = plan("pull_request", paths=("crates/kuku-tui/src/terminal/windows.rs",))
        self.assertEqual(["ubuntu-latest", "windows-latest"], [job["os"] for job in jobs])
        self.assertEqual(("none", "startup-info,paste"), (jobs[1]["contract"], jobs[1]["cases"]))
        jobs, tooling, _ = plan("pull_request", paths=("scripts/acceptance/desktop/windows_setup.py",))
        self.assertEqual(["ubuntu-latest", "windows-latest"], tooling)
        self.assertEqual(["windows-latest"], [job["os"] for job in jobs])

    def test_draft_and_main_push_skip_installed_jobs_and_keep_the_affected_checks(self):
        for event, draft in (("push", False), ("pull_request", True)):
            with self.subTest(event=event):
                jobs, tooling, verify_web = plan(event, draft, paths=("crates/kuku-tui/src/terminal.rs",))
                self.assertFalse(tooling)
                self.assertEqual("terminal", jobs[0]["contract"])
                self.assertEqual("none", jobs[0]["installed"])
                self.assertFalse(verify_web)
                # Web pushes have a dedicated workflow.
                self.assertEqual(([], [], draft), plan(event, draft, paths=("apps/web/src/main.ts",)))
        jobs, tooling, _ = plan("push")
        self.assertEqual("workspace", jobs[0]["contract"])
        self.assertEqual(["ubuntu-latest"], tooling)

    def test_weekly_and_manual_platform_keep_full_checks(self):
        jobs, tooling, _ = plan("schedule")
        self.assertEqual(3, len(jobs))
        self.assertEqual(3, len(tooling))
        self.assertTrue(all(entry["installed"] == "full" and entry["web"] for entry in jobs))
        jobs, tooling, verify_web = plan("workflow_dispatch", platform="windows")
        self.assertEqual(["windows-latest"], tooling)
        self.assertEqual("workspace", jobs[0]["contract"])
        self.assertEqual("full", jobs[0]["installed"])
        self.assertFalse(jobs[0]["browser"])
        self.assertFalse(verify_web)

    def test_manual_windows_desktop_targets_only_the_graphical_client(self):
        jobs, tooling, verify_web = plan("workflow_dispatch", platform="windows-desktop")
        self.assertEqual(["windows-latest"], tooling)
        windows, = jobs
        self.assertEqual("windows-latest", windows["os"])
        self.assertEqual("none", windows["contract"])
        self.assertEqual("desktop", windows["installed"])
        self.assertFalse(windows["web"])
        self.assertFalse(verify_web)

    def test_release_parallelizes_native_contracts_with_archive_builds(self):
        jobs, tooling, verify_web = plan("release")
        self.assertEqual(["ubuntu-latest", "macos-latest", "windows-latest"], tooling)
        self.assertEqual(tooling, [entry["os"] for entry in jobs])
        self.assertTrue(all(entry["contract"] == "workspace" for entry in jobs))
        self.assertTrue(all(entry["installed"] == "none" and not entry["web"] for entry in jobs))
        self.assertFalse(verify_web)

    @patch("ci_plan.subprocess.check_output", return_value=b"old\nname\0new name\0")
    def test_changed_paths_use_merge_tree_and_preserve_both_rename_paths(self, git):
        self.assertEqual(("old\nname", "new name"), changed_paths())
        git.assert_called_once_with(["git", "diff", "--name-only", "--no-renames", "-z", "HEAD^1", "HEAD"])

    @patch("ci_plan.subprocess.check_output", side_effect=[b"crates/kuku-tui/src/ui.rs\0", b"crates/kuku/src/new.rs\0"])
    def test_untracked_sdk_module_widens_local_check(self, git):
        self.assertEqual("workspace", rust_scope(changed_paths("main", worktree="checkout")))
        diff, others = git.call_args_list
        self.assertEqual(["--merge-base", "main", "--"], diff.args[0][-3:])
        self.assertEqual(["git", "ls-files", "-z", "--others", "--exclude-standard"], others.args[0])
        self.assertEqual({"cwd": "checkout"}, diff.kwargs)
        self.assertEqual(diff.kwargs, others.kwargs)
