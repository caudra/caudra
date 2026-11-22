import { expect, test } from "bun:test"

import { coalescedRead } from "./refresh"

const REFUSAL = "Session closed"

test("a burst refreshes once after the pending read, never concurrently", async () => {
  const replies = [Promise.withResolvers<number>(), Promise.withResolvers<number>()]
  const received: unknown[] = []
  let calls = 0
  const queue = coalescedRead(
    () => replies[calls++].promise,
    (value, error) => received.push([value, error])
  )
  const complete = queue.refresh()
  void queue.refresh()
  void queue.refresh()
  expect(calls).toBe(1)
  replies[0].resolve(1)
  await replies[0].promise
  expect(calls).toBe(2)
  replies[1].resolve(2)
  await complete
  expect(received).toEqual([
    [1, null],
    [2, null]
  ])
})

test("a closed or switched panel ignores an old response", async () => {
  const reply = Promise.withResolvers<number>()
  const received: unknown[] = []
  const queue = coalescedRead(
    () => reply.promise,
    (value) => received.push(value)
  )
  const complete = queue.refresh()
  queue.dispose()
  reply.resolve(1)
  await complete
  await queue.refresh()
  expect(received).toEqual([])
})

test("a refusal is visible and a later explicit refresh can recover", async () => {
  let fail = true
  const received: unknown[] = []
  const queue = coalescedRead(
    async () => {
      if (fail) throw new Error(REFUSAL)
      return 2
    },
    (value, error) => received.push([value, error])
  )
  await queue.refresh()
  fail = false
  await queue.refresh()
  expect(received).toEqual([
    [null, REFUSAL],
    [2, null]
  ])
})
