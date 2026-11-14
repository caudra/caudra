import { z } from "zod"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const DETECT_LANGUAGE_PATH = "/api/detect-language"
/** The window the server's model reads. */
export const MAX_GUESS_BYTES = 4096
/** Shorter text the model guesses wrong too often to be worth sending. */
const MIN_LINES = 20
const MIN_CHARS = 400
/** The model's slugs the language list names otherwise. */
const SLUG_LANGUAGES: Record<string, string> = {
  asm: "Gas",
  gemfile: "Ruby",
  gemspec: "Ruby",
  gradle: "Groovy",
  objectivec: "Objective-C",
  vba: "VBScript",
}
const detectedSchema = z.object({ language: z.string().nullable() })

export type Guess = (text: string, signal?: AbortSignal) => Promise<string | null>

/** Whether `text` is long enough for the server's model to tell its language. */
export function guessable(text: string): boolean {
  if (text.length < MIN_CHARS) return false
  let lines = 0
  for (const line of text.split("\n")) {
    if (line.trim() !== "" && ++lines >= MIN_LINES) return true
  }
  return false
}

/** Asks the server which language the start of a text is in, as a name or
 * alias the language list knows; null when the model is unsure. Asks again
 * only when the start changed. */
export function guessLanguage(fetch: Fetch, storage: TokenStorage): Guess {
  const send = signedIn(fetch, storage)
  let last: { sample: string; language: string | null } | null = null
  return async (text, signal) => {
    const sample = text.slice(0, MAX_GUESS_BYTES)
    if (last?.sample === sample) return last.language
    const body = new TextEncoder().encode(sample).subarray(0, MAX_GUESS_BYTES)
    const response = await send(DETECT_LANGUAGE_PATH, { method: "POST", body, signal })
    const { language: slug } = detectedSchema.parse(await response.json())
    const language = slug === null ? null : SLUG_LANGUAGES[slug] ?? slug
    last = { sample, language }
    return language
  }
}
