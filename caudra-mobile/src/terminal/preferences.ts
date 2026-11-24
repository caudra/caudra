import * as SecureStore from "expo-secure-store"
import { z } from "zod"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

export const PREFERENCES_KEY = "caudra.terminal-preferences"

const preferencesSchema = z.object({
  /** Volume down holds Ctrl and volume up Fn for the next key. */
  volumeKeys: z.boolean(),
  /** Back sends Escape instead of leaving the terminal. */
  backSendsEscape: z.boolean(),
  /** The extra keys and the bell tap. */
  haptics: z.boolean(),
})

/** How this device's terminals take keys and give feedback. */
export type TerminalPreferences = z.output<typeof preferencesSchema>

export const DEFAULT_PREFERENCES: TerminalPreferences = { volumeKeys: false, backSendsEscape: false, haptics: true }

/** The stored preferences over the defaults, so a preference added later starts at its default. */
function storedPreferences(): TerminalPreferences {
  try {
    const text = SecureStore.getItem(PREFERENCES_KEY)
    return text === null ? DEFAULT_PREFERENCES : { ...DEFAULT_PREFERENCES, ...preferencesSchema.partial().parse(JSON.parse(text)) }
  } catch (error) {
    console.warn("Caudra could not read the terminal preferences", error)
    return DEFAULT_PREFERENCES
  }
}

let preferences: StoreApi<TerminalPreferences> | null = null

/** The device's terminal preferences, read from the secure store once on first use. */
export function terminalPreferences(): StoreApi<TerminalPreferences> {
  return (preferences ??= createStore(storedPreferences))
}

export function chooseTerminalPreference<Key extends keyof TerminalPreferences>(key: Key, value: TerminalPreferences[Key]) {
  const store = terminalPreferences()
  store.setState({ [key]: value })
  SecureStore.setItemAsync(PREFERENCES_KEY, JSON.stringify(store.getState())).catch((error: unknown) =>
    console.warn("Caudra could not save the terminal preferences", error)
  )
}

export function useTerminalPreference<Key extends keyof TerminalPreferences>(key: Key): TerminalPreferences[Key] {
  return useStore(terminalPreferences(), (state) => state[key])
}
