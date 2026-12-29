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
UI_LAB = "ui-lab"
RUST_SCOPES = {"terminal": TERMINAL, "hosts": (*TERMINAL, "kuku-client", "kuku-server"), "workspace": ()}

# Exercise the process boundary that changed. The full suite owns variants of each flow.
CASE_RULES = (
    (("scripts/acceptance/fixtures/aimock.mjs", "scripts/acceptance/package*.json"),
     ("statusline", "reading-activities")),
    (("crates/kuku/src/session/runtime/delegat*", "crates/kuku/src/session/runtime/driver.rs",
      "crates/kuku/src/query/runtime_tools/agents.rs", "crates/kuku/src/query/runtime_tools.rs",
      "crates/kuku/prompts/blocks/delegation.md", "scripts/acceptance/interactive_script.py"),
     ("delegated-json", "agent-cards")),
    (("crates/kuku-tui/src/transcript/agent*", "crates/kuku-tui/src/app/agents.rs"), ("agent-cards",)),
    (("crates/kuku/src/skill/*", "crates/kuku/skills/*", "crates/kuku/build/docs.rs"), ("skill-real-path",)),
    (("crates/kuku/src/permission/*", "crates/kuku/src/query/run_js*",
      "crates/kuku/src/session/runtime/controls.rs", "crates/kuku/src/session/runtime/observe.rs",
      "crates/kuku/src/session/runtime/script_permissions.rs",
      "crates/kuku-tui/src/*permission*", "scripts/acceptance/interactive_permissions.py"), ("permissions",)),
    (("crates/kuku-tui/src/terminal*", "apps/kuku/src/*", "crates/kuku-client/src/local*",
      "scripts/acceptance/interactive_fixture.py"), ("startup-info", "paste")),
    (("crates/kuku-tui/src/interaction*", "crates/kuku-tui/src/keys.rs", "crates/kuku-tui/src/editor.rs",
      "scripts/acceptance/interactive_composer.py"), ("composer-actions", "keyboard-queue")),
    (("crates/kuku-tui/src/clipboard.rs",), ("paste",)),
    (("crates/kuku-tui/src/app/agent_setup.rs",), ("agent-setup",)),
    (("crates/kuku-tui/src/statusline*",), ("statusline",)),
    (("crates/kuku-tui/src/setup*", "crates/kuku/src/config*", "scripts/acceptance/interactive_model_recovery.py"),
     ("first-run",)),
    (("crates/kuku-tui/src/*model*", "crates/kuku-server/src/routes/models.rs",
      "crates/kuku-server/src/service/model_default.rs"), ("model-search",)),
    (("crates/kuku-cli/src/*", "crates/kuku-client/src/http*", "scripts/acceptance/interactive_script.py"),
     ("remote-and-script",)),
    (("crates/kuku-cli/src/commands/run*",), ("delegated-json",)),
    (("crates/kuku-tui/src/ui*", "crates/kuku-tui/src/markup*", "crates/kuku-tui/src/transcript*",
      "crates/kuku-tui/src/theme*", "crates/kuku-tui/src/text.rs"), ("reading-activities",)),
    (("crates/kuku-tui/src/recording.rs", "crates/kuku-tui/src/recording/*", "locales/*/tui/lab.ftl"), (UI_LAB,)),
    (("scripts/acceptance/interactive_rendering.py",), ("rendering", UI_LAB)),
    (("crates/kuku-tui/src/jobs*", "crates/kuku-tui/src/app/background_jobs.rs",
      "crates/kuku-tui/src/transcript/job.rs", "crates/kuku/src/session/runtime/jobs*",
      "crates/kuku/src/query/job_slots.rs", "crates/kuku-server/src/routes/jobs.rs",
      "scripts/acceptance/interactive_lifecycle.py"), ("background-job",)),
    (("crates/kuku-tui/src/app.rs", "crates/kuku-tui/src/app/delivery.rs",
      "crates/kuku-server/src/routes/commands.rs", "crates/kuku-server/src/run_manager/commands.rs",
      "crates/kuku-client/src/http*", "crates/kuku/src/session/runtime/driver.rs",
      "crates/kuku/src/session/runtime/controls*", "crates/kuku/src/session/runtime/receipts.rs",
      "crates/kuku/src/session/runtime/recovery.rs", "crates/kuku/src/session/runtime/record*"),
     ("interrupt", "send-status")),
    (("crates/kuku/src/event/store*", "crates/kuku/src/context/revert*",
      "crates/kuku/src/session/runtime/history.rs", "crates/kuku-server/src/routes/events.rs",
      "crates/kuku-server/src/routes/rewind*", "crates/kuku-tui/src/*rewind*",
      "scripts/acceptance/interactive_history.py"), ("edit-message", "rewind-files")),
)
WEB = ("apps/web/*", ".github/workflows/web-ci.yml",
       "crates/kuku-server/tests/common/fixtures/interactive-protocol.json")
BROWSER = (*WEB, "apps/kuku/src/*", "apps/kuku/Cargo.toml", "crates/kuku-server/src/routes/*",
           "crates/kuku-server/src/service/access.rs", "crates/kuku-server/src/service/mod.rs",
           "crates/kuku-server/src/wire*", "scripts/acceptance/interactive_browser.py")
SHARED_SDK = ("Cargo.toml", "Cargo.lock", ".cargo/*", "crates/kuku/Cargo.toml", "crates/kuku/build.rs",
              "crates/kuku/src/util/process_tree.rs")
TERMINAL_BACKEND = ("crates/kuku-tui/Cargo.toml", "crates/kuku-tui/src/terminal*", "apps/kuku/Cargo.toml")
NATIVE_SDK = {
    "windows": (*SHARED_SDK, "crates/kuku/src/event/store.rs", "crates/kuku/src/event/store/archive.rs",
                "crates/kuku/src/event/store/snapshot.rs", "crates/kuku/src/event/store/packing.rs",
                "crates/kuku/src/util/fs_sync*", "crates/kuku/src/util/private_directory*",
                "crates/kuku/src/tool/builtin/common/file_io.rs",
                "crates/kuku/src/tool/builtin/run_command*", "crates/kuku/tests/event_store.rs"),
    "macos": (*SHARED_SDK, "crates/kuku/src/util/bound_directory.rs", "crates/kuku/src/*macos*"),
}
NATIVE_TERMINAL = {
    "windows": (*TERMINAL_BACKEND, "crates/kuku-client/src/local*", "apps/kuku/*",
                "crates/kuku-tui/build.rs", "crates/kuku-tui/src/setup/config/credential.rs",
                "scripts/acceptance/desktop/*windows*", ".github/workflows/release.yml"),
    "macos": (*TERMINAL_BACKEND, "crates/kuku-tui/src/*macos*", "crates/kuku-client/src/*macos*"),
}
HARNESS = (".github/workflows/ci.yml", ".github/workflows/ci-platform.yml",
           "scripts/acceptance/run.py", "scripts/acceptance/interactive.py")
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
    if scope == "sdk":
        return ["-p", "kuku", "-p", "kuku-app"]
    return (["--workspace"] if scope == "workspace" else
            [arg for package in RUST_SCOPES[scope] for arg in ("-p", package)])


def platform_paths(paths, platform):
    other = "macos" if platform == "windows" else "windows"
    return tuple(path for path in paths if other not in Path(path).stem.lower())


def job(platform, contract, installed="none", cases=(), browser=False, web=False):
    os, terminal = PLATFORMS[platform]
    return dict(os=os, terminal=terminal, contract=contract, installed=installed,
                cases=",".join(cases), browser=browser, web=web)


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
    product = [path for path in paths if not matches((path,), TEST_ONLY)]
    cases = dict.fromkeys(case for patterns, names in CASE_RULES if matches(product, patterns)
                          for case in names)
    browser = matches(product, BROWSER)
    if browser:
        cases["browser"] = None
    if not cases and matches(paths, HARNESS):
        cases["startup-info"] = None
    jobs = []
    if scope or cases:
        jobs.append(job("linux", scope or "none", "selected" if cases else "none",
                        cases=cases, browser=browser, web=browser))
    for name in ("macos", "windows"):
        relevant = platform_paths(paths, name)
        sdk = matches(relevant, NATIVE_SDK[name])
        terminal = matches(relevant, NATIVE_TERMINAL[name])
        if sdk or terminal:
            jobs.append(job(name, "sdk" if sdk else "none", "selected" if terminal else "none",
                            cases=("startup-info", "paste") if terminal else ()))
    if matches(paths, ("scripts/acceptance/desktop/*windows*", "scripts/acceptance/test_windows_desktop.py")):
        tooling.append(PLATFORMS["windows"][0])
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
