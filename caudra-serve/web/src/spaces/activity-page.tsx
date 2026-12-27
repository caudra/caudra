import { PageHeader } from "#web/fleet/layout"
import { ActivityTab } from "#web/spaces/activity-tab"
import { pageNamed } from "#web/spaces/space-pages"
import { SpentHere, UnknownSpace, useSpaceShown } from "#web/spaces/space-shown"

const { label: TITLE } = pageNamed("activity")

/** What the sessions of one space used and spent, what was blocked, and who changed the space. */
export function ActivityPage() {
  const { shown, go } = useSpaceShown()
  return (
    <div className="flex flex-col gap-4 text-sm" data-testid="activity-page" data-space={shown?.space.id}>
      <PageHeader title={TITLE} topic="spaces" />
      {shown ? (
        <>
          <SpentHere space={shown.space} />
          <ActivityTab key={shown.space.id} view={shown.view} space={shown.space} go={go} />
        </>
      ) : <UnknownSpace />}
    </div>
  )
}
