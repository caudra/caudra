import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { btwAskSchema } from "@/acp/btw"
import type { AskedQuestion } from "@/acp/controls"
import { clarification, clarifiedTask, suggestable } from "@/chat/clarify"
import type { QuestionAsk } from "@/chat/question"
import type { Ask } from "@/chat/types"

const fixture = (name: string) => btwAskSchema.parse(JSON.parse(readFileSync(new URL(`../../../src/chat/fixtures/acp/${name}`, import.meta.url), "utf8")))
const FIXTURE = fixture("btw-clarify.json")
const SUGGEST = fixture("btw-suggest.json")
const REGION: AskedQuestion = {
  question: "Which region?",
  header: "Region",
  options: [
    { label: "eu", description: "" },
    { label: "us", description: "" },
  ],
  multiple: false,
  optional: false,
  default: [],
}
const NOTES: AskedQuestion = {
  question: "Anything else?",
  header: "",
  options: [{ label: "canary", description: "Hosts that take a release first" }],
  multiple: true,
  optional: true,
  default: [],
}
const SECRET: AskedQuestion = { ...REGION, options: [], answer: { kind: "secret", name: "TOKEN" } }

function native(questions: AskedQuestion[]): QuestionAsk {
  return { kind: "question", requestId: 1, nativeId: "q", message: "", questions, source: null, subagentId: null }
}

const SERVER_FORM: Ask = {
  kind: "form",
  requestId: 2,
  message: "Deploy",
  schema: {
    type: "object",
    properties: {
      target: { type: "string", title: "Target", description: "Where it goes", enum: ["staging", "prod"] },
      reason: { type: "string" },
    },
    required: ["target"],
  },
}

test("a native question reads as the terminal words it", () => {
  expect(clarification(native([REGION]))).toBe(FIXTURE.clarify!.context)
  expect(clarification(native([REGION]))).toBe(SUGGEST.clarify!.context)
})

test("every question of a form is numbered, with its kind, whether it may be skipped, and its options' descriptions", () => {
  expect(clarification(native([REGION, NOTES]))).toBe(
    "About: 1/2 · Region\nWhich region?\n(single answer)\n- eu\n- us\n\n" +
      "About: 2/2 · Q2\nAnything else?\n(multiple answers, optional)\n- canary\n  Hosts that take a release first",
  )
})

test("a server's form reads its fields as questions", () => {
  expect(clarification(SERVER_FORM)).toBe(
    "About: 1/2 · Target\nWhere it goes\n(single answer)\n- staging\n- prod\n\nAbout: 2/2 · reason\nreason\n(text, optional)",
  )
})

// The terminal's wording, copied from `an_answer_kind_is_described_with_its_limits` in
// caudra-agent/src/mcp/elicitation.rs.
test.each<[string, AskedQuestion["answer"], string]>([
  ["a yes or no", { kind: "boolean" }, "yes or no"],
  ["plain text", { kind: "text" }, "text"],
  ["an email with a cap", { kind: "text", format: "email", max_length: 50 }, "an email address, at most 50 characters"],
  ["a length range", { kind: "text", min_length: 3, max_length: 20 }, "text, 3 to 20 characters"],
  ["an exact length", { kind: "text", min_length: 1, max_length: 1 }, "text, 1 character"],
  ["a whole number range", { kind: "number", integer: true, minimum: 1, maximum: 10 }, "a whole number from 1 to 10"],
  ["a number floor", { kind: "number", integer: false, minimum: 0 }, "a number of at least 0"],
])("%s is described with its limits", (_name, answer, kind) => {
  expect(clarification(native([{ ...REGION, options: [], answer }]))).toBe(`About: 1/1 · Region\nWhich region?\n(${kind})`)
})

test("a server's yes or no, whole number, and limited pick read as the terminal shows them", () => {
  const form: Ask = {
    kind: "form",
    requestId: 4,
    message: "Deploy",
    schema: {
      type: "object",
      properties: {
        canary: { type: "boolean", title: "Canary" },
        hosts: { type: "integer", title: "Hosts", minimum: 1, maximum: 10 },
        regions: { type: "array", title: "Regions", minItems: 1, maxItems: 2, items: { type: "string", enum: ["eu", "us"] } },
      },
      required: ["canary", "hosts", "regions"],
    },
  }
  expect(clarification(form)).toBe(
    "About: 1/3 · Canary\nCanary\n(yes or no)\n- Yes\n- No\n\n" +
      "About: 2/3 · Hosts\nHosts\n(a whole number from 1 to 10)\n\n" +
      "About: 3/3 · Regions\nRegions\nPick 1 to 2.\n(multiple answers)\n- eu\n- us",
  )
})

test.each<[string, Ask, string | undefined]>([
  ["the main agent's question", native([REGION]), undefined],
  ["a subagent's question", { ...native([REGION]), subagentId: "task-1" }, "task-1"],
  ["a subagent's question put off", { ...native([REGION]), subagentId: "task-1", delivery: { kind: "deferred", task_id: "task-1", docked: true } }, undefined],
  ["a server's form", SERVER_FORM, undefined],
])("a side question about %s reads its asker's conversation", (_name, ask, taskId) => {
  expect(clarifiedTask(ask)).toBe(taskId)
})

test.each<[string, Ask]>([
  ["a secret", native([SECRET])],
  ["a page to open", native([])],
  ["a form too long to show", { ...native([REGION]), replaced: true }],
  ["a permission", { kind: "permission", requestId: 3, toolCall: { toolCallId: "c", title: "Run rm" }, options: [] }],
])("%s has nothing to ask about", (_name, ask) => {
  expect(clarification(ask)).toBeNull()
})

test("a suggestion may fill every question of the agent's form, as the suggest fixture lists them", () => {
  const typed: AskedQuestion = { ...REGION, options: [], answer: { kind: "text" } }
  expect(suggestable(native([REGION]))).toEqual(SUGGEST.clarify!.questions!)
  expect(suggestable(native([REGION, NOTES, typed]))).toEqual([
    ...SUGGEST.clarify!.questions!,
    { labels: ["canary"], multiple: true, typed: false },
    { labels: [], multiple: false, typed: true },
  ])
})

test.each<[string, Ask]>([
  ["a secret", native([SECRET])],
  ["a server's question", { ...native([REGION]), source: { source: "mcp", server: "deploy", message: "Pick" } }],
  ["a server's form", SERVER_FORM],
  ["a form too long to show", { ...native([REGION]), replaced: true }],
])("%s takes no suggested answer", (_name, ask) => {
  expect(suggestable(ask)).toBeNull()
})
