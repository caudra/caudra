/** How long a prompt waits for its session's saves before it is refused. */
export const SEND_GATE_WAIT_MS = 10_000
export const SAVES_TOO_SLOW = `saving took more than ${SEND_GATE_WAIT_MS / 1000} s`

/** Saves what a registrant holds unsaved, rejecting with why it could not. */
export type Flush = () => Promise<void>

/** The saves each session's prompts wait for, so the agent never reads a
 * file older than the one the person sees. */
export interface SendGate {
  /** Runs `flush` before each prompt to `sessionId` goes out. Registering
   * `key` again replaces its flush, and the returned function unregisters it. */
  register: (sessionId: string, key: string, flush: Flush) => () => void
  /** Whether a prompt to `sessionId` waits for a save. */
  holds: (sessionId: string) => boolean
  /** Runs every flush registered for `sessionId`. Rejects as soon as one
   * fails, or with `SAVES_TOO_SLOW` after `SEND_GATE_WAIT_MS`. */
  pass: (sessionId: string) => Promise<void>
}

export function createSendGate(setTimeout: (run: () => void, ms: number) => () => void): SendGate {
  const sessions = new Map<string, Map<string, { flush: Flush }>>()
  return {
    register: (sessionId, key, flush) => {
      const registered = { flush }
      const keyed = sessions.get(sessionId) ?? new Map<string, { flush: Flush }>()
      sessions.set(sessionId, keyed.set(key, registered))
      return () => {
        if (keyed.get(key) !== registered) return
        keyed.delete(key)
        if (keyed.size === 0) sessions.delete(sessionId)
      }
    },
    holds: (sessionId) => sessions.has(sessionId),
    pass: (sessionId) =>
      new Promise((resolve, reject) => {
        const flushes = [...(sessions.get(sessionId)?.values() ?? [])].map(({ flush }) => new Promise<void>((saved) => saved(flush())))
        const cancel = setTimeout(() => reject(new Error(SAVES_TOO_SLOW)), SEND_GATE_WAIT_MS)
        void Promise.all(flushes).then(() => resolve(), reject).finally(cancel)
      }),
  }
}
