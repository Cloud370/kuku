"""Select contract jobs, installed cases, and Web assets for GitHub CI."""

import argparse
from fnmatch import fnmatchcase
import json
from pathlib import Path
import subprocess


PLATFORMS = {
    "linux": ("ubuntu-latest", "Linux PTY"),
    "macos": ("macos-latest", "macOS PTY"),
    "windows": ("windows-latest", "Windows ConPTY"),
}

# Always include the unified binary so installed checks can reuse the test build.
TERMINAL = ("kuku-tui", "kuku-cli", "kuku-app")
RUST_SCOPES = {"terminal": TERMINAL, "hosts": (*TERMINAL, "kuku-client", "kuku-server"), "workspace": ()}

CASE_RULES = (
    (("crates/kuku/src/session/runtime/delegat*", "crates/kuku/src/session/runtime/driver.rs",
      "crates/kuku/src/query/runtime_tools*", "crates/kuku-tui/src/transcript/agent*",
      "crates/kuku-cli/src/commands/run*", "scripts/acceptance/interactive_script.py"),
     ("delegated-json", "agent-cards")),
    (("crates/kuku/src/skill/*", "crates/kuku/skills/*", "crates/kuku/build/docs.rs"),
     ("skill-real-path",)),
    (("crates/kuku/src/permission/*", "crates/kuku/src/query/run_js*",
      "crates/kuku/src/session/runtime/controls.rs", "crates/kuku/src/session/runtime/observe.rs",
      "crates/kuku/src/session/runtime/script_permissions.rs",
      "crates/kuku-tui/src/*permission*", "crates/kuku-tui/src/notifications.rs",
      "scripts/acceptance/interactive_permissions.py"),
     ("permissions",)),
    (("crates/kuku-tui/src/interaction*", "crates/kuku-tui/src/terminal*", "crates/kuku-tui/src/app.rs",
      "crates/kuku-tui/src/lib.rs", "crates/kuku-tui/src/keys.rs", "crates/kuku-tui/src/menu*",
      "crates/kuku-client/src/*", "crates/kuku-cli/src/lib.rs", "crates/kuku-cli/src/cli_args.rs",
      "apps/kuku/*", "scripts/acceptance/interactive_composer.py"),
     ("startup-info", "composer-actions", "model-search", "agent-setup", "paste", "statusline",
      "interrupt", "keyboard-queue", "send-status")),
    (("crates/kuku-tui/src/app/*", "crates/kuku-tui/src/jobs*"),
     ("interrupt", "keyboard-queue", "send-status")),
    (("crates/kuku-tui/src/app/agent_setup.rs",), ("agent-setup",)),
    (("crates/kuku-tui/src/statusline*", "crates/kuku-tui/src/ui/*"), ("statusline",)),
    (("crates/kuku-tui/src/editor.rs", "crates/kuku-tui/src/clipboard.rs"), ("composer-actions", "paste")),
    (("crates/kuku-tui/src/setup*", "crates/kuku/src/config/*", "crates/kuku/src/config.rs",
      "crates/kuku-tui/src/*model_default*", "crates/kuku-server/src/routes/models.rs",
      "crates/kuku-server/src/service/model_default.rs", "scripts/acceptance/interactive_model_recovery.py",
      "scripts/acceptance/interactive_lifecycle.py"),
     ("first-run", "model-setup", "defaults", "model-search")),
    (("crates/kuku-cli/*", "crates/kuku-client/*", "crates/kuku-server/src/routes/models.rs", "apps/kuku/*",
      "scripts/acceptance/interactive_script.py"),
     ("remote-and-script",)),
    (("crates/kuku-tui/src/ui*", "crates/kuku-tui/src/markup*", "crates/kuku-tui/src/transcript*",
      "crates/kuku-tui/src/theme*", "crates/kuku-tui/src/text.rs",
      "scripts/acceptance/interactive_rendering.py"),
     ("rendering",)),
    (("crates/kuku-tui/src/transcript*", "crates/kuku-tui/src/ui/*",
      "scripts/acceptance/interactive_rendering.py"),
     ("reading-activities",)),
    (("crates/kuku-tui/src/jobs*", "crates/kuku-tui/src/app/background_jobs.rs",
      "crates/kuku-tui/src/transcript/job.rs", "crates/kuku/src/session/runtime/jobs*",
      "crates/kuku/src/query/job_slots.rs",
      "crates/kuku-server/src/routes/jobs.rs", "scripts/acceptance/interactive_lifecycle.py"),
     ("background-job", "background-job-timeout", "job-cleanup")),
    (("crates/kuku-server/*", "crates/kuku-client/*", "crates/kuku/src/event/store*",
      "crates/kuku/src/session/runtime/mod.rs", "crates/kuku/src/session/runtime/driver.rs",
      "crates/kuku/src/session/runtime/controls*", "crates/kuku/src/session/runtime/creation.rs",
      "crates/kuku/src/session/runtime/observe.rs",
      "crates/kuku/src/session/runtime/receipts.rs", "crates/kuku/src/session/runtime/recovery.rs",
      "crates/kuku/src/session/runtime/record*", "scripts/acceptance/interactive_lifecycle.py"),
     ("provider-failure", "lost-receipt", "interrupt", "send-status")),
    (("crates/kuku/src/event/store*", "crates/kuku/src/context/revert*",
      "crates/kuku/src/session/runtime/history.rs", "crates/kuku-server/src/routes/events.rs",
      "crates/kuku-server/src/routes/rewind*", "crates/kuku-tui/src/*rewind*",
      "scripts/acceptance/interactive_history.py", "scripts/acceptance/interactive_lifecycle.py"),
     ("rewind", "rewind-history", "rewind-files", "edit-message", "input-history")),
)
WEB = ("apps/web/*", ".github/workflows/web-ci.yml",
       "crates/kuku-server/tests/common/fixtures/interactive-protocol.json")
BROWSER = (*WEB, "apps/kuku/src/*", "apps/kuku/Cargo.toml", "crates/kuku-server/src/routes/*",
           "crates/kuku-server/src/service/*", "crates/kuku-server/src/service.rs", "crates/kuku-server/src/wire/*",
           "crates/kuku-server/src/wire.rs", "crates/kuku-client/src/http*",
           "scripts/acceptance/interactive_browser.py")
NATIVE_SDK = ("Cargo.toml", "Cargo.lock", ".cargo/*", "crates/kuku/build.rs",
              "crates/kuku/src/event/store.rs", "crates/kuku/src/event/store/archive.rs",
              "crates/kuku/src/event/store/snapshot.rs", "crates/kuku/src/event/store/packing.rs",
              "crates/kuku/src/util/fs_sync*", "crates/kuku/src/util/private_directory*",
              "crates/kuku/src/tool/builtin/common/file_io.rs",
              "crates/kuku/src/tool/builtin/run_command/*", "crates/kuku/tests/event_store.rs")
NATIVE_TERMINAL = ("crates/kuku-tui/src/terminal*", "crates/kuku-client/src/local*",
                   "apps/kuku/*", "scripts/acceptance/desktop/*", ".github/workflows/release.yml")
INSTALL_HARNESS = (".github/workflows/ci.yml", ".github/workflows/ci-platform.yml",
                   "scripts/acceptance/run.py", "scripts/acceptance/interactive.py",
                   "scripts/acceptance/interactive_fixture.py")
SCRIPTS = ("scripts/acceptance/*", "scripts/install.*", "scripts/release_notes.py")
TOOLING = (*SCRIPTS, ".github/workflows/ci*.yml", ".github/workflows/release.yml")
NON_RUST = (*SCRIPTS, "apps/web/*", ".github/workflows/web-ci.yml", "docs/*", "scripts/docs-translate/*",
            ".github/workflows/docs-translate*.yml", ".github/ISSUE_TEMPLATE/*")
TEST_ONLY = ("crates/*/tests/*", "crates/*/tests.rs", "crates/*_tests.rs", "apps/web/*.test.ts", "apps/web/*.test.tsx")


def matches(paths, patterns):
    return any(fnmatchcase(path, pattern) for path in paths for pattern in patterns)


def rust_scope(paths):
    if paths is None:
        return "workspace"
    rust = [path for path in paths if not matches((path,), NON_RUST)
            and not ("/" not in path and path.endswith(".md"))]
    if not rust:
        return None
    for scope, packages in RUST_SCOPES.items():
        roots = tuple("apps/kuku/" if name == "kuku-app" else f"crates/{name}/" for name in packages)
        if all(path.startswith(roots) for path in rust):
            return scope
    return "workspace"


def cargo_args(scope):
    return (["--workspace"] if scope == "workspace" else
            [arg for package in RUST_SCOPES[scope] for arg in ("-p", package)])


def platform_paths(paths, platform):
    other = "macos" if platform == "windows" else "windows"
    return tuple(path for path in paths if other not in Path(path).stem.lower())


def job(platform, contract, installed="none", cases=(), browser=False, web=False):
    os, terminal = PLATFORMS[platform]
    return dict(os=os, terminal=terminal, contract=contract, installed=installed,
                cases=",".join(cases), browser=browser, web=web,
                artifact="browser-linux" if browser and contract == "none" else os)


def plan(event, draft=False, platform="all", paths=None):
    if event == "release":
        jobs = [job(name, "workspace") for name in PLATFORMS]
        return jobs, [entry["os"] for entry in jobs], False
    if event == "workflow_dispatch" and platform == "windows-desktop":
        return [job("windows", "none", "desktop")], [PLATFORMS["windows"][0]], False
    if event in ("schedule", "workflow_dispatch"):
        platforms = PLATFORMS if platform == "all" else (platform,)
        jobs = [job(name, "workspace", "full", browser=name == "linux", web=True)
                for name in platforms]
        return jobs, [entry["os"] for entry in jobs], platform == "all"
    scope = rust_scope(paths)
    tooling = ["ubuntu-latest"] if paths is None or matches(paths, TOOLING) else []
    web_checks = event == "pull_request" and matches(paths or (), WEB)
    if event != "pull_request" or draft:
        jobs = [job("linux", scope)] if scope else []
        return jobs, tooling, web_checks

    paths = paths or ()
    harness = matches(paths, INSTALL_HARNESS)
    product = [path for path in paths if not matches((path,), TEST_ONLY)]
    cases = dict.fromkeys(case for patterns, names in CASE_RULES if matches(product, patterns)
                          for case in names)
    if harness:
        cases.update(dict.fromkeys(("startup-info", "composer-actions", "delegated-json", "agent-cards")))
    jobs = []
    if scope or cases:
        jobs.append(job("linux", scope or "none", "selected" if cases else "none", cases=cases))
    if harness or matches(product, BROWSER):
        jobs.append(job("linux", "none", "selected", cases=("browser",), browser=True, web=True))
    for name in ("macos", "windows"):
        relevant = platform_paths(paths, name)
        sdk = harness or matches(relevant, NATIVE_SDK)
        terminal = harness or matches(relevant, NATIVE_TERMINAL)
        if sdk or terminal:
            jobs.append(job(name, "sdk" if sdk else "none", "smoke" if terminal else "none"))
        if harness or matches(relevant, ("scripts/acceptance/desktop/*",
                                         "scripts/acceptance/test_windows_desktop.py")):
            tooling.append(PLATFORMS[name][0])
    return jobs, tooling, web_checks


def changed_paths(base="HEAD^1", *, worktree=None):
    # Both sides of renames matter when code moves between packages.
    diff = ["git", "diff", "--name-only", "--no-renames", "-z"]
    if worktree is None:
        data = subprocess.check_output([*diff, base, "HEAD"])
    else:
        data = subprocess.check_output([*diff, "--merge-base", base, "--"], cwd=worktree)
        data += subprocess.check_output(["git", "ls-files", "-z", "--others", "--exclude-standard"], cwd=worktree)
    return tuple(path.decode("utf-8", "surrogateescape") for path in data.split(b"\0") if path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--event", required=True, choices=("pull_request", "push", "schedule", "workflow_dispatch", "release"))
    parser.add_argument("--draft", choices=("true", "false"), default="false")
    parser.add_argument("--before", help="previous push revision when present in this checkout")
    parser.add_argument("--platform", default="all", choices=("all", *PLATFORMS, "windows-desktop"))
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    draft = args.draft == "true"
    paths = changed_paths() if args.event == "pull_request" else None
    if args.event == "push" and args.before:
        # A shallow checkout may not contain the start of a multi-commit push.
        if subprocess.run(["git", "cat-file", "-e", args.before], stderr=subprocess.DEVNULL).returncode == 0:
            paths = changed_paths(args.before)
    jobs, tooling, web_checks = plan(args.event, draft, args.platform, paths)
    scope = next((entry["contract"] for entry in jobs if entry["contract"] in RUST_SCOPES), None)
    outputs = {"platform_jobs": [entry for entry in jobs if not entry["web"]],
               "web_jobs": [entry for entry in jobs if entry["web"]],
               "tooling": tooling, "web_checks": web_checks,
               "cargo_args": cargo_args(scope) if scope else []}
    with args.output.open("a", encoding="utf-8") as stream:
        for name, value in outputs.items():
            print(f"{name}={json.dumps(value, separators=(',', ':'))}", file=stream)
    print(json.dumps(outputs, indent=2))


if __name__ == "__main__":
    main()
