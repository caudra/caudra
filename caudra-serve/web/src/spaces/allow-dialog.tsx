import { useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import type { SpaceEdit, SpaceId, Written } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { FOR_EVERY_SESSION, type ItemWords } from "@/spaces/text"
import { useApp } from "@/store"

/** The look of a button that names a space, whose name can take more than one line. */
export const SPACE_BUTTON = "relative h-auto min-h-7 max-w-full py-1 whitespace-normal wrap-anywhere pointer-coarse:min-h-11"

/** Asks before `edit` allows or blocks one thing in a space, in the words of the caller. `close` gets what was saved, or
 * nothing when the user leaves it. */
export function AllowDialog({ edit, words, close }: { edit: Extract<SpaceEdit, { id: SpaceId }>; words: ItemWords; close: (written?: Written) => void }) {
  const said = useSaidSaved()
  const { item, title, action, warning, saved, unchanged } = words
  const limits = useApp(({ spaces }) => spaces && spaceOf(spaces, edit.id)?.limits)
  const [opened] = useState(limits)
  // A space that is gone has no changed limits to review. The answer to the preview says that it is gone.
  const review = useReviewedEdit(edit, ({ change }) => said(change === null ? unchanged : saved, change), close, limits ?? opened)
  return (
    <ReviewedDialog title={title} detail={FOR_EVERY_SESSION} action={action} review={review} harmless={edit.kind === "allow"} item={item} close={() => close()} testId="space-allow">
      {warning && <Notice tone="warning" data-testid="space-allow-warning">{warning}</Notice>}
    </ReviewedDialog>
  )
}
