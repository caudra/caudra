import { afterEach, beforeEach, expect, jest, test } from "bun:test"

import { Refused } from "@/lib/api"
import { DrawingSaver, SAVE_DELAY_MS } from "./drawing-saver"

const LOADED = "a".repeat(64)
const FIRST_SAVE = "b".repeat(64)
const SECOND_SAVE = "c".repeat(64)
const OPENED_TEXT = "opened"
const STALE = "The file changed since it was read; reload it before saving"
const OFFLINE = "The network is down."
const PRECONDITION_FAILED = 412
const SERVER_ERROR = 500

type Call = { text: string; base: string; answer: (hash: string) => void; refuse: (error: unknown) => void }

let calls: Call[]
let scene: string
let saver: DrawingSaver

beforeEach(() => {
  jest.useFakeTimers()
  calls = []
  scene = OPENED_TEXT
  saver = new DrawingSaver(LOADED, OPENED_TEXT, (text, base) => new Promise((resolve, reject) => calls.push({ text, base, answer: resolve, refuse: reject })))
  saver.attach(async () => scene)
})

afterEach(() => {
  saver.release()
  jest.useRealTimers()
})

async function settle() {
  await new Promise((resolve) => setImmediate(resolve))
}

/** The person changes the scene to `text`, which the editor reports as `signature`. */
function draw(text: string, signature: string) {
  saver.touch()
  scene = text
  saver.change(signature)
}

test("the changes the editor makes as it opens a file, however many and late, are no edit, so opening and closing writes nothing", async () => {
  for (const signature of ["1", "4", "4", "7"]) saver.change(signature)
  jest.advanceTimersByTime(SAVE_DELAY_MS * 3)
  await settle()

  expect(calls).toEqual([])
  expect(saver.state()).toEqual({ status: "saved" })
  expect(saver.clean()).toBe(true)
  expect(saver.release()).toBeNull()
})

test("a touch that changes nothing a save writes, such as a selection, is no edit", async () => {
  saver.change("7")
  saver.touch()
  saver.change("7")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()

  expect(calls).toEqual([])
  expect(saver.clean()).toBe(true)
})

test("edits save a second after the last of them, over the version the editor opened, and the saver knows the version it wrote", async () => {
  saver.change("7")
  draw("one", "8")
  jest.advanceTimersByTime(SAVE_DELAY_MS / 2)
  draw("two", "9")
  expect(saver.state()).toEqual({ status: "unsaved" })
  jest.advanceTimersByTime(SAVE_DELAY_MS - 1)
  await settle()
  expect(calls).toEqual([])

  jest.advanceTimersByTime(1)
  await settle()
  expect(calls.map(({ text, base }) => [text, base])).toEqual([["two", LOADED]])
  expect(saver.state()).toEqual({ status: "saving" })

  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(saver.state()).toEqual({ status: "saved" })
  expect(saver.saved).toEqual({ text: "two", hash: FIRST_SAVE })
  expect([saver.knows(LOADED), saver.knows(FIRST_SAVE), saver.knows(SECOND_SAVE)]).toEqual([true, true, false])
})

test("a save asked for, as a prompt asks before it goes, writes at once and resolves once the file holds the edits", async () => {
  draw("one", "8")
  let flushed = false
  const flush = saver.save().then(() => (flushed = true))
  await settle()
  expect(calls).toHaveLength(1)
  expect(flushed).toBe(false)

  calls[0].answer(FIRST_SAVE)
  await flush
  expect(saver.clean()).toBe(true)
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls, "the flush takes the place of the save the edit put off").toHaveLength(1)
})

test("a prompt's flush drains through an edit made while the save it waits for runs", async () => {
  draw("one", "8")
  let drained = false
  const drain = saver.drain().then(() => (drained = true))
  await settle()
  draw("two", "9")
  calls[0].answer(FIRST_SAVE)
  await settle()

  expect([drained, calls.map(({ text, base }) => [text, base])]).toEqual([
    false,
    [
      ["one", LOADED],
      ["two", FIRST_SAVE],
    ],
  ])
  calls[1].answer(SECOND_SAVE)
  await drain
  expect(saver.clean()).toBe(true)
})

test("a save writes the scene once the editor admits it, and only what it admits", async () => {
  let admit = (_text: string) => {}
  saver.attach(() => new Promise((resolve) => (admit = resolve)))
  draw("held", "8")
  const flush = saver.save()
  await settle()
  expect([calls, saver.state()]).toEqual([[], { status: "saving" }])

  admit("admitted")
  await settle()
  calls[0].answer(FIRST_SAVE)
  await flush
  expect(calls.map(({ text }) => text)).toEqual(["admitted"])
})

test("an edit undone back to the text the file holds writes nothing", async () => {
  draw(OPENED_TEXT, "8")
  await saver.save()

  expect(calls).toEqual([])
  expect(saver.state()).toEqual({ status: "saved" })
})

test("one save runs at a time, and the edits made during it go in one save over the version it wrote", async () => {
  draw("one", "8")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  draw("two", "9")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  draw("three", "10")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls).toHaveLength(1)

  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(calls.map(({ text, base }) => [text, base])).toEqual([
    ["one", LOADED],
    ["three", FIRST_SAVE],
  ])
  calls[1].answer(SECOND_SAVE)
  await settle()
  expect(saver.saved.hash).toBe(SECOND_SAVE)
})

test("a save the file refuses as stale keeps the edits, saves nothing more on its own, and only a save asked for tries again", async () => {
  const refusal = new Refused(STALE, PRECONDITION_FAILED)
  draw("one", "8")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  calls[0].refuse(refusal)
  await settle()
  expect(saver.state()).toEqual({ status: "conflict", error: refusal })

  draw("two", "9")
  jest.advanceTimersByTime(SAVE_DELAY_MS * 3)
  await settle()
  expect(calls).toHaveLength(1)
  expect(saver.state()).toEqual({ status: "conflict", error: refusal })

  const flush = saver.save()
  await settle()
  expect(calls.map(({ text, base }) => [text, base])).toEqual([
    ["one", LOADED],
    ["two", LOADED],
  ])
  calls[1].refuse(refusal)
  await expect(flush).rejects.toBe(refusal)
})

test("an editor that goes while the file refuses its edits as stale hands them back without trying again", async () => {
  const refusal = new Refused(STALE, PRECONDITION_FAILED)
  draw("one", "8")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  calls[0].refuse(refusal)
  await settle()
  draw("two", "9")

  expect(await saver.release()).toEqual({ text: "two", error: refusal })
  expect(calls).toHaveLength(1)
})

test("a save that fails for another reason says why, and the next save asked for writes the edits again", async () => {
  const failure = new Refused(OFFLINE, SERVER_ERROR)
  draw("one", "8")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  calls[0].refuse(failure)
  await settle()
  expect(saver.state()).toEqual({ status: "failed", error: failure })

  const flush = saver.save()
  await settle()
  calls[1].answer(FIRST_SAVE)
  await flush
  expect(calls.map(({ text, base }) => [text, base])).toEqual([
    ["one", LOADED],
    ["one", LOADED],
  ])
  expect(saver.state()).toEqual({ status: "saved" })
})

test("an editor that goes with edits saves them first, and changes after it went are no edits", async () => {
  draw("one", "8")
  const released = saver.release()
  await settle()
  calls[0].answer(FIRST_SAVE)

  expect(await released).toBeNull()
  draw("late", "9")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls).toHaveLength(1)
})

test.each<[string, () => Promise<unknown> | null]>([
  ["a save asked for", () => saver.drain()],
  ["the editor going", () => saver.release()],
])("input on its way into an editor that shows no edit yet is an edit, and %s writes it once the editor admits it", async (_, flush) => {
  let pending = true
  let admit = (_text: string) => {}
  saver.attach(
    () => new Promise((resolve) => (admit = resolve)),
    () => pending
  )
  expect(saver.clean()).toBe(false)
  const flushed = flush()
  await settle()

  pending = false
  admit("arrived")
  await settle()
  calls[0].answer(FIRST_SAVE)
  await flushed
  expect([calls.map(({ text }) => text), saver.clean()]).toEqual([["arrived"], true])
})

const AGENT_VERSION = "d".repeat(64)
const AGENT_TEXT = "agent"

test("a version the agent wrote, merged into an editor without edits, is the file's scene, so nothing saves", async () => {
  saver.change("1")
  saver.touch()
  saver.rebase(AGENT_VERSION, AGENT_TEXT, "2", false)
  saver.change("2")
  jest.advanceTimersByTime(SAVE_DELAY_MS * 3)
  await settle()

  expect(calls).toEqual([])
  expect([saver.clean(), saver.knows(AGENT_VERSION), saver.saved]).toEqual([true, true, { text: AGENT_TEXT, hash: AGENT_VERSION }])
})

test("the file back at a version the editor left for the agent's is news, though the editor opened it", () => {
  saver.rebase(AGENT_VERSION, AGENT_TEXT, "2", false)

  expect([saver.knows(AGENT_VERSION), saver.knows(LOADED)]).toEqual([true, false])
})

test("the versions the editor's saves wrote are its own until the file shows a later one", async () => {
  for (const [text, signature, hash] of [["one", "8", FIRST_SAVE], ["two", "9", SECOND_SAVE]]) {
    draw(text, signature)
    void saver.save()
    await settle()
    calls.at(-1)!.answer(hash)
    await saver.idle()
  }
  expect([LOADED, FIRST_SAVE, SECOND_SAVE].map((hash) => saver.knows(hash))).toEqual([true, true, true])

  saver.seen(FIRST_SAVE)
  expect([LOADED, FIRST_SAVE, SECOND_SAVE].map((hash) => saver.knows(hash))).toEqual([false, true, true])
  saver.seen(SECOND_SAVE)
  expect([LOADED, FIRST_SAVE, SECOND_SAVE].map((hash) => saver.knows(hash))).toEqual([false, false, true])
})

test("a read that finds the file back at the version it showed before a save still on its way is news once a second read finds it too", async () => {
  draw("one", "8")
  void saver.save()
  await settle()
  calls[0].answer(FIRST_SAVE)
  await saver.idle()

  expect([saver.seen(LOADED), saver.knows(LOADED)]).toEqual([true, true])
  expect([saver.seen(LOADED), saver.knows(LOADED)]).toEqual([false, false])
  expect([saver.seen(FIRST_SAVE), saver.knows(FIRST_SAVE)]).toEqual([false, true])
})

test("a read that finds the file back at its earlier version, then one that finds the save, takes the save as the version the file shows", async () => {
  draw("one", "8")
  void saver.save()
  await settle()
  calls[0].answer(FIRST_SAVE)
  await saver.idle()

  expect(saver.seen(LOADED)).toBe(true)
  expect([saver.seen(FIRST_SAVE), saver.knows(LOADED), saver.knows(FIRST_SAVE)]).toEqual([false, false, true])
})

test("a version the agent wrote, merged into an editor with edits, saves the merged scene over it a second later", async () => {
  draw("one", "8")
  scene = "merged"
  saver.rebase(AGENT_VERSION, AGENT_TEXT, "9", true)
  saver.change("9")
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()

  expect(calls.map(({ text, base }) => [text, base])).toEqual([["merged", AGENT_VERSION]])
})

test("a merge after a save the agent's write made stale clears the conflict and saves the edits over the agent's version", async () => {
  const refusal = new Refused(STALE, PRECONDITION_FAILED)
  draw("one", "8")
  const flush = saver.save().catch(() => {})
  await settle()
  calls[0].refuse(refusal)
  await saver.idle()
  await flush
  expect(saver.state()).toEqual({ status: "conflict", error: refusal })

  saver.rebase(AGENT_VERSION, AGENT_TEXT, "9", !saver.clean())
  expect(saver.state()).toEqual({ status: "unsaved" })
  jest.advanceTimersByTime(SAVE_DELAY_MS)
  await settle()
  expect(calls.map(({ base }) => base)).toEqual([LOADED, AGENT_VERSION])
})

test("idle waits for the save on its way and the one queued behind it", async () => {
  draw("one", "8")
  void saver.save()
  await settle()
  draw("two", "9")
  void saver.save().catch(() => {})
  let idle = false
  void saver.idle().then(() => (idle = true))
  calls[0].answer(FIRST_SAVE)
  await settle()
  expect(idle).toBe(false)
  calls[1].answer(SECOND_SAVE)
  await settle()
  expect(idle).toBe(true)
})
