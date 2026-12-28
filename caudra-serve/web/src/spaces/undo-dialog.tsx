import { Undo2Icon } from "lucide-react"

import { useHistory } from "#web/spaces/activity-tab"
import { LoadFailed } from "#web/spaces/parts"
import { ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { CHANGE_FAILED, READING_CHANGES, UNDID, UNDO, UNDO_CHANGE } from "@/spaces/text"

/** Shows one change of the history and what undoing it does to the open sessions, or why the server refuses it, before
 * it does. */
export function UndoDialog({ change, close }: { change: number; close: () => void }) {
  const said = useSaidSaved()
  const { shown, failed, retry } = useHistory(null, change + 1)
  const review = useReviewedEdit(shown === null ? null : { kind: "undo", change }, (written) => said(UNDID, written.change), close)
  const lines = shown?.changes.find((entry) => entry.change === change)?.lines ?? []
  return (
    <ReviewedDialog title={UNDO_CHANGE} action={UNDO} icon={Undo2Icon} review={review} close={close} testId="space-undo">
      {shown === null ? (
        failed ? <LoadFailed retry={retry} data-testid="space-undo-failed">{CHANGE_FAILED}</LoadFailed> : <p role="status" className="text-muted-foreground">{READING_CHANGES}</p>
      ) : lines.length > 0 && (
        <ul className="flex flex-col gap-1 text-muted-foreground" data-testid="space-undo-lines">{lines.map((line, index) => <li key={index} className="wrap-anywhere">{line}</li>)}</ul>
      )}
    </ReviewedDialog>
  )
}
