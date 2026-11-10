import { placeSearch, type DocsPlace } from "@/docs/address"
import { usePanel } from "@/router"
import { useApp } from "@/store"

/** Moves the Docs panel, and its link with it. */
export function useDocsNavigation() {
  const { setPanel } = usePanel()
  const visit = useApp((state) => state.visitDocs)
  const step = useApp((state) => state.stepDocs)
  const settle = useApp((state) => state.settleDocs)
  const current = useApp((state) => state.docsPlace)
  const show = (place: DocsPlace) => setPanel("docs", placeSearch(place))
  return {
    /** Opens the panel at `place`, or where it was left. */
    open: (place?: DocsPlace) => {
      if (place) visit(place)
      show(place ?? current)
    },
    step: (direction: "back" | "forward") => {
      const place = step(direction)
      if (place) show(place)
    },
    /** Marks `section` of the page shown as where reading is, in place of
     * the last place rather than after it. */
    settle: (section: string | null) => show(settle(section)),
  }
}
