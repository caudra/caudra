import type { CreateElicitationResponse, RequestPermissionResponse } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import { QUESTION_ACCEPTED_REPLY, QUESTION_DECLINED_REPLY, QUESTION_DISMISSED_REPLY, type NativeAnswer } from "@/acp/controls"
import { brief } from "@/chat/budget"
import { secretQuestion } from "@/chat/question"
import type { Ask } from "@/chat/types"

export const ANSWERED = "Answered"
export const DISMISSED = "Dismissed"
export const DECLINED = "Declined"
export const SKIPPED = "Skipped"
export const SAVED = "Saved"
export const DONE = "Done"

const REPLIES: Record<string, string> = {
  [QUESTION_DISMISSED_REPLY]: DISMISSED,
  [QUESTION_DECLINED_REPLY]: DECLINED,
  [QUESTION_ACCEPTED_REPLY]: DONE,
}

/** The labels a question form's reply picked, or null for any other reply. */
function pickedLabels(reply: string): string[] | null {
  try {
    const parsed: unknown = JSON.parse(reply)
    return Array.isArray(parsed) ? parsed.flat().filter((label): label is string => typeof label === "string") : null
  } catch {
    return null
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
  const labels = REPLIES[reply] === undefined ? pickedLabels(reply) : null
  return REPLIES[reply] ?? (labels?.length ? brief(labels.join(", ")) : ANSWERED)
}
