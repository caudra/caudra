import type { BreakdownKey, ChartSplit } from "@/usage/query"

/** How many colours the usage palette in theme.css holds, besides Other's neutral. */
export const PALETTE_SIZE = 20

const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193

/** The colours known keys always take, as palette slots counted from 1, so a provider, a purpose, or a token type looks
 * the same in every view. */
const FIXED: Partial<Record<BreakdownKey | ChartSplit, Record<string, number>>> = {
  provider: {
    google: 1, mistral: 2, openai: 3, anthropic: 4, zai: 5, openrouter: 6, decision: 7, copilot: 8, tensorx: 9,
    "copilot-enterprise": 11, deepseek: 12, "llama-cpp": 13, opencode: 15, aperture: 16, xai: 17, ollama: 18, synthetic: 19, chatgpt: 20,
  },
  purpose: {
    chat: 1, cache_warm: 2, learning: 3, compaction: 4, extract: 5, btw: 6, decision: 7, memory: 8, autopilot: 9, goal: 10,
    change_request: 11, incognito: 12, title: 14, browser: 15, computer: 16, structured: 17, tool_json_repair: 18, image: 19, embedding: 20,
  },
  token_type: { input: 1, output: 2, cache_read: 3, cache_creation: 6 },
}

function hash(key: string): number {
  let value = FNV_OFFSET
  for (let index = 0; index < key.length; index++) value = Math.imul(value ^ key.charCodeAt(index), FNV_PRIME)
  return value >>> 0
}

const byName = (left: string, right: string) => (left < right ? -1 : left > right ? 1 : 0)

/** Each key's palette slot, counted from 0. A key of `dimension` with a fixed colour takes it, and any other key takes
 * the slot its name picks among the slots no fixed colour of that dimension holds. When two keys on screen want the
 * same slot, a fixed key keeps it over a named one, and otherwise the key earlier by name keeps it; the other takes
 * the next free slot. So the same keys always get the same slots, on every device, whatever their order. */
export function colorSlots(dimension: BreakdownKey | ChartSplit, keys: Iterable<string>): Map<string, number> {
  const fixed = FIXED[dimension] ?? {}
  const reserved = new Set(Object.values(fixed).map((slot) => slot - 1))
  const open = Array.from({ length: PALETTE_SIZE }, (_, slot) => slot).filter((slot) => !reserved.has(slot))
  const isFixed = (key: string) => Object.hasOwn(fixed, key)
  const preferred = (key: string) => (isFixed(key) ? fixed[key]! - 1 : open[hash(key) % open.length]!)
  const ordered = [...new Set(keys)].sort((left, right) => Number(!isFixed(left)) - Number(!isFixed(right)) || byName(left, right))
  const assigned = new Map<string, number>()
  const taken = new Set<number>()
  const displaced: string[] = []
  for (const key of ordered) {
    const slot = preferred(key)
    if (taken.has(slot)) displaced.push(key)
    else {
      taken.add(slot)
      assigned.set(key, slot)
    }
  }
  for (const key of displaced) {
    const start = preferred(key)
    const free = Array.from({ length: PALETTE_SIZE }, (_, step) => (start + step) % PALETTE_SIZE).find((slot) => !taken.has(slot)) ?? start
    taken.add(free)
    assigned.set(key, free)
  }
  return assigned
}
