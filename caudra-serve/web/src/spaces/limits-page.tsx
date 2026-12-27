import { useContext, useState } from "react"

import { PageHeader } from "#web/fleet/layout"
import { AskToDelete } from "#web/spaces/delete-space-dialog"
import { LimitDialog } from "#web/spaces/limit-dialog"
import { LimitsTab } from "#web/spaces/limits-tab"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { SpaceMenu } from "#web/spaces/space-menu"
import { pageNamed } from "#web/spaces/space-pages"
import { MachineNotes, ManagedNotice, SpentHere, useSpaceShown } from "#web/spaces/space-shown"
import { useOpenSpace } from "#web/spaces/switch"
import type { SpaceId } from "@/spaces/api"
import { divided } from "@/spaces/model"

const { label: TITLE } = pageNamed("limits")

/** What one space blocks, allows and may spend. The address holds the open dialog, so Back and a link find it again. */
export function LimitsPage() {
  const shown = useSpaceShown()
  const open = useOpenSpace()
  const askToDelete = useContext(AskToDelete)
  const [parent, setParent] = useState<SpaceId | null>(null)
  if (shown === null) return null
  const { view, space, search, go } = shown
  const changeable = view.managed_by === null
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="limits-page" data-space={space.id}>
      <PageHeader title={TITLE} topic="spaces" actions={changeable && divided(view) && <SpaceMenu view={view} space={space} create={setParent} remove={() => askToDelete(space)} />} />
      <ManagedNotice />
      <MachineNotes view={view} id={space.id} />
      <SpentHere space={space} />
      <LimitsTab view={view} space={space} edit={changeable ? (part) => go({ edit: part }) : null} />
      {changeable && search.edit !== undefined && <LimitDialog key={`${space.id} ${search.edit}`} view={view} space={space} part={search.edit} close={() => go({ edit: undefined }, true)} />}
      {changeable && parent !== null && <NewSpaceDialog view={view} parent={parent} close={() => setParent(null)} made={open} />}
    </div>
  )
}
