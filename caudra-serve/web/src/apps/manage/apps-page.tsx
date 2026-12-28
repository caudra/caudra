import { useNavigate } from "@tanstack/react-router"
import { AppWindowIcon, BlocksIcon } from "lucide-react"

import type { AppSummary } from "@/apps/api"
import { RUN_STATUS } from "@/apps/text"
import { useAttention } from "#web/attention/context"
import { useAppsListing } from "@/headless/use-apps"
import { useApp } from "@/store"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useDocsNavigation } from "#web/docs/navigation"
import topics from "#web/docs/topics.json"
import { docsAddress } from "@/docs/address"
import { PageHeader } from "#web/fleet/layout"
import { useLeaveFleet } from "#web/router"
import { ItemPlace, PageFoot, ScopedPage, useHeld, useItemMenu, useSpacesOf } from "#web/spaces/page-scope"
import { LoadFailed } from "#web/spaces/parts"
import { HealthPill, When } from "./parts"

export const APPS_TITLE = "Apps"
export const APPS_DETAIL = "Apps the agent published on this server, with how each is doing, its last run and its next trigger."
export const NO_APPS = "No apps here yet. Ask the agent in a session to make one, for example an app that posts a summary of yesterday's commits every morning. Apps it publishes show here."
export const HOW_APPS_WORK = "How apps are made"
export const OPEN_APP = "Open"
export const HAS_UI = "UI"
export const LOADING_APPS = "Loading apps…"
const NONE: AppSummary[] = []
const nameOf = ({ name }: AppSummary) => name

export function pausedText(count: number): string {
  return count === 1 ? "1 trigger paused" : `${count} triggers paused`
}

/** Opens app `app`'s UI in a workspace tab and shows the workspace. */
export function useOpenAppTab(): (app: string) => void {
  const open = useApp((state) => state.openCenterTab)
  const leave = useLeaveFleet()
  return (app) => {
    open({ kind: "app", app }, { focus: true })
    leave()
  }
}

function HowAppsWork() {
  const { open } = useDocsNavigation()
  return (
    <Button variant="link" size="sm" className="pointer-coarse:min-h-11" onClick={() => open(docsAddress(topics.apps) ?? undefined)}>
      {HOW_APPS_WORK}
    </Button>
  )
}

function AppMeta({ app }: { app: AppSummary }) {
  const last = app.running ?? app.last_run
  return (
    <div className="flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-muted-foreground" data-testid="app-activity">
      {last && (
        <span data-testid="app-last-run">
          {last.tool} · {RUN_STATUS[last.status].label} <When at={last.finished_at ?? last.started_at} />
        </span>
      )}
      {app.next_fire !== null && (
        <span data-testid="app-next-fire">
          Next trigger <When at={app.next_fire} />
        </span>
      )}
      {app.paused_triggers > 0 && <span data-testid="app-paused">{pausedText(app.paused_triggers)}</span>}
    </div>
  )
}

function AppCard({ app, inSpaces }: { app: AppSummary; inSpaces: RowAction[] }) {
  const navigate = useNavigate()
  const openTab = useOpenAppTab()
  return (
    <ListCard
      icon={app.ui ? AppWindowIcon : BlocksIcon}
      title={app.name}
      onOpen={() => void navigate({ to: "/hub/apps/$name", params: { name: app.name } })}
      wholeCard
      pills={
        <>
          <HealthPill health={app.health} reasons={app.reasons} />
          {app.ui && <StatusPill size="sm" label={HAS_UI} />}
          <ItemPlace kind="app" id={app.name} />
        </>
      }
      meta={app.description && <span className="break-words">{app.description}</span>}
      aside={
        app.ui && (
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => openTab(app.name)} data-testid="app-open">
            <AppWindowIcon />{OPEN_APP}
          </Button>
        )
      }
      menu={inSpaces.length > 0 && <RowMenu label={`Actions for ${app.name}`} actions={inSpaces} testId="app-menu" />}
      data-testid="app-row"
      data-app={app.name}
    >
      <AppMeta app={app} />
    </ListCard>
  )
}

/** The apps the server runs, on the page of a space those it has: how each is doing, its last run and its next trigger. */
export function AppsPage() {
  const { listing: every, error } = useAppsListing(!useAttention().connected)
  const reread = useApp((state) => state.refreshApps)
  const { pick } = useHeld()
  const { actions, dialogs, keepFocus } = useItemMenu()
  const rows = useSpacesOf("app", (every ?? NONE).map(nameOf))
  const listing = every && pick("app", every, nameOf)
  return (
    <ScopedPage id="apps">
      <PageHeader title={APPS_TITLE} topic="apps-page" description={APPS_DETAIL} />
      {error && <LoadFailed retry={() => void reread()} data-testid="apps-failed">{error}</LoadFailed>}
      {listing === null && !error && <p role="status" className="text-sm text-muted-foreground">{LOADING_APPS}</p>}
      {listing && (
        <section aria-label={APPS_TITLE} tabIndex={-1} onFocus={keepFocus} className="outline-none">
          {listing.length === 0 ? (
            <EmptyState icon={BlocksIcon} action={<HowAppsWork />} data-testid="apps-empty">
              {NO_APPS}
            </EmptyState>
          ) : (
            <ul className="flex flex-col gap-2" data-testid="apps">
              {listing.map((app) => <AppCard key={app.name} app={app} inSpaces={actions("app", app.name)} />)}
            </ul>
          )}
        </section>
      )}
      <PageFoot rows={rows} />
      {dialogs}
    </ScopedPage>
  )
}
