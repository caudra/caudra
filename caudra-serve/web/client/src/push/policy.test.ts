import { expect, test } from "bun:test"

import { formatClock, MUTED, parseClock, silenceLabel, silenced, SNOOZE_HOUR, SNOOZE_MORNING, snoozePresets } from "@/push/policy"

const HOUR_MS = 60 * 60 * 1000
const EVENING = new Date(2026, 10, 19, 21, 15)
const BEFORE_DAWN = new Date(2026, 10, 19, 1, 30)

test.each([
  ["22:00", 22 * 60],
  ["7:05", 7 * 60 + 5],
  [" 00:00 ", 0],
  ["23:59", 23 * 60 + 59],
  ["24:00", null],
  ["7", null],
  ["07:60", null],
])("parseClock(%p) reads %p", (text, minutes) => {
  expect(parseClock(text)).toBe(minutes)
})

test.each([
  [0, "00:00"],
  [7 * 60, "07:00"],
  [22 * 60 + 30, "22:30"],
])("formatClock(%p) is %p", (minutes, text) => {
  expect(formatClock(minutes)).toBe(text)
  expect(parseClock(text)).toBe(minutes)
})

test("the morning snooze ends at eight the next morning, or this one before dawn", () => {
  const [hour, evening] = snoozePresets(EVENING)
  const [, dawn] = snoozePresets(BEFORE_DAWN)

  expect(hour).toEqual({ label: SNOOZE_HOUR, until: EVENING.getTime() + HOUR_MS })
  expect(evening).toEqual({ label: SNOOZE_MORNING, until: new Date(2026, 10, 20, 8).getTime() })
  expect(dawn!.until).toBe(new Date(2026, 10, 19, 8).getTime())
})

test("a snooze silences until it ends, a mute until it is undone", () => {
  const now = EVENING.getTime()
  const snoozed = { muted: false, snoozedUntil: new Date(2026, 10, 19, 22, 15).getTime() }

  expect(silenced(snoozed, now)).toBe(true)
  expect(silenceLabel(snoozed, now)).toBe("Snoozed until 22:15")
  expect(silenced(snoozed, snoozed.snoozedUntil)).toBe(false)
  expect(silenceLabel(snoozed, snoozed.snoozedUntil)).toBeNull()
  expect(silenceLabel({ muted: true, snoozedUntil: null }, now)).toBe(MUTED)
  expect(silenced(undefined, now)).toBe(false)
})
