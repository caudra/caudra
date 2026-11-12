import { memo, useLayoutEffect, useRef } from "react"

import { Clock } from "@/chat/clock-leaf"
import { formatCost, formatTokens } from "@/chat/turn/facts"
import { lastTurn, type UsageTotals } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { activityOf } from "@/status/activity"
import "@/chat/turn/turn.css"
import "@/status/strip.css"

export const USAGE_DETAILS = "Session usage"
export const UNPRICED_TURNS = "Some turns have no reported price."
const PERCENT = 100

type Usage = ChatSession["usage"]

export function contextPercent(usage: NonNullable<Usage>): number {
  return usage.size > 0 ? Math.min(PERCENT, Math.round((usage.used / usage.size) * PERCENT)) : 0
}

/** How full the context window is, as a bar and a share. */
function Gauge({ usage }: { usage: NonNullable<Usage> }) {
  const fill = useRef<HTMLSpanElement>(null)
  const percent = contextPercent(usage)
  useLayoutEffect(() => {
    fill.current!.style.width = `${percent}%`
  }, [percent])
  return (
    <span className="status-gauge" data-testid="context-gauge">
      <span className="status-gauge-bar" aria-hidden>
        <span ref={fill} className="status-gauge-fill" />
      </span>
      {percent}%
    </span>
  )
}

function Fact({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt>{label}</dt>
      <dd>{value}</dd>
    </>
  )
}

function UsageDetails({ usage, totals }: { usage: Usage; totals: UsageTotals }) {
  return (
    <dl className="status-details">
      {usage && <Fact label="Context" value={`${usage.used.toLocaleString()} / ${usage.size.toLocaleString()} · ${contextPercent(usage)}%`} />}
      <Fact label="Input" value={totals.inputTokens.toLocaleString()} />
      <Fact label="Output" value={totals.outputTokens.toLocaleString()} />
      <Fact label="Cache read" value={totals.cacheReadTokens.toLocaleString()} />
      <Fact label="Cache write" value={totals.cacheWriteTokens.toLocaleString()} />
      {totals.priced > 0 && <Fact label="Cost" value={formatCost(totals.costUsd)} />}
      <Fact label="Turns" value={totals.reports.toLocaleString()} />
    </dl>
  )
}

/** One line over the composer that never changes height: what the turn is
 * doing and for how long, how full the context is, and what the session
 * spent, with the counts behind those a click away. */
export const StatusStrip = memo(function StatusStrip({ session }: { session: ChatSession }) {
  const activity = activityOf(session)
  const startedAt = session.turn === null ? null : (lastTurn(session.turns)?.startedAt ?? null)
  const { usage, totals } = session
  const reported = usage !== null || totals.reports > 0
  return (
    <div className="status-strip" data-testid="status-strip">
      <div className="status-lane chat-lane">
        <span className="status-activity" data-testid="status-activity" data-activity={activity.kind}>
          <span className="status-dot" aria-hidden />
          <span className="status-text">{activity.text}</span>
          {startedAt !== null && <Clock since={startedAt} className="status-clock" />}
        </span>
        {reported && (
          <Popover>
            <PopoverTrigger className="status-usage" aria-label={USAGE_DETAILS}>
              {usage && <Gauge usage={usage} />}
              {usage && <span className="status-context">{formatTokens(usage.used)} / {formatTokens(usage.size)}</span>}
              {totals.priced > 0 && <span data-testid="session-spend">{formatCost(totals.costUsd)}</span>}
            </PopoverTrigger>
            <PopoverContent align="end" className="w-64 p-3 text-xs">
              <UsageDetails usage={usage} totals={totals} />
              {totals.priced < totals.reports && <p className="mt-2 text-muted-foreground">{UNPRICED_TURNS}</p>}
            </PopoverContent>
          </Popover>
        )}
      </div>
    </div>
  )
})
