import { expect, test } from "bun:test"

import { createClock, formatElapsed, rowElapsed, TICK_MS } from "@/chat/clock"

test.each<[number, string]>([
  [-50, "<0.1s"],
  [0, "<0.1s"],
  [99, "<0.1s"],
  [100, "0.1s"],
  [3_249, "3.2s"],
  [9_999, "9.9s"],
  [10_000, "10s"],
  [12_900, "12s"],
  [59_999, "59s"],
  [60_000, "1m 0s"],
  [102_000, "1m 42s"],
  [3_599_999, "59m 59s"],
  [3_900_000, "1h 5m"],
])("%d ms reads as %s", (ms, text) => {
  expect(formatElapsed(ms)).toBe(text)
})

test.each<[number, string | null]>([
  [0, null],
  [999, null],
  [1_000, "1.0s"],
  [12_900, "12s"],
])("a row says of %d ms %p", (ms, text) => {
  expect(rowElapsed(ms)).toBe(text)
})

function page() {
  const state = { now: 0, hidden: false, timers: 0, started: 0 }
  let tick: (() => void) | null = null
  let visibility: (() => void) | null = null
  const clock = createClock({
    now: () => state.now,
    every: (run, ms) => {
      expect(ms).toBe(TICK_MS)
      tick = run
      state.timers++
      state.started++
      return () => {
        tick = null
        state.timers--
      }
    },
    hidden: () => state.hidden,
    onVisibility: (changed) => {
      visibility = changed
    },
  })
  return {
    clock,
    state,
    advance(ms: number) {
      state.now += ms
      tick?.()
    },
    hide(hidden: boolean) {
      state.hidden = hidden
      visibility?.()
    },
  }
}

/** An element that counts how often its text is written. */
function element() {
  const shown = { text: null as string | null, writes: 0 }
  return {
    shown,
    target: {
      get textContent() {
        return shown.text
      },
      set textContent(text: string | null) {
        shown.text = text
        shown.writes++
      },
    },
  }
}

test("one timer serves every clock, writes a clock only when what it reads changes, and stops with the last", () => {
  const { clock, state, advance } = page()
  const fast = element()
  const slow = element()
  state.now = 20_000

  const stopFast = clock.watch(fast.target, 19_000)
  const stopSlow = clock.watch(slow.target, 0)
  advance(TICK_MS)
  advance(TICK_MS)

  expect(state.timers).toBe(1)
  expect(fast.shown).toEqual({ text: "1.2s", writes: 3 })
  expect(slow.shown).toEqual({ text: "20s", writes: 1 })
  stopFast()
  expect(state.timers).toBe(1)
  stopSlow()
  expect(state.timers).toBe(0)
  expect(state.started).toBe(1)
})

test("a hidden page stops the timer, and showing it again catches every clock up at once", () => {
  const { clock, state, advance, hide } = page()
  const { shown, target } = element()
  clock.watch(target, 0)

  hide(true)
  advance(5_000)
  expect(state.timers).toBe(0)
  expect(shown.text).toBe("<0.1s")
  hide(false)

  expect(state.timers).toBe(1)
  expect(shown.text).toBe("5.0s")
})

test("a clock watched while the page is hidden shows its time and starts no timer", () => {
  const { clock, state, hide } = page()
  const { shown, target } = element()
  state.now = 4_000
  hide(true)

  clock.watch(target, 1_000)

  expect(shown.text).toBe("3.0s")
  expect(state.timers).toBe(0)
})
