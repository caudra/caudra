import { lazy, Suspense } from "react"
import type { ComponentType } from "react"
import type { ViewerKind } from "./schema"
import type { BrowserViewProps } from "./screencast"

const screencast = lazy(() => import("./screencast"))

const views: Record<ViewerKind, ComponentType<BrowserViewProps>> = { screencast, dom: screencast }

export function BrowserView({ kind, ...props }: BrowserViewProps & { kind: ViewerKind }) {
  const View = views[kind]
  return (
    <Suspense fallback={<p className="browser-empty">Loading browser view…</p>}>
      <View {...props} />
    </Suspense>
  )
}
