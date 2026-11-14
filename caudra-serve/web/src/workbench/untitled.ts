import { z } from "zod"

import type { TokenStorage } from "@/store/shell"

export const UNTITLED_KEY = "caudra-untitled"
const WRITE_DELAY_MS = 400

const storedSchema = z.record(z.string(), z.string())

/** The text of the untitled files, kept in this browser until each is saved or closed. */
export interface UntitledDrafts {
  text: (nonce: string) => string
  /** Takes `text` now and keeps it once typing pauses. */
  set: (nonce: string, text: string) => void
  drop: (nonce: string) => void
  /** Keeps every text that waits for a pause in typing. */
  flush: () => void
  /** Whether the browser refused to keep the latest text of `nonce`. */
  unkept: (nonce: string) => boolean
  subscribe: (listener: () => void) => () => void
}

function parse(text: string | null): Record<string, string> {
  if (text === null) return {}
  try {
    return storedSchema.parse(JSON.parse(text))
  } catch {
    return {}
  }
}

/** The drafts `storage` keeps, less those of untitled files `kept` no longer names. */
export function untitledDrafts(storage: TokenStorage, kept: Set<string>): UntitledDrafts {
  let stored: Record<string, string> = {}
  try {
    stored = parse(storage.getItem(UNTITLED_KEY))
  } catch {
    // Storage that refuses keeps the drafts for this page only.
  }
  const texts = new Map(Object.entries(stored).filter(([nonce]) => kept.has(nonce)))
  const dropped = new Set(Object.keys(stored).filter((nonce) => !kept.has(nonce)))
  const refused = new Set<string>()
  const listeners = new Set<() => void>()
  let timer: ReturnType<typeof setTimeout> | null = null
  const notify = () => {
    for (const listener of listeners) listener()
  }
  /** Writes over what another page of this browser kept only the drafts this page holds or dropped. */
  const write = () => {
    if (timer !== null) clearTimeout(timer)
    timer = null
    const before = refused.size
    try {
      const merged = { ...parse(storage.getItem(UNTITLED_KEY)), ...Object.fromEntries(texts) }
      for (const nonce of dropped) delete merged[nonce]
      if (Object.keys(merged).length === 0) storage.removeItem(UNTITLED_KEY)
      else storage.setItem(UNTITLED_KEY, JSON.stringify(merged))
      dropped.clear()
      refused.clear()
    } catch {
      for (const nonce of texts.keys()) refused.add(nonce)
    }
    if (refused.size !== before) notify()
  }
  if (dropped.size > 0) write()
  if (typeof window !== "undefined") window.addEventListener("pagehide", () => timer !== null && write())
  return {
    text: (nonce) => texts.get(nonce) ?? "",
    set: (nonce, text) => {
      if (texts.get(nonce) === text) return
      const had = texts.has(nonce) && texts.get(nonce) !== ""
      texts.set(nonce, text)
      if (timer !== null) clearTimeout(timer)
      timer = setTimeout(write, WRITE_DELAY_MS)
      if (had !== (text !== "")) notify()
    },
    drop: (nonce) => {
      if (!texts.delete(nonce)) return
      dropped.add(nonce)
      refused.delete(nonce)
      write()
      notify()
    },
    flush: () => {
      if (timer !== null) write()
    },
    unkept: (nonce) => refused.has(nonce),
    subscribe: (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
  }
}
