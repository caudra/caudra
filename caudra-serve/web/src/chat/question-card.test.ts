import { expect, test } from "bun:test"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import type { AskedQuestion } from "@/acp/controls"
import { QuestionCard } from "#web/chat/question-card"
import { LONE_SEAT, seated } from "#web/test/seat"

const SECRET_NAME = "DEPLOY_TOKEN"
const MASKED = 'type="password"'

function card(questions: AskedQuestion[]): string {
  const ask = { kind: "question", requestId: 1, nativeId: "q-1", message: "", questions, source: null, subagentId: null } as const
  return renderToStaticMarkup(seated(createElement(QuestionCard, { ask, answer: () => undefined, seat: LONE_SEAT })))
}

function asked(answer: AskedQuestion["answer"]): AskedQuestion {
  return { question: "Token?", header: SECRET_NAME, options: [], multiple: false, optional: false, default: [], answer }
}

test("a secret the owner asks for shows a masked field", () => {
  expect(card([asked({ kind: "secret", name: SECRET_NAME })])).toContain(MASKED)
})

test("a typed question shows a plain field", () => {
  expect(card([asked({ kind: "text" })])).not.toContain(MASKED)
})
