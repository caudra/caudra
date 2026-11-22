import { lazy, Suspense } from "react"

import type { Attachment } from "@/composer/draft"

const Dialog = lazy(() => import("./attachment-inspector-dialog"))

/** What the attachment inspector shows: `attachment` of `sessionId`'s draft.
 * `save` stores an edit and answers whether the draft took it, `remove`
 * takes the attachment out of the draft, and `close` takes the inspector away. */
export interface AttachmentInspectorProps {
  sessionId: string
  attachment: Attachment
  save: (attachment: Attachment) => boolean
  remove: () => void
  close: () => void
}

/** Shows what an attachment sends, in a dialog loaded only when one first opens. */
export function AttachmentInspector(props: AttachmentInspectorProps) {
  return (
    <Suspense fallback={null}>
      <Dialog {...props} />
    </Suspense>
  )
}
