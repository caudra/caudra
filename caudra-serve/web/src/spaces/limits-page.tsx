import { useState } from "react"

import { PageHeader } from "#web/fleet/layout"
import { DeleteSpaceDialog } from "#web/spaces/delete-space-dialog"
import { LimitDialog } from "#web/spaces/limit-dialog"
import { LimitsTab } from "#web/spaces/limits-tab"
import { NewSpaceDialog } from "#web/spaces/new-space-dialog"
import { SpaceMenu } from "#web/spaces/space-menu"
import { pageNamed } from "#web/spaces/space-pages"
import { SpentHere, UnknownSpace, useSpaceShown } from "#web/spaces/space-shown"
import { useOpenSpace } from "#web/spaces/switch"
import type { SpaceId, SpaceView } from "@/spaces/api"
import { divided } from "@/spaces/model"

const { label: TITLE } = pageNamed("limits")

/** What one space blocks, allows and may spend. The address holds the open dialog, so Back and a link find it again. */
export function LimitsPage() {
  const { shown, search, go } = useSpaceShown()
  const open = useOpenSpace()
  const [parent, setParent] = useState<SpaceId | null>(null)
  const [deleting, setDeleting] = useState<SpaceView | null>(null)
  const view = shown?.view
  const space = shown?.space
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="limits-page" data-space={space?.id}>
      <PageHeader title={TITLE} topic="spaces" actions={view && space && divided(view) && <SpaceMenu view={view} space={space} create={setParent} remove={() => setDeleting(space)} />} />
      {view && space ? (
        <>
          <SpentHere space={space} />
          <LimitsTab view={view} space={space} edit={(part) => go({ edit: part })} />
          {search.edit !== undefined && <LimitDialog key={`${space.id} ${search.edit}`} view={view} space={space} part={search.edit} close={() => go({ edit: undefined }, true)} />}
        </>
      ) : !deleting && <UnknownSpace />}
      {view && parent !== null && <NewSpaceDialog view={view} parent={parent} close={() => setParent(null)} go={({ space: made }) => { if (made) open(made) }} />}
      {view && deleting && <DeleteSpaceDialog view={view} space={deleting} close={() => setDeleting(null)} go={({ space: into }) => { setDeleting(null); if (into) open(into) }} />}
    </div>
  )
}
