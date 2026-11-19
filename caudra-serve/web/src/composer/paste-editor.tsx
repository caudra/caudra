import { lazy, Suspense, type RefObject } from "react"

import type { Draft } from "@/composer/draft"
import type { ChipRange } from "@/composer/pastes"

const Dialog = lazy(() => import("./paste-editor-dialog"))

/** What the paste editor works on: `chip` of `draft`, shown in `field`.
 * `live` answers whether the field still shows that chip where it was, so an
 * edit never lands on a draft that changed under the editor. `setDraft`
 * stores the draft before an edit goes into `field`, and `close` takes the
 * editor away. */
export interface PasteEditorProps {
  chip: ChipRange
  draft: Draft
  field: RefObject<HTMLTextAreaElement | null>
  live: () => boolean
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
