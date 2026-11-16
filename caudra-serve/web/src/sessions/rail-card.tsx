import { cn } from "cn"
import { LoaderCircleIcon, SquareTerminalIcon } from "lucide-react"

import { formatTokens } from "@/chat/turn/facts"
import { useNow } from "@/hooks/use-now"
import { nodeOf } from "@/lib/node"
import { TaskLink } from "@/orchestration/task-link"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { age, ATTENTION_LABELS, type Attention } from "@/sessions/organization"
import { TONES, useSessionLabel } from "@/sessions/session-row"
import { moreSubagents, SessionHolder, shellsLabel, STOPPING, useSessionStatus } from "@/status/session-status"
import { Gauge } from "@/status/strip"
import { projectsOf, useApp } from "@/store"

/** The most subagents a card names before it counts the rest. */
export const CARD_SUBAGENTS = 3
const CONTEXT = "Context"
const DETAIL = "flex min-w-0 items-center gap-1.5 text-muted-foreground [&_svg]:size-3 [&_svg]:shrink-0"

export function planProgress(done: number, total: number): string {
  return `${done} of ${total} ${total === 1 ? "step" : "steps"}`
}

/** A session on the collapsed rail, in more words than its icon: its
 * status, what it runs, how far its plan and context are when the page has
 * it loaded, and where it is. */
export function RailCard({ session, pill }: { session: ListedSession; pill: Attention | null }) {
  const now = useNow()
  const status = useSessionStatus(session.id)
  const plan = useApp((state) => state.sessions[session.id]?.plan)
  const usage = useApp((state) => state.sessions[session.id]?.usage ?? null)
  const place = useApp((state) => placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
  const listed = status?.subagents.slice(0, CARD_SUBAGENTS) ?? []
  const more = status === undefined ? 0 : status.subagents.length - listed.length + status.more
  const shells = status?.shells ?? 0
  const done = plan?.filter((entry) => entry.status === "completed").length ?? 0
  const updated = session.updatedAt && age(session.updatedAt, now)
  const title = useSessionLabel(session)
  return (
    <div className="flex flex-col gap-1.5 text-xs" data-testid="rail-card">
      <p className="flex items-baseline gap-2">
        <span className="min-w-0 flex-1 font-medium break-words">{title}</span>
        {pill && <span className={cn("shrink-0", TONES[pill])}>{ATTENTION_LABELS[pill]}</span>}
      </p>
      {status?.stopping && <p className="text-muted-foreground">{STOPPING}</p>}
      {(listed.length > 0 || more > 0) && (
        <ul className="flex flex-col gap-0.5" data-testid="card-subagents">
          {listed.map((subagent) => (
            <li key={subagent.id} className={DETAIL}>
              <LoaderCircleIcon aria-hidden className="animate-spin" />
              <TaskLink sessionId={session.id} taskId={subagent.id} className="min-h-0">
                <span className="truncate">{subagent.name}</span>
              </TaskLink>
            </li>
          ))}
          {more > 0 && <li className="pl-4.5 text-muted-foreground">{moreSubagents(more)}</li>}
        </ul>
      )}
      {shells > 0 && (
        <p className={DETAIL} data-testid="card-shells">
          <SquareTerminalIcon aria-hidden />
          {shellsLabel(shells)}
        </p>
      )}
      {plan !== undefined && plan.length > 0 && (
        <p className="text-muted-foreground" data-testid="card-plan">
          {planProgress(done, plan.length)}
        </p>
      )}
      {usage && (
        <p className={DETAIL} data-testid="card-context">
          {CONTEXT}
          <Gauge usage={usage} />
          {formatTokens(usage.used)} / {formatTokens(usage.size)}
        </p>
      )}
      <p className={cn(DETAIL, "flex-wrap")}>
        <span className="truncate">{place}</span>
        <SessionHolder id={session.id} node={nodeOf(session)} />
        {updated && <span className="ml-auto shrink-0 tabular-nums">{updated}</span>}
      </p>
    </div>
  )
}
