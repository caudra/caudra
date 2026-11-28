import { afterEach, beforeEach, expect, jest, test } from "bun:test"

import { Refused } from "@/lib/api"
import { SAVE_CONFLICTS } from "@/media/sheet"
import { EngineStopped } from "./sheet-faults"
import { EDIT_POLL_MS, SAVE_DELAY_MS, SheetSaver, type SheetEngine, type WriteSheet } from "./sheet-saver"

const LOADED = "a".repeat(64)
const FIRST_SAVE = "b".repeat(64)
const SECOND_SAVE = "c".repeat(64)
const RELOADED = "d".repeat(64)
const STALE = "The file changed since it was read; reload it before saving"
const OFFLINE = "The network is down."
const PRECONDITION_FAILED = 412

class Engine implements SheetEngine {
  readonly edits: number[] = []
  private queued = 0

  edit(value: number) {
    this.edits.push(value)
    this.queued++
  }

  flushSendQueue() {
    const queue = new Uint8Array(this.queued > 0 ? 2 : 1)
    this.queued = 0
    return queue
  }

  toBytes() {
    return new Uint8Array(this.edits)
  }
}

type Call = { bytes: number[]; base: string; answer: (hash: string) => void; refuse: (error: unknown) => void }

let calls: Call[]
let engine: Engine
let saver: SheetSaver

const write: WriteSheet = (bytes, base) => new Promise((resolve, reject) => calls.push({ bytes: [...bytes], base, answer: resolve, refuse: reject }))

beforeEach(() => {
  jest.useFakeTimers()
  calls = []
  engine = new Engine()
  saver = new SheetSaver()
  saver.adopt(engine, LOADED, write)
  saver.setEditable(true)
})

afterEach(() => {
  saver.release(engine)
  jest.useRealTimers()
})

async function settle() {
  await new Promise((resolve) => setImmediate(resolve))
}

/** Edits `values` and lets the view see them. */
function edit(...values: number[]) {
  for (const value of values) engine.edit(value)
  jest.advanceTimersByTime(EDIT_POLL_MS)
}

test("edits save a second after the last of them, over the version the view loaded", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS / 2)
  edit(2)
  expect(saver.state()).toEqual({ status: "unsaved" })
  jest.advanceTimersByTime(SAVE_DELAY_MS - 1)
  await settle()
  expect(calls).toHaveLength(0)

  jest.advanceTimersByTime(1)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([[[1, 2], LOADED]])
  expect(saver.state()).toEqual({ status: "saving" })

  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(saver.state()).toEqual({ status: "saved" })
  expect(saver.version).toBe(FIRST_SAVE)
  expect(saver.knows(FIRST_SAVE)).toBe(true)
})

test("the view knows the version its edits build on, and one its save wrote until it takes the answer, never an earlier one", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  saver.know(FIRST_SAVE)
  expect([saver.knows(LOADED), saver.knows(FIRST_SAVE)]).toEqual([true, true])

  calls[0].answer(FIRST_SAVE)
  await settle()
  expect([saver.knows(LOADED), saver.knows(FIRST_SAVE)]).toEqual([false, true])
})

test("one save runs at a time, and the edits made during it go in one save after it", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  edit(2)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  edit(3)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls).toHaveLength(1)

  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([
    [[1], LOADED],
    [[1, 2, 3], FIRST_SAVE],
  ])
  calls[1].answer(SECOND_SAVE)
  await settle()
  expect(saver.version).toBe(SECOND_SAVE)
})

test.each([...SAVE_CONFLICTS])("a save the file refuses with %p keeps the edits in the view, and only a save asked for tries again", async (status) => {
  const refusal = new Refused(STALE, status)
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  calls[0].refuse(refusal)
  await settle()
  expect(saver.state()).toEqual({ status: "conflict", error: refusal })

  edit(2)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls).toHaveLength(1)
  expect(saver.clean()).toBe(false)

  const asked = saver.save()
  await settle()
  calls[1].refuse(refusal)
  await expect(asked).rejects.toBe(refusal)
  expect(calls[1].bytes).toEqual([1, 2])
})

test("a save that failed for another reason is tried again a second after the next edit", async () => {
  const failure = new Error(OFFLINE)
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  calls[0].refuse(failure)
  await settle()
  expect(saver.state()).toEqual({ status: "failed", error: failure })

  edit(2)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([
    [[1], LOADED],
    [[1, 2], LOADED],
  ])
})

test("what the engine queues while the view is read-only is never saved", async () => {
  saver.setEditable(false)
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()

  expect(calls).toHaveLength(0)
  expect(saver.state()).toEqual({ status: "saved" })
  expect(saver.clean()).toBe(true)
})

test.each<[string, boolean, number[][]]>([
  ["an edit made just before the view turns read-only is saved", true, [[1]]],
  ["what the engine queued while the view was read-only stays dropped once it takes edits again", false, []],
])("%s", async (_name, editable, saved) => {
  saver.setEditable(editable)
  engine.edit(1)
  saver.setEditable(!editable)
  jest.advanceTimersByTime(EDIT_POLL_MS + SAVE_DELAY_MS)
  await settle()

  expect(calls.map(({ bytes }) => bytes)).toEqual(saved)
})

test("a view that goes saves the edits it holds before its engine is freed, and answers none once the file holds them", async () => {
  engine.edit(1)
  const released = saver.release(engine)
  engine.edit(2)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([[[1], LOADED]])

  calls[0].answer(FIRST_SAVE)
  expect(await released).toBeNull()
})

test.each([
  ["before the view goes", true],
  ["as the view goes", false],
])("a view whose save the file refuses %s saves nothing more, and answers its edits with the refusal", async (_when, refusedFirst) => {
  const refusal = new Refused(STALE, PRECONDITION_FAILED)
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  if (refusedFirst) calls[0].refuse(refusal)
  await settle()
  const released = saver.release(engine)
  calls[0].refuse(refusal)

  expect(await released).toEqual({ bytes: new Uint8Array([1]), error: refusal })
  expect(calls).toHaveLength(1)
})

test("a view that goes while its save fails for another reason saves every edit once more, and answers them when that save fails too", async () => {
  const failure = new Error(OFFLINE)
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  engine.edit(2)
  const released = saver.release(engine)
  calls[0].refuse(failure)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([
    [[1], LOADED],
    [[1, 2], LOADED],
  ])

  calls[1].refuse(failure)
  expect(await released).toEqual({ bytes: new Uint8Array([1, 2]), error: failure })
})

/** Starts a save of the edit 1, makes the edit 2 while it is on its way, lets the view go, and
 * shows the engine of the view's next file in its place before that save answers. */
async function releasedDuringSave() {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  engine.edit(2)
  const released = saver.release(engine)
  const next = new Engine()
  saver.adopt(next, RELOADED, write)
  return { released, next }
}

test("a view that goes while its save is on its way, then shows another engine, writes the edits made since over the version that save wrote", async () => {
  const { released, next } = await releasedDuringSave()
  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([
    [[1], LOADED],
    [[1, 2], FIRST_SAVE],
  ])

  calls[1].answer(SECOND_SAVE)
  expect(await released).toBeNull()
  saver.release(next)
})

test("a view that goes while its save is on its way, then shows another engine, answers its edits with the refusal when the file refuses that save", async () => {
  const refusal = new Refused(STALE, PRECONDITION_FAILED)
  const { released, next } = await releasedDuringSave()
  calls[0].refuse(refusal)

  expect(await released).toEqual({ bytes: new Uint8Array([1, 2]), error: refusal })
  expect(calls).toHaveLength(1)
  saver.release(next)
})

test("the version a view's last save wrote as it went is news to the engine the view shows next", async () => {
  engine.edit(1)
  const released = saver.release(engine)
  await settle()
  const next = new Engine()
  saver.adopt(next, RELOADED, write)
  saver.know(FIRST_SAVE)
  calls[0].answer(FIRST_SAVE)

  expect(await released).toBeNull()
  expect([saver.version, saver.knows(FIRST_SAVE)]).toEqual([RELOADED, false])
  saver.release(next)
})

test("a reload drops the edits the earlier engine held, and the answer of its save, whose version is then news to the view", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  const reloaded = new Engine()
  saver.adopt(reloaded, RELOADED, write)
  saver.know(FIRST_SAVE)
  calls[0].answer(FIRST_SAVE)
  await settle()

  expect(saver.version).toBe(RELOADED)
  expect(saver.state()).toEqual({ status: "saved" })
  expect(saver.knows(FIRST_SAVE)).toBe(false)
  saver.release(reloaded)
})

test("once its engine stopped, the view says so even after the save on its way lands, rejects a save, and asks that engine nothing again", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  engine.edit(2)
  const asked = jest.spyOn(engine, "flushSendQueue")

  saver.halt()
  calls[0].answer(FIRST_SAVE)
  await settle()
  jest.advanceTimersByTime(EDIT_POLL_MS + SAVE_DELAY_MS)
  await expect(saver.save()).rejects.toBeInstanceOf(EngineStopped)

  expect(saver.state()).toEqual({ status: "stopped" })
  expect([asked.mock.calls.length, calls.length, saver.clean(), saver.release(engine)]).toEqual([0, 1, true, null])
})

test("a view that shows a new engine after the old one stopped saves again", async () => {
  saver.halt()
  engine = new Engine()
  saver.adopt(engine, RELOADED, write)

  edit(3)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()

  expect(calls.map(({ bytes, base }) => [bytes, base])).toEqual([[[3], RELOADED]])
  expect(saver.state()).toEqual({ status: "saving" })
})

test("a save that lands before the view asked the engine for an edit made during it never says saved", async () => {
  edit(1)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  engine.edit(2)

  calls[0].answer(FIRST_SAVE)
  await settle()

  expect(saver.state()).toEqual({ status: "unsaved" })
})
