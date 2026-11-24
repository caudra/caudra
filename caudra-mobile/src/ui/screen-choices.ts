import * as SecureStore from "expo-secure-store"
import { z } from "zod"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

const choicesSchema = z.object({ terminal: z.boolean(), chat: z.boolean() })
const NONE: ScreenChoices = { terminal: false, chat: false }

/** A yes or no for each kind of screen, remembered on this device. */
export type ScreenChoices = z.output<typeof choicesSchema>
export type ScreenKind = keyof ScreenChoices

function storedChoices(key: string, subject: string): ScreenChoices {
  try {
    const text = SecureStore.getItem(key)
    return text === null ? NONE : choicesSchema.parse(JSON.parse(text))
  } catch (error) {
    console.warn(`Caudra could not read the ${subject} choices`, error)
    return NONE
  }
}

/** The device's `subject` choices, kept in the secure store under `key` and read once on first use. Each starts as no. */
export function screenChoices(key: string, subject: string) {
  let choices: StoreApi<ScreenChoices> | null = null
  const store = () => (choices ??= createStore(() => storedChoices(key, subject)))
  const choose = (kind: ScreenKind, value: boolean) => {
    store().setState({ [kind]: value })
    SecureStore.setItemAsync(key, JSON.stringify(store().getState())).catch((error: unknown) =>
      console.warn(`Caudra could not save the ${subject} choices`, error)
    )
  }
  return { store, choose }
}

export function useScreenChoice(choices: StoreApi<ScreenChoices>, kind: ScreenKind): boolean {
  return useStore(choices, (state) => state[kind])
}
