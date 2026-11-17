import type { CreateElicitationResponse, RequestPermissionResponse } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import { QUESTION_ACCEPTED_REPLY, QUESTION_DECLINED_REPLY, QUESTION_DEFERRED_REPLY, QUESTION_DISMISSED_REPLY, type NativeAnswer } from "@/acp/controls"
import { brief } from "@/chat/budget"
import { secretQuestion } from "@/chat/question"
import type { Ask } from "@/chat/types"

export const ANSWERED = "Answered"
export const DISMISSED = "Dismissed"
export const DECLINED = "Declined"
export const SKIPPED = "Skipped"
export const SAVED = "Saved"
export const DONE = "Done"

export const DEFERRED = "Answer later"

const REPLIES: Record<string, string> = {
  [QUESTION_DISMISSED_REPLY]: DISMISSED,
  [QUESTION_DECLINED_REPLY]: DECLINED,
  [QUESTION_ACCEPTED_REPLY]: DONE,
  [QUESTION_DEFERRED_REPLY]: DEFERRED,
}

/** The labels a question form's reply picked, bare or beside a note; null
 * for a dismissal with a note; undefined for any other reply. */
function pickedLabels(reply: string): string[] | null | undefined {
  try {
    const parsed: unknown = JSON.parse(reply)
    const answers = typeof parsed === "object" && parsed !== null && "note" in parsed && "answers" in parsed ? parsed.answers : parsed
    if (answers === null) return null
    return Array.isArray(answers) ? answers.flat().filter((label): label is string => typeof label === "string") : undefined
  } catch {
    return undefined
  }
}

/** What the person answered `ask` with, in a few words for the timeline. A
 * secret is only ever said to be saved or declined, never shown. */
export function answerSummary(ask: Ask, answer: AskAnswer): string {
  if (ask.kind === "permission") {
    const { outcome } = answer as RequestPermissionResponse
    if (outcome.outcome !== "selected") return DISMISSED
    const option = ask.options.find((each) => each.optionId === outcome.optionId)
    return option ? brief(option.name) : ANSWERED
  }
  if (ask.kind === "form") {
    const { action } = answer as CreateElicitationResponse
    return action === "accept" ? ANSWERED : action === "decline" ? SKIPPED : DISMISSED
  }
  const { reply } = answer as NativeAnswer
  if (secretQuestion(ask.questions) !== null) return reply === QUESTION_DECLINED_REPLY ? DECLINED : SAVED
  if (REPLIES[reply] !== undefined) return REPLIES[reply]
  const labels = pickedLabels(reply)
  if (labels === null) return DISMISSED
  return labels?.length ? brief(labels.join(", ")) : ANSWERED
}
