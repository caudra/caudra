import { Notice } from "#web/components/surfaces/notice"
import { ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import type { SpaceEdit, Written } from "@/spaces/api"
import { FOR_EVERY_SESSION, type ItemWords } from "@/spaces/text"

/** The look of a button that names a space, whose name can take more than one line. */
export const SPACE_BUTTON = "relative h-auto min-h-7 max-w-full py-1 whitespace-normal wrap-anywhere pointer-coarse:min-h-11"

/** Asks before `edit` allows or blocks one thing in a space, in the words of the caller. `close` gets what was saved, or
 * nothing when the user leaves it. */
export function AllowDialog({ edit, words, close }: { edit: SpaceEdit; words: ItemWords; close: (written?: Written) => void }) {
  const said = useSaidSaved()
  const { item, title, action, warning, saved, unchanged } = words
  const review = useReviewedEdit(edit, ({ change }) => said(change === null ? unchanged : saved, change), close)
  return (
    <ReviewedDialog title={title} detail={FOR_EVERY_SESSION} action={action} review={review} harmless={edit.kind === "allow"} item={item} close={() => close()} testId="space-allow">
      {warning && <Notice tone="warning" data-testid="space-allow-warning">{warning}</Notice>}
    </ReviewedDialog>
  )
}
