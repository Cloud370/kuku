# Manage Memory

Memory carries lasting preferences and project findings across Sessions. In an open conversation, click **Memory** or enter `/memory` to open the panel, inspect what the Agent saved and what it actually received on the next request, and correct, forget, or change the write policy.

| Shortcut | Action |
|---|---|
| `Tab` | Cycle between **Activity**, **Supplied to `<agent>`**, and **On disk** |
| `↑` / `↓` | Select a row in the list |
| `PgUp` / `PgDn` | Scroll the details pane on the right |
| `R` | Reload panel data |

> **Note:** If the Agent switches workspaces while the panel is open, press `R` to reload and verify the displayed project path before editing notes or changing the write mode.

## Check what was saved

1. **Give a lasting instruction during ordinary work.** “Include the median in the next few reports” applies to this conversation. To carry the rule forward, say “Remember to include the median in benchmark reports in every new conversation for this project.” Once saved, the transcript shows the text and scope.
2. **Inspect the source in Activity:** Open **Activity** to review saved changes and pending suggestions. Details list the supplying Agent, Session and Turn, source excerpt, and referenced file (manual notes may have no recorded source).
3. **Review or undo:** In **Activity**, press `U` to undo a saved change, `A` to accept a suggestion, or `D` to reject it; check the impact and press `Enter` to confirm, or `Esc` to go back. If an entry shows **Suggestion expired**, press `D` to reject it or `R` to reload the current state.
4. **Verify what was supplied:** Open a new conversation in the same workspace, send a task, switch to **Supplied to `<agent>`** for that Agent, and press `V` to view the exact Markdown supplied to the model. A stale entry may still show its old text in the details pane even when the model received only a file path reference.

## Correct or forget a note

### In the panel

- **Add a project note:** Press `N`.
- **Correct or forget an existing entry:** Switch to **On disk**, select the item, and press `E` to correct or `F` to forget.
- **Preview and confirm:** When adding or correcting, press `Enter` to preview the change (scroll with `PgUp` / `PgDn`), release `Enter`, and press it again to confirm.
- **Global notes or Agent edits:** Select `main` to edit global notes. You can also ask an active Agent to correct or forget a specific note directly (subject to project write policy and tool permissions).

> **Note:**
> - **Terminal key compatibility:** If your terminal reports only key-press events, follow the prompt and press `Tab` then `Enter` to confirm.
> - **Recovering from load errors:** Your draft stays intact if loading notes fails; once the read error is resolved, press `Ctrl+R` in the editor or `R` in the preview to reload.

### Edit the Markdown files directly

You can also edit the [Markdown files](../reference/file-layout.md) directly on disk. To keep entries individually manageable from the terminal panel, write each item as a unique, single-line unordered bullet (headings are optional). Local edits preserve unrelated text such as tables and blockquotes. See [Memory](../how-it-works/memory.md#scope-source-verification-and-limits) for when changes take effect.

## Control Agent writes

Press `M` in the panel, choose one of the project-level policies below, and press `Enter` to confirm (persisted across Agents and models):

- **Auto-save:** Agents can write directly to long-term memory.
- **Suggest only:** Agents submit suggestions for you to accept or reject manually.
- **Agent writes off:** Disables Agent writes and suggestions.

You can add, edit, or delete notes manually in every mode. If a tool approval is pending, return to the composer and press `Tab` to review it. [Memory modes](../how-it-works/memory.md#how-notes-are-saved) · [Permissions](../how-it-works/permissions.md#memory)
