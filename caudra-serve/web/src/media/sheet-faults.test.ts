import { expect, test } from "bun:test"

import { EngineStopped, fault, SharedEngine, stopping } from "./sheet-faults"

const OUT_OF_STACK = "Maximum call stack size exceeded."

function named(name: string): Error {
  const error = new Error(OUT_OF_STACK)
  error.name = name
  return error
}

test.each([
  ["a wasm trap", new WebAssembly.RuntimeError("unreachable"), true],
  ["Chromium's stack out", new RangeError(OUT_OF_STACK), true],
  ["Firefox's stack out", named("InternalError"), true],
  ["a formula the engine refused", new Error("Invalid defined name formula"), false],
  ["a call to a stopped engine", new EngineStopped(), false],
])("whether %s faults the engine", (_case, error, faults) => {
  expect(fault(error)).toBe(faults)
  expect(stopping(error)).toBe(faults || error instanceof EngineStopped)
})

test("a fault stops the shared engine once for every view, and no call reaches it after", () => {
  const shared = new SharedEngine()
  let heard = 0
  shared.subscribe(() => heard++)
  let calls = 0
  const call = shared.guarded((trap: boolean) => {
    calls++
    if (trap) throw new WebAssembly.RuntimeError("unreachable")
    return calls
  })

  expect(call(false)).toBe(1)
  expect(() => call(true)).toThrow(WebAssembly.RuntimeError)
  expect(() => call(false)).toThrow(EngineStopped)
  expect([shared.stopped(), heard, calls]).toEqual([true, 1, 2])
})

test("an error that leaves the shared engine fit to call never stops it", () => {
  const shared = new SharedEngine()
  const call = shared.guarded(() => {
    throw new Error("Invalid sheet name")
  })

  expect(call).toThrow("Invalid sheet name")
  expect(shared.stopped()).toBe(false)
})
