import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"
import type { AppState, TokenStorage } from "@/store"
import type { DomFallbackReason, Tab, ViewerKind } from "@/browser/schema"
import { browserProjectKey } from "@/center/model"
import type { BrowserNews } from "@/events/stream"
import type { NodeId } from "@/lib/node"
import { canonicalNodeKey } from "@/lib/node-id"
import { shared } from "@/lib/share"
import { scopeHasProject } from "@/store/projects"

const VIEW_KEY = "caudra-browser-view"
export const RECENTS_KEY = "caudra-browser-recent"
export const MAX_RECENTS = 8
/** The addresses worth opening again: a blank page or the browser's own pages are not. */
const RECORDED = /^(https?|file):/i
export type BrowserFallback = DomFallbackReason | "frameFailed"

const recentPageSchema = z.strictObject({ url: z.string(), title: z.string() })
const recentsSchema = z.record(z.string(), z.array(recentPageSchema))
export type RecentPage = z.infer<typeof recentPageSchema>

function storedRecents(storage: TokenStorage): Record<string, RecentPage[]> {
  try {
    const parsed = recentsSchema.safeParse(JSON.parse(storage.getItem(RECENTS_KEY) ?? "{}"))
    return parsed.success ? Object.fromEntries(Object.entries(parsed.data).map(([key, pages]) => [canonicalNodeKey(key), pages])) : {}
  } catch {
    return {}
  }
}

export interface BrowserState {
  browserView: ViewerKind
  browserFallbacks: Record<string, BrowserFallback>
  /** The pages each project's browser has open, by `browserProjectKey`. */
  browserPages: Record<string, Tab[]>
  chooseBrowserView: (kind: ViewerKind, tab: string | null) => void
  fallbackBrowserView: (tab: string, reason: BrowserFallback) => void
  /** Records the pages `project`'s browser has open. A page new to the
   * layout opens behind the shown tab, and a page gone closes its tab. */
  reportBrowserPages: (node: NodeId, project: string, pages: Tab[]) => void
  /** What the event stream last told of each project's browser, by
   * `browserProjectKey`. */
  browserNews: Record<string, BrowserNews>
  hearBrowser: (news: BrowserNews) => void
  /** The pages each project's browser showed last, newest first, by `browserProjectKey`. */
  browserRecents: Record<string, RecentPage[]>
  recordBrowserPage: (node: NodeId, project: string, page: RecentPage) => void
}

export function createBrowserSlice(
  storage: TokenStorage
): StateCreator<AppState, [], [], BrowserState> {
  let browserView: ViewerKind = "dom"
  try {
    if (storage.getItem(VIEW_KEY) === "screencast") browserView = "screencast"
  } catch {}
  return (set, get) => ({
    browserView,
    browserFallbacks: {},
    browserPages: {},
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
      })),
    reportBrowserPages: (node, project, pages) => {
      set((state) => ({ browserPages: { ...state.browserPages, [browserProjectKey(node, project)]: pages } }))
      get().reconcileCenterTabs(
        (tab) =>
          tab.kind === "browser" &&
          tab.node === node &&
          tab.project === project &&
          !pages.some((page) => page.id === tab.page),
        scopeHasProject(get(), node, project) ? pages.map((page) => ({ kind: "browser", node, project, page: page.id })) : []
      )
    },
    browserNews: {},
    hearBrowser: (news) =>
      set((state) => {
        const key = browserProjectKey(news.node, news.project)
        const kept = shared(state.browserNews[key], news)
        return kept === state.browserNews[key] ? state : { browserNews: { ...state.browserNews, [key]: kept } }
      }),
    browserRecents: storedRecents(storage),
    recordBrowserPage: (node, project, page) => {
      if (!RECORDED.test(page.url)) return
      const key = browserProjectKey(node, project)
      const pages = get().browserRecents[key] ?? []
      if (pages[0]?.url === page.url && pages[0].title === page.title) return
      const browserRecents = {
        ...get().browserRecents,
        [key]: [page, ...pages.filter((shown) => shown.url !== page.url)].slice(0, MAX_RECENTS),
      }
      set({ browserRecents })
      try {
        storage.setItem(RECENTS_KEY, JSON.stringify(browserRecents))
      } catch {}
    },
  })
}
