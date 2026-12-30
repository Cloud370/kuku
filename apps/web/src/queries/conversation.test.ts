import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Entry, Observation, PendingApproval, Snapshot, Target } from "@/api/sessions";
import { useConversation } from "./conversation";

const target: Target = { workspace: "/workspace", session: "s1", agent: "main" };
const reviewer = { ...target, agent: "reviewer" };
const encoder = new TextEncoder();
const approval: PendingApproval = {
  kind: "script",
  request: {
    id: "opaque-reviewer",
    conversation: "reviewer",
    tool: "write_file",
    risk: "write",
    summary: "Write report",
  },
  job_id: "job-1",
  blocks_turn: false,
};

function snapshot(selected: Target, cursor: number): Snapshot {
  return {
    ok: true,
    workspace: selected.workspace,
    session_id: selected.session,
    cursor,
    agent: {
      address: selected.agent,
      creation_event_id: 1,
      status: "running",
      config: {},
      turn: 1,
      last_error: null,
      permission: null,
      questions: [],
      usage: { input_tokens: null, output_tokens: null },
    },
    agents: [
      { address: selected.agent, creation_event_id: 1, status: "running", turn: 1, execution_id: 5, pending_inputs: 0, pending_delegations: {}, waiting_for_delegation: null, questions: [] },
    ],
    pending: [],
    selection: null,
  };
}

function message(id: number, agent: string, text: string): Entry {
  return { id, agent, turn: 1, type: "assistant", text };
}

function committed(entry: Entry): Observation {
  return { type: "committed", id: entry.id, agent: entry.agent, kind: "model.response", entry };
}

function observations(frames: Observation[], signal?: AbortSignal | null) {
  return new Response(
    new ReadableStream<Uint8Array>({
      start(controller) {
        for (const frame of frames)
          controller.enqueue(encoder.encode(`${JSON.stringify(frame)}\n`));
        if (signal)
          signal.addEventListener(
            "abort",
            () => {
              controller.close();
            },
            { once: true },
          );
        else controller.close();
      },
    }),
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("observation lifetime", () => {
  it("starts at the snapshot boundary, reconnects after the last global cursor, and pages backward", async () => {
    const after: string[] = [];
    const before: string[] = [];
    let approvalReads = 0;
    const first = committed(message(9, "main", "New committed text"));
    const other = committed(message(10, "reviewer", "Another agent"));
    const next = committed(message(11, "main", "After reconnect"));
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith("/permissions"))
        return Promise.resolve(Response.json({ ok: true, approvals: ++approvalReads === 1 ? [] : [approval] }));
      if (url.pathname.endsWith("/snapshot"))
        return Promise.resolve(Response.json(snapshot(target, 8)));
      if (url.pathname.endsWith("/history")) {
        const cursor = url.searchParams.get("before");
        before.push(cursor ?? "");
        return Promise.resolve(
          Response.json(
            cursor === "9"
              ? { ok: true, entries: [message(7, "main", "Initial history")], next_before: 7 }
              : { ok: true, entries: [message(3, "main", "Earlier history")], next_before: null },
          ),
        );
      }
      const cursor = url.searchParams.get("after");
      after.push(cursor ?? "");
      return Promise.resolve(
        cursor === "8"
          ? observations([first, first, other])
          : observations([first, next], init?.signal),
      );
    });
    vi.stubGlobal("fetch", fetchMock);
    const { result, unmount } = renderHook(() => useConversation(target));
    try {
      await waitFor(() => {
        expect(result.current.view.entries.map(({ id }) => id)).toEqual([7, 9, 11]);
      });
      expect(after).toEqual(["8", "10"]);
      await waitFor(() => { expect(result.current.view.approvals).toEqual([approval]); });
      const preserveScroll = vi.fn();
      result.current.loadOlder(preserveScroll);
      await waitFor(() => {
        expect(result.current.view.entries.map(({ id }) => id)).toEqual([3, 7, 9, 11]);
      });
      expect(before).toEqual(["9", "7"]);
      expect(preserveScroll).toHaveBeenCalledOnce();
    } finally {
      unmount();
    }
  });

  it("discards a stale approval read after another client answers a peer's script", async () => {
    let finish!: (response: Response) => void;
    const stale = new Promise<Response>((resolve) => { finish = resolve; });
    let reads = 0;
    vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith("/permissions"))
        return ++reads === 1 ? stale : Response.json({ ok: true, approvals: [] });
      if (url.pathname.endsWith("/snapshot")) return Response.json(snapshot(target, 8));
      if (url.pathname.endsWith("/history")) return Response.json({ entries: [], next_before: null });
      return observations([
        { type: "committed", id: 9, agent: reviewer.agent, kind: "runtime.operation",
          operation: "script_permission_replied", state_changed: true },
        committed(message(10, "main", "After the decision")),
      ], init?.signal);
    });
    const seen: string[] = [];
    const { result, unmount } = renderHook(() => {
      const { view } = useConversation(target);
      seen.push(...view.approvals.map(({ request }) => request.id));
      return view;
    });
    try {
      await waitFor(() => { expect(result.current.entries.at(-1)?.id).toBe(10); });
      await act(async () => {
        finish(Response.json({ ok: true, approvals: [approval] }));
        await stale;
      });
      await waitFor(() => { expect(reads).toBe(2); });
      expect(seen).toEqual([]);
    } finally {
      unmount();
    }
  });

  it.each(["message_rewind", "history_jump"])(
    "reloads the selected branch on replayed %s and discards an earlier page still in flight",
    async (operation) => {
      const after: number[] = [];
      const before: number[] = [];
      let cursor = 8;
      let disconnect!: () => void;
      let finishOlder!: (page: Response) => void;
      const olderPage = new Promise<Response>((resolve) => {
        finishOlder = resolve;
      });
      let olderSignal: AbortSignal | null | undefined;
      const change = (id: number, agent: string): Observation => ({
        type: "committed",
        id,
        agent,
        kind: "runtime.operation",
        operation,
        state_changed: true,
      });
      vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
        const url = new URL(path, location.origin);
        if (url.pathname.endsWith("/permissions")) return Response.json({ ok: true, approvals: [] });
        if (url.pathname.endsWith("/snapshot")) return Response.json(snapshot(target, cursor));
        if (url.pathname.endsWith("/history")) {
          const boundary = Number(url.searchParams.get("before"));
          before.push(boundary);
          if (boundary === 7) {
            olderSignal = init?.signal;
            return olderPage;
          }
          return Response.json(
            boundary === 9
              ? { ok: true, entries: [message(7, "main", "Hidden branch")], next_before: 7 }
              : { ok: true, entries: [message(12, "main", "Replacement")], next_before: null },
          );
        }
        const since = Number(url.searchParams.get("after"));
        after.push(since);
        if (since === 8) {
          return new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                disconnect = () => {
                  controller.close();
                };
                for (const frame of [change(9, "reviewer"), committed(message(10, "main", "Old"))])
                  controller.enqueue(encoder.encode(`${JSON.stringify(frame)}\n`));
              },
            }),
          );
        }
        return observations(
          since === 10
            ? [change(11, "main")]
            : [committed(message(14, "main", "New branch reply"))],
          init?.signal,
        );
      });
      const { result, unmount } = renderHook(() => useConversation(target));
      const ids = () => result.current.view.entries.map(({ id }) => id);
      try {
        await waitFor(() => {
          expect(ids()).toEqual([7, 10]);
        });
        const preserveScroll = vi.fn();
        act(() => {
          result.current.loadOlder(preserveScroll);
        });
        expect(olderSignal?.aborted).toBe(false);
        cursor = 13;
        disconnect();
        await waitFor(() => {
          expect(ids()).toEqual([12, 14]);
        });
        expect(olderSignal?.aborted).toBe(true);
        await act(async () => {
          finishOlder(
            Response.json({ ok: true, entries: [message(3, "main", "Late")], next_before: 3 }),
          );
          await olderPage;
        });
        expect(ids()).toEqual([12, 14]);
        expect(result.current.view.before).toBeNull();
        expect(preserveScroll).not.toHaveBeenCalled();
        expect(after).toEqual([8, 10, 13]);
        expect(before).toEqual([9, 7, 14]);
      } finally {
        unmount();
      }
    },
  );

  it("aborts the old Agent subscription and ignores a frame that arrives after it was aborted", async () => {
    let oldController: ReadableStreamDefaultController<Uint8Array> | undefined;
    let oldSignal: AbortSignal | null | undefined;
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith("/permissions"))
        return Promise.resolve(Response.json({ ok: true, approvals: [] }));
      const selected = url.searchParams.get("agent") === reviewer.agent ? reviewer : target;
      if (url.pathname.endsWith("/snapshot"))
        return Promise.resolve(Response.json(snapshot(selected, 8)));
      if (url.pathname.endsWith("/history")) {
        return Promise.resolve(
          Response.json({
            ok: true,
            entries: [message(7, selected.agent, selected.agent)],
            next_before: null,
          }),
        );
      }
      if (selected.agent === target.agent) {
        oldSignal = init?.signal;
        return Promise.resolve(
          new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                oldController = controller;
              },
            }),
          ),
        );
      }
      return Promise.resolve(
        observations([committed(message(9, selected.agent, "Reviewer response"))], init?.signal),
      );
    });
    vi.stubGlobal("fetch", fetchMock);
    const { result, rerender, unmount } = renderHook(({ selected }) => useConversation(selected), {
      initialProps: { selected: target },
    });
    try {
      await waitFor(() => {
        expect(oldSignal?.aborted).toBe(false);
      });
      rerender({ selected: reviewer });
      expect(oldSignal?.aborted).toBe(true);
      const lateFrame = committed(message(12, target.agent, "Late main response"));
      oldController?.enqueue(encoder.encode(`${JSON.stringify(lateFrame)}\n`));
      await waitFor(() => {
        expect(result.current.view.entries.map(({ agent, id }) => [agent, id])).toEqual([
          ["reviewer", 7],
          ["reviewer", 9],
        ]);
      });
    } finally {
      unmount();
    }
  });
});
