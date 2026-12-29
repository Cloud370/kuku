import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, expect, it, vi } from "vitest";
import type { QuestionRequest } from "@/api/sessions";
import { CommandRecovery } from "@/components/CommandRecovery";
import { useCommands } from "@/stores/commands";
import { answerKey, useDrafts } from "@/stores/drafts";
import { PendingQuestion } from "./PendingQuestion";

const target = { workspace: "/tmp/example", session: "s1", agent: "worker" };
const question: QuestionRequest = {
  id: "first",
  agent: "worker",
  turn: 5,
  tool_call_id: "ask",
  text: "Time zone?",
  options: ["Local", "UTC"],
  required: true,
};
const intent = {
  ...target,
  commandId: "one",
  command: { type: "reply_question", request_id: question.id, text: "GMT" },
} as const;

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  useCommands.setState({ pending: [], outcome: undefined });
  useDrafts.setState({ answers: {} });
});

it("keeps drafts separate and read-only after another client answers without stealing focus", () => {
  const onAnswer = vi.fn();
  const props = { target, request: question, disabled: false, onAnswer };
  const { rerender } = render(<input aria-label="Message" defaultValue="keep" />);
  const message = screen.getByLabelText("Message");
  message.focus();
  rerender(
    <>
      <input aria-label="Message" defaultValue="keep" />
      <PendingQuestion {...props} />
    </>,
  );
  expect(document.activeElement).toBe(message);
  expect(screen.getByText(/Answer required before the task can finish/)).toBeTruthy();
  const input = screen.getByLabelText("Answer worker · Time zone?");
  fireEvent.change(input, { target: { value: "GMT" } });
  rerender(<PendingQuestion {...props} request={{ ...question, id: "second" }} />);
  expect(screen.queryByDisplayValue("GMT")).toBeNull();
  rerender(<PendingQuestion {...props} disabled />);
  fireEvent.click(screen.getByText("Local (recommended)"));
  fireEvent.click(screen.getByText("Send answer"));
  rerender(<PendingQuestion {...props} closed />);
  const draft = screen.getByDisplayValue<HTMLTextAreaElement>("GMT");
  expect(draft.readOnly).toBe(true);
  if (!draft.form) throw new Error("Missing draft form");
  fireEvent.submit(draft.form);
  expect(screen.queryByText("Send answer")).toBeNull();
  expect(screen.queryByText("Local (recommended)")).toBeNull();
  expect(onAnswer).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("Discard draft"));
  expect(useDrafts.getState().answers).toEqual({});
});

it("submits the selected option or a custom answer only on explicit action", () => {
  const onAnswer = vi.fn();
  render(
    <PendingQuestion
      target={target}
      request={{ ...question, required: false }}
      disabled={false}
      onAnswer={onAnswer}
    />,
  );
  expect(screen.getByText(/Optional · you can answer after the task finishes/)).toBeTruthy();
  expect(onAnswer).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("Local (recommended)"));
  expect(onAnswer).toHaveBeenCalledWith("Local");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "GMT" } });
  expect(onAnswer).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByText("Send answer"));
  expect(onAnswer).toHaveBeenLastCalledWith("GMT");
});

it("clears only the submitted draft after a receipt and keeps a losing client's answer", async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ code: "reply_not_pending" }, { status: 409 }))
    .mockResolvedValueOnce(
      Response.json({
        ok: true,
        receipt: { command_id: "two", event_id: 4, agent: target.agent },
      }),
    );
  vi.stubGlobal("fetch", fetch);
  const { editAnswer } = useDrafts.getState();
  const { submit } = useCommands.getState();
  editAnswer(target, question, "GMT");
  editAnswer(target, { ...question, id: "other" }, "keep");
  await expect(submit(intent)).rejects.toMatchObject({ code: "reply_not_pending" });
  expect(useCommands.getState().pending).toEqual([]);
  expect(useDrafts.getState().answers[answerKey(target, question.id)]?.text).toBe("GMT");
  await submit({ ...intent, commandId: "two" });
  expect(useDrafts.getState().answers[answerKey(target, question.id)]).toBeUndefined();
  expect(useDrafts.getState().answers[answerKey(target, "other")]?.text).toBe("keep");
});

it("reports a stale resend and keeps the draft when another client answered first", async () => {
  const fetch = vi.fn().mockResolvedValue(
    Response.json({ code: "reply_not_pending", message: "Already answered" }, { status: 409 }),
  );
  vi.stubGlobal("fetch", fetch);
  useDrafts.getState().editAnswer(target, question, "GMT");
  useCommands.setState({ pending: [{ intent, status: "missing" }] });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter>
        <CommandRecovery />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  fireEvent.click(screen.getByText("Resend original"));
  expect((await screen.findByRole("alert")).textContent).toContain("Already answered");
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(useCommands.getState().pending).toEqual([]);
  expect(useDrafts.getState().answers[answerKey(target, question.id)]?.text).toBe("GMT");
  fireEvent.click(screen.getByText("Dismiss"));
  expect(screen.queryByRole("alert")).toBeNull();
});
