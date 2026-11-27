import type { Suggestion } from "@/acp/btw"
import type { AskedQuestion } from "@/acp/controls"
import { initialDraft, isTyped, type QuestionDraft } from "@/chat/question"

type SuggestedAnswer = Suggestion["answers"][number]

function sameDraft(one: QuestionDraft, other: QuestionDraft): boolean {
  return one.typed === other.typed && one.picked.length === other.picked.length && one.picked.every((label, index) => label === other.picked[index])
}

/** `before` with `answer` filled in, or null where it gives nothing `question` takes. */
function suggested(question: AskedQuestion, before: QuestionDraft, { pick, custom }: SuggestedAnswer, ownWords: boolean): QuestionDraft | null {
  const typed = isTyped(question)
  const words = custom?.trim() ?? ""
  const takesWords = words !== "" && (typed || (ownWords && question.answer?.kind !== "boolean"))
  if (typed) return takesWords ? { ...before, typed: words } : null
  const picks = pick.filter((label) => question.options.some((option) => option.label === label))
  if (question.multiple) {
    if (picks.length === 0 && !takesWords) return null
    return { picked: [...new Set([...before.picked, ...picks])], typed: takesWords ? words : before.typed }
  }
  if (picks.length > 0) return { picked: [picks[0]], typed: "" }
  return takesWords ? { picked: [], typed: words } : null
}

/** `drafts` with the answers `suggestion` gives, as the person could have given them: a single
 * answer's pick replaces the pick, a multiple one's adds to it, and words of its own fill the box
 * where the question is typed, or where the form takes the person's `ownWords`, unless a single
 * answer picked. A question the form lacks and a label it does not offer are ignored. Nothing is
 * submitted. `filled` counts the questions that changed. */
export function applySuggestion(
  questions: AskedQuestion[],
  drafts: QuestionDraft[],
  suggestion: Suggestion,
  ownWords: boolean
): { drafts: QuestionDraft[]; filled: number } {
  const next = questions.map((question, index) => drafts[index] ?? initialDraft(question))
  const changed = new Set<number>()
  for (const answer of suggestion.answers) {
    const index = answer.question - 1
    const question = questions[index]
    if (question === undefined) continue
    const draft = suggested(question, next[index], answer, ownWords)
    if (draft === null || sameDraft(draft, next[index])) continue
    next[index] = draft
    changed.add(index)
  }
  return { drafts: next, filled: changed.size }
}
