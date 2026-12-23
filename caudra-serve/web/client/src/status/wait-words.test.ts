import { expect, test } from "bun:test"

import type { RequestWait } from "@/chat/request-wait"
import { waitText } from "@/status/wait-words"

const SENT: RequestWait = { kind: "provider", provider: "Anthropic", model: "claude-opus-5-6", accepted: false, sentAt: 0, slowAfterMs: 30_000 }
const ACCEPTED: RequestWait = { ...SENT, accepted: true }
const RETRY: RequestWait = { kind: "retry", message: "Anthropic is overloaded", retryAt: 12_000 }

test.each<[string, RequestWait, number, string | null]>([
  ["says nothing at first", SENT, 1_999, null],
  ["names the provider", SENT, 6_700, "Waiting for Anthropic · 6s"],
  ["says the provider accepted it", ACCEPTED, 14_000, "Anthropic accepted the request · 14s"],
  ["says it is slow though it was accepted", ACCEPTED, 48_000, "Anthropic is slow to respond · 48s"],
  ["counts minutes", SENT, 74_000, "Anthropic is slow to respond · 1m 14s"],
  ["counts down to the next try at once", RETRY, 0, "Anthropic is overloaded · retrying in 12s"],
  ["keeps the last second until it passed", RETRY, 11_999, "Anthropic is overloaded · retrying in 1s"],
  ["tries again", RETRY, 12_000, "Anthropic is overloaded · retrying now"],
])("a wait %s", (_name, wait, now, text) => {
  expect(waitText(wait, now)).toBe(text)
})
