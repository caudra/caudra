import { expect } from "bun:test"

/** A pure transition: what a message makes of a model, and the effects the
 * runtime is to run. */
export type Update<M, Msg, W, E extends { type: string }> = (model: M, msg: Msg, world: W) => { model: M; effects: readonly E[] }

interface Run<M, Msg, W, E extends { type: string }> {
  update: Update<M, Msg, W, E>
  /** What a change to the world is announced as. */
  worldChanged?: Msg
  model: M
  world: W
  pending: E[]
}

export type Step<M, Msg, W, E extends { type: string }> = (run: Run<M, Msg, W, E>) => void

/** Whether `actual` holds every field `partial` names, recursively. */
export function matches(actual: unknown, partial: unknown): boolean {
  if (partial === null || typeof partial !== "object") return Object.is(actual, partial)
  if (actual === null || typeof actual !== "object") return false
  if (Array.isArray(partial)) {
    return Array.isArray(actual) && actual.length === partial.length && partial.every((item, index) => matches(actual[index], item))
  }
  return Object.entries(partial).every(([key, value]) => matches((actual as Record<string, unknown>)[key], value))
}

function dispatch<M, Msg, W, E extends { type: string }>(run: Run<M, Msg, W, E>, msg: Msg) {
  const { model, effects } = run.update(run.model, msg, run.world)
  run.model = model
  run.pending.push(...effects)
}

function take<M, Msg, W, E extends { type: string }, T extends E["type"]>(
  run: Run<M, Msg, W, E>,
  type: T,
  partial: unknown
): Extract<E, { type: T }> {
  const index = run.pending.findIndex((effect) => effect.type === type && matches(effect, partial ?? {}))
  if (index < 0) {
    throw new Error(`No pending ${type} effect matches ${JSON.stringify(partial ?? {})}; pending: ${describe(run.pending)}`)
  }
  return run.pending.splice(index, 1)[0] as Extract<E, { type: T }>
}

function describe(effects: readonly { type: string }[]): string {
  return effects.length === 0 ? "none" : effects.map((effect) => JSON.stringify(effect)).join(", ")
}

/** Runs `steps` from `given` through `update`. Every effect an update
 * returns stays pending until a step accounts for it, and the story fails
 * when any is left unaccounted for at its end. Returns the last model. */
export function story<M, Msg, W, E extends { type: string }>(
  setup: { update: Update<M, Msg, W, E>; worldChanged?: Msg },
  given: { model: M; world: W },
  ...steps: Step<M, Msg, W, E>[]
): M {
  const run: Run<M, Msg, W, E> = { ...setup, model: given.model, world: given.world, pending: [] }
  for (const step of steps) step(run)
  if (run.pending.length > 0) throw new Error(`Effects left unaccounted for: ${describe(run.pending)}`)
  return run.model
}

/** The steps a story of one update is told in. */
export function steps<M, Msg, W, E extends { type: string }>() {
  type S = Step<M, Msg, W, E>
  return {
    message: (msg: Msg): S => (run) => dispatch(run, msg),
    model: (check: (model: M) => void): S => (run) => check(run.model),
    /** Changes the world, and tells the update so. */
    world: (change: Partial<W> | ((world: W) => W)): S => (run) => {
      run.world = typeof change === "function" ? change(run.world) : { ...run.world, ...change }
      if (run.worldChanged !== undefined) dispatch(run, run.worldChanged)
    },
    effects: {
      /** The pending effects are exactly `effects`, in order. */
      expectExact: (effects: E[]): S => (run) => {
        expect(run.pending).toEqual(effects)
        run.pending = []
      },
      /** One pending effect of `type` holds every field `partial` names. */
      expect: <T extends E["type"]>(type: T, partial?: Partial<Extract<E, { type: T }>> | Record<string, unknown>, check?: (effect: Extract<E, { type: T }>) => void): S => (run) => {
        const effect = take(run, type, partial)
        check?.(effect)
      },
      /** No pending effect is of `type`. */
      expectNo: (type: E["type"]): S => (run) => {
        const found = run.pending.filter((effect) => effect.type === type)
        if (found.length > 0) throw new Error(`Expected no ${type} effect, got ${describe(found)}`)
      },
      /** Takes one pending effect of `type`, as `expect` does, and
       * dispatches what it came back with. */
      resolve: <T extends E["type"]>(type: T, then: (effect: Extract<E, { type: T }>) => Msg, partial?: Partial<Extract<E, { type: T }>> | Record<string, unknown>): S => (run) => {
        dispatch(run, then(take(run, type, partial)))
      },
      /** Nothing is pending. */
      none: (): S => (run) => {
        if (run.pending.length > 0) throw new Error(`Expected no effects, got ${describe(run.pending)}`)
      },
      /** Drops every pending effect of `types`, or all of them. */
      ignore: (...types: E["type"][]): S => (run) => {
        run.pending = types.length === 0 ? [] : run.pending.filter((effect) => !types.includes(effect.type))
      },
    },
  }
}
