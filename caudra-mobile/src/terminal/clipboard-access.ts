import { z } from "zod"

import type { TokenStorage } from "@/store"

export const CLIPBOARD_ACCESS_KEY = "caudra-terminal-clipboard"

const choiceSchema = z.enum(["ask", "always", "never"])
const accessSchema = z.object({ write: choiceSchema, read: choiceSchema })

/** Whether a server's terminal programs may use the clipboard: ask each time, always, or never. */
export type ClipboardChoice = z.output<typeof choiceSchema>
/** What a server's terminal programs may do with the phone's clipboard through OSC 52. */
export type ClipboardAccess = z.output<typeof accessSchema>
export type ClipboardUse = keyof ClipboardAccess

export const CLIPBOARD_CHOICES = choiceSchema.options
export const DEFAULT_CLIPBOARD_ACCESS: ClipboardAccess = { write: "ask", read: "never" }

/** The choices kept in a server's storage over the defaults. */
export function clipboardAccess(storage: TokenStorage): ClipboardAccess {
  try {
    const text = storage.getItem(CLIPBOARD_ACCESS_KEY)
    return text === null ? DEFAULT_CLIPBOARD_ACCESS : { ...DEFAULT_CLIPBOARD_ACCESS, ...accessSchema.partial().parse(JSON.parse(text)) }
  } catch (error) {
    console.warn("Caudra could not read the terminal clipboard choices", error)
    return DEFAULT_CLIPBOARD_ACCESS
  }
}

export function chooseClipboardAccess(storage: TokenStorage, use: ClipboardUse, choice: ClipboardChoice) {
  storage.setItem(CLIPBOARD_ACCESS_KEY, JSON.stringify({ ...clipboardAccess(storage), [use]: choice }))
}
