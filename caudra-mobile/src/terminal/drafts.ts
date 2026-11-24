import { z } from "zod"

import type { TokenStorage } from "@/store"

export const DRAFTS_KEY = "caudra-terminal-drafts"
/** The terminals whose drafts a server's storage keeps, the latest written last. */
export const MAX_DRAFTS = 16
/** A longer draft stays only while the screen lives, so one paste cannot swell the server's storage. */
export const MAX_DRAFT_LENGTH = 16_384

const draftsSchema = z.record(z.string(), z.string())

function storedDrafts(storage: TokenStorage): Record<string, string> {
  try {
    return draftsSchema.parse(JSON.parse(storage.getItem(DRAFTS_KEY) ?? "{}"))
  } catch (error) {
    console.warn("Caudra could not read the terminal drafts", error)
    return {}
  }
}

/** What the compose field of terminal `key` (`terminalKey`) held when last written, or "". */
export function terminalDraft(storage: TokenStorage, key: string): string {
  return storedDrafts(storage)[key] ?? ""
}

/** Keeps `text` as terminal `key`'s draft, or none when empty or too long, dropping the oldest past `MAX_DRAFTS`. */
export function keepTerminalDraft(storage: TokenStorage, key: string, text: string) {
  const drafts = storedDrafts(storage)
  delete drafts[key]
  if (text !== "" && text.length <= MAX_DRAFT_LENGTH) drafts[key] = text
  const entries = Object.entries(drafts).slice(-MAX_DRAFTS)
  if (entries.length === 0) storage.removeItem(DRAFTS_KEY)
  else storage.setItem(DRAFTS_KEY, JSON.stringify(Object.fromEntries(entries)))
}
