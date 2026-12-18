import { lazy, Suspense } from "react"

import { Caption } from "#web/chat/tools/bodies/kit"

const Viewer = lazy(() => import("#web/chat/tools/bodies/json-viewer"))

export type JsonTreeProps = { value: unknown; source?: string; opened?: boolean; mode?: "preview" | "tools" }

/** A JSON value as a tree. The viewer loads the first time a card shows
 * one, so the chat bundle carries none of it. `source` is the text the
 * value arrived as, which its raw view and its copy keep. An `opened` tree
 * starts with every branch open, however large the value. */
export function JsonTree(props: JsonTreeProps) {
  return (
    <Suspense fallback={<Caption>Loading JSON…</Caption>}>
      <Viewer {...props} />
    </Suspense>
  )
}
