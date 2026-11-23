import type { ShareLimits, SharedContent } from "../../modules/intents"

export interface ShareNative {
  takeShared(limits: ShareLimits): Promise<SharedContent | null>
  releaseShared(id: string): void
}

/**
 * Shows one share at a time and releases the files of each once JavaScript is done with them. A newer share
 * replaces the one shown, unless the sheet is reading its files: then it waits until the sheet finishes.
 */
export function createShareQueue(native: ShareNative, limits: ShareLimits, show: (shared: SharedContent | null) => void) {
  let shown: SharedContent | null = null
  let waiting: SharedContent | null = null
  let reading = false

  function arrived(next: SharedContent) {
    if (reading) {
      if (waiting !== null) native.releaseShared(waiting.id)
      waiting = next
      return
    }
    if (shown !== null) native.releaseShared(shown.id)
    shown = next
    show(next)
  }

  return {
    /** Takes the share that waits; true when one did. */
    take(): Promise<boolean> {
      return native.takeShared(limits).then(
        (next) => {
          if (next !== null) arrived(next)
          return next !== null
        },
        (error: unknown) => {
          console.warn("Caudra could not take what was shared", error)
          return false
        }
      )
    },
    /** The sheet started reading `item`'s files. */
    reading(item: SharedContent) {
      if (item === shown) reading = true
    },
    /** The sheet is done with `item`, delivered or dismissed. */
    finish(item: SharedContent) {
      if (item !== shown) return
      native.releaseShared(item.id)
      reading = false
      shown = waiting
      waiting = null
      show(shown)
    },
  }
}

export type ShareQueue = ReturnType<typeof createShareQueue>
