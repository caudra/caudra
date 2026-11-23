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

test("a question's header, options and their descriptions show in full, however long", () => {
  const long = (start: string) => `${start} ${"and also treat the repository's linked worktrees as part of the project ".repeat(4)}end`
  const question: AskedQuestion = {
    question: "How should permissions work?",
    header: long("Permissions"),
    options: [{ label: long("Ask, and auto-allow worktrees"), description: long("Same as above") }],
    multiple: false,
    optional: false,
    default: [],
  }
  const html = card([question])
  for (const text of [question.header, question.options[0].label, question.options[0].description]) expect(html).toContain(text.replaceAll("'", "&#x27;"))
})
