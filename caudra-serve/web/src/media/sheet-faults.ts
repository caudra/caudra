/** The name of the error Firefox throws when a stack runs out. */
const INTERNAL_ERROR = "InternalError"
const STOPPED = "The spreadsheet engine stopped"
/** The glue's exports that free what it gave the wasm, `__wbindgen_free`, and each object's own,
 * which its finalizers call too. */
const FREE_EXPORT = /_free$/
/** How many times a call to the shared engine runs again on a new instance after one faulted: a
 * fault its text makes again is its own. */
const FREE_RETRIES = 1

/** A call to an engine that stopped, which never reaches its wasm. */
export class EngineStopped extends Error {
  constructor() {
    super(STOPPED)
    this.name = "EngineStopped"
  }
}

/** Whether `error` leaves the engine that threw it unfit to call again: a wasm trap, or a stack
 * that ran out, which Chromium throws as a RangeError and Firefox as an InternalError. Unwinding
 * from either leaves the engine's own stack short, so the next deep call traps. */
export function fault(error: unknown): boolean {
  return error instanceof WebAssembly.RuntimeError || error instanceof RangeError || (error instanceof Error && error.name === INTERNAL_ERROR)
}

/** Whether `error` came from an engine that stopped, as it stopped or after. */
export function stopping(error: unknown): boolean {
  return error instanceof EngineStopped || fault(error)
}

/** `exports`, an engine's wasm instance's, with each function guarded: after the first call that
 * faults, a call throws `EngineStopped` without reaching the instance, and freeing does nothing,
 * so the glue's own cleanup after the fault, which frees in `finally` and as objects are
 * collected, never re-enters it. */
export function guardedExports(exports: WebAssembly.Exports): WebAssembly.Exports {
  let halted = false
  const guarded: WebAssembly.Exports = {}
  for (const [name, value] of Object.entries(exports)) {
    guarded[name] =
      typeof value !== "function"
        ? value
        : (...args: unknown[]): unknown => {
            if (halted && FREE_EXPORT.test(name)) return undefined
            if (halted) throw new EngineStopped()
            try {
              return (value as (...args: unknown[]) => unknown)(...args)
            } catch (error) {
              if (fault(error)) halted = true
              throw error
            }
          }
  }
  return guarded
}

/** What the shared engine needs of an engine's glue: its init, and the init that starts a
 * replacement at once on the wasm the first was compiled from. */
export interface SharedGlue {
  default(input?: { module_or_path?: unknown }): Promise<unknown>
  initSync(input: { module: WebAssembly.Module }): unknown
}

/** The engine IronCalc's workbook calls its free functions on, which every view of the page shares.
 * They only read text, so a call that faults leaves its instance for a new one, which answers it,
 * and no view stops. A call that faults the new one too throws, to the view that made it. Only when
 * no new one starts does the engine stop for every view: each later call then throws
 * `EngineStopped` without reaching the wasm. */
export class SharedEngine {
  private halted = false
  private readonly listeners = new Set<() => void>()

  readonly stopped = (): boolean => this.halted

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  /** The glue's exports on instances from `start`: the first's values, its init as `init`, and
   * each free function by name from `free`, called on the instance that runs now. An instance a
   * free function faults is replaced on the wasm its init was given. */
  serve<Glue extends SharedGlue>(start: () => Glue) {
    let current = start()
    let module: WebAssembly.Module | null = null
    const restart = () => {
      if (module === null) return false
      const fresh = start()
      fresh.initSync({ module })
      current = fresh
      return true
    }
    return {
      first: current,
      init: async (input?: { module_or_path?: unknown }) => {
        const ready = await current.default(input)
        if (input?.module_or_path instanceof WebAssembly.Module) module = input.module_or_path
        return ready
      },
      free: (name: keyof Glue) => this.guarded((...args: unknown[]) => (current[name] as (...args: unknown[]) => unknown)(...args), restart),
    }
  }

  /** `call` on this engine, which `restart` answers whether it replaced after a fault. */
  guarded<Args extends unknown[], Result>(call: (...args: Args) => Result, restart: () => boolean = () => false): (...args: Args) => Result {
    return (...args) => {
      for (let retries = 0; ; retries++) {
        if (this.halted) throw new EngineStopped()
        try {
          return call(...args)
        } catch (error) {
          if (!fault(error)) throw error
          if (!restarted(restart)) {
            this.halted = true
            for (const listener of this.listeners) listener()
            throw error
          }
          if (retries === FREE_RETRIES) throw error
        }
      }
    }
  }
}

function restarted(restart: () => boolean): boolean {
  try {
    return restart()
  } catch {
    return false
  }
}

export const sharedEngine = new SharedEngine()
