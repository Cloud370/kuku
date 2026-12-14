import { useRef } from "react";
import type { SubmitEvent } from "react";
import type { QuestionRequest, Target } from "@/api/sessions";
import { Button } from "@/components/ui/Button";
import { answerKey, useDrafts } from "@/stores/drafts";

function policy(request: QuestionRequest) {
  switch (request.if_unanswered) {
    case "wait":
      return "Your decision is required";
    case "skip":
      return "Optional · does not delay this task";
    case "use_first":
      return request.deadline_ms === null
        ? "May assume the first option after timeout"
        : `May assume the first option after ${new Date(request.deadline_ms).toLocaleTimeString()}`;
  }
}

interface Props {
  target: Target;
  request: QuestionRequest;
  disabled: boolean;
  closed?: boolean;
  onAnswer?: (text: string) => void;
  onExtend?: () => void;
}

export function PendingQuestion({ target, request, disabled, closed, onAnswer, onExtend }: Props) {
  const answer = useDrafts((s) => s.answers[answerKey(target, request.id)]?.text ?? "");
  const edit = useDrafts((s) => s.editAnswer);
  const started = useRef(false);
  function reply(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault();
    if (answer.trim() && !disabled) onAnswer?.(answer);
  }

  return (
    <form
      onSubmit={reply}
      className="shrink-0 border-y border-[var(--color-warning-border)] bg-[var(--color-warning)] px-4 py-2.5"
    >
      <p className="text-xs font-medium text-[var(--color-text-muted)]">
        {request.agent} · {closed ? "Question closed · unsent draft" : policy(request)} ·{" "}
        {request.id}
      </p>
      <p className="my-1 text-sm whitespace-pre-wrap">{request.text}</p>
      {!closed && (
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
          placeholder="Or enter your own answer"
          onChange={(event) => {
            const text = event.target.value;
            edit(target, request, text);
            if (
              text &&
              !disabled &&
              !started.current &&
              !request.extended &&
              request.deadline_ms !== null &&
              Date.now() < request.deadline_ms
            ) {
              started.current = true;
              onExtend?.();
            }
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
