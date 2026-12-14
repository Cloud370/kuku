import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { QuestionRequest } from "@/api/sessions";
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
  if_unanswered: "use_first",
  deadline_ms: Date.now() + 30_000,
  extended: false,
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useDrafts.setState({ answers: {} });
});

it("keeps each draft through remount and expiration without focusing or sending", () => {
  const onAnswer = vi.fn();
  const onExtend = vi.fn();
  const props = { target, request: question, disabled: false, onAnswer, onExtend };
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
  const input = screen.getByLabelText("Answer worker · Time zone?");
  fireEvent.change(input, { target: { value: "G" } });
  fireEvent.change(input, { target: { value: "GMT" } });
  expect(onExtend).toHaveBeenCalledTimes(1);
  rerender(<PendingQuestion {...props} request={{ ...question, id: "second" }} />);
  expect(screen.queryByDisplayValue("GMT")).toBeNull();
  rerender(<PendingQuestion {...props} closed disabled />);
  expect(screen.getByDisplayValue("GMT").hasAttribute("readonly")).toBe(true);
  expect(screen.queryByText("Send answer")).toBeNull();
  expect(onAnswer).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("Discard draft"));
  expect(useDrafts.getState().answers).toEqual({});
});

it("submits the selected option or a custom answer only on explicit action", () => {
  const onAnswer = vi.fn();
  const onExtend = vi.fn();
  render(
    <PendingQuestion
      target={target}
      request={{ ...question, if_unanswered: "skip", deadline_ms: null }}
      disabled={false}
      onAnswer={onAnswer}
      onExtend={onExtend}
    />,
  );
  fireEvent.click(screen.getByText("Local (recommended)"));
  expect(onAnswer).toHaveBeenCalledWith("Local");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "GMT" } });
  expect(onExtend).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText("Send answer"));
  expect(onAnswer).toHaveBeenLastCalledWith("GMT");
});

it("clears only the submitted draft after a receipt and keeps a losing client's answer", async () => {
  const intent = {
    ...target,
    commandId: "one",
    command: { type: "reply_question", request_id: question.id, text: "GMT" },
  } as const;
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
