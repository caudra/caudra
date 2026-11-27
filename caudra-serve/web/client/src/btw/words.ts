import type { BtwOrigin } from "@/btw/reducer"

export const SIDE_QUESTION = "Side question"
export const SIDE_DESCRIPTION = "Answered beside the conversation, with read-only tools. It never adds to the conversation."
export const SIDE_PLACEHOLDER = "Ask about this conversation"
export const NEW_THREAD = "New thread"
export const ANSWERING = "Answering…"
export const ASK = "Ask"
export const SIDE_THREAD = "Side questions"
export const ABOUT_FORM = "About the open question form"
/** The summary that fits where the panel opened, which also heads it in the thread. */
export const SUMMARY_ACTIONS: Record<BtwOrigin, string> = {
  chat: "Summarize for chat",
  question: "Suggest an answer",
  plan: "Refine plan",
}
export const RESULT_ACTIONS: Record<BtwOrigin, string> = {
  chat: "Use in chat",
  question: "Apply to form",
  plan: "Use",
}
export const NOTHING_TO_SUMMARIZE = "Nothing to summarize yet. Ask a question first, then wait for its answer"
export const UNSUGGESTABLE = "/btw cannot suggest answers to this form"
export const NO_SUGGESTION = "The answer did not match the form, so it cannot fill it. Copy it instead."
export const NOTHING_FILLED = "The suggestion changed no answer on the form"

export function filledAnswers(count: number): string {
  return `Filled ${count} ${count === 1 ? "answer" : "answers"} on the form, unsubmitted`
}

export function askedFrom(from: string): string {
  return `Asked from ${from}`
}

export function aboutTask(taskId: string): string {
  return `About task ${taskId}`
}
