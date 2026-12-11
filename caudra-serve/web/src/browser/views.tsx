import { lazy, Suspense } from "react"
import type { ComponentType } from "react"
import type { ViewerKind } from "@/browser/schema"
import type { BrowserViewProps } from "./screencast"
import type { DomViewConnection } from "./dom-view"
import { useAgentCursor, usePageCursor, usePageSelection, type PageFeed } from "./use-browser"

type Props = BrowserViewProps & { dom: DomViewConnection }
const views: Record<ViewerKind, ComponentType<Props>> = {
  screencast: lazy(() => import("./screencast")),
  dom: lazy(() => import("./dom-view"))
}

/** The page of tab `tab`, drawing again for the agent's cursor, the page's own cursor and the
 * page's selection without the toolbar around it. */
export function BrowserView({
  kind,
  feed,
  tab,
  ...props
}: Omit<Props, "cursor" | "pageCursor" | "selection"> & { kind: ViewerKind; feed: PageFeed; tab: string }) {
  const View = views[kind]
  const cursor = useAgentCursor(feed, tab)
  const pageCursor = usePageCursor(feed, tab)
  const selection = usePageSelection(feed)
  return (
    <Suspense fallback={<p className="browser-empty">Loading browser view…</p>}>
      <View {...props} cursor={cursor} pageCursor={pageCursor} selection={selection} />
    </Suspense>
  )
}
