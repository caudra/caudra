import { useSyncExternalStore } from "react"

import { isFailure, problemOf } from "@/chat/tools/model"
import type { Turns } from "@/chat/turns"
import type { ToolCallState } from "@/chat/types"

/** How much finished work a session's timeline keeps open. */
export type Density = "auto" | "compact" | "expanded"

export const DENSITIES: readonly Density[] = ["auto", "compact", "expanded"]
export const DENSITY_GROUP = "Density"
export const DENSITY_LABELS: Record<Density, string> = { auto: "Auto", compact: "Compact", expanded: "Expanded" }
export const DENSITY_NOTES: Record<Density, string> = {
  auto: "Work that was open while it ran folds when the next prompt starts.",
  compact: "Work that was open while it ran folds when its turn ends.",
  expanded: "Every call in a run shows, and nothing folds until you fold it.",
}
export const DENSITY_KEY = "caudra-chat-density-v1"
/** More sessions than one browser keeps open, so the choice for one in use is never dropped. */
const MAX_SESSIONS = 256

const listeners = new Set<() => void>()
let chosen: Map<string, Density> | null = null

/** What this browser stored, or null where it refuses to be read. */
function saved(): Map<string, Density> | null {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(DENSITY_KEY) ?? "{}")
    if (typeof stored !== "object" || stored === null) return new Map()
    return new Map(Object.entries(stored).filter((entry): entry is [string, Density] => DENSITIES.includes(entry[1])))
  } catch {
    return null
  }
}

const densities = () => (chosen ??= saved() ?? new Map())

function changed() {
  for (const listener of listeners) listener()
}

/** Follows a choice another tab of this browser made. */
function heard(event: StorageEvent) {
  if (event.key !== DENSITY_KEY && event.key !== null) return
  chosen = saved() ?? chosen
  changed()
}

function subscribe(listener: () => void) {
  if (listeners.size === 0) window.addEventListener("storage", heard)
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
    if (listeners.size === 0) window.removeEventListener("storage", heard)
  }
}

/** The density chosen for `sessionId` in this browser, `auto` until one is.
 * A child's conversation (`<parent>/<subagent>`) follows its parent's. */
export function useDensity(sessionId: string): Density {
  const owner = sessionId.split("/", 1)[0]
  const read = () => densities().get(owner) ?? "auto"
  return useSyncExternalStore(subscribe, read, read)
}

/** Chooses `density` for `sessionId` over what the browser stored last, so
 * another tab's choices for other sessions stay. A choice the browser
 * refuses to store lasts until the page reloads. */
export function setDensity(sessionId: string, density: Density) {
  const next = saved() ?? new Map(densities())
  next.delete(sessionId)
  if (density !== "auto") next.set(sessionId, density)
  if (next.size > MAX_SESSIONS) next.delete(next.keys().next().value!)
  chosen = next
  try {
    localStorage.setItem(DENSITY_KEY, JSON.stringify(Object.fromEntries(next)))
  } catch {
    // The page still follows the choice.
  }
  changed()
}

/** Whether a call stays in sight when the work around it folds: it failed,
 * finished but went wrong, ran with arguments the response then changed, was
 * cancelled, or was left behind. Cancelled and left behind are not failed,
 * but neither hides. */
export function standsOut(call: ToolCallState): boolean {
  return call.execution === "cancelled" || call.provenance === "abandoned" || isFailure(call) || problemOf(call) !== null || call.revised === true
}

/** Whether work in the turn `turnId` that was open only because it ran folds
 * now: once a prompt started a later turn (Auto), once the turn ended
 * (Compact), or never (Expanded). */
export function foldsAway(turns: Turns, turnId: string | undefined, density: Density): boolean {
  const turn = turnId === undefined ? undefined : turns.byId[turnId]
  if (turn === undefined || turn.state === "running" || density === "expanded") return false
  if (density === "compact") return true
  for (let index = turns.order.length - 1; index >= 0 && turns.order[index] !== turnId; index--) {
    if (turns.byId[turns.order[index]].prompt !== null) return true
  }
  return false
}
