import { useNavigate } from "@tanstack/react-router"
import { cn } from "cn"
import { useMemo } from "react"

import type { AppHealth, AppSummary } from "@/apps/api"
import { byHealth } from "@/apps/attention"
import { HEALTH, lastRunText, nextTriggerText, reasonText } from "@/apps/text"
import { useAppsListing } from "@/headless/use-apps"
import type { PillTone } from "@/lib/state-tone"
import { useApp } from "@/store"
import { Disclosure, Row, Rows, useSectionOpen } from "#web/home/section"

export const APPS = "Apps"
export const ALL_APPS = "All apps"
const NO_APPS: AppSummary[] = []
const DOT_TONES: Record<PillTone, string> = {
  muted: "bg-muted-foreground",
  busy: "bg-primary",
  ok: "bg-emerald-500",
  warn: "bg-amber-500",
  error: "bg-destructive",
}

/** The server's apps, the least healthy first, listed again as they change while `shown`. None while apps are off. */
export function useHomeApps(shown: boolean): AppSummary[] {
  const { listing } = useAppsListing(shown)
  return useMemo(() => (listing?.kind === "listed" ? byHealth(listing.apps) : NO_APPS), [listing])
}

function useOpenAppPage(): (app: string) => void {
  const navigate = useNavigate()
  return (app) => void navigate({ to: "/hub/apps/$name", params: { name: app } })
}

function HealthDot({ health }: { health: AppHealth }) {
  const { label, tone } = HEALTH[health]
  return <span aria-hidden title={label} className={cn("size-2 shrink-0 rounded-full", DOT_TONES[tone])} data-testid="home-app-health" data-health={health} />
}

/** An app that needs the user: its health and the weightiest reason behind it. Opens the app's page. */
export function AppAttentionItem({ app }: { app: AppSummary }) {
  const openPage = useOpenAppPage()
  const reason = app.reasons[0]
  return (
    <Row
      testId="home-app-attention"
      data-app={app.name}
      title={app.name}
      icon={<HealthDot health={app.health} />}
      details={[HEALTH[app.health].label, reason === undefined ? null : reasonText(reason).title]}
      onOpen={() => openPage(app.name)}
    />
  )
}

/** An app with its health, last run and next trigger. Opens the app's UI in a tab beside Home when it has one, else its page. */
function AppItem({ app, group, now }: { app: AppSummary; group: string | undefined; now: number }) {
  const openPage = useOpenAppPage()
  const openCenterTab = useApp((state) => state.openCenterTab)
  return (
    <Row
      testId="home-app"
      data-app={app.name}
      title={app.name}
      icon={<HealthDot health={app.health} />}
      details={[app.health === "ok" ? null : HEALTH[app.health].label, lastRunText(app, now), app.next_fire === null ? null : nextTriggerText(app.next_fire, now)]}
      onOpen={() => (app.ui ? openCenterTab({ kind: "app", app: app.name }, { group, focus: true }) : openPage(app.name))}
    />
  )
}

/** Every app folded to `summary`, at most `limit` rows once opened, and a link to the Apps page. */
export function AppsSection({ apps, summary, limit, group, now }: { apps: AppSummary[]; summary: string; limit: number; group: string | undefined; now: number }) {
  const [open, setOpen] = useSectionOpen("apps")
  const navigate = useNavigate()
  return (
    <Disclosure title={APPS} summary={summary} testId="home-apps" open={open} setOpen={setOpen}>
      <Rows rows={apps.map((app) => <AppItem key={app.name} app={app} group={group} now={now} />)} limit={limit} more={{ label: ALL_APPS, run: () => void navigate({ to: "/hub/apps" }) }} />
    </Disclosure>
  )
}
