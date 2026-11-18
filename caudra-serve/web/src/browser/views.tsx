import { lazy, Suspense } from "react"
import type { ComponentType } from "react"
import type { ViewerKind } from "@/browser/schema"
import type { BrowserViewProps } from "./screencast"
import type { DomViewConnection } from "./dom-view"

type Props = BrowserViewProps & { dom: DomViewConnection }
const views: Record<ViewerKind, ComponentType<Props>> = {
  screencast: lazy(() => import("./screencast")),
  dom: lazy(() => import("./dom-view"))
}

export function BrowserView({ kind, ...props }: Props & { kind: ViewerKind }) {
  const View = views[kind]
  return (
    <Suspense fallback={<p className="browser-empty">Loading browser view…</p>}>
      <View {...props} />
    </Suspense>
  )
}
