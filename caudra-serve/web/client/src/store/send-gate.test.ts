import { expect, test } from "bun:test"

import { createSendGate, EVERY_SESSION, SAVES_TOO_SLOW, SEND_GATE_WAIT_MS, type Flush } from "@/store/send-gate"

const SESSION = "s1"
const OTHER_SESSION = "s2"
const SHEET = "/proj/budget.xlsx"
const OTHER_SHEET = "/proj/plan.xlsx"
const CONFLICT = "budget.xlsx changed on disk since it was opened"
const PASSED = "passed"

const never = () => new Promise<void>(() => undefined)
const neverFires = () => () => undefined

function deferred() {
  let resolve!: () => void
  const promise = new Promise<void>((settle) => (resolve = settle))
  return { promise, resolve }
}

/** A clock whose timers run only when told to. */
function clock() {
  const timers: { ms: number; run: () => void }[] = []
  return {
    setTimeout: (run: () => void, ms: number) => {
      const timer = { ms, run }
      timers.push(timer)
      return () => {
        const index = timers.indexOf(timer)
        if (index >= 0) timers.splice(index, 1)
      }
    },
    pending: () => timers.map((timer) => timer.ms),
    fire: () => timers.splice(0).forEach((timer) => timer.run()),
  }
}

function outcome(pass: Promise<void>): Promise<string> {
  return pass.then(
    () => PASSED,
    (error: Error) => error.message
  )
}

test("a pass flushes every save of its session, each time, and none of another session's", async () => {
  const gate = createSendGate(neverFires)
  const sheet = deferred()
  const flushed: string[] = []
  gate.register(SESSION, SHEET, () => (flushed.push(SHEET), sheet.promise))
  gate.register(SESSION, OTHER_SHEET, async () => void flushed.push(OTHER_SHEET))
  gate.register(OTHER_SESSION, SHEET, async () => void flushed.push(OTHER_SESSION))

  const first = outcome(gate.pass(SESSION))
  expect(flushed).toEqual([SHEET, OTHER_SHEET])
  sheet.resolve()

  expect(await first).toBe(PASSED)
  expect(await outcome(gate.pass(SESSION))).toBe(PASSED)
  expect(flushed).toEqual([SHEET, OTHER_SHEET, SHEET, OTHER_SHEET])
})

test.each<[string, Flush]>([
  ["rejects", () => Promise.reject(new Error(CONFLICT))],
  [
    "throws before it returns",
    () => {
      throw new Error(CONFLICT)
    },
  ],
])("a save that %s fails the pass with its reason, without waiting for the others", async (_, failing) => {
  const gate = createSendGate(neverFires)
  gate.register(SESSION, SHEET, never)
  gate.register(SESSION, OTHER_SHEET, failing)

  expect(await outcome(gate.pass(SESSION))).toBe(CONFLICT)
})

test("a save still running at the deadline fails the pass as too slow", async () => {
  const time = clock()
  const gate = createSendGate(time.setTimeout)
  gate.register(SESSION, SHEET, never)

  const pass = outcome(gate.pass(SESSION))
  expect(time.pending()).toEqual([SEND_GATE_WAIT_MS])
  time.fire()

  expect(await pass).toBe(SAVES_TOO_SLOW)
})

test("a pass that ends before the deadline cancels it", async () => {
  const time = clock()
  const gate = createSendGate(time.setTimeout)
  gate.register(SESSION, SHEET, async () => undefined)

  expect(await outcome(gate.pass(SESSION))).toBe(PASSED)
  expect(time.pending()).toEqual([])
})

test("a key flushes only what it registered last, which forgetting an earlier registration keeps", async () => {
  const gate = createSendGate(neverFires)
  const flushed: string[] = []
  const forgetFirst = gate.register(SESSION, SHEET, async () => void flushed.push("first"))
  gate.register(SESSION, SHEET, async () => void flushed.push("second"))
  forgetFirst()

  expect(gate.holds(SESSION)).toBe(true)
  expect(await outcome(gate.pass(SESSION))).toBe(PASSED)
  expect(flushed).toEqual(["second"])
})

test("a save for every session holds and flushes the prompts to each session, beside that session's own", async () => {
  const gate = createSendGate(neverFires)
  const flushed: string[] = []
  const forget = gate.register(EVERY_SESSION, SHEET, async () => void flushed.push(SHEET))
  gate.register(SESSION, OTHER_SHEET, async () => void flushed.push(OTHER_SHEET))
  expect([gate.holds(SESSION), gate.holds(OTHER_SESSION)]).toEqual([true, true])

  expect(await outcome(gate.pass(OTHER_SESSION))).toBe(PASSED)
  expect(flushed).toEqual([SHEET])
  expect(await outcome(gate.pass(SESSION))).toBe(PASSED)
  expect(flushed).toEqual([SHEET, OTHER_SHEET, SHEET])

  forget()
  expect([gate.holds(SESSION), gate.holds(OTHER_SESSION)]).toEqual([true, false])
})

test("a save for every session that fails refuses a prompt to any of them", async () => {
  const gate = createSendGate(neverFires)
  gate.register(EVERY_SESSION, SHEET, () => Promise.reject(new Error(CONFLICT)))

  expect(await outcome(gate.pass(OTHER_SESSION))).toBe(CONFLICT)
})

test("a session holds prompts only while a save is registered for it", () => {
  const gate = createSendGate(neverFires)
  expect(gate.holds(SESSION)).toBe(false)

  const forget = gate.register(SESSION, SHEET, never)
  expect([gate.holds(SESSION), gate.holds(OTHER_SESSION)]).toEqual([true, false])
  forget()
  forget()

  expect(gate.holds(SESSION)).toBe(false)
})
