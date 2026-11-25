/** How long a prompt waits for its session's saves before it is refused. */
export const SEND_GATE_WAIT_MS = 10_000
export const SAVES_TOO_SLOW = `saving took more than ${SEND_GATE_WAIT_MS / 1000} s`
/** The scope of a save that a prompt to any session waits for, such as one of a file in a
 * worktree that every session there can read. */
export const EVERY_SESSION: unique symbol = Symbol("every session")

/** Saves what a registrant holds unsaved, rejecting with why it could not. */
export type Flush = () => Promise<void>
/** The prompts a save holds: those to one session, or with `EVERY_SESSION`, those to all. */
export type GateScope = string | typeof EVERY_SESSION

/** The saves each session's prompts wait for, so the agent never reads a
 * file older than the one the person sees. */
export interface SendGate {
  /** Runs `flush` before each prompt in `scope` goes out. Registering `key`
   * in a scope again replaces its flush, and the returned function
   * unregisters it. */
  register: (scope: GateScope, key: string, flush: Flush) => () => void
  /** Whether a prompt to `sessionId` waits for a save. */
  holds: (sessionId: string) => boolean
  /** Runs every flush registered for `sessionId` or for every session.
   * Rejects as soon as one fails, or with `SAVES_TOO_SLOW` after
   * `SEND_GATE_WAIT_MS`. */
  pass: (sessionId: string) => Promise<void>
}

export function createSendGate(setTimeout: (run: () => void, ms: number) => () => void): SendGate {
  const scopes = new Map<GateScope, Map<string, { flush: Flush }>>()
  return {
    register: (scope, key, flush) => {
      const registered = { flush }
      const keyed = scopes.get(scope) ?? new Map<string, { flush: Flush }>()
      scopes.set(scope, keyed.set(key, registered))
      return () => {
        if (keyed.get(key) !== registered) return
        keyed.delete(key)
        if (keyed.size === 0) scopes.delete(scope)
      }
    },
    holds: (sessionId) => scopes.has(sessionId) || scopes.has(EVERY_SESSION),
    pass: (sessionId) =>
      new Promise((resolve, reject) => {
        const registered = ([sessionId, EVERY_SESSION] as const).flatMap((scope) => [...(scopes.get(scope)?.values() ?? [])])
        const flushes = registered.map(({ flush }) => new Promise<void>((saved) => saved(flush())))
        const cancel = setTimeout(() => reject(new Error(SAVES_TOO_SLOW)), SEND_GATE_WAIT_MS)
        void Promise.all(flushes).then(() => resolve(), reject).finally(cancel)
      }),
  }
}
