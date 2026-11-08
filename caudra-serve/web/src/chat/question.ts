import type { AskedQuestion } from "@/acp/controls"

export const REQUIRED_TEXT = "Answer this question"
const OPENABLE_PROTOCOLS = new Set(["http:", "https:"])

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

/** One label list per question, or the questions a server's form still
 * needs answered. The agent's own questions can all be skipped. */
export function questionAnswers(questions: AskedQuestion[], drafts: QuestionDraft[]): { answers: string[][] } | { missing: number[] } {
  const answers = questions.map((question, index) => labels(question, drafts[index] ?? initialDraft(question)))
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
