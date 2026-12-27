import { createContext, useState } from "react"
import { Trash2Icon } from "lucide-react"

import { SpaceSelect } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { ALL_SPACES, GENERAL, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { within } from "@/spaces/model"
import { DELETE_DETAIL, DELETE_SPACE, deletedSpace, deleteTitle, MOVE_EVERYTHING_TO } from "@/spaces/text"

/** Asks before the space of the page is deleted. The dialog stands beside the page, which goes with its space. */
export const AskToDelete = createContext<(space: SpaceView) => void>(() => undefined)

/** Deletes a space once the user chose where everything in it goes, which `deleted` is told. */
export function DeleteSpaceDialog({ view, space, close, deleted }: { view: SpacesView; space: SpaceView; close: () => void; deleted: (into: SpaceId) => void }) {
  const said = useSaidSaved()
  const [into, setInto] = useState(space.parent === null || space.parent === ALL_SPACES ? GENERAL : space.parent)
  const inside = within(view, space.id)
  const review = useReviewedEdit({ kind: "delete", id: space.id, into }, () => said(deletedSpace(space.name), null), () => deleted(into), space.path)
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
