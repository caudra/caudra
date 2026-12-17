import { expect, test } from "bun:test"
import { contextPercent, lowestLeft, quotaTier, readingAge, resetText, sessionUsage, type QuotaTier } from "@/provider-accounts/usage"
import { NO_USAGE } from "@/chat/turns"

test("reset time distinguishes an elapsed window from one with no reset date", () => {
  const now = Date.parse("2026-11-18T13:00:00Z")
  expect(resetText("2026-11-18T15:00:00Z", now)).toBe("Resets in 2 h")
  expect(resetText("2026-11-18T12:00:00Z", now)).toBe("Reset")
  expect(resetText(null, now)).toBe("Reset time unknown")
})

test("reading age uses the server's elapsed seconds, including a fresh reading", () => {
  expect(readingAge(null)).toBe("No quota reading")
  expect(readingAge(0)).toBe("Read less than a minute ago")
  expect(readingAge(90)).toBe("Read 1 min ago")
})

test("unknown quota does not mask an empty account or count as spent", () => {
  const left = (...values: (number | null)[]) => lowestLeft(values.map(left_percent => ({ left_percent })))
  expect(left(null, 45, 12)).toBe(12)
  expect(left(12, null, 0)).toBe(0)
  expect(left(null)).toBeNull()
  expect(left()).toBeNull()
})

test("unpriced usage still shows the session's reported token counts", () => {
  expect(sessionUsage(NO_USAGE)).toEqual([])
  expect(sessionUsage({ ...NO_USAGE, reports: 1, inputTokens: 123 })).toContainEqual({ label: "Input", value: "123" })
  expect(sessionUsage({ ...NO_USAGE, reports: 1 }).some(fact => fact.label === "Cost")).toBe(false)
})

test.each([
  [{ used: 50_000, size: 200_000 }, 25],
  [{ used: 1, size: 0 }, 0],
  [{ used: 300, size: 200 }, 100],
])("context %p is %p% full", (usage, percent) => {
  expect(contextPercent(usage)).toBe(percent)
})

const THRESHOLDS = { switch_below: 5, prefer_below: 20 }

test.each<[number, QuotaTier]>([
  [40, "healthy"],
  [80, "healthy"],
  [80.1, "low"],
  [80.6, "low"],
  [95, "low"],
  [95.1, "spent"],
  [95.6, "spent"],
  [100, "spent"],
])("a window %p percent used is %p, as the terminal colours it", (used, tier) => {
  expect(quotaTier(used, THRESHOLDS)).toBe(tier)
})
