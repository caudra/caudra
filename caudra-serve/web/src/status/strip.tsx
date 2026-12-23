import { memo, useLayoutEffect, useRef, type ReactNode, type Ref } from "react"
import { useShallow } from "zustand/react/shallow"

import { contextPercent } from "@/provider-accounts/usage"
import { Clock } from "#web/chat/clock-leaf"
import { NO_PREFILL, shownWait } from "@/chat/prefill"
import type { Todo } from "@/chat/todos/model"
import { TodoChip } from "#web/chat/todos/panel"
import { todoSource } from "#web/chat/todos/panel-setting"
import { formatCost, formatTokens } from "@/chat/turn/facts"
import { lastTurn, type UsageTotals } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { activityOf, type Activity, type ActivityKind } from "@/status/activity"
import { ActivityChips } from "#web/status/activity-chips"
import { PrefillMeter } from "#web/status/prefill"
import { useWaitText, WaitText } from "#web/status/request-wait"
import { useApp } from "@/store"
import "#web/chat/turn/turn.css"
import "#web/status/strip.css"

export const USAGE_DETAILS = "Session usage"
export const UNPRICED_TURNS = "Some turns have no reported price."
/** The turn waits on the reader, whose ask the strip names rather than a prefill. */
const WAITING: ActivityKind = "waiting"
const WORKING: ActivityKind = "working"

type Usage = ChatSession["usage"]

/** How full the context window is, as a bar and a share. */
export function Gauge({ usage }: { usage: NonNullable<Usage> }) {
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

/** What the turn is doing and since when, or how far the provider has read its
 * prompt unless the turn waits on the reader, which matters more. A request
 * without output says how long it waits, in place of the turn's clock. It
 * reads the prefill from the store itself, so a progress frame draws only this. */
function ActivityText({ sessionId, activity, startedAt }: { sessionId: string; activity: Activity; startedAt: number | null }) {
  const prefill = useApp((state) => state.sessions[sessionId]?.prefill ?? NO_PREFILL)
  const wait = activity.kind === WORKING ? shownWait(prefill) : null
  const waiting = useWaitText(wait)
  if (waiting !== null) return <WaitText wait={wait} text={waiting} />
  return (
    <>
      {prefill.progress === null || activity.kind === WAITING
        ? <span className="status-text">{activity.text}</span>
        : <PrefillMeter progress={prefill.progress} perSecond={prefill.rate.perSecond} />}
      {startedAt !== null && <Clock since={startedAt} className="status-clock" />}
    </>
  )
}

/** The chat's status at the end of the composer's control line, which never
 * changes its height: what the turn is doing and for how long, what else runs
 * or waits, the todo list's progress, how full the context is and what the
 * session spent, then the queue's count in `queueRef` and the chat's
 * `actions`. Each opens what it sums up. */
export const StatusStrip = memo(function StatusStrip({
  session,
  todoPanel,
  todos,
  queueRef,
  actions,
}: {
  session: ChatSession
  todoPanel: string
  todos: readonly Todo[]
  queueRef?: Ref<HTMLSpanElement>
  actions?: ReactNode
}) {
  const activity = useApp(useShallow((state) => activityOf(state.sessions[session.id] ?? session)))
  const startedAt = useApp((state) => session.turn === null ? null : (lastTurn((state.sessions[session.id] ?? session).turns)?.startedAt ?? null))
  const { usage, totals } = session
  const reported = usage !== null || totals.reports > 0
  return (
    <div className="dock-status" data-testid="status-strip">
      <span className="status-activity" data-testid="status-activity" data-activity={activity.kind}>
        <span className="status-dot" aria-hidden />
        <ActivityText sessionId={session.id} activity={activity} startedAt={startedAt} />
      </span>
      <ActivityChips sessionId={session.id} />
      <TodoChip panel={todoPanel} source={todoSource(session.id, null)} items={todos} task={null} />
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
      {queueRef && <span ref={queueRef} className="contents" />}
      {actions}
    </div>
  )
})
