import { useState, type MouseEvent } from "react"
import { cn } from "cn"
import { CalendarClockIcon, ChevronDownIcon, ChevronRightIcon, WebhookIcon } from "lucide-react"
import { toast } from "sonner"

import type { AppTrigger } from "@/apps/api"
import { scheduleText } from "@/apps/text"
import { formatTime } from "@/devices/text"
import { useOccurrences } from "@/headless/use-apps"
import { errorMessage } from "@/lib/error-message"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Switch } from "#web/components/ui/switch"
import { HelpButton } from "#web/docs/help-button"
import { OccurrenceStatusPill, When } from "./parts"
import { LOAD_OLDER } from "./runs"

export const TRIGGERS = "Triggers"
export const NO_TRIGGERS = "This app has no triggers. Its tools run only when something calls them."
export const PAUSE_ALL = "Pause all"
export const RESUME_ALL = "Resume all"
export const HISTORY = "History"
export const NO_OCCURRENCES = "It has not fired yet."
export const VIEW_RUN = "View run"
const SCHEMES: Record<string, string> = { caudra: "Caudra", github: "GitHub" }
const OCCURRENCE_KINDS = { schedule: "Scheduled", webhook: "Delivery", commission: "Session finished" } as const

export function triggerSwitchLabel(trigger: string): string {
  return `Run ${trigger}`
}

export function webhookPath(app: string, trigger: string): string {
  return `/apps/webhooks/${app}/${trigger}`
}

function describe(app: string, trigger: AppTrigger): { text: string; detail: string } {
  return trigger.kind === "schedule"
    ? { text: scheduleText(trigger.cron, trigger.timezone), detail: trigger.cron }
    : { text: `Webhook, ${SCHEMES[trigger.scheme] ?? trigger.scheme} signature`, detail: `POST ${webhookPath(app, trigger.name)}` }
}

/** The trigger's occurrences, the latest first: when, how it ended and why, and its run. */
function Occurrences({ app, trigger, openRun }: { app: string; trigger: string; openRun: (run: string) => void }) {
  const feed = useOccurrences(app, trigger)
  return (
    <div className="mt-2 flex flex-col gap-2" data-testid="trigger-history">
      {feed.error && <Notice tone="danger" role="alert">{feed.error}</Notice>}
      {!feed.busy && feed.items.length === 0 && !feed.error && <EmptyState compact>{NO_OCCURRENCES}</EmptyState>}
      {feed.items.length > 0 && (
        <ol className="flex flex-col divide-y rounded-lg border text-xs">
          {feed.items.map((occurrence) => (
            <li key={occurrence.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-2.5 py-1.5" data-testid="occurrence">
              <OccurrenceStatusPill status={occurrence.status} />
              <span title={formatTime(occurrence.scheduled_for)}>
                {OCCURRENCE_KINDS[occurrence.kind]} <When at={occurrence.scheduled_for} />
              </span>
              {occurrence.detail && <span className="min-w-0 basis-full break-words text-muted-foreground sm:basis-auto">{occurrence.detail}</span>}
              {occurrence.run && (
                <Button size="xs" variant="link" className="ml-auto pointer-coarse:min-h-11" onClick={() => openRun(occurrence.run!)} data-testid="occurrence-run">
                  {VIEW_RUN}
                </Button>
              )}
            </li>
          ))}
        </ol>
      )}
      {feed.hasMore && (
        <Button size="sm" variant="outline" className="self-start pointer-coarse:min-h-11" disabled={feed.busy} onClick={feed.more}>
          {LOAD_OLDER}
        </Button>
      )}
    </div>
  )
}

function TriggerCard({ app, trigger, setPaused, openRun }: { app: string; trigger: AppTrigger; setPaused: (paused: boolean) => void; openRun: (run: string) => void }) {
  const [open, setOpen] = useState(false)
  const { text, detail } = describe(app, trigger)
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon
  const toggle = ({ currentTarget }: MouseEvent<HTMLElement>) => {
    const card = currentTarget.closest("li")
    setOpen(!open)
    if (open) requestAnimationFrame(() => card?.scrollIntoView({ block: "nearest" }))
  }
  return (
    <ListCard
      icon={trigger.kind === "schedule" ? CalendarClockIcon : WebhookIcon}
      title={trigger.name}
      meta={
        <>
          <span>{text}</span>
          <code className="break-all">{detail}</code>
        </>
      }
      aside={<Switch checked={trigger.paused_at === null} onCheckedChange={(on) => setPaused(!on)} aria-label={triggerSwitchLabel(trigger.name)} data-testid="trigger-switch" />}
      data-testid="trigger"
      data-trigger={trigger.name}
    >
      <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
        {trigger.paused_at !== null ? (
          <span data-testid="trigger-paused">
            Paused <When at={trigger.paused_at} />
          </span>
        ) : (
          trigger.next !== null && (
            <span>
              Next <When at={trigger.next} />
            </span>
          )
        )}
        {trigger.last && (
          <span className="flex items-center gap-1.5" data-testid="trigger-last">
            Last fired <When at={trigger.last.scheduled_for} />
            <OccurrenceStatusPill status={trigger.last.status} />
          </span>
        )}
      </div>
      <Sticky className={cn("-mb-1.25 flex py-1 [--sticky-surface:var(--card)]", !open && "static data-stuck:border-transparent")}>
        <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" aria-expanded={open} onClick={toggle} data-testid="trigger-history-toggle">
          <Chevron aria-hidden />
          {HISTORY}
        </Button>
      </Sticky>
      {open && <Occurrences app={app} trigger={trigger.name} openRun={openRun} />}
    </ListCard>
  )
}

/** Each trigger with when it fires, when it last fired and a switch that pauses it, its history on request. */
export function TriggersSection({ app, triggers, setPaused, openRun }: { app: string; triggers: AppTrigger[]; setPaused: (paused: boolean, trigger?: string) => Promise<void>; openRun: (run: string) => void }) {
  const change = (paused: boolean, trigger?: string) => void setPaused(paused, trigger).catch((error: unknown) => toast.error(errorMessage(error)))
  const running = triggers.some((trigger) => trigger.paused_at === null)
  if (triggers.length === 0) return <EmptyState compact data-testid="no-triggers">{NO_TRIGGERS}</EmptyState>
  return (
    <div className="flex flex-col gap-3" data-testid="app-triggers">
      <div className="flex items-center gap-1">
        <HelpButton topic="app-triggers" label={TRIGGERS} />
        <Button size="sm" variant="outline" className="ml-auto pointer-coarse:min-h-11" onClick={() => change(running)} data-testid="triggers-all">
          {running ? PAUSE_ALL : RESUME_ALL}
        </Button>
      </div>
      <ul className="flex flex-col gap-2">
        {triggers.map((trigger) => (
          <TriggerCard key={trigger.name} app={app} trigger={trigger} setPaused={(paused) => change(paused, trigger.name)} openRun={openRun} />
        ))}
      </ul>
    </div>
  )
}
