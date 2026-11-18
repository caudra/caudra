import { expect, test } from "bun:test"

import { createWriteBehind } from "./write-behind"

const FIRST = "first"
const SECOND = "second"
const OFFLINE = "storage is busy"

function recorder() {
  const written: string[] = []
  const warned: string[] = []
  let failing = new Set<string>()
  const writes = createWriteBehind(
    async (id) => {
      if (failing.has(id)) throw new Error(OFFLINE)
      written.push(id)
    },
    (id) => void warned.push(id)
  )
  return { writes, written, warned, fail: (ids: string[]) => (failing = new Set(ids)) }
}

test("a flush writes each changed item once", async () => {
  const { writes, written } = recorder()
  writes.change(FIRST)
  writes.change(FIRST)
  writes.change(SECOND)
  await writes.flush()
  await writes.flush()
  expect(written).toEqual([FIRST, SECOND])
})

test("an item whose write failed is written again by the next flush", async () => {
  const { writes, written, warned, fail } = recorder()
  fail([FIRST])
  writes.change(FIRST)
  await writes.flush()
  expect(warned).toEqual([FIRST])
  fail([])
  await writes.flush()
  expect(written).toEqual([FIRST])
})

test("a flush waits for the writes a flush before it started", async () => {
  const held = Promise.withResolvers<void>()
  const started = Promise.withResolvers<void>()
  const finished: string[] = []
  const writes = createWriteBehind(
    async (id) => {
      if (id === FIRST) {
        started.resolve()
        await held.promise
      }
      finished.push(id)
    },
    () => {}
  )
  writes.change(FIRST)
  void writes.flush()
  await started.promise
  writes.change(SECOND)
  const second = writes.flush()
  held.resolve()
  await second
  expect(finished).toEqual([FIRST, SECOND])
})

test("a forgotten item is not written", async () => {
  const { writes, written } = recorder()
  writes.change(FIRST)
  writes.forget(FIRST)
  await writes.flush()
  expect(written).toEqual([])
})
