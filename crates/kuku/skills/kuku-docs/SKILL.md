---
name: kuku-docs
description: Explain how to use this version of kuku, including setup, Sessions, context limits, Skills, tools, the CLI, and the Rust SDK.
---

Identify the running kuku version if known. Use the directory given in the Skill's location marker as the base for its local files.

The documentation for this version is under references/docs. For a specific question, read the relevant page by its real path, or search the language directory if the page is unknown. For a broad question, start with references/docs/en/index.md or references/docs/zh/index.md, then read only the relevant sections. Batch independent reads when their paths are known. Cite the page and section.

For context questions, read the context command in the CLI reference. The default input limit keeps ordinary requests bounded and makes room for the reply. Kuku can compact older history while preserving the current task. A larger limit is useful when the user explicitly wants more material kept together. Inspect the exact Session or Agent with the managed CLI's context command before changing its limit. Use the Session's workspace in `--workspace`, which may differ from the Agent's working directory. If needed, use `list --all --json` to resolve a known Session ID to its workspace. Report the effective limit for its current route.
