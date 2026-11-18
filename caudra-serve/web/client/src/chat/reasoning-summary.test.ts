import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { liveReasoningSummary, reasoningSummary, type ReasoningSummary } from "@/chat/reasoning-summary"

interface Case extends ReasoningSummary {
  name: string
  text: string
  streaming: ReasoningSummary
}

const SHARED_CASES = new URL("../../../../../caudra-agent/testdata/reasoning_summary.json", import.meta.url)
const CASES: Case[] = JSON.parse(readFileSync(SHARED_CASES, "utf8"))

test.each(CASES.map((testCase) => [testCase.name, testCase] as const))("%s matches the TUI's rule", (_name, { text, title, body, streaming }) => {
  expect(reasoningSummary(text)).toEqual({ title, body })
  expect(liveReasoningSummary(text)).toEqual(streaming)
})
