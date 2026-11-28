import { expect, test } from "bun:test"

import { EngineStopped, fault, guardedExports, SharedEngine, stopping } from "./sheet-faults"

const OUT_OF_STACK = "Maximum call stack size exceeded."
/** The smallest wasm module: its magic number and version. */
const MODULE = new WebAssembly.Module(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]))
const MEMORY = new WebAssembly.Memory({ initial: 1 })

/** A stand-in for one engine's glue: its free function `tokens` answers which engine it is, or
 * traps on the engines started before the one `trapping` numbers. */
class Glue {
  module: unknown = null
  readonly id: number
  constructor(id: number) {
    this.id = id
  }
  async default(input?: { module_or_path?: unknown }) {
    this.module = input?.module_or_path ?? null
  }
  initSync({ module }: { module: WebAssembly.Module }) {
    this.module = module
  }
  tokens(trapping: number): number {
    if (this.id < trapping) throw new WebAssembly.RuntimeError("unreachable")
    return this.id
  }
}

/** A shared engine on stand-in glues, the glues it started, and what each of two views heard. */
function served() {
  const shared = new SharedEngine()
  const heard = [0, 0]
  shared.subscribe(() => heard[0]++)
  shared.subscribe(() => heard[1]++)
  const started: Glue[] = []
  const glue = shared.serve(() => {
    const next = new Glue(started.length)
    started.push(next)
    return next
  })
  return { shared, heard, started, glue, tokens: glue.free("tokens") as (trapping: number) => number }
}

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

test("once a call faults an instance, its exports never reach it again, and the glue's frees, in finally or of an object, do nothing", () => {
  const reached: string[] = []
  const exports = guardedExports({
    run: (trap: boolean) => {
      reached.push("run")
      if (trap) throw new WebAssembly.RuntimeError("unreachable")
    },
    __wbindgen_free: () => reached.push("free"),
    __wbindgen_malloc: () => reached.push("malloc"),
    __wbg_model_free: () => reached.push("model free"),
    memory: MEMORY,
  } as unknown as WebAssembly.Exports)
  const run = exports.run as (trap: boolean) => void
  const glued = (trap: boolean) => {
    try {
      run(trap)
    } finally {
      ;(exports.__wbindgen_free as () => void)()
    }
  }

  glued(false)
  expect(() => glued(true)).toThrow(WebAssembly.RuntimeError)
  ;(exports.__wbg_model_free as () => void)()
  expect(() => (exports.__wbindgen_malloc as () => void)()).toThrow(EngineStopped)
  expect(() => run(false)).toThrow(EngineStopped)
  expect([reached, exports.memory]).toEqual([["run", "free", "run"], MEMORY])
})

test("a fault in a free function starts a new instance on the same wasm, which answers the call, and no view hears a stop", async () => {
  const { shared, heard, started, glue, tokens } = served()
  await glue.init({ module_or_path: MODULE })

  expect(tokens(0)).toBe(0)
  expect(tokens(1)).toBe(1)
  expect(tokens(0)).toBe(1)
  expect([heard, shared.stopped(), started.map(({ module }) => module)]).toEqual([[0, 0], false, [MODULE, MODULE]])
})

test("a call that faults the new instance too throws, and leaves another new one for every later call", async () => {
  const { shared, heard, started, glue, tokens } = served()
  await glue.init({ module_or_path: MODULE })

  expect(() => tokens(Infinity)).toThrow(WebAssembly.RuntimeError)
  expect(tokens(0)).toBe(2)
  expect([heard, shared.stopped(), started.length]).toEqual([[0, 0], false, 3])
})

test("with no compiled wasm to start another on, a fault in a free function stops the engine for every view", async () => {
  const { shared, heard, glue, tokens } = served()
  await glue.init()

  expect(() => tokens(1)).toThrow(WebAssembly.RuntimeError)
  expect(() => tokens(0)).toThrow(EngineStopped)
  expect([heard, shared.stopped()]).toEqual([[1, 1], true])
})
