import { lazy, Suspense } from "react"

import { Caption } from "#web/chat/tools/bodies/kit"

const Viewer = lazy(() => import("#web/chat/tools/bodies/json-viewer"))

/** A JSON value as a tree. The viewer loads the first time a card shows
 * one, so the chat bundle carries none of it. `source` is the text the
 * value arrived as, which its raw view and its copy keep. */
export function JsonTree({ value, source }: { value: unknown; source?: string }) {
  return (
    <Suspense fallback={<Caption>Loading JSON…</Caption>}>
      <Viewer value={value} source={source} />
    </Suspense>
  )
}
