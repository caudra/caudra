import { useContext, useEffect } from "react"

import { hasPrompt } from "@/composer/draft"
import { textField } from "@/lib/word-delete"
import { StoreContext, type AppState } from "@/store"

/** Whether closing or reloading the page now likely comes from a slip, such as `Ctrl+W` meant to delete a word: the open
 * session has an unsent prompt, the focused field holds text, or a terminal is open. */
export function leaveNeedsAsking(
  state: Pick<AppState, "activeSessionId" | "drafts"> & { center: Pick<AppState["center"], "tabs"> },
  focused: Element | null
): boolean {
  const draft = state.activeSessionId === null ? undefined : state.drafts[state.activeSessionId]
  const field = textField(focused)
  return (
    (draft !== undefined && hasPrompt(draft)) ||
    (field !== null && field.value !== "" && field.closest(".xterm") === null) ||
    Object.values(state.center.tabs).some((tab) => tab.kind === "terminal")
  )
}

/** Has the browser ask before the page closes or reloads when `leaveNeedsAsking`. A browser tab closes on `Ctrl+W`
 * before the page sees the key, so asking is all the page can do there. */
export function useLeaveGuard() {
  const store = useContext(StoreContext)!
  useEffect(() => {
    const ask = (event: BeforeUnloadEvent) => {
      if (!leaveNeedsAsking(store.getState(), document.activeElement)) return
      event.preventDefault()
      event.returnValue = ""
    }
    window.addEventListener("beforeunload", ask)
    return () => window.removeEventListener("beforeunload", ask)
  }, [store])
}
