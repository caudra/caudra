import { expect, test } from "bun:test"

import { decisionHeadline, decisionsLabel, decisionTone, loudDecisions, screeningTag, warningChips } from "@/chat/decisions"
import type { Decision } from "@/chat/types"

const BASE = { subject: "root", feature: "shell", label: "shell_effect", chip: "may write" }
const LOUD: Decision = { ...BASE, state: "settled", tone: "loud", mode: "enforce", outcome: "acted", summary: "Shell can write", details: [] }
const ACTED: Decision = { ...LOUD, tone: "acted", summary: "Shell reads only" }
const QUIET: Decision = { ...BASE, state: "quiet", cause: "no rules", chip: "no matches", details: [] }
const PENDING: Decision = { ...BASE, state: "pending", chip: "checking writes", since: null }

test.each([
  ["a settled decision", LOUD, "loud", "Shell can write"],
  ["a quiet decision", QUIET, "quiet", "no rules · no matches"],
  ["a quiet decision without a cause", { ...QUIET, cause: undefined }, "quiet", "no matches"],
  ["a pending decision", PENDING, "pending", "checking writes…"],
] as const)("%s reads in its tone with its headline", (_case, decision, tone, headline) => {
  expect(decisionTone(decision)).toBe(tone)
  expect(decisionHeadline(decision)).toBe(headline)
})

test.each([
  [[LOUD], "1 decision: may write"],
  [[LOUD, QUIET], "2 decisions: may write, no matches"],
] as const)("decisions are labelled by their count and chips", (decisions, label) => {
  expect(decisionsLabel(decisions)).toBe(label)
})

test.each([
  [1, "1 warning"],
  [3, "3 warnings"],
])("a folded run with %i loud decisions shows one loud chip", (count, words) => {
  expect(warningChips(count)).toEqual([{ words, tone: "loud" }])
})

test("a folded run warns of its settled loud decisions alone", () => {
  expect(loudDecisions([{ decisions: [LOUD, ACTED, QUIET] }, {}, { decisions: [PENDING, LOUD] }])).toEqual([LOUD, LOUD])
})

test("a screening reads with spaces for underscores", () => {
  expect(screeningTag("needs_review")).toBe("screening needs review")
})
