import { expect, test } from "bun:test"

import type { Suggestion } from "@/acp/btw"
import type { AskedQuestion } from "@/acp/controls"
import { applySuggestion } from "@/btw/suggestion"
import type { QuestionDraft } from "@/chat/question"

const YES = "Yes"
const NO = "No"
const UNOFFERED = "Maybe"
const SUGGESTED = "only on Fridays"

function question(multiple: boolean): AskedQuestion {
  return {
    question: "Deploy?",
    header: "Deploy",
    options: [YES, NO].map((label) => ({ label, description: "" })),
    multiple,
    optional: false,
    default: [],
  }
}

const NOTE: AskedQuestion = { ...question(false), options: [], answer: { kind: "text" } }
const SWITCH: AskedQuestion = { ...question(false), answer: { kind: "boolean" } }

function suggested(number: number, pick: string[], custom?: string): Suggestion {
  return { answers: [{ question: number, pick, ...(custom !== undefined && { custom }) }] }
}

test.each<[string, boolean, QuestionDraft, string[], string | undefined, number, QuestionDraft]>([
  ["a single pick", false, { picked: [], typed: "" }, [YES], undefined, 1, { picked: [YES], typed: "" }],
  ["a single pick replaces", false, { picked: [NO], typed: "" }, [YES], undefined, 1, { picked: [YES], typed: "" }],
  ["a single pick replaces words", false, { picked: [], typed: "later" }, [YES], undefined, 1, { picked: [YES], typed: "" }],
  ["a multiple pick adds", true, { picked: [NO], typed: "" }, [YES], undefined, 1, { picked: [NO, YES], typed: "" }],
  ["an unoffered label is dropped", false, { picked: [], typed: "" }, [UNOFFERED], undefined, 0, { picked: [], typed: "" }],
  ["words of its own", false, { picked: [], typed: "" }, [], SUGGESTED, 1, { picked: [], typed: SUGGESTED }],
  ["a single pick beats words", false, { picked: [], typed: "" }, [YES], SUGGESTED, 1, { picked: [YES], typed: "" }],
  ["a multiple takes both", true, { picked: [], typed: "" }, [YES], SUGGESTED, 1, { picked: [YES], typed: SUGGESTED }],
  ["the same answer changes nothing", false, { picked: [YES], typed: "" }, [YES], undefined, 0, { picked: [YES], typed: "" }],
  ["blank words change nothing", false, { picked: [], typed: "" }, [], "  ", 0, { picked: [], typed: "" }],
])("%s", (_name, multiple, before, pick, custom, filled, after) => {
  expect(applySuggestion([question(multiple)], [before], suggested(1, pick, custom), true)).toEqual({ drafts: [after], filled, note: "" })
})

test.each([0, 2])("a suggestion for question %p, which the form lacks, is ignored", (number) => {
  expect(applySuggestion([question(false)], [], suggested(number, [YES]), true)).toEqual({ drafts: [{ picked: [], typed: "" }], filled: 0, note: "" })
})

test("a typed question takes the words and no pick", () => {
  expect(applySuggestion([NOTE], [], suggested(1, [YES], ` ${SUGGESTED} `), false)).toEqual({ drafts: [{ picked: [], typed: SUGGESTED }], filled: 1, note: "" })
})

test.each<[string, AskedQuestion, boolean]>([
  ["a form that takes no words of the person's own", question(false), false],
  ["a yes or no question", SWITCH, true],
])("%s takes no words of its own", (_name, asked, ownWords) => {
  expect(applySuggestion([asked], [], suggested(1, [], SUGGESTED), ownWords).filled).toBe(0)
})

const WHY = "the deploy\n  already runs there"
const REASON = "Deploy: the deploy already runs there"
const UNNAMED: AskedQuestion = { ...question(false), header: "" }

test.each<[string, AskedQuestion[], Suggestion, string, string]>([
  ["a reason goes on a line named for its question", [question(false)], { answers: [{ question: 1, pick: [YES], why: WHY }] }, "", REASON],
  ["a question without a header is named by its number", [question(false), UNNAMED], { answers: [{ question: 2, pick: [NO], why: WHY }] }, "", "Q2: the deploy already runs there"],
  ["a reason follows the note already written", [question(false)], { answers: [{ question: 1, pick: [YES], why: WHY }] }, "ship it today", `ship it today\n${REASON}`],
  ["a reason the note already holds is not repeated", [question(false)], { answers: [{ question: 1, pick: [YES], why: WHY }] }, `mine\n${REASON}`, `mine\n${REASON}`],
  ["a reason for an answer the form does not take is left out", [question(false)], { answers: [{ question: 1, pick: [UNOFFERED], why: WHY }] }, "", ""],
  ["a blank reason is left out", [question(false)], { answers: [{ question: 1, pick: [YES], why: "  " }] }, "", ""],
])("%s", (_name, questions, suggestion, note, expected) => {
  expect(applySuggestion(questions, [], suggestion, true, note).note).toBe(expected)
})

test("a reason for an answer the form already holds still reaches the note", () => {
  const applied = applySuggestion([question(false)], [{ picked: [YES], typed: "" }], { answers: [{ question: 1, pick: [YES], why: WHY }] }, true)
  expect(applied).toEqual({ drafts: [{ picked: [YES], typed: "" }], filled: 0, note: REASON })
})

test("answers fill the questions they name, counted once each", () => {
  const suggestion: Suggestion = {
    answers: [
      { question: 2, pick: [NO] },
      { question: 1, pick: [YES] },
      { question: 2, pick: [YES] },
    ],
  }
  expect(applySuggestion([question(false), question(true)], [], suggestion, true)).toEqual({
    drafts: [
      { picked: [YES], typed: "" },
      { picked: [NO, YES], typed: "" },
    ],
    filled: 2,
    note: "",
  })
})
