# Web Client

This page defines the target design for the browser client (currently a development preview and protocol fixture client). See [Interactive clients](interactive-clients.md) for the protocol and verification shared between terminal and browser. [Browser source](../../../apps/web) · [Host entry points](overview.md#host-entry-points-and-multi-window-boundaries)

## Positioning and reuse boundaries

The browser client focuses on **large-screen reading, evidence review, unified multi-Agent views, and shareable URLs**—not replicating terminal editing or building a metrics dashboard:

- **Positioning**: Provide an independently addressable work log per Session (supporting diffs, command facts, test reports, and an on-demand usage drawer) where multiple Agents share one ordered record instead of splitting into per-Agent channels or bubble streams.
- **Preserved protocol contracts**: HTTP/NDJSON commands and receipts, Session-level ordered observation stream and dedup cursors, local recovery of unconfirmed commands, same-origin embedded assets with local ticket / remote token auth, and cross-client protocol fixtures under `crates/kuku-server/tests/common/fixtures`.

## Interaction and multi-Agent model

- **Conversation grammar + progressive structure**: Bottom composer (`Enter` interjects, explicit action queues for the next Turn, drafts saved per Agent). Send target follows perspective (room keeps the previous target; entering an Agent lens binds that Agent automatically). Generate stable Session ID and command ID before first send. Show draft, unconfirmed send, queued input, and admitted input directly on the message itself, pinning queued items immediately above the composer. Show sticky section headers and a vertical spine as Turns accumulate; update duration and tokens only on Turn settlement with no per-second ticking.
- **Room and lens**:
  - **Room (default)**: Shows all Agent messages in commit order (byline marks sender and recipient), collapses consecutive single-Agent tool calls into compact work rows, and renders all pending questions and approvals inline where they occurred. Answering in any tab settles globally; other tabs sync and the participant strip updates pending counts live.
  - **Lens**: Picking an Agent from the top participant strip filters the same log (no extra subscription; switching participants never issues model requests), showing foreign messages as quoted context and the Agent's own work expanded; `Escape` returns to the room. Room and lenses keep separate scroll anchors, with "Jump to latest" anchored next to the composer rather than floating in a corner.
- **Peek on demand and usage drawer**: Arguments, structured results, diffs, retained outputs (paged by byte offset), and the Session usage drawer stay collapsed by default, opening in overlays without moving reading position. Missing usage displays as missing rather than estimated; cache hit rate counts only samples reporting both input and cache reads.
- **Addressable and responsive**: URL identifies workspace, Session, and optional Agent lens or entry; presentation preferences (theme, language, collapse) stay local only. Wide, medium, and narrow breakpoints share one component set with no separate Agent sidebar.

## Visuals, accessibility, and internationalization

- **Visuals and token layers**: Share dark and light cool blue-gray + teal accent palettes with the terminal across three CSS variable layers: Primitive → Semantic → Component (no hardcoded component colors), with unit tests enforcing contrast across both themes. Animate only streaming cursors and phase indicators, honoring `reduced-motion`.
- **Attention budget and non-goals**: Fixed reading priority (pending items > Agent replies > user messages > evidence > work and thinking > metadata) with no stacked emphasis (no accent color on pending items, no bold user messages, no cards for Turn headers). Side-by-side splits cap at two panes on wide screens and are never default; Team time-aligned swimlanes are explicitly out of scope.
- **Full keyboard and semantic announcements**: Room/lens navigation, decision panels, and drawers are keyboard reachable with no focus traps. Status and identity never rely on color alone; provide semantic landmarks and throttled live regions.
- **Internationalization**: Support English and Simplified Chinese in v1; extract strings at compile time and fail builds on missing keys. Map server errors by stable code to local copy (falling back to raw text on unknown codes). Never translate user/model text, Agent addresses, or code.

## Three-layer architecture and strongly typed projection

```text
SDK facts layer        CommandExecutionFacts, FileMutationFacts, TurnSummary, AgentSnapshot
Server projection      Strongly typed Session entries (Tagged Enum: event kind, producer, recipient, Turn stats)
Client view layer      Pure Reducer (state, frame) → state, rendered by viewport and local preferences
```

- **Ownership split**: Tool pairing/classification, diff summaries, Turn stats, retained output references, and recipients belong to server projection; collapsing, room compaction, lens filtering, scroll anchors, and responsive layout belong to client views (no shared rendering layer with the terminal).
- **Strongly typed contract**: Phase 0 replaces untyped wire JSON with Rust Tagged Enums (eliminating drifts like `reasoning_preview` vs. `thinking`), auto-generating browser TypeScript types and shared protocol fixtures so the browser keeps zero handwritten protocol types while the terminal consumes the same contract (covering producer Agent, speaker/recipient, thinking text, structured tool facts, Turn stats, and stable error codes).
- **State and rendering**: A pure Reducer drives a single ordered log (directly replayable from recorded streams in tests); request-response resources go through a cancellable query layer, and unconfirmed commands persist separately. Closed Markdown blocks cache and only re-parse the tail; long logs virtualize with stable measurement.
- **Assets and packaging**: Build outputs embed into the unified binary for same-origin delivery (source builds fall back when not embedded). Dev servers proxy API traffic to a designated local service; lockfiles reproduce builds within syntax-highlighting and font size budgets.

## Phased delivery and verification

| Phase | Scope and acceptance core |
|---|---|
| 0. Strong typed contract | Strongly typed server projection, auto-generated TS types and shared fixtures, terminal migrated in lockstep; replay multi-Agent recordings through the Reducer to verify bylines and lens ownership. |
| 1. Shell and reading | Layout, token and contrast tests, i18n, connection gate, sidebar, participant strip, room/lens, deep links, compact work rows, and paged Peek; cover wide/medium/narrow breakpoints and accessibility cases. |
| 2. Writing and decisions | Target selection and drafts, delivery timing, queue withdrawal, unconfirmed command recovery, inline questions/approvals, and interrupts; pass all cross-tab shared command recovery scenarios. |
| 3. Breadth | Model and thinking settings, Skills/path completions, Jobs, named values, service status, and Session search/delete; full keyboard reachability and recorded-stream replay checks. |
| 4. Review and usage | Server-aggregated read-only file-change review and on-demand usage drawer; closing restores focus and scroll position. |

Verification spans four layers: **protocol** (fixtures and recorded-stream replay assert Reducer state), **presentation** (recorded streams drive Storybook visual snapshots in both themes and three widths), **behavior** (real server runs shared command / cross-client recovery scenarios; see [Interactive client testing](interactive-clients.md#how-to-test-during-development)), and **embedded build acceptance** ([Installed client acceptance](../contributing/testing.md#installed-client-acceptance)).
