import { useEffect, useState } from "react"
import { Undo2Icon } from "lucide-react"

import { ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { UNDID, UNDO, UNDO_CHANGE } from "@/spaces/text"
import { useApp } from "@/store"

/** Shows one change of the history and what undoing it does to the open sessions, or why the server refuses it, before
 * it does. */
export function UndoDialog({ change, close }: { change: number; close: () => void }) {
  const client = useApp((state) => state.spacesClient)
  const said = useSaidSaved()
  const [lines, setLines] = useState<string[]>([])
  const review = useReviewedEdit({ kind: "undo", change }, (written) => {
    said(UNDID, written.change)
    close()
  })
  useEffect(() => {
    let current = true
    client.history(null, change + 1).then(
      ({ changes }) => { if (current) setLines(changes.find((entry) => entry.change === change)?.lines ?? []) },
      () => undefined,
    )
    return () => { current = false }
  }, [client, change])
  return (
    <ReviewedDialog title={UNDO_CHANGE} action={UNDO} icon={Undo2Icon} review={review} close={close} testId="space-undo">
      {lines.length > 0 && <ul className="flex flex-col gap-1 text-muted-foreground" data-testid="space-undo-lines">{lines.map((line, index) => <li key={index} className="wrap-anywhere">{line}</li>)}</ul>}
    </ReviewedDialog>
  )
}
