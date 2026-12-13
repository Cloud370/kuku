# Manage Memory

In an open conversation, press **F4** or enter `/memory`. Use **Tab** to switch between **Activity** and **Supplied to** for the selected Agent. Use **↑/↓** to select a row and **PgUp/PgDn** to read the details.

## Check what was saved

1. Give a lasting instruction during ordinary work, for example “In this project, always include the median in benchmark reports.” Let the Turn finish. Background review may continue after the reply.
2. Open **Activity**. Check the scope and the proposed or saved change. When available, the source shows the original Agent, Session, Turn, event, excerpt, model and referenced file. A manual note may lack a recorded source.
3. Press **U** to undo a saved change, **A** to accept a suggestion or **D** to reject it. Review the effect and press **Enter** to confirm or **Esc** to go back. If a review failed or was interrupted, check the file first. **R** retries that file change. If the notes changed in the meantime, review the suggestion again. Only a failed review that produced no edit needs another model request.
4. In a new conversation in the same workspace, send a task and open **Supplied to**. Press **V** to inspect the actual Markdown supplied. A stale entry can show its prior text in the details even when the model received only a reference to the file.

## Correct or forget a note

Press **N** to add a project note. In **Supplied to**, select a list item and press **E** to correct it or **F** to forget it. Review the change before confirming. For global notes, use `main`. If the file has changed or the target is ambiguous, check the current [Markdown file](../reference/file-layout.md) before trying again.

You can also edit the Markdown directly. Use a unique, single-line bullet for each item you want to manage from the terminal. Headings are optional. Local edits preserve unrelated text, including tables and quotations. Undo affects later context and leaves previously sent requests and Session records intact.

## Control learning

Press **M**, select **Auto-save**, **Suggest only** or **Learning off**, then press **Enter**. This stores the project policy across Agents and models. Selecting Auto-save or Suggest only also opts this Session into learning. Other command-line Sessions that never opted in remain disabled. See [How Memory works](../how-it-works/memory.md) for the provider and privacy implications.
