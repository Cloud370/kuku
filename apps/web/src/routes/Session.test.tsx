import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, expect, it, vi } from "vitest";
import type { Observation, PendingApproval } from "@/api/sessions";
import { useCommands } from "@/stores/commands";
import { Session } from "./Session";

vi.mock("@/components/layout/MainLayout", () => ({
  MainLayout: ({ children }: { children: ReactNode }) => children,
}));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  useCommands.setState({ pending: [], outcome: undefined });
});

it("follows a peer's script approval into a Job and replies to its exact owner", async () => {
  const target = { workspace: "/work", session: "s1", agent: "main" };
  const request = {
    id: "opaque-worker",
    conversation: "worker",
    tool: "write_file",
    risk: "write",
    summary: "Write report",
    workspace: "/work/reports",
  };
  let approvals: PendingApproval[] = [{ kind: "script", request, job_id: null, blocks_turn: true }];
  const commands: unknown[] = [];
  let emit!: (event: Observation) => void;
  vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    if (url.pathname.endsWith("/models")) return Response.json({ models: [] });
    if (url.pathname.endsWith("/snapshot"))
      return Response.json({
        cursor: 8,
        agents: [],
        agent: { address: "main", status: "idle", config: {}, permission: null },
        pending: [],
      });
    if (url.pathname.endsWith("/history")) return Response.json({ entries: [], next_before: null });
    if (url.pathname.endsWith("/permissions")) {
      expect(url.searchParams.get("workspace")).toBe(target.workspace);
      expect(url.searchParams.has("agent")).toBe(false);
      return Response.json({ ok: true, approvals });
    }
    if (url.pathname.endsWith("/observe"))
      return new Response(new ReadableStream<Uint8Array>({
        start(controller) {
          emit = (event) => {
            controller.enqueue(new TextEncoder().encode(`${JSON.stringify(event)}\n`));
          };
          init?.signal?.addEventListener("abort", () => { controller.close(); });
        },
      }));
    if (url.pathname.endsWith("/commands") && typeof init?.body === "string") {
      const body = JSON.parse(init.body) as { command_id: string; agent: string };
      commands.push(body);
      approvals = [];
      return Response.json({
        ok: true,
        receipt: { command_id: body.command_id, agent: body.agent, event_id: 11 },
      });
    }
    throw new Error(`Unexpected request ${path}`);
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter>
        <Session target={target} workspacePanel={null} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  expect(await screen.findByText("worker · write_file")).toBeTruthy();
  approvals = [{ kind: "script", request, job_id: "job-5", blocks_turn: true }];
  act(() => {
    emit({ type: "committed", id: 9, agent: "worker", kind: "tool.result" });
  });
  expect(await screen.findByText(/Job job-5 · Turn waiting/)).toBeTruthy();
  approvals = [{ kind: "script", request, job_id: "job-5", blocks_turn: false }];
  act(() => {
    emit({
      type: "committed", id: 10, agent: "worker", kind: "runtime.operation",
      operation: "inputs_accepted", state_changed: true,
    });
  });
  expect(await screen.findByText(/Job job-5 · Background/)).toBeTruthy();
  fireEvent.click(screen.getByText("Allow Once"));
  await waitFor(() => { expect(screen.queryByText("Allow Once")).toBeNull(); });
  expect(commands).toEqual([expect.objectContaining({
    agent: "worker", type: "reply_permission", request_id: request.id, allow: true,
  })]);
});
