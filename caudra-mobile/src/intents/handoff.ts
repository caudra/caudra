import type { Draft } from "@/composer/draft"
import { randomId } from "@/lib/random-id"

let latest: { id: string; draft: Draft } | null = null

/** Keeps `draft` for the screen a route opens, too large for its address. Only the latest is kept. */
export function handOff(draft: Draft): string {
  latest = { id: randomId(), draft }
  return latest.id
}

/** The draft `handOff` kept under `id`, while it is the latest. */
export function handedOff(id: string): Draft | undefined {
  return latest?.id === id ? latest.draft : undefined
}
