import { Link } from "@tanstack/react-router"

import type { AppHealth, HealthReason, OccurrenceStatus, RunStatus } from "@/apps/api"
import { HEALTH, needsIntegrations, OCCURRENCE_STATUS, reasonText, relativeTime, RUN_STATUS } from "@/apps/text"
import { formatTime } from "@/devices/text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"

export const OPEN_INTEGRATIONS = "Open Integrations"
export const DISMISS = "Dismiss run"
export const DISMISS_TITLE = "Dismiss this run?"
export const DISMISS_DETAIL =
  "Caudra records the run as failed with an unknown outcome, and the run no longer counts toward the app's health. Check the service first, because the run's requests may have reached it."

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

/** Each reason behind an app's health in plain words, with what to do about it. A run that never finished offers to
 * `dismiss` it. */
export function ReasonList({ reasons, dismiss }: { reasons: HealthReason[]; dismiss: (run: string) => void }) {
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
            {reason.kind === "run_stalled" && (
              <ConfirmAction title={DISMISS_TITLE} detail={DISMISS_DETAIL} confirm={DISMISS} destructive={false} onConfirm={() => dismiss(reason.run)} testId="app-dismiss-confirm">
                <Button size="sm" variant="outline" className="mt-1 self-start pointer-coarse:min-h-11" data-testid="app-dismiss">
                  {DISMISS}
                </Button>
              </ConfirmAction>
            )}
          </li>
        )
      })}
    </ul>
  )
}
