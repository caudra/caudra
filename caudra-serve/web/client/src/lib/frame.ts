/** How long a flush waits for a frame before it runs without one: a hidden tab draws none. */
export const FRAME_WAIT_MS = 100

export interface FrameEnv {
  /** Runs `run` before the next paint; null where the page has no frames. */
  requestFrame: ((run: () => void) => number) | null
  cancelFrame?: (frame: number) => void
  /** Runs `run` after `ms`, unless the cancel it returns runs first. */
  setTimeout: (run: () => void, ms: number) => () => void
}

/** Runs what it is given once, at the next frame or after `FRAME_WAIT_MS`, whichever comes first. */
export function frameScheduler(env: FrameEnv): (run: () => void) => void {
  return (run) => {
    let ran = false
    const once = () => {
      if (ran) return
      ran = true
      cancel()
      run()
    }
    const cancel = env.setTimeout(() => {
      if (frame !== undefined) env.cancelFrame?.(frame)
      once()
    }, FRAME_WAIT_MS)
    const frame = env.requestFrame?.(once)
  }
}
