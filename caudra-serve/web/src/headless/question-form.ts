import { askDraftKey, draftLabels, freshAskDraft, type AskDraft, type QuestionAsk } from "@/chat/question"
import { useApp } from "@/store"

/** What the person holds on a question form while it waits, kept by the
 * store so it survives the form being drawn again: the draft and the way to
 * change it, the labels each question would send, which are answered, how
 * many of several are left, and whether the form shows what it would send. */
export function useQuestionDraft(sessionId: string, ask: QuestionAsk) {
  const key = askDraftKey(ask)
  const editAsk = useApp((state) => state.editAsk)
  const draft = useApp((state) => state.askDrafts[sessionId]?.[key]) ?? freshAskDraft(ask)
  const edit = (change: Partial<AskDraft>) => editAsk(sessionId, key, change)
  const several = ask.questions.length > 1
  const labels = draftLabels(ask.questions, draft.answers)
  const answered = labels.map((picked) => picked.length > 0)
  const left = several ? answered.filter((each) => !each).length : 0
  const reviewing = draft.reviewing && left > 0
  return { draft, edit, several, labels, answered, left, reviewing }
}
