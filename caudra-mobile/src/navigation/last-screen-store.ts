import * as SecureStore from "expo-secure-store"

import { parseLastScreen, type LastScreen } from "~/navigation/last-screen"

export const LAST_SCREEN_KEY = "caudra.last-screen"

/** What the key held when this process first read it, until the opener takes it. */
let launch: LastScreen | null | undefined
/** What the key holds, as far as this process knows. */
let kept: string | null = null

function readOnce() {
  if (launch !== undefined) return
  try {
    kept = SecureStore.getItem(LAST_SCREEN_KEY)
  } catch (error) {
    console.warn("Caudra could not read the screen to reopen", error)
  }
  launch = parseLastScreen(kept)
}

/** Keeps the screen `text` records for the next cold start, or none for null. */
export function keepLastScreen(text: string | null) {
  readOnce()
  if (text === kept) return
  kept = text
  const writing = text === null ? SecureStore.deleteItemAsync(LAST_SCREEN_KEY) : SecureStore.setItemAsync(LAST_SCREEN_KEY, text)
  writing.catch((error: unknown) => console.warn("Caudra could not save the screen to reopen", error))
}

/** Keeps none, while `text` is still the screen kept. */
export function dropLastScreen(text: string) {
  if (kept === text) keepLastScreen(null)
}

/** The screen shown when the app last left the foreground, the first time this process asks, and null after. */
export function takeLaunchScreen(): LastScreen | null {
  readOnce()
  const taken = launch ?? null
  launch = null
  return taken
}
