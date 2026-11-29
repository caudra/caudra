import { expect, test } from "bun:test"

import { turns } from "./turns"

const BUSY = "Too many tasks wait their turn."
const MAX_WAITING = 2
const ABORTED = new Error("The reader left.")
const FAILED = new Error("The task failed.")

/** A task that finishes once `release` runs, which logs when it starts and ends. */
function held(name: string, log: string[]) {
  let release = () => {}
  const gate = new Promise<void>((resolve) => (release = resolve))
  const run = async () => {
    log.push(`${name} starts`)
    await gate
    log.push(`${name} ends`)
    return name
  }
  return { run, release }
}

const signal = () => new AbortController().signal

/** Lets every reaction queued so far run. */
const settle = () => new Promise((resolve) => setImmediate(resolve))

test("tasks run one at a time in the order they came", async () => {
  const queue = turns(MAX_WAITING, BUSY)
  const log: string[] = []
  const tasks = ["first", "second"].map((name) => held(name, log))
  const results = tasks.map(({ run }) => queue.run(run, signal()))
  for (const { release } of tasks) release()

  expect(await Promise.all(results)).toEqual(["first", "second"])
  expect(log).toEqual(["first starts", "first ends", "second starts", "second ends"])
})

test("a task whose signal aborts while it waits settles at once with the reason, never runs, and frees its place", async () => {
  const queue = turns(MAX_WAITING, BUSY)
  const log: string[] = []
  const running = held("running", log)
  const drawn = queue.run(running.run, signal())
  const readers = Array.from({ length: MAX_WAITING }, () => new AbortController())
  const reasons: unknown[] = []
  for (const reader of readers) queue.run(async () => log.push("left"), reader.signal).catch((reason) => reasons.push(reason))

  for (const reader of readers) reader.abort(ABORTED)
  await settle()
  expect(reasons).toEqual(readers.map(() => ABORTED))
  const later = Array.from({ length: MAX_WAITING }, (_, index) => queue.run(async () => index, signal()))
  running.release()

  expect(await drawn).toBe("running")
  expect(await Promise.all(later)).toEqual([0, 1])
  expect(log).toEqual(["running starts", "running ends"])
})

test("a task past the most that may wait while one runs is refused as busy", async () => {
  const queue = turns(MAX_WAITING, BUSY)
  const running = held("running", [])
  const accepted = [queue.run(running.run, signal()), ...Array.from({ length: MAX_WAITING }, () => queue.run(async () => "waited", signal()))]

  await expect(queue.run(async () => "refused", signal())).rejects.toThrow(BUSY)
  running.release()
  expect(await Promise.all(accepted)).toEqual(["running", "waited", "waited"])
})

test("a task whose signal aborted already never waits", async () => {
  const queue = turns(MAX_WAITING, BUSY)
  const log: string[] = []

  await expect(queue.run(async () => log.push("ran"), AbortSignal.abort(ABORTED))).rejects.toBe(ABORTED)
  expect(log).toEqual([])
})

test("a task that fails settles with its error, and the next one still runs", async () => {
  const queue = turns(MAX_WAITING, BUSY)
  const failed = queue.run(async () => {
    throw FAILED
  }, signal())

  await expect(failed).rejects.toBe(FAILED)
  expect(await queue.run(async () => "next", signal())).toBe("next")
})
