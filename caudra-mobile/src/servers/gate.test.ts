import { expect, test } from "bun:test"

import { createGate } from "./gate"

const ABORTED = "gave up"

test("an open gate lets requests through at once", async () => {
  expect(await createGate().pass()).toBeUndefined()
})

test("a closed gate holds requests until it opens", async () => {
  const gate = createGate()
  gate.close()
  let passed = false
  const waiting = gate.pass().then(() => (passed = true))
  await Promise.resolve()
  expect(passed).toBe(false)
  gate.open()
  await waiting
  expect(passed).toBe(true)
})

test("a held request whose signal aborts fails with its reason", async () => {
  const gate = createGate()
  gate.close()
  const abort = new AbortController()
  const waiting = gate.pass(abort.signal)
  abort.abort(new Error(ABORTED))
  await expect(waiting).rejects.toThrow(ABORTED)
})

test("a held request lets go of its signal once the gate opens", async () => {
  const gate = createGate()
  gate.close()
  const abort = new AbortController()
  const removed: string[] = []
  const remove = abort.signal.removeEventListener.bind(abort.signal)
  abort.signal.removeEventListener = (type: string, listener: EventListenerOrEventListenerObject | null) => {
    removed.push(type)
    remove(type, listener)
  }
  const waiting = gate.pass(abort.signal)
  gate.open()
  await waiting
  expect(removed).toEqual(["abort"])
})

test("closing twice still opens with one open", async () => {
  const gate = createGate()
  gate.close()
  const waiting = gate.pass()
  gate.close()
  gate.open()
  expect(await waiting).toBeUndefined()
})
