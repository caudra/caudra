import { useSyncExternalStore } from "react"

export interface ChoiceSetting<Choice extends string> {
  /** The choice, as the hook every reader follows at once. */
  use: () => Choice
  set: (next: Choice) => void
}

/** One of `choices` this browser remembers under `key`, `fallback` until one is made. A choice
 * the browser refuses to store lasts until the page reloads. */
export function choiceSetting<Choice extends string>(key: string, choices: readonly Choice[], fallback: Choice): ChoiceSetting<Choice> {
  const listeners = new Set<() => void>()
  let chosen: Choice | null = null
  const saved = () => {
    try {
      const stored = localStorage.getItem(key)
      return choices.find((choice) => choice === stored) ?? fallback
    } catch {
      return fallback
    }
  }
  const read = () => (chosen ??= saved())
  const subscribe = (listener: () => void) => {
    listeners.add(listener)
    return () => void listeners.delete(listener)
  }
  return {
    use: () => useSyncExternalStore(subscribe, read, read),
    set: (next) => {
      chosen = next
      try {
        localStorage.setItem(key, next)
      } catch {
        // The current page still follows the choice.
      }
      for (const listener of listeners) listener()
    },
  }
}
