import { expect, test } from "bun:test"

import { FRAME_WAIT_MS, frameScheduler } from "@/lib/frame"

function env(frames: boolean) {
  const frame: (() => void)[] = []
  const timers: { run: () => void; ms: number; cancelled: boolean }[] = []
  const schedule = frameScheduler({
    requestFrame: frames ? (run) => void frame.push(run) : null,
    setTimeout: (run, ms) => {
      const timer = { run, ms, cancelled: false }
      timers.push(timer)
      return () => {
        timer.cancelled = true
      }
    },
  })
  return { schedule, frame, timers }
}

test("a flush runs once at the next frame, and its wait is called off", () => {
  const { schedule, frame, timers } = env(true)
  let runs = 0
  schedule(() => runs++)
  expect(runs).toBe(0)
  frame[0]()
  expect(runs).toBe(1)
  expect(timers).toMatchObject([{ ms: FRAME_WAIT_MS, cancelled: true }])
  timers[0].run()
  expect(runs).toBe(1)
})

test("a flush runs after the wait when no frame comes, and a late frame runs nothing", () => {
  const { schedule, frame, timers } = env(true)
  let runs = 0
  schedule(() => runs++)
  timers[0].run()
  expect(runs).toBe(1)
  frame[0]()
  expect(runs).toBe(1)
})

test("a page without frames flushes after the wait", () => {
  const { schedule, timers } = env(false)
  let runs = 0
  schedule(() => runs++)
  timers[0].run()
  expect(runs).toBe(1)
})
