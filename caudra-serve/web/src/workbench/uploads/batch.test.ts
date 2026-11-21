import { expect, test } from "bun:test"

import { ALREADY_EXISTS, entriesOf, sampled, statsOf, withState, type Batch, type EntryState } from "./batch"

const file = (bytes: number) => new File(["x".repeat(bytes)], "file")
const SET = { files: [{ path: "a.txt", file: file(100) }, { path: "b.txt", file: file(300) }, { path: "c.txt", file: file(50) }], folders: ["empty"] }
const BLOCKED = "A folder is already there"

const batchOf = (replace: boolean): Batch => ({
  id: 1, target: "", place: "repo", phase: "running", cancelled: false, speed: null, sample: null,
  entries: entriesOf(SET, { existing: ["b.txt"], blocked: [{ path: "c.txt", reason: BLOCKED }] }, replace),
})

test.each<[string, boolean, EntryState, boolean]>([
  ["skipped", false, { kind: "skipped", reason: ALREADY_EXISTS }, false],
  ["replaced", true, { kind: "queued" }, true],
])("an existing file is %s as the user chose", (_, replace, state, replaces) => {
  const existing = batchOf(replace).entries.find(entry => entry.path === "b.txt")!
  expect(existing.state).toEqual(state)
  expect(existing.replace).toBe(replaces)
})

test("a path the server never writes fails before it is sent, and empty folders come first", () => {
  const { entries } = batchOf(true)
  expect(entries[0]).toMatchObject({ path: "empty", folder: true, state: { kind: "queued" } })
  expect(entries.find(entry => entry.path === "c.txt")!.state).toEqual({ kind: "failed", reason: BLOCKED })
})

test("the stats count only what is still to send or sent, by bytes", () => {
  let batch = withState(batchOf(true), "a.txt", { kind: "done" })
  batch = withState(batch, "b.txt", { kind: "sending", sent: 100 })
  const stats = statsOf(batch)
  expect(stats).toMatchObject({ files: 2, filesDone: 1, bytes: 400, bytesDone: 200, fraction: 0.5 })
  expect(stats.sending.map(entry => entry.path)).toEqual(["b.txt"])
  expect(stats.failed.map(entry => entry.path)).toEqual(["c.txt"])
})

test("the speed smooths samples at least a sample's span apart, and the time left follows it", () => {
  const sending = (sent: number) => withState(batchOf(true), "b.txt", { kind: "sending", sent })
  let batch = sampled(sending(0), 0)
  batch = sampled({ ...sending(100), sample: batch.sample }, 100)
  expect(batch.speed).toBeNull()
  batch = sampled({ ...sending(200), sample: batch.sample, speed: batch.speed }, 1000)
  expect(batch.speed).toBe(200)
  batch = sampled({ ...sending(300), sample: batch.sample, speed: batch.speed }, 2000)
  expect(batch.speed).toBeCloseTo(170)
  const { bytes, bytesDone, secondsLeft } = statsOf(batch)
  expect(secondsLeft).toBeCloseTo((bytes - bytesDone) / 170)
})
