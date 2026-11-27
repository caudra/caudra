import { expect, test } from "bun:test"

import { LONG_PRESS_MS, REPEAT_MS, startKeyGesture, SWIPE_UP_PX, type KeyHold, type Schedule } from "#web/terminal/key-gesture"

const PRESS = "press"
const POPUP = "popup"
const LOCK = "lock"
const SHOWN = "shown"
const HIDDEN = "hidden"

/** A clock the test turns by hand. */
function fakeClock() {
  let now = 0
  let timers: { at: number; fire: () => void }[] = []
  const schedule: Schedule = (ms, fire) => {
    const timer = { at: now + ms, fire }
    timers.push(timer)
    return () => {
      timers = timers.filter((other) => other !== timer)
    }
  }
  const advance = (ms: number) => {
    const until = now + ms
    for (;;) {
      const next = timers.toSorted((a, b) => a.at - b.at)[0]
      if (next === undefined || next.at > until) break
      timers = timers.filter((other) => other !== next)
      now = next.at
      next.fire()
    }
    now = until
  }
  return { schedule, advance, pending: () => timers.length }
}

function gesture(hold: KeyHold, hasPopup = false) {
  const clock = fakeClock()
  const events: string[] = []
  const key = startKeyGesture(hold, hasPopup, {
    press: () => events.push(PRESS),
    pressPopup: () => events.push(POPUP),
    lock: () => events.push(LOCK),
    showPopup: (shown) => events.push(shown ? SHOWN : HIDDEN),
  }, clock.schedule)
  return { key, clock, events }
}

test.each<KeyHold>(["none", "repeat", "lock"])("a tap on a %s key presses it once on release", (hold) => {
  const { key, clock, events } = gesture(hold)
  clock.advance(LONG_PRESS_MS - 1)
  expect(events).toEqual([])
  key.release()
  key.release()
  clock.advance(LONG_PRESS_MS)
  expect(events).toEqual([PRESS])
  expect(clock.pending()).toBe(0)
})

test("holding a repeating key presses it after the long press and then every interval until released", () => {
  const { key, clock, events } = gesture("repeat")
  clock.advance(LONG_PRESS_MS)
  expect(events).toEqual([PRESS])
  clock.advance(REPEAT_MS * 3)
  expect(events).toEqual([PRESS, PRESS, PRESS, PRESS])
  key.release()
  clock.advance(REPEAT_MS * 3)
  expect(events).toEqual([PRESS, PRESS, PRESS, PRESS])
})

test("holding a latch locks it, and the release presses nothing", () => {
  const { key, clock, events } = gesture("lock")
  clock.advance(LONG_PRESS_MS * 2)
  key.release()
  expect(events).toEqual([LOCK])
})

test("a plain key never repeats", () => {
  const { key, clock, events } = gesture("none")
  clock.advance(LONG_PRESS_MS * 2)
  key.release()
  expect(events).toEqual([PRESS])
})

test("a swipe up shows the popup and presses it on release, and stops the repeat", () => {
  const { key, clock, events } = gesture("repeat", true)
  key.move(SWIPE_UP_PX)
  expect(events).toEqual([])
  key.move(SWIPE_UP_PX + 1)
  key.move(SWIPE_UP_PX * 2)
  clock.advance(LONG_PRESS_MS * 2)
  key.release()
  expect(events).toEqual([SHOWN, HIDDEN, POPUP])
})

test("sliding back down hides the popup and the release presses the key", () => {
  const { key, events } = gesture("none", true)
  key.move(SWIPE_UP_PX + 1)
  key.move(0)
  key.release()
  expect(events).toEqual([SHOWN, HIDDEN, PRESS])
})

test("a swipe up after the repeat started still presses the popup", () => {
  const { key, clock, events } = gesture("repeat", true)
  clock.advance(LONG_PRESS_MS)
  key.move(SWIPE_UP_PX + 1)
  clock.advance(REPEAT_MS * 3)
  key.release()
  expect(events).toEqual([PRESS, SHOWN, HIDDEN, POPUP])
})

test("a key without a popup ignores a swipe up", () => {
  const { key, events } = gesture("none")
  key.move(SWIPE_UP_PX * 2)
  key.release()
  expect(events).toEqual([PRESS])
})

test("a cancel presses nothing, hides the popup and stops the timers", () => {
  const { key, clock, events } = gesture("repeat", true)
  key.move(SWIPE_UP_PX + 1)
  key.cancel()
  key.release()
  key.move(0)
  clock.advance(LONG_PRESS_MS * 2)
  expect(events).toEqual([SHOWN, HIDDEN])
  expect(clock.pending()).toBe(0)
})
