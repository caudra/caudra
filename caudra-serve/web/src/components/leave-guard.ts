import { useContext, useEffect } from "react"

import { hasPrompt } from "@/composer/draft"
import { textField } from "#web/lib/word-delete"
import { StoreContext, type AppState } from "@/store"

/** Whether closing or reloading the page now likely comes from a slip, such as `Ctrl+W` meant to delete a word: a chat
 * tab's session has an unsent prompt, the focused field holds text, or a terminal is open. */
export function leaveNeedsAsking(
  state: Pick<AppState, "drafts"> & { center: Pick<AppState["center"], "tabs"> },
  focused: Element | null
): boolean {
  const tabs = Object.values(state.center.tabs)
  const field = textField(focused)
  return (
    tabs.some((tab) => tab.kind === "chat" && state.drafts[tab.session] !== undefined && hasPrompt(state.drafts[tab.session]!)) ||
    (field !== null && field.value !== "" && field.closest(".xterm") === null) ||
    tabs.some((tab) => tab.kind === "terminal" || tab.kind === "incognito")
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
    const flush = () => store.getState().untitled.flush()
    window.addEventListener("beforeunload", ask)
    window.addEventListener("pagehide", flush)
    return () => {
      window.removeEventListener("beforeunload", ask)
      window.removeEventListener("pagehide", flush)
    }
  }, [store])
}
