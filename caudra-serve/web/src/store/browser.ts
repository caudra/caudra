import type { StateCreator } from "zustand/vanilla"
import type { AppState, TokenStorage } from "@/store"
import type { DomFallbackReason, ViewerKind } from "@/browser/schema"

const VIEW_KEY = "caudra-browser-view"
export type BrowserFallback = DomFallbackReason | "frameFailed"

export interface BrowserState {
  browserView: ViewerKind
  browserFallbacks: Record<string, BrowserFallback>
  chooseBrowserView: (kind: ViewerKind, tab: string | null) => void
  fallbackBrowserView: (tab: string, reason: BrowserFallback) => void
}

export function createBrowserSlice(
  storage: TokenStorage
): StateCreator<AppState, [], [], BrowserState> {
  let browserView: ViewerKind = "screencast"
  try {
    if (storage.getItem(VIEW_KEY) === "dom") browserView = "dom"
  } catch {}
  return (set) => ({
    browserView,
    browserFallbacks: {},
    chooseBrowserView: (kind, tab) => {
      try {
        storage.setItem(VIEW_KEY, kind)
      } catch {}
      set((state) => {
        const browserFallbacks = { ...state.browserFallbacks }
        if (tab) delete browserFallbacks[tab]
        return { browserView: kind, browserFallbacks }
      })
    },
    fallbackBrowserView: (tab, reason) =>
      set((state) => ({
        browserFallbacks: { ...state.browserFallbacks, [tab]: reason }
      }))
  })
}
