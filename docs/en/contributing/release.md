# Release

This page documents the current release process for the kuku repository.

## Prerequisites

The releasing account must have permission to push release tags.

## Versioning

Releases follow SemVer with a `v` prefix on Git tags:

```text
v0.MINOR.PATCH
```

- Feature release: increment `MINOR` and reset `PATCH` to `0`
- Bug-fix release: increment `PATCH`
- While in `0.x`, `MINOR` releases may still include breaking changes

## Prereleases

When a feature set is not yet stable, use `-alpha.N` as a developer-facing prerelease suffix. CI treats any tag carrying a SemVer prerelease suffix as a prerelease.

Example progression:

```text
0.2.0-alpha.3 -> 0.2.0
```

## Release steps

1. Decide the release version and exact candidate commit, and prepare the [release notes](#release-notes).
2. For a dry run, manually trigger the Release workflow on the candidate ref with `tag` left empty and `preview-version` set to the target version to check binary version and update manifests; download the release archives and `release-metadata` artifact to inspect each item.
3. Create an annotated `v<version>` tag on the candidate commit and push it. The unified binary reads its release version directly from the tag.
4. Once the workflow succeeds, inspect the GitHub Release to verify archives, checksums, update manifests, and prerelease status.

The Release workflow runs full-workspace contract tests and packaging in parallel on Linux, macOS, and Windows, runs installed client acceptance directly against the built artifacts, and verifies the Linux ARM64 archive on a native Linux ARM64 runner. Public release happens only after all checks above pass on the same commit; dry-run outputs remain in workflow artifacts only.

## Release notes

Prepare user-facing Chinese release notes under a `## [VERSION]` or `## [VERSION] - YYYY-MM-DD` heading in `CHANGELOG.md`. The Release workflow (`.github/workflows/release.yml`) extracts that section body and appends generated contributor acknowledgments, an expandable PR list, and a full source diff link since the previous published ancestor on the same update channel (the workflow itself does not insert install commands).

If you want copy-pasteable one-line install commands as the final section of the GitHub Release body (right above the download list), add them manually at the end of the generated content in the draft or after publishing, or update the workflow template accordingly.

Contributors or Agents can synthesize notes from merged PRs, source code, and acceptance evidence between the previous published release and the candidate commit, grouping new features, UX improvements, bug fixes, and upgrade notes as applicable. Focus on what users can do and include only measured numbers backed by acceptance evidence from this candidate; the generated PR list is placed in the expandable block automatically.

> Write user-facing Chinese release notes for `<version>`. Compare all merged PRs, source changes, and acceptance evidence from the previous release to `<candidate SHA>`, explain clearly what users can do, organize actual changes into new features, experience improvements, bug fixes, and upgrade notes, and write the summary under the matching version in `CHANGELOG.md`. Cite only measured numbers backed by acceptance evidence from this candidate; PR details are collected into the expandable list by the release workflow.

To preview notes only, trigger the Release workflow with `tag` empty, `preview-version` set, and `notes-only` enabled, then download the `release-notes` artifact.

## Build paths

- `make build`: Builds the standard local Linux release target.
- `make release-linux`: Builds the portable x86-64 musl release artifact.

Linux releases ship static musl archives for both x86-64 and ARM64. CI builds both architectures and verifies the ARM64 archive on a native Linux ARM64 runner. Use the host target for daily development; cross-compile `aarch64-unknown-linux-musl` locally when device builds are needed.

The release profile uses `opt-level = 2` (balancing runtime speed), strip, Thin LTO, `codegen-units = 4`, and `panic = "abort"`. Compare binary sizes only with matching target, features, and source revision; dev/test executables keep debug info and are not release artifacts.

Release archives include the terminal client, server API, built-in `kuku-docs` Skill carrying docs from the release commit, and both project license files. Run `interactive --archive` on the matching platform to verify the installed binary outside the source tree (see [Installed client acceptance](testing.md#installed-client-acceptance)).

## Update channels

Install scripts default to the stable update manifest. To install a prerelease, pass that version's `latest.json` URL via `--source` (Shell script) or `-Source` (PowerShell script). Saving `update.channel` in kuku config does not change the install script's download source.

## When to move to 1.0

Move to `1.0` when the public API is stable, external users depend on it in production, and breaking changes should become rare.
