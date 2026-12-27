import { PageHeader } from "#web/fleet/layout"
import { ActivityTab } from "#web/spaces/activity-tab"
import { pageNamed } from "#web/spaces/space-pages"
import { ManagedNotice, SpentHere, useSpaceShown } from "#web/spaces/space-shown"

const { label: TITLE } = pageNamed("activity")

/** What the sessions of one space used and spent, what was blocked, and who changed the space. */
export function ActivityPage() {
  const shown = useSpaceShown()
  if (shown === null) return null
  const { view, space, go } = shown
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="activity-page" data-space={space.id}>
      <PageHeader title={TITLE} topic="spaces" />
      <ManagedNotice />
      <SpentHere space={space} />
      <ActivityTab key={space.id} view={view} space={space} go={go} />
    </div>
  )
}
