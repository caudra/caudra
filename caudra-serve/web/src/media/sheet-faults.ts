/** The name of the error Firefox throws when a stack runs out. */
const INTERNAL_ERROR = "InternalError"
const STOPPED = "The spreadsheet engine stopped"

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

/** The engine IronCalc's workbook calls its free functions on, which every view of the page shares.
 * Once a call to it faults, it stops for every view: each later call throws `EngineStopped`
 * without reaching the wasm. */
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

  /** `call` on this engine. */
  guarded<Args extends unknown[], Result>(call: (...args: Args) => Result): (...args: Args) => Result {
    return (...args) => {
      if (this.halted) throw new EngineStopped()
      try {
        return call(...args)
      } catch (error) {
        if (fault(error)) {
          this.halted = true
          for (const listener of this.listeners) listener()
        }
        throw error
      }
    }
  }
}

export const sharedEngine = new SharedEngine()
