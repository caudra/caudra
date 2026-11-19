import { lazy, Suspense, type RefObject } from "react"

import type { Draft } from "@/composer/draft"

const Dialog = lazy(() => import("./paste-editor-dialog"))

/** What the paste editor works on: chip `id` of `draft`, shown in `field`.
 * `setDraft` stores the draft before an edit goes into `field`, and `close`
 * takes the editor away. */
export interface PasteEditorProps {
  id: number
  draft: Draft
  field: RefObject<HTMLTextAreaElement | null>
  setDraft: (draft: Draft) => void
  close: () => void
}

/** Edits what a paste chip holds, in a dialog loaded only when a chip first opens. */
export function PasteEditor(props: PasteEditorProps) {
  return (
    <Suspense fallback={null}>
      <Dialog {...props} />
    </Suspense>
  )
}
