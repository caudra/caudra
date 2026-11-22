/** How long after the app settles on the relay it first looks for a closer address. */
export const UPGRADE_FIRST_MS = 5000
/** How long it waits after the first look that found none, doubling after each one. */
export const UPGRADE_RETRY_MS = 30_000
/** The longest wait between two looks. */
export const UPGRADE_MAX_MS = 600_000

/** Where the look for a closer address stands: one runs or is due soon, or the last one found none. */
export type UpgradeState = "checking" | "relay-only"

export interface UpgradeDeps {
  /** Looks for a closer address that proves it is the paired server, and resolves to it, or to null. */
  look: () => Promise<string | null>
  /** Moves to `url`, which just proved itself. */
  found: (url: string) => void
  heard: (state: UpgradeState) => void
  later: (run: () => void, ms: number) => () => void
}

export interface Upgrade {
  /** Starts looking again from the first, short wait, and forgets any look in flight. */
  start: () => void
  /** Stops looking, and forgets any look in flight. */
  stop: () => void
}

/** Looks for a closer address while the app reaches its server through the relay, waiting longer after each look that finds none. */
export function createUpgrade({ look, found, heard, later }: UpgradeDeps): Upgrade {
  let run = 0
  let cancel: (() => void) | null = null
  let retryMs = UPGRADE_RETRY_MS

  function stop() {
    run += 1
    cancel?.()
    cancel = null
  }

  function wait(ms: number) {
    const current = run
    cancel = later(() => void lookNow(current), ms)
  }

  async function lookNow(current: number) {
    cancel = null
    heard("checking")
    const url = await look().catch(() => null)
    if (current !== run) return
    if (url !== null) {
      stop()
      found(url)
      return
    }
    heard("relay-only")
    wait(retryMs)
    retryMs = Math.min(retryMs * 2, UPGRADE_MAX_MS)
  }

  return {
    start: () => {
      stop()
      retryMs = UPGRADE_RETRY_MS
      heard("checking")
      wait(UPGRADE_FIRST_MS)
    },
    stop,
  }
}
