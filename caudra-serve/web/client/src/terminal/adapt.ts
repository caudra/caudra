import type { Mode } from "@/terminal/flow"

/** When a terminal shows the latest screen rather than every byte: as the
 * connection warrants, never, or always. */
export type ModeSetting = "adaptive" | "raw" | "sync"
export const MODE_SETTINGS: readonly ModeSetting[] = ["raw", "adaptive", "sync"]
export const DEFAULT_MODE: ModeSetting = "adaptive"

/** A round trip that switches an adaptive link to sync once it lasted
 * [`SLOW_FOR_MS`]. */
export const SLOW_ABOVE_MS = 150
export const SLOW_FOR_MS = 5000
/** A round trip that switches an adaptive link back to raw once it lasted
 * [`FAST_FOR_MS`]. */
export const FAST_BELOW_MS = 60
export const FAST_FOR_MS = 30_000
/** How many times the undrawn output may cross the low watermark within
 * [`BACKLOG_WINDOW_MS`] before an adaptive link switches to sync. */
export const BACKLOGS_TO_SYNC = 2
export const BACKLOG_WINDOW_MS = 30_000

export interface Adapt {
  setting: ModeSetting
  mode: Mode
  /** Since when every round trip measured said to switch, if they do. */
  since: number | null
  /** When the undrawn output lately crossed the low watermark upward. */
  backlogs: number[]
}

export type AdaptEvent =
  | { kind: "setting"; setting: ModeSetting }
  | { kind: "rtt"; srtt: number; now: number }
  /** The undrawn output crossed the low watermark upward. */
  | { kind: "backlog"; now: number }
  /** The socket closed because the page read too slowly: the server
   * closed it, or the page did once its screen fell past the high
   * watermark. */
  | { kind: "behind" }

export function startAdapt(setting: ModeSetting): Adapt {
  return { setting, mode: setting === "sync" ? "sync" : "raw", since: null, backlogs: [] }
}

/**
 * The next state of a link's choice of mode. A forced setting holds its
 * mode. An adaptive one starts raw, switches to sync on a round trip past
 * [`SLOW_ABOVE_MS`] for [`SLOW_FOR_MS`], on a backlog that keeps building,
 * or on a socket that fell behind, and switches back on a round trip below
 * [`FAST_BELOW_MS`] for [`FAST_FOR_MS`].
 */
export function adapt(state: Adapt, event: AdaptEvent): Adapt {
  if (event.kind === "setting") {
    const mode = event.setting === "adaptive" ? state.mode : event.setting
    return { ...startAdapt(event.setting), mode }
  }
  if (state.setting !== "adaptive") {
    return state
  }
  switch (event.kind) {
    case "rtt":
      return state.mode === "raw"
        ? sustained(state, event.srtt > SLOW_ABOVE_MS, SLOW_FOR_MS, event.now)
        : sustained(state, event.srtt < FAST_BELOW_MS, FAST_FOR_MS, event.now)
    case "backlog": {
      if (state.mode === "sync") {
        return state
      }
      const backlogs = [...state.backlogs.filter((at) => event.now - at < BACKLOG_WINDOW_MS), event.now]
      return backlogs.length >= BACKLOGS_TO_SYNC ? toggled(state) : { ...state, backlogs }
    }
    case "behind":
      return state.mode === "raw" ? toggled(state) : state
  }
}

/** Switches once `switching` held for `forMs`, counted from its first sample. */
function sustained(state: Adapt, switching: boolean, forMs: number, now: number): Adapt {
  if (!switching) {
    return { ...state, since: null }
  }
  const since = state.since ?? now
  return now - since >= forMs ? toggled(state) : { ...state, since }
}

function toggled(state: Adapt): Adapt {
  return { ...state, mode: state.mode === "raw" ? "sync" : "raw", since: null, backlogs: [] }
}
