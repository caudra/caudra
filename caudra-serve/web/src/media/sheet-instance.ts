import type * as Glue from "@ironcalc/wasm"
import type { Model } from "@ironcalc/wasm"

import { EngineStopped, fault } from "./sheet-faults"
import { compileEngine, engine } from "./sheet-wasm"

/** The half of a model's `free()` that never reaches the wasm: the model forgets its memory and
 * leaves the glue's finalizer, so collecting it never calls a stopped engine. */
const FORGET = "__destroy_into_raw"
const FREE = "free"
const BLANK_LOCALE = "en"
const BLANK_LANGUAGE = "en"
const BLANK_ZONE = "UTC"

type Forgettable = Model & Record<typeof FORGET, () => number>

let compiled: Promise<WebAssembly.Module> | null = null

/** Compiles the engine once per page. A compile that failed is tried again by the next view. */
export function compiledEngine(): Promise<WebAssembly.Module> {
  compiled ??= compileEngine().catch((error: unknown) => {
    compiled = null
    throw error
  })
  return compiled
}

/** A view's own engine: a wasm instance no other view calls, so a trap in it stops this view alone.
 * The first call that faults stops it: `onStop` hears it, its models forget their memory, and every
 * later call throws `EngineStopped` without reaching the wasm. */
export class ViewEngine {
  private halted = false
  private readonly models = new Set<Model>()
  private readonly glue: typeof Glue
  private readonly onStop: () => void

  private constructor(glue: typeof Glue, onStop: () => void) {
    this.glue = glue
    this.onStop = onStop
  }

  static async start(onStop: () => void): Promise<ViewEngine> {
    const module = await compiledEngine()
    const glue = engine()
    await glue.default({ module_or_path: module })
    return new ViewEngine(glue, onStop)
  }

  get stopped(): boolean {
    return this.halted
  }

  /** The workbook `bytes` in this engine, in `language`. Its `free()` does nothing once the engine
   * stopped. */
  open(bytes: Uint8Array, language: string): Model {
    const model = this.call(() => this.glue.Model.fromBytes(bytes, language))
    this.models.add(model)
    return new Proxy(model, {
      get: (target, property, receiver) => {
        const value: unknown = Reflect.get(target, property, receiver)
        if (property === FREE) return () => this.free(target)
        if (typeof value !== "function") return value
        return (...args: unknown[]) => this.call(() => Reflect.apply(value, target, args))
      },
    })
  }

  private free(model: Model) {
    if (!this.models.delete(model)) return
    this.call(() => model.free())
  }

  private call<Result>(run: () => Result): Result {
    if (this.halted) throw new EngineStopped()
    try {
      return run()
    } catch (error) {
      if (fault(error)) this.stop()
      throw error
    }
  }

  private stop() {
    this.halted = true
    for (const model of this.models) (model as Forgettable)[FORGET]()
    this.models.clear()
    this.onStop()
  }
}

/** A workbook named `name` with one empty sheet, in the engine's encoding, in the browser's time zone. */
export async function blankWorkbook(name: string): Promise<Uint8Array<ArrayBuffer>> {
  const module = await compiledEngine()
  const glue = engine()
  await glue.default({ module_or_path: module })
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone || BLANK_ZONE
  const model = new glue.Model(name, BLANK_LOCALE, zone, BLANK_LANGUAGE)
  try {
    return new Uint8Array(model.toBytes())
  } finally {
    model.free()
  }
}
