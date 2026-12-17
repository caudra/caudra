import { createContext, useContext } from "react"

/** The snippets a call ran, by their text as written, as the server laid each out for reading. */
export const NO_SNIPPETS: Readonly<Record<string, string>> = {}
export const LaidOutSnippets = createContext(NO_SNIPPETS)

/** The snippet `source` as the server laid it out, else null. */
export function useLaidOutSnippet(source: string): string | null {
  const snippets = useContext(LaidOutSnippets)
  return Object.hasOwn(snippets, source) ? snippets[source]! : null
}
