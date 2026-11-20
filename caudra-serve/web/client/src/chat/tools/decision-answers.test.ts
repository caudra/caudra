import { expect, test } from "bun:test"

import { optionLabel, runnerUpWords, scaleOf, type Verdict, type VerdictOption } from "@/chat/tools/decision-answers"

const LOW: VerdictOption = { label: "cosmetic", description: null, probability: 0.45, won: true }
const HIGH: VerdictOption = { label: "blocking", description: null, probability: 0.4, won: false }
const SCORE: Verdict = { name: "severity", kind: "score", instructions: null, options: [LOW, HIGH], winner: LOW, runnerUp: HIGH, score: 0.4, confidence: null }

test.each([
  ["score", "0 cosmetic"],
  ["choice", "cosmetic"],
] as const)("a %s option reads as %s", (kind, label) => {
  expect(optionLabel({ ...SCORE, kind }, LOW)).toBe(label)
})

test("an uncertain verdict names its runner-up, a sure one nothing", () => {
  expect(runnerUpWords(SCORE)).toBe("uncertain, runner-up 1 blocking 40.0%")
  expect(runnerUpWords({ ...SCORE, runnerUp: null })).toBeNull()
})

test.each([
  [0.4, { words: "score 0.40 on 0–1", fill: 0.4 }],
  [3, { words: "score 3.00 on 0–1", fill: 1 }],
])("a score of %d falls on its scale", (score, scale) => {
  expect(scaleOf({ ...SCORE, score })).toEqual(scale)
})

test("a verdict without a score has no scale", () => {
  expect(scaleOf({ ...SCORE, kind: "choice", score: null })).toBeNull()
})
