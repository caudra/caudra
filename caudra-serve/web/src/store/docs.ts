import type { StateCreator } from "zustand/vanilla"

import { DOCS_HOME, samePlace, type DocsPlace } from "@/docs/address"
import { docsApi, type DocsContents, type DocsPage } from "@/docs/api"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** The manual the server shipped with, the place the Docs panel shows, and
 * the places before and after it. The same for every session, and kept while
 * the panel is closed, so it reopens where it was left. */
export interface DocsState {
  docsContents: DocsContents | null
  /** Each page read so far, by its slug. */
  docsPages: Record<string, DocsPage>
  docsError: string | null
  docsPlace: DocsPlace
  docsBack: DocsPlace[]
  docsForward: DocsPlace[]
  docsQuery: string
  loadDocsContents: () => Promise<void>
  loadDocsPage: (slug: string) => Promise<void>
  /** Moves to `place`, remembering the one left to go back to. */
  visitDocs: (place: DocsPlace) => void
  /** Moves one place back or forward, and says where, or null at either end. */
  stepDocs: (direction: "back" | "forward") => DocsPlace | null
  /** Moves to `section` of the page shown, as reading scrolls there, so
   * Back skips it. */
  settleDocs: (section: string | null) => DocsPlace
  setDocsQuery: (query: string) => void
}

export function createDocsSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], DocsState> {
  return (set, get) => {
    const api = docsApi(fetch, storage)
    const failed = (error: unknown) => set({ docsError: failureText(error, get().refresh) })

    return {
      docsContents: null,
      docsPages: {},
      docsError: null,
      docsPlace: DOCS_HOME,
      docsBack: [],
      docsForward: [],
      docsQuery: "",
      loadDocsContents: async () => {
        if (get().docsContents) return
        try {
          set({ docsContents: await api.contents(), docsError: null })
        } catch (error) {
          failed(error)
        }
      },
      loadDocsPage: async (slug) => {
        if (get().docsPages[slug]) return
        try {
          const page = await api.page(slug)
          set({ docsPages: { ...get().docsPages, [slug]: page }, docsError: null })
        } catch (error) {
          failed(error)
        }
      },
      visitDocs: (place) => {
        const { docsPlace, docsBack } = get()
        if (samePlace(place, docsPlace)) return
        set({ docsPlace: place, docsBack: [...docsBack, docsPlace], docsForward: [], docsError: null })
      },
      stepDocs: (direction) => {
        const { docsPlace, docsBack, docsForward } = get()
        const [from, to] = direction === "back" ? [docsBack, docsForward] : [docsForward, docsBack]
        const place = from.at(-1)
        if (!place) return null
        const moved = { docsPlace: place, docsError: null }
        set(
          direction === "back"
            ? { ...moved, docsBack: from.slice(0, -1), docsForward: [...to, docsPlace] }
            : { ...moved, docsForward: from.slice(0, -1), docsBack: [...to, docsPlace] }
        )
        return place
      },
      settleDocs: (section) => {
        const docsPlace = { doc: get().docsPlace.doc, section }
        set({ docsPlace })
        return docsPlace
      },
      setDocsQuery: (docsQuery) => set({ docsQuery }),
    }
  }
}
