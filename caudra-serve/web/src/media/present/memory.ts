import { MAX_SLIDE_NUMBER, MAX_STEP } from "@/drawing/slide-limits"
import type { FileSource } from "@/media/model"
import { wholeIn } from "./link"
import type { Place } from "./navigation"

/** Where the page keeps the slide each deck was last presented at. */
export const PLACES_KEY = "caudra-present-places"
/** How many decks the page keeps a slide for, the latest presented first. */
export const MAX_PLACES = 50

interface Remembered extends Place {
  deck: string
}

/** What names the deck `source` holds among those the page remembers a slide for. */
export function deckKey(source: FileSource): string {
  return JSON.stringify([source.node ?? null, source.worktreeId ?? null, source.path])
}

/** The slide the deck `deck` was last presented at, or null when the page keeps none. */
export function rememberedPlace(storage: Pick<Storage, "getItem">, deck: string): Place | null {
  const found = remembered(storage).find((entry) => entry.deck === deck)
  return found ? { id: found.id, slide: found.slide, step: found.step } : null
}

/** Keeps `place` as the slide the deck `deck` was last presented at, forgetting the decks presented
 * longest ago past `MAX_PLACES`. */
export function rememberPlace(storage: Pick<Storage, "getItem" | "setItem">, deck: string, place: Place) {
  const kept = [{ deck, ...place }, ...remembered(storage).filter((entry) => entry.deck !== deck)].slice(0, MAX_PLACES)
  try {
    storage.setItem(PLACES_KEY, JSON.stringify(kept))
  } catch {
    // Private browsing and full storage only lose where Present resumes.
  }
}

function remembered(storage: Pick<Storage, "getItem">): Remembered[] {
  try {
    const value: unknown = JSON.parse(storage.getItem(PLACES_KEY) ?? "[]")
    return Array.isArray(value) ? value.filter(isRemembered) : []
  } catch {
    return []
  }
}

function isRemembered(value: unknown): value is Remembered {
  if (typeof value !== "object" || value === null) return false
  const { deck, id, slide, step } = value as Record<string, unknown>
  return typeof deck === "string" && (id === null || typeof id === "string") && wholeIn(slide, 0, MAX_SLIDE_NUMBER) !== null && wholeIn(step, 0, MAX_STEP) !== null
}
