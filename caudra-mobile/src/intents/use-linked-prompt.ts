import { useContext, useEffect, useRef } from "react"
import { router } from "expo-router"

import { EMPTY_DRAFT, joinedDrafts } from "@/composer/draft"
import { StoreContext } from "@/store"

/** Adds the prompt a session link carries to the end of that session's draft, once, and takes it out of the route. It never sends. */
export function useLinkedPrompt(sessionId: string, prompt: string) {
  const store = useContext(StoreContext)!
  const added = useRef<string | null>(null)
  useEffect(() => {
    if (prompt === "") added.current = null
    if (prompt === "" || added.current === prompt) return
    added.current = prompt
    const { drafts, setDraft } = store.getState()
    setDraft(sessionId, joinedDrafts(drafts[sessionId] ?? EMPTY_DRAFT, { text: prompt, attachments: [] }))
    router.setParams({ prompt: undefined })
  }, [store, sessionId, prompt])
}
