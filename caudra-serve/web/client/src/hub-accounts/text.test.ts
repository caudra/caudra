import { expect, test } from "bun:test"

import { readingAgeOf, readingLines, sharedWith } from "@/hub-accounts/text"

const NOW = Date.parse("2026-11-30T12:00:00Z")
const HOUR_MS = 3_600_000

test("a reading shows one line per window with its reset", () => {
  const reading = { node: "gpu", observed_at_ms: NOW - 2 * HOUR_MS, windows: [{ label: "5h", used_percent: 40, resets_at_ms: NOW + 3 * HOUR_MS }, { label: "weekly", used_percent: 12.5 }] }

  expect(readingLines(reading, NOW)).toEqual(["5h · 40% used · Resets in 3 h", "weekly · 12.5% used · Reset time unknown"])
  expect(readingAgeOf(reading, NOW)).toBe("Read 2 h ago")
})

test.each([
  [0, null],
  [1, "Also lent to 1 other node"],
  [3, "Also lent to 3 other nodes"],
])("an account lent to %i other nodes says %p", (others, text) => {
  expect(sharedWith(others)).toBe(text)
})
