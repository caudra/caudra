import { useNavigate } from "@tanstack/react-router"
import { useMemo } from "react"

import type { AppSummary } from "@/apps/api"
import { byHealth } from "@/apps/attention"
import { HEALTH, lastRunText, nextTriggerText, reasonText } from "@/apps/text"
import { useAttention } from "#web/attention/context"
import { useAppsListing } from "@/headless/use-apps"
import { APPS, HealthDot, useOpenApp } from "#web/apps/apps-list"
import { Disclosure, Row, Rows, useSectionOpen } from "#web/home/section"
import { useHeld } from "#web/spaces/page-scope"
import { usePageAddress } from "#web/spaces/space-pages"
import { pickedHome } from "@/spaces/place"
import { spaceBefore } from "@/spaces/text"
import { useApp } from "@/store"

export const ALL_APPS = "All apps"
const NO_APPS: AppSummary[] = []
const HEALTH_TEST_ID = "home-app-health"

/** The server's apps, the least healthy first, listed again as they change while `shown`. */
export function useHomeApps(shown: boolean): AppSummary[] {
  const { connected } = useAttention()
  const { listing } = useAppsListing(shown && !connected)
  return useMemo(() => (listing ? byHealth(listing) : NO_APPS), [listing])
}

/** An app that needs the user: its health and the weightiest reason behind it. Opens the app's page. */
export function AppAttentionItem({ app }: { app: AppSummary }) {
  const navigate = useNavigate()
  const reason = app.reasons[0]
  const home = useHeld("sidebar").itemOf("app", app.name)?.home
  const space = useApp((state) => spaceBefore(state.spaces, home, pickedHome(state)))
  return (
    <Row
      testId="home-app-attention"
      data-app={app.name}
      title={app.name}
      icon={<HealthDot health={app.health} testId={HEALTH_TEST_ID} />}
      space={space}
      details={[HEALTH[app.health].label, reason === undefined ? null : reasonText(reason).title]}
      onOpen={() => void navigate({ to: "/hub/apps/$name", params: { name: app.name } })}
    />
  )
}

/** An app with its health, last run and next trigger. Opens the app's UI in a tab beside Home when it has one, else its page. */
function AppItem({ app, group, now }: { app: AppSummary; group: string | undefined; now: number }) {
  const openApp = useOpenApp()
  return (
    <Row
      testId="home-app"
      data-app={app.name}
      title={app.name}
      icon={<HealthDot health={app.health} testId={HEALTH_TEST_ID} />}
      details={[app.health === "ok" ? null : HEALTH[app.health].label, lastRunText(app, now), app.next_fire === null ? null : nextTriggerText(app.next_fire, now)]}
      onOpen={() => openApp(app, group)}
    />
  )
}

/** Every app folded to `summary`, at most `limit` rows once opened, and a link to the Apps page. */
export function AppsSection({ apps, summary, limit, group, now }: { apps: AppSummary[]; summary: string; limit: number; group: string | undefined; now: number }) {
  const [open, setOpen] = useSectionOpen("apps")
  const page = usePageAddress("apps")
  const navigate = useNavigate()
  return (
    <Disclosure title={APPS} summary={summary} testId="home-apps" open={open} setOpen={setOpen}>
      <Rows rows={apps.map((app) => <AppItem key={app.name} app={app} group={group} now={now} />)} limit={limit} more={{ label: ALL_APPS, run: () => void navigate({ to: page }) }} />
    </Disclosure>
  )
}
