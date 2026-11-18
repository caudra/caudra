import { expect, test } from "bun:test"

import type { SharedContent } from "../../modules/intents"
import { createShareQueue } from "./share-queue"

const LIMITS = { maxFiles: 1, maxBytes: 1 }
const FIRST = "first"
const SECOND = "second"
const THIRD = "third"

function setup() {
  const arriving: SharedContent[] = []
  const released: string[] = []
  const shown: (SharedContent | null)[] = []
  const queue = createShareQueue(
    { takeShared: async () => arriving.shift() ?? null, releaseShared: (id) => void released.push(id) },
    LIMITS,
    (shared) => void shown.push(shared)
  )
  const arrive = async (id: string) => {
    arriving.push({ id, text: id, subject: null, files: [], refusal: null })
    queue.take()
    await Bun.sleep(0)
  }
  const current = () => {
    const item = shown.at(-1)
    if (!item) throw new Error("no share is shown")
    return item
  }
  return { queue, arrive, released, shown: () => shown.map((item) => item?.id ?? null), current }
}

test("a newer share replaces one the sheet only shows, releasing its files", async () => {
  const { arrive, released, shown } = setup()
  await arrive(FIRST)
  await arrive(SECOND)
  expect(shown()).toEqual([FIRST, SECOND])
  expect(released).toEqual([FIRST])
})

test("shares arriving while the sheet reads one wait, and the newest is shown once the read one is released", async () => {
  const { queue, arrive, released, shown, current } = setup()
  await arrive(FIRST)
  const reading = current()
  queue.reading(reading)
  await arrive(SECOND)
  await arrive(THIRD)
  expect(shown()).toEqual([FIRST])
  expect(released).toEqual([SECOND])
  queue.finish(reading)
  expect(released).toEqual([SECOND, FIRST])
  expect(shown()).toEqual([FIRST, THIRD])
})

test("dismissing the last share releases it once and shows nothing", async () => {
  const { queue, arrive, released, shown, current } = setup()
  await arrive(FIRST)
  const dismissed = current()
  queue.finish(dismissed)
  queue.finish(dismissed)
  expect(released).toEqual([FIRST])
  expect(shown()).toEqual([FIRST, null])
})
