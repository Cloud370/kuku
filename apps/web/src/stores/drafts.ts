import { create } from "zustand";
import type { QuestionRequest, Target } from "@/api/sessions";

export function targetKey({ workspace, session, agent }: Target) {
  return JSON.stringify([workspace, session, agent]);
}

interface AnswerDraft {
  target: Target;
  request: QuestionRequest;
  text: string;
}

export function answerKey(target: Target, request: string) {
  return JSON.stringify([targetKey(target), request]);
}

export const useDrafts = create<{
  answers: Record<string, AnswerDraft>;
  editAnswer: (target: Target, request: QuestionRequest, text: string) => void;
  drafts: Record<string, string>;
  change: (key: string, value: string) => void;
}>((set) => ({
  answers: {},
  editAnswer: (target, request, text) => {
    set((state) => {
      const answers = { ...state.answers };
      const key = answerKey(target, request.id);
      if (text) answers[key] = { target, request, text };
      else Reflect.deleteProperty(answers, key);
      return { answers };
    });
  },
  drafts: {},
  change: (key, value) => {
    set(({ drafts }) => ({ drafts: { ...drafts, [key]: value } }));
  },
}));
