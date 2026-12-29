import type { SubmitEvent } from "react";
import type { QuestionRequest, Target } from "@/api/sessions";
import { Button } from "@/components/ui/Button";
import { answerKey, useDrafts } from "@/stores/drafts";

interface Props {
  target: Target;
  request: QuestionRequest;
  disabled: boolean;
  closed?: boolean;
  onAnswer?: (text: string) => void;
}

export function PendingQuestion({ target, request, disabled, closed, onAnswer }: Props) {
  const answer = useDrafts((s) => s.answers[answerKey(target, request.id)]?.text ?? "");
  const edit = useDrafts((s) => s.editAnswer);
  const label = closed
    ? "Question closed · unsent draft"
    : request.required
      ? "Answer required before the task can finish"
      : "Optional · you can answer after the task finishes";

  function reply(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!closed && !disabled && answer.trim()) onAnswer?.(answer);
  }

  return (
    <form
      onSubmit={reply}
      className="shrink-0 border-y border-[var(--color-warning-border)] bg-[var(--color-warning)] px-4 py-2.5"
    >
      <p className="text-xs font-medium text-[var(--color-text-muted)]">
        {request.agent} · {label} · {request.id}
      </p>
      <p className="my-1 text-sm whitespace-pre-wrap">{request.text}</p>
      {!closed && request.options.length > 0 && (
        <div className="my-2 flex flex-wrap gap-2">
          {request.options.map((option, index) => (
            <Button
              key={index}
              type="button"
              size="sm"
              variant="secondary"
              disabled={disabled}
              className="max-w-full break-all whitespace-pre-wrap"
              onClick={() => onAnswer?.(option)}
            >
              {option}
              {index === 0 && " (recommended)"}
            </Button>
          ))}
        </div>
      )}
      <div className="flex gap-2 items-start">
        <textarea
          aria-label={`Answer ${request.agent} · ${request.text}`}
          rows={2}
          value={answer}
          readOnly={closed}
          placeholder="Enter your answer"
          onChange={(event) => {
            edit(target, request, event.target.value);
          }}
          className="min-w-0 w-full resize-y rounded-[var(--radius-md)] border border-[var(--color-border)] bg-[var(--color-surface-raised)] px-2 py-1 text-sm"
        />
        {closed ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              edit(target, request, "");
            }}
          >
            Discard draft
          </Button>
        ) : (
          <Button type="submit" size="sm" disabled={disabled || !answer.trim()}>
            Send answer
          </Button>
        )}
      </div>
    </form>
  );
}
