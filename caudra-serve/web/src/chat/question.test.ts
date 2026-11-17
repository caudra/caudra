import { expect, test } from "bun:test"

import type { AskedQuestion } from "@/acp/controls"
import { initialDraft, nextUnanswered, openableUrl, pick, questionAnswers, secretQuestion } from "@/chat/question"

const RED = "Red"
const GREEN = "Green"
const TYPED = "Teal"

function question(change: Partial<AskedQuestion> = {}): AskedQuestion {
  return {
    question: "Which colour?",
    header: "Colour",
    options: [
      { label: RED, description: "" },
      { label: GREEN, description: "" },
    ],
    multiple: false,
    optional: false,
    default: [],
    ...change,
  }
}

test("a question starts out with its default picked, or typed when it takes a typed answer", () => {
  expect(initialDraft(question({ default: [GREEN] }))).toEqual({ picked: [GREEN], typed: "" })
  expect(initialDraft(question({ answer: { kind: "text" }, default: [TYPED] }))).toEqual({ picked: [], typed: TYPED })
})

test("a single choice keeps one label, and a multiple choice keeps each picked", () => {
  const single = question()
  const many = question({ multiple: true })
  const empty = initialDraft(single)

  expect(pick(single, pick(single, empty, RED, true), GREEN, true).picked).toEqual([GREEN])
  expect(pick(many, pick(many, empty, RED, true), GREEN, true).picked).toEqual([RED, GREEN])
  expect(pick(many, { picked: [RED, GREEN], typed: "" }, RED, false).picked).toEqual([GREEN])
})

test.each<[string, boolean[], number | undefined, number]>([
  ["from the start, the first without an answer", [true, false, false], undefined, 1],
  ["after a question, the next one on", [false, true, false], 0, 2],
  ["past the last, round to the first", [false, true, true], 1, 0],
  ["where only the one after which it looks is left, that one", [true, false, true], 1, 1],
  ["where every question is answered, none", [true, true], undefined, -1],
])("the next question without an answer, %s", (_name, answered, after, next) => {
  expect(nextUnanswered(answered, after)).toBe(next)
})

test("a choice sends what was typed as one more label, and a skipped one sends none", () => {
  const choice = question()

  expect(questionAnswers([choice, choice], [{ picked: [RED], typed: ` ${TYPED} ` }, initialDraft(choice)])).toEqual({
    answers: [[RED, TYPED], []],
  })
})

test("a server's required typed question must be answered, and an optional one may be skipped", () => {
  const required = question({ options: [], answer: { kind: "number", integer: true } })
  const optional = question({ options: [], answer: { kind: "text" }, optional: true })

  expect(questionAnswers([required, optional], [initialDraft(required), initialDraft(optional)])).toEqual({ missing: [0] })
  expect(questionAnswers([required, optional], [{ picked: [], typed: "4" }, initialDraft(optional)])).toEqual({ answers: [["4"], []] })
})

test("only a lone masked field answers as a secret", () => {
  const secret = question({ options: [], answer: { kind: "secret", name: "TOKEN" } })

  expect(secretQuestion([secret])).toBe(secret)
  expect(secretQuestion([secret, question()])).toBeNull()
  expect(secretQuestion([question()])).toBeNull()
})

test.each([
  ["https://example.com/consent", "https://example.com/consent"],
  ["http://localhost:8080/", "http://localhost:8080/"],
  ["javascript:alert(1)", null],
  ["file:///etc/passwd", null],
  ["not a url", null],
  [undefined, null],
])("the page %p opens as %p", (url, openable) => {
  expect(openableUrl(url)).toBe(openable)
})
