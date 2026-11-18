/** Holds requests while the app is in the background, and lets them all through once it returns. */
export interface Gate {
  /** Settles at once while open; else once opened, or with `signal`'s reason if it aborts first. */
  pass: (signal?: AbortSignal | null) => Promise<void>
  open: () => void
  close: () => void
}

export function createGate(): Gate {
  let opened: Promise<void> | null = null
  let release = () => {}

  return {
    pass: async (signal) => {
      if (opened === null) return
      if (!signal) return opened
      signal.throwIfAborted()
      const aborted = Promise.withResolvers<never>()
      const abort = () => aborted.reject(signal.reason)
      signal.addEventListener("abort", abort, { once: true })
      try {
        await Promise.race([opened, aborted.promise])
      } finally {
        signal.removeEventListener("abort", abort)
      }
    },
    open: () => {
      opened = null
      release()
    },
    close: () => {
      if (opened !== null) return
      opened = new Promise((resolve) => (release = resolve))
    },
  }
}
