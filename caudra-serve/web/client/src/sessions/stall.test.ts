import { expect, test } from "bun:test"
import type { SessionStall } from "@/events/stream"
import { stallText, weekdayTime } from "@/sessions/stall"

const NOW = Date.UTC(2026, 11, 26, 12)
const RESETS = NOW + 60 * 60_000
const spent: SessionStall = { provider: "OpenAI", cause: "spent", until_ms: RESETS, more: 0 }
const review = { id: "tsk_review", name: "Review auth" }

test.each<[string, SessionStall | undefined, string]>([
  ["the main agent out of quota", spent, `OpenAI has no quota left · resets ${weekdayTime(RESETS)}`],
  ["a subagent out of quota", { ...spent, subagent: review }, `Review auth · OpenAI has no quota left · resets ${weekdayTime(RESETS)}`],
  ["a reset that passed", { ...spent, until_ms: NOW }, "OpenAI has no quota left"],
  ["no reset time", { ...spent, until_ms: undefined }, "OpenAI has no quota left"],
  ["a failing provider", { provider: "Anthropic", cause: "failing", more: 0 }, "Anthropic keeps failing · retrying"],
  ["more than one stuck", { provider: "Anthropic", cause: "failing", more: 2 }, "Anthropic keeps failing · retrying · 2 more stuck"],
  ["a holder that does not say", undefined, "The model provider is not answering"],
])("names %s", (_, stall, text) => {
  expect(stallText(stall, NOW)).toBe(text)
})
