import type { AskedQuestion } from "@/acp/controls"
import type { Ask } from "@/chat/types"

export const REQUIRED_TEXT = "Answer this question"
const OPENABLE_PROTOCOLS = new Set(["http:", "https:"])
const AGENT_ASKS = "The agent asks"
const SUBAGENT_ASKS = "A subagent asks"

export type QuestionAsk = Extract<Ask, { kind: "question" }>

/** What a question form is headed with: the server's message, else who asks. */
export function questionTitle(ask: QuestionAsk): string {
  if (ask.source !== null) return ask.source.message
  return ask.subagentId === null ? AGENT_ASKS : SUBAGENT_ASKS
}

/** What the person holds on an ask while it waits, which the chat keeps so it
 * survives putting the ask off, putting it aside, and drawing it again. */
export interface AskDraft {
  /** One per question of a native form; none for any other ask. */
  answers: QuestionDraft[]
  /** The note for the agent, sent with the answer or the dismissal. */
  note: string
  noting: boolean
  /** It waits off the seat until the person opens it. */
  aside: boolean
  /** The form shows what it would send before it sends with questions unanswered. */
  reviewing: boolean
  /** The seat shows only its line, so the conversation above it reads. */
  folded: boolean
}

/** What keys an ask's draft: the call that asked, which a form put off asks
 * again under a new request, else the request. */
export function askDraftKey(ask: Ask): string {
  return ask.kind === "question" && ask.callId !== undefined ? ask.callId : String(ask.requestId)
}

export function freshAskDraft(ask: Ask): AskDraft {
  return { answers: ask.kind === "question" ? ask.questions.map(initialDraft) : [], note: "", noting: false, aside: false, reviewing: false, folded: false }
}

/** What `ask` asks, on one line: the call a permission is for, else its message. */
export function askSummary(ask: Ask): string | null {
  const text = ask.kind === "permission" ? ask.toolCall.title : ask.message
  return text?.replace(/\s+/g, " ").trim() || null
}

/** The agent's own question takes a note; a server's form or a secret does not. */
export function takesNote(ask: Ask): boolean {
  return ask.kind === "question" && ask.source === null && secretQuestion(ask.questions) === null
}

/** The person put it off, or the agent asked without waiting: nothing waits on it. */
export function isDeferred(ask: Ask): boolean {
  return ask.kind === "question" && ask.delivery?.kind === "deferred"
}

/** What one question of a native form holds while the user fills it: the
 * labels picked and the words typed, which a choice adds as one more label. */
export interface QuestionDraft {
  picked: string[]
  typed: string
}

/** A question answered in a box rather than from its options. */
export function isTyped(question: AskedQuestion): boolean {
  const kind = question.answer?.kind
  return kind === "text" || kind === "number" || kind === "secret"
}

/** The one masked field `request_secret` asks for, which answers apart from a form. */
export function secretQuestion(questions: AskedQuestion[]): AskedQuestion | null {
  const [only] = questions
  return questions.length === 1 && only.answer?.kind === "secret" ? only : null
}

/** An ask for the token, key or password `request_secret` wants, rather than an answer. */
export function isSecretAsk(ask: Ask): boolean {
  return ask.kind === "question" && secretQuestion(ask.questions) !== null
}

export function initialDraft(question: AskedQuestion): QuestionDraft {
  return isTyped(question) ? { picked: [], typed: question.default[0] ?? "" } : { picked: question.default, typed: "" }
}

export function pick(question: AskedQuestion, draft: QuestionDraft, label: string, on: boolean): QuestionDraft {
  if (!question.multiple) return { ...draft, picked: on ? [label] : [] }
  const rest = draft.picked.filter((picked) => picked !== label)
  return { ...draft, picked: on ? [...rest, label] : rest }
}

function labels(question: AskedQuestion, draft: QuestionDraft): string[] {
  const typed = draft.typed.trim()
  if (isTyped(question)) return typed === "" ? [] : [typed]
  return typed === "" ? draft.picked : [...draft.picked, typed]
}

/** The labels each question would send now, none where it is unanswered. */
export function draftLabels(questions: AskedQuestion[], drafts: QuestionDraft[]): string[][] {
  return questions.map((question, index) => labels(question, drafts[index] ?? initialDraft(question)))
}

/** The first question after `after` still unanswered, coming round to
 * `after` itself last, or -1 once every one is answered. */
export function nextUnanswered(answered: readonly boolean[], after = -1): number {
  for (let step = 1; step <= answered.length; step++) {
    const index = (after + step) % answered.length
    if (!answered[index]) return index
  }
  return -1
}

/** One label list per question, or the questions a server's form still
 * needs answered. The agent's own questions can all be skipped. */
export function questionAnswers(questions: AskedQuestion[], drafts: QuestionDraft[]): { answers: string[][] } | { missing: number[] } {
  const answers = draftLabels(questions, drafts)
  const missing = questions.flatMap((question, index) =>
    question.answer !== undefined && !question.optional && answers[index].length === 0 ? [index] : []
  )
  return missing.length === 0 ? { answers } : { missing }
}

/** `url` when it is a web page the browser may open, never a script or a local file. */
export function openableUrl(url: string | undefined): string | null {
  if (url === undefined || !URL.canParse(url)) return null
  return OPENABLE_PROTOCOLS.has(new URL(url).protocol) ? url : null
}
