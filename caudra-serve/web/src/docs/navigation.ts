import { useRouter } from "@tanstack/react-router"

import { placeSearch, type DocsPlace } from "@/docs/address"
import { usePanel } from "#web/router"
import { useApp } from "@/store"

/** Moves the Docs panel, and its link with it. */
export function useDocsNavigation() {
  const router = useRouter()
  const { setPanel } = usePanel()
  const visit = useApp((state) => state.visitDocs)
  const step = useApp((state) => state.stepDocs)
  const current = useApp((state) => state.docsPlace)
  const setQuery = useApp((state) => state.setDocsQuery)
  const show = (place: DocsPlace) => setPanel("docs", placeSearch(place))
  return {
    /** Opens the panel at `place`, ending any search so the place shows, or where it was left, search and all. */
    open: (place?: DocsPlace) => {
      if (place) {
        setQuery("")
        visit(place)
      }
      show(place ?? current)
    },
    step: (direction: "back" | "forward") => {
      const place = step(direction)
      if (place) show(place)
    },
    /** Puts `place` in the link, leaving the panel open or closed. */
    link: (place: DocsPlace) =>
      void router.navigate({ to: ".", search: (previous) => ({ ...previous, ...placeSearch(place) }), replace: true }),
  }
}
