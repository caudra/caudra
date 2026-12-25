import { useState } from "react"
import { Trash2Icon } from "lucide-react"

import { SpaceSelect } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import type { Go } from "#web/spaces/search"
import { ALL_SPACES, GENERAL, type SpacesView, type SpaceView } from "@/spaces/api"
import { within } from "@/spaces/model"
import { DELETE_DETAIL, DELETE_SPACE, deletedSpace, deleteTitle, MOVE_EVERYTHING_TO } from "@/spaces/text"

/** Deletes a space once the user chose where everything in it goes, and shows that one. */
export function DeleteSpaceDialog({ view, space, close, go }: { view: SpacesView; space: SpaceView; close: () => void; go: Go }) {
  const said = useSaidSaved()
  const [into, setInto] = useState(space.parent === null || space.parent === ALL_SPACES ? GENERAL : space.parent)
  const inside = within(view, space.id)
  const review = useReviewedEdit({ kind: "delete", id: space.id, into }, () => {
    said(deletedSpace(space.name), null)
    close()
    go({ space: into, edit: undefined }, true)
  })
  return (
    <ReviewedDialog title={deleteTitle(space.name)} detail={DELETE_DETAIL} action={DELETE_SPACE} icon={Trash2Icon} destructive review={review} fields={["into"]} close={close} testId="space-delete">
      <SpaceSelect
        label={MOVE_EVERYTHING_TO}
        value={into}
        onChange={setInto}
        spaces={view.spaces.filter(({ id }) => id !== ALL_SPACES && !inside.has(id))}
        problem={problemAt(review, "into")}
        testId="space-delete-into"
      />
    </ReviewedDialog>
  )
}
