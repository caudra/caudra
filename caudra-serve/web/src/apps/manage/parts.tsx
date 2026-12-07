import { Link } from "@tanstack/react-router"

import type { AppHealth, HealthReason, OccurrenceStatus, RunStatus } from "@/apps/api"
import { HEALTH, needsIntegrations, OCCURRENCE_STATUS, reasonText, relativeTime, RUN_STATUS } from "@/apps/text"
import { formatTime } from "@/devices/text"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"

export const OPEN_INTEGRATIONS = "Open Integrations"

/** A time as how long ago or from now it is, with the date and time on hover. */
export function When({ at }: { at: number }) {
  return (
    <time dateTime={new Date(at).toISOString()} title={formatTime(at)}>
      {relativeTime(at)}
    </time>
  )
}

export function RunStatusPill({ status }: { status: RunStatus }) {
  const { label, tone } = RUN_STATUS[status]
  return <StatusPill size="sm" tone={tone} label={label} data-testid="run-status" />
}

export function OccurrenceStatusPill({ status }: { status: OccurrenceStatus }) {
  const { label, tone } = OCCURRENCE_STATUS[status]
  return <StatusPill size="sm" tone={tone} label={label} data-testid="occurrence-status" />
}

/** An app's health as a tinted label, and on hover the reasons behind it. */
export function HealthPill({ health, reasons }: { health: AppHealth; reasons: HealthReason[] }) {
  const { label, tone } = HEALTH[health]
  const pill = <StatusPill size="sm" tone={tone} label={label} data-testid="app-health" data-health={health} />
  if (reasons.length === 0) return pill
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span tabIndex={0} className="rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring">{pill}</span>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs">
        <ul className="flex flex-col gap-0.5">
          {reasons.map((reason, index) => <li key={index}>{reasonText(reason).title}</li>)}
        </ul>
      </TooltipContent>
    </Tooltip>
  )
}

/** Each reason behind an app's health in plain words, with what to do about it. */
export function ReasonList({ reasons }: { reasons: HealthReason[] }) {
  return (
    <ul className="flex flex-col gap-2" data-testid="app-reasons">
      {reasons.map((reason, index) => {
        const { title, advice } = reasonText(reason)
        return (
          <li key={index} className="flex flex-col gap-0.5 rounded-lg border px-3 py-2" data-reason={reason.kind}>
            <span className="text-sm font-medium break-words">{title}</span>
            <span className="text-xs text-muted-foreground">{advice}</span>
            {needsIntegrations(reason) && (
              <Link to="/hub/integrations" className="self-start text-xs underline underline-offset-2 hover:no-underline pointer-coarse:py-2">
                {OPEN_INTEGRATIONS}
              </Link>
            )}
          </li>
        )
      })}
    </ul>
  )
}
