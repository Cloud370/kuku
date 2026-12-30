# Manage Memory

In an open conversation, click **Memory** or enter `/memory`. Use **Tab** to cycle through **Activity**, **Supplied to** and **On disk**. Use **↑/↓** to select a row and **PgUp/PgDn** to read its details. While browsing the panel, press **R** to reload it. If the Agent switches projects while the panel is open, reload and check the displayed workspace before editing notes or changing the mode.

## Check what was saved

1. Give a lasting instruction during ordinary work, for example “In this project, always include the median in benchmark reports.” A saved change shows its content and scope in the conversation when it happens.
2. Open **Activity** to inspect saved changes and suggestions. The details can include the Agent that supplied the evidence, its Session and Turn, the excerpt and the referenced file. A manual note may lack a recorded source.
3. Press **U** to undo a saved change, **A** to accept a suggestion or **D** to reject it. Review the effect and press **Enter** to confirm or **Esc** to go back. When a suggestion is marked **Suggestion expired**, press **D** to reject it or **R** to reload the current state.
4. In a new conversation in the same workspace, send a task and open **Supplied to** for the selected Agent. Press **V** to inspect the actual Markdown supplied. A stale entry can show its prior text in the details even when the model received only a reference to the file.

## Correct or forget a note

Press **N** to add a project note. In **On disk**, select a list item and press **E** to correct it or **F** to forget it. When adding or correcting, press **Enter** to preview the change. When the preview appears, use **PgUp/PgDn** to scroll if needed. Release **Enter** and press it again to confirm. If your terminal only reports key presses, follow the prompt and press **Tab** then **Enter** instead. If the notes fail to load, your draft stays open. Fix the read error and press **Ctrl+R** in the editor or **R** in the preview to reload the notes. For global notes, use `main`. An active Agent can also handle a clear request to correct or forget a specific note, subject to the project mode and tool permissions.

You can also edit the [Markdown files](../reference/file-layout.md) directly. Use a unique, single-line bullet for each item you want to manage from the terminal. Headings are optional. Local edits preserve unrelated text, including tables and quotations. See [what reaches an Agent](../how-it-works/memory.md#what-reaches-an-agent) for when changes enter its context.

## Control Agent writes

Press **M**, select **Auto-save**, **Suggest only** or **Agent writes off**, then press **Enter**. This stores the project policy across Agents and models. You can still manage notes yourself in every mode. Return to the composer and press **Tab** to review pending tool approvals. [Memory modes](../how-it-works/memory.md#how-notes-are-saved) · [Permissions](../how-it-works/permissions.md#memory)
