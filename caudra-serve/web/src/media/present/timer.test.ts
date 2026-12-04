import { expect, test } from "bun:test"

import { clockText, elapsed, isTimerState, paceOf, paused, reset, running, started, STOPPED, type Pace } from "./timer"

const MINUTE = 60_000

test("the timer counts only while it runs, and resumes where it paused", () => {
  const first = started(STOPPED, 1_000)
  expect([running(first), elapsed(first, 4_000)]).toEqual([true, 3_000])
  const held = paused(first, 5_000)
  expect([running(held), elapsed(held, 60_000)]).toEqual([false, 4_000])
  const again = started(held, 10_000)
  expect(elapsed(again, 12_000)).toBe(6_000)
  expect(started(again, 99_000), "starting a running timer changes nothing").toBe(again)
  expect(paused(STOPPED, 5_000), "pausing a stopped timer changes nothing").toBe(STOPPED)
})

test("a reset stops the timer at zero and keeps its countdown", () => {
  const counting = started({ ...STOPPED, countdownMs: 20 * MINUTE }, 0)
  expect(reset(counting)).toEqual({ ...STOPPED, countdownMs: 20 * MINUTE })
  expect(elapsed(reset(counting), 5_000)).toBe(0)
})

test.each<[string, number, number, Pace]>([
  ["ahead of the slides", 2 * MINUTE, 4, "on"],
  ["level with the slides", 5 * MINUTE, 4, "on"],
  ["a little behind", 6 * MINUTE, 3, "behind"],
  ["far behind", 8 * MINUTE, 2, "late"],
  ["past the countdown", 21 * MINUTE, 9, "late"],
])("%s is %p", (_, elapsedMs, slide, pace) => {
  expect(paceOf(elapsedMs, 20 * MINUTE, slide, 20)).toBe(pace)
})

test.each([
  [0, "0:00"],
  [59_999, "0:59"],
  [61_000, "1:01"],
  [3_725_000, "1:02:05"],
  [-65_000, "-1:05"],
])("%d ms reads %p", (ms, text) => {
  expect(clockText(ms)).toBe(text)
})

test.each([
  [STOPPED, true],
  [{ ...STOPPED, startedAt: 5 }, true],
  [{ ...STOPPED, offset: "1" }, false],
  [{ startedAt: null, pausedAt: null, offset: 0 }, false],
  [null, false],
])("%o reads as a timer: %p", (value, valid) => {
  expect(isTimerState(value)).toBe(valid)
})
