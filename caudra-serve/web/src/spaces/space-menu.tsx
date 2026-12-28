import { useId, useState } from "react"
import { FolderInputIcon, PauseIcon, PencilIcon, PlayIcon, PlusIcon, Trash2Icon } from "lucide-react"

import { RowMenu } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Field } from "#web/env/env-sections"
import { BusyIcon } from "#web/memory/busy-icon"
import { SpaceSelect } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved, useSaveNow } from "#web/spaces/saved"
import { ALL_SPACES, GENERAL, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { ancestors, divided, isFixed, pausedBy, within } from "@/spaces/model"
import {
  DELETE,
  MOVE,
  MOVE_SPACE,
  movedSpace,
  moveSpaceTitle,
  moreFor,
  NAME,
  NEW_SPACE_INSIDE,
  PAUSE,
  PAUSE_DETAIL,
  pausedSpace,
  pauseTitle,
  RENAME,
  renamedSpace,
  renameTitle,
  RESUME,
  resumedSpace,
  resumeNamed,
  SAVE,
} from "@/spaces/text"

interface DialogProps {
  view: SpacesView
  space: SpaceView
  close: () => void
}

export function PauseDialog({ space, close }: DialogProps) {
  const said = useSaidSaved()
  const review = useReviewedEdit({ kind: "change", id: space.id, patch: { paused: true } }, ({ change }) => said(pausedSpace(space.name), change), close, space.name)
  return <ReviewedDialog title={pauseTitle(space.name)} detail={PAUSE_DETAIL} action={PAUSE} icon={PauseIcon} review={review} close={close} testId="space-pause" />
}

export function RenameDialog({ space, close }: DialogProps) {
  const id = useId()
  const said = useSaidSaved()
  const [written, setWritten] = useState(space.name)
  const name = written.trim()
  const review = useReviewedEdit(
    name === "" || name === space.name ? null : { kind: "change", id: space.id, patch: { name } },
    ({ change }) => said(renamedSpace(space.name, name), change),
    close,
    space.name,
  )
  const problem = problemAt(review, "name")
  return (
    <ReviewedDialog title={renameTitle(space.name)} action={SAVE} review={review} harmless fields={["name"]} close={close} testId="space-rename">
      <Field id={id} label={NAME} problem={problem}>
        <Input id={id} autoFocus autoComplete="off" value={written} aria-invalid={problem !== null} aria-describedby={problem === null ? undefined : `${id}-hint`} onChange={(event) => setWritten(event.target.value)} className="pointer-coarse:min-h-11" data-testid="space-name" />
      </Field>
    </ReviewedDialog>
  )
}

export function MoveDialog({ view, space, close }: DialogProps) {
  const said = useSaidSaved()
  const [chosen, setChosen] = useState<SpaceId>()
  const inside = within(view, space.id)
  const around = view.spaces.filter(({ id }) => id !== space.parent && !inside.has(id))
  const into = around.find(({ id }) => id === chosen)
  const review = useReviewedEdit(
    into === undefined ? null : { kind: "change", id: space.id, patch: { parent: into.id } },
    ({ change }) => said(movedSpace(space.name, into?.name ?? ""), change),
    close,
    space.parent,
  )
  const title = moveSpaceTitle(space.name)
  return (
    <ReviewedDialog title={title} action={MOVE} icon={FolderInputIcon} review={review} fields={["parent"]} close={close} testId="space-move">
      <SpaceSelect label={title} hideLabel value={into?.id} onChange={setChosen} spaces={around} problem={problemAt(review, "parent")} testId="space-move-into" />
    </ReviewedDialog>
  )
}

/** The button that pauses `space` or resumes the one that holds it, and the menu of what else to do with it once there are
 * several. General has no menu, as nobody renames, moves or deletes it and a new space belongs next to it. `remove` asks
 * before it deletes. */
export function SpaceMenu({ view, space, create, remove }: { view: SpacesView; space: SpaceView; create: (parent: SpaceId) => void; remove: () => void }) {
  const { saving, saveNow } = useSaveNow()
  const [open, setOpen] = useState<"pause" | "rename" | "move" | null>(null)
  const paused = pausedBy(view, space.id)
  const resume = ({ id, name }: SpaceView) => {
    const around = ancestors(view, id).findLast((outer) => outer.paused)
    return saveNow({ kind: "change", id, patch: { paused: false } }, resumedSpace(name, around?.name))
  }
  const dialog: DialogProps = { view, space, close: () => setOpen(null) }
  return (
    <div className="flex min-w-0 items-center gap-1">
      {paused !== null ? (
        <Button size="sm" variant="outline" className="min-w-0 shrink pointer-coarse:min-h-11" aria-disabled={saving} onClick={() => saving || void resume(paused)} data-testid="space-resume">
          <BusyIcon busy={saving} icon={PlayIcon} />
          <span className="truncate">{paused.id === space.id ? RESUME : resumeNamed(paused.name)}</span>
        </Button>
      ) : space.id !== ALL_SPACES && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setOpen("pause")} data-testid="space-pause-start">
          <PauseIcon aria-hidden />
          {PAUSE}
        </Button>
      )}
      {divided(view) && space.id !== GENERAL && (
        <RowMenu
          label={moreFor(space.name)}
          testId="space-more"
          actions={[
            { label: NEW_SPACE_INSIDE, icon: PlusIcon, movesFocus: true, onSelect: () => create(space.id) },
            ...(isFixed(space.id) ? [] : [
              { label: RENAME, icon: PencilIcon, movesFocus: true, onSelect: () => setOpen("rename") },
              { label: MOVE_SPACE, icon: FolderInputIcon, movesFocus: true, onSelect: () => setOpen("move") },
              { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: remove },
            ]),
          ]}
        />
      )}
      {open === "pause" && <PauseDialog {...dialog} />}
      {open === "rename" && <RenameDialog {...dialog} />}
      {open === "move" && <MoveDialog {...dialog} />}
    </div>
  )
}
