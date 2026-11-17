import { expect, test } from "bun:test"

import type { AskAnswer } from "@/acp/connection"
import { DEFERRED_ANSWER, QUESTION_DECLINED_REPLY, QUESTION_DISMISSED_REPLY, questionReply, secretReply } from "@/acp/controls"
import { ANSWERED, answerSummary, DECLINED, DEFERRED, DISMISSED, SAVED, SKIPPED } from "@/chat/answered"
import type { Ask } from "@/chat/types"

const ALLOW = "Allow once"
const PICKED = "Rust"
const NOTE = "only the stable toolchain"
const SECRET = "hunter2"
const permission: Ask = {
  kind: "permission",
  requestId: 1,
  toolCall: { toolCallId: "c1" },
  options: [{ optionId: "allow", name: ALLOW, kind: "allow_once" }],
}
const form: Ask = { kind: "form", requestId: 2, message: "Name?", schema: { type: "object", properties: {} } }
const question = (header: string): Extract<Ask, { kind: "question" }> => ({
  kind: "question",
  requestId: 3,
  nativeId: "q",
  message: "",
  questions: [{ header, question: "Which?", options: [{ label: PICKED, description: "" }], multiple: false, optional: false, default: [] }],
  source: null,
  subagentId: null,
})

test.each<[string, Ask, AskAnswer, string]>([
  ["an option picked by its name", permission, { outcome: { outcome: "selected", optionId: "allow" } }, ALLOW],
  ["an option this page does not know", permission, { outcome: { outcome: "selected", optionId: "gone" } }, ANSWERED],
  ["a permission dismissed", permission, { outcome: { outcome: "cancelled" } }, DISMISSED],
  ["a form filled", form, { action: "accept", content: {} }, ANSWERED],
  ["a form skipped", form, { action: "decline" }, SKIPPED],
  ["a form dismissed", form, { action: "cancel" }, DISMISSED],
  ["a question by the labels picked", question("Language"), questionReply([[PICKED]]), PICKED],
  ["a question dismissed", question("Language"), { reply: QUESTION_DISMISSED_REPLY }, DISMISSED],
  ["a question answered with a note", question("Language"), questionReply([[PICKED]], NOTE), PICKED],
  ["a question dismissed with a note", question("Language"), questionReply(null, NOTE), DISMISSED],
  ["a question put off", question("Language"), DEFERRED_ANSWER, DEFERRED],
])("%s", (_name, ask, answer, summary) => {
  expect(answerSummary(ask, answer)).toBe(summary)
})

test("a secret is only ever said to be saved or declined", () => {
  const secret = question("API token")
  const asked: Ask = { ...secret, questions: [{ ...secret.questions[0], options: [], answer: { kind: "secret", name: "API_TOKEN" } }] }

  expect(answerSummary(asked, secretReply(SECRET, false))).toBe(SAVED)
  expect(answerSummary(asked, secretReply(SECRET, false))).not.toContain(SECRET)
  expect(answerSummary(asked, { reply: QUESTION_DECLINED_REPLY })).toBe(DECLINED)
})
