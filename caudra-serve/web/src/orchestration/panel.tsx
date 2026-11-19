import { useCallback, useMemo, useState } from "react"

import { BackgroundChild } from "#web/chat/children/background-child"
import { UnreadGuidance } from "#web/chat/children/unread-guidance"
import { BoundedText } from "#web/chat/show-more"
import type { Subagent } from "@/chat/types"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { SidebarMenu } from "#web/components/ui/sidebar"
import { TaskControls } from "#web/controls/task-controls"
import { HoverCardsContext, useHoverCards } from "#web/hooks/use-hover-cards"
import { saveLayout } from "#web/lib/layout"
import { usePanel } from "#web/router"
import { shownOrder } from "@/sessions/organization"
import { SESSION_ROW, SessionRow } from "#web/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import { chatConnectionOf, sessionFeatures, sessionNode, useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"
import { Guide } from "./guide"
import {
  ACTIVE_STATES,
  GUIDE_FEATURE,
  IN_BACKGROUND_FACT,
  LIST_FEATURE,
  TRANSCRIPT_FEATURE,
  TRANSCRIPT_TAIL_FEATURE,
  agentBudget,
  elapsed,
  isTerminal,
  lineage,
  selectsTask,
  selectsWorkflow,
  taskState,
  taskAgent,
  workflowSelection,
  type Task,
  type TaskNode,
  type Workflow
} from "@/orchestration/model"
import { Transcript } from "./transcript"
import { useRemote } from "./use-remote"
import { RemoteCommissions } from "#web/watch/remote-commissions"

const PAGE_ENTRIES = 50
const TEXT_STYLE = "max-h-64 overflow-auto whitespace-pre-wrap break-words text-xs"
const INDENTS = ["pl-0", "pl-3", "pl-6", "pl-9"]
export const OPEN_SESSION = "Open a session to inspect its tasks."
const NO_SUBAGENTS: readonly Subagent[] = []
const LISTED_SESSIONS = 8
const TASKS_PANEL = "tasks"
const TASK_REFUSAL =
  "This server does not support the Tasks panel. Update Caudra on the server to use it."

function flattened(nodes: TaskNode[]): { node: TaskNode; depth: number }[] {
  const pending = nodes.map((node) => ({ node, depth: 0 })).reverse()
  const rows: { node: TaskNode; depth: number }[] = []
  while (pending.length) {
    const row = pending.pop()!
    rows.push(row)
    for (const node of [...row.node.children].reverse())
      pending.push({ node, depth: row.depth + 1 })
  }
  return rows
}

function StateBadge({ state }: { state: string }) {
  return (
    <Badge variant={["failed", "error"].includes(state) ? "destructive" : "secondary"}>
      {state === "cancelling" ? "Cancelling" : state}
    </Badge>
  )
}

function StopTask({
  sessionId,
  task,
  disabled,
  refresh,
  onCancelled
}: {
  sessionId: string
  task: Task
  disabled: boolean
  refresh: () => void
  onCancelled: () => void
}) {
  const stop = useApp((state) => state.stopChild)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  return (
    <div className="flex flex-col gap-2">
      <Button
        variant="outline"
        className="min-h-11 self-start"
        disabled={disabled || busy || !ACTIVE_STATES.has(task.state)}
        onClick={() => {
          setBusy(true)
          setError(null)
          void stop(sessionId, task.task_id, task.kind === "shell" ? "task" : "subagent")
            .then(onCancelled)
            .catch((error) => setError(errorMessage(error)))
            .finally(() => {
              setBusy(false)
              refresh()
            })
        }}
      >
        {busy || task.state === "cancelling"
          ? task.kind === "shell"
            ? "Stopping…"
            : "Cancelling…"
          : task.kind === "shell"
            ? "Stop task"
            : "Cancel subagent"}
      </Button>
      {task.kind === "agent" && !task.background && !disabled && (
        <BackgroundChild sessionId={sessionId} subagentId={task.task_id} className="min-h-11 self-start" say={setError} />
      )}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}

export function WorkflowDetails({
  workflow,
  select
}: {
  workflow: Workflow
  select: (task: string) => void
}) {
  const budget = agentBudget(workflow)
  const [logs, setLogs] = useState(PAGE_ENTRIES)
  return (
    <section className="flex min-w-0 flex-col gap-3" aria-label="Workflow details">
      <div className="flex items-start justify-between gap-2">
        <h3 className="min-w-0 break-words font-medium">{workflow.display_name}</h3>
        <StateBadge state={workflow.status} />
      </div>
      <p className="text-xs text-muted-foreground">{workflow.workflow_name}</p>
      <div className="flex flex-col gap-1">
        <label htmlFor={`budget-${workflow.run_id}`} className="text-xs">
          {budget.used} / {budget.limit} agents · {budget.remaining} remaining
        </label>
        <progress
          id={`budget-${workflow.run_id}`}
          className="h-2 w-full accent-primary"
          max={100}
          value={budget.percent}
        />
        <p className="text-xs text-muted-foreground">
          {workflow.usage.tokens_used.toLocaleString()} tokens used
        </p>
      </div>
      <ol className="flex flex-col gap-2 border-l pl-3 text-sm" aria-label="Workflow phases">
        {workflow.phases.map((phase, index) => (
          <li
            key={`${phase}:${index}`}
            aria-current={phase === workflow.phase ? "step" : undefined}
            className={phase === workflow.phase ? "font-medium" : "text-muted-foreground"}
          >
            {phase}
            {phase === workflow.phase
              ? " · current"
              : workflow.phase_history.some((entry) => entry.title === phase)
                ? " · visited"
                : ""}
          </li>
        ))}
      </ol>
      {workflow.phase_history.length > 0 && (
        <details className="text-xs">
          <summary className="min-h-11 py-3">Phase history</summary>
          <ol className="flex flex-col gap-2 border-l pl-3" aria-label="Phase history">
            {workflow.phase_history.slice(-PAGE_ENTRIES).map((phase, index) => (
              <li key={`${phase.started_at}:${index}`}>
                {phase.title} ·{" "}
                <time dateTime={new Date(phase.started_at * 1000).toISOString()}>
                  {new Date(phase.started_at * 1000).toLocaleTimeString()}
                </time>
              </li>
            ))}
          </ol>
        </details>
      )}
      {workflow.pause_message && <p className="text-sm">{workflow.pause_message}</p>}
      {workflow.error && <p className="text-sm text-destructive">{workflow.error}</p>}
      {workflow.roster.length > 0 && (
        <section aria-label="Workflow agents" className="flex flex-col gap-1">
          <h4 className="text-sm font-medium">Agents</h4>
          {workflow.roster.slice(0, PAGE_ENTRIES).map((entry, index) => {
            const row = entry && typeof entry === "object" && !Array.isArray(entry) ? entry : {}
            const id = typeof row.task_id === "string" ? row.task_id : null
            const label =
              typeof row.label === "string"
                ? row.label
                : typeof row.name === "string"
                  ? row.name
                  : (id ?? `Agent ${index + 1}`)
            return (
              <div key={index} className="flex flex-wrap items-center gap-2 text-xs">
                {id ? (
                  <Button
                    variant="link"
                    className="min-h-11 min-w-0 whitespace-normal"
                    onClick={() => select(id)}
                  >
                    {label}
                  </Button>
                ) : (
                  <span>{label}</span>
                )}
                {typeof row.state === "string" && <StateBadge state={row.state} />}
              </div>
            )
          })}
          {workflow.roster.length > PAGE_ENTRIES && (
            <p className="text-xs text-muted-foreground">More agents appear in the task list.</p>
          )}
        </section>
      )}
      <section className="flex flex-col gap-2 text-xs" aria-label="Workflow logs">
        <h4 className="text-sm font-medium">Logs</h4>
        {workflow.logs.length === 0 && <p className="text-muted-foreground">No log entries yet.</p>}
        {workflow.logs.slice(0, logs).map((log, index) => (
          <p key={index} className="break-words">
            {log.message}
          </p>
        ))}
        {workflow.logs.length > logs && (
          <Button
            className="min-h-11"
            variant="outline"
            onClick={() => setLogs(logs + PAGE_ENTRIES)}
          >
            Show more logs
          </Button>
        )}
      </section>
      {workflow.result_preview && (
        <BoundedText className={TEXT_STYLE} text={workflow.result_preview} />
      )}
    </section>
  )
}

function ConnectedPanel({ sessionId }: { sessionId: string }) {
  const { search, setPanel } = usePanel()
  const listTasks = useApp((state) => state.listTasks)
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const subagents = useApp((state) => state.sessions[sessionId]?.subagents ?? NO_SUBAGENTS)
  const readiness = useApp((state) => state.sessions[sessionId]?.readiness)
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const load = useCallback(() => listTasks(sessionId), [listTasks, sessionId])
  const { data, error, refresh } = useRemote(load, revision)
  const [shown, setShown] = useState(PAGE_ENTRIES)
  const [cancelling, setCancelling] = useState<ReadonlySet<string>>(() => new Set())
  const tasks = useMemo(
    () =>
      data?.tasks.map((task) =>
        taskState(
          task,
          features.includes(TRANSCRIPT_TAIL_FEATURE)
            ? undefined
            : taskAgent(task, subagents),
          cancelling
        )
      ) ?? [],
    [data, cancelling, subagents, features]
  )
  const rows = useMemo(() => flattened(lineage(tasks)), [tasks])
  const selection = search.task
  const selected = selection === undefined ? undefined : tasks.find((task) => selectsTask(task, selection))
  const workflow = selection === undefined ? undefined : data?.workflows.find((workflow) => selectsWorkflow(workflow, selection))
  const agent = selected ? taskAgent(selected, subagents) : undefined
  const select = (task?: string) => setPanel("tasks", { task })
  const readOnly = readiness !== "ready"
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="orchestration-panel">
      <header className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1">
        <h2 className="text-sm font-medium">Tasks</h2>
        <Button variant="ghost" size="sm" className="min-h-11" onClick={refresh}>
          Refresh tasks
        </Button>
      </header>
      <div
        data-task-scroll
        data-testid="task-scroll"
        className="flex min-h-0 min-w-0 flex-1 flex-col gap-4 overflow-y-auto overscroll-contain p-3 pb-[max(1rem,env(safe-area-inset-bottom))]"
      >
        {readOnly && (
          <p role="status" className="text-sm text-muted-foreground">
            This session is read-only. You can inspect its tasks but not guide or stop them.
          </p>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        {!data && !error && (
          <p role="status" className="text-sm text-muted-foreground">
            Loading tasks…
          </p>
        )}
        {search.task ? (
          <>
            <Button variant="ghost" className="min-h-11 self-start" onClick={() => select()}>
              Back to all tasks
            </Button>
            {data && !selected && !workflow && (
              <p className="text-sm text-muted-foreground">
                This task is not in the session's task list. The server may no longer keep it.
              </p>
            )}
            {workflow && (
              <WorkflowDetails key={workflow.run_id} workflow={workflow} select={select} />
            )}
            {selected && (
              <>
                <section
                  className="flex min-w-0 flex-col gap-2"
                  aria-label="Task details"
                  data-testid="task-detail"
                >
                  <div className="flex items-start justify-between gap-2">
                    <h3 className="min-w-0 break-words font-medium">{selected.label}</h3>
                    <StateBadge state={selected.state} />
                  </div>
                  <p className="break-all font-mono text-xs text-muted-foreground">
                    {selected.task_id}
                  </p>
                  <p className="text-xs text-muted-foreground">
                    {selected.kind} · {elapsed(selected)}
                    {selected.background && ` · ${IN_BACKGROUND_FACT}`}
                    {agent?.model && ` · ${agent.model}`}
                    {agent?.tokens != null && ` · ${agent.tokens.toLocaleString()} tokens`}
                  </p>
                  {agent?.activity && <p className="text-sm">{agent.activity}</p>}
                  {selected.reports?.length ? (
                    <details className="text-sm">
                      <summary className="min-h-11 py-3">
                        Reports · {selected.reports.length}
                      </summary>
                      <BoundedText className={TEXT_STYLE} text={selected.reports.join("\n\n")} />
                      {selected.reports_truncated && <p>The server truncated earlier reports.</p>}
                    </details>
                  ) : null}
                  {selected.result_preview && (
                    <BoundedText className={TEXT_STYLE} text={selected.result_preview} />
                  )}
                  {selected.result_truncated && (
                    <p className="text-xs text-muted-foreground">Result preview truncated.</p>
                  )}
                  <StopTask
                    key={selected.invocation_id}
                    sessionId={sessionId}
                    task={selected}
                    disabled={readOnly || !!error}
                    refresh={refresh}
                    onCancelled={() =>
                      setCancelling((previous) => new Set([...previous, selected.invocation_id]))
                    }
                  />
                </section>
                {selected.kind === "agent" &&
                  (features.includes(GUIDE_FEATURE) ? (
                    <Guide
                      key={selected.invocation_id}
                      sessionId={sessionId}
                      task={selected}
                      disabled={readOnly || !!error}
                      refresh={refresh}
                    />
                  ) : (
                    <p className="text-sm text-muted-foreground">
                      Update the server to guide or replace subagent turns.
                    </p>
                  ))}
                {selected.kind === "agent" && <UnreadGuidance sessionId={sessionId} taskId={selected.task_id} />}
                {selected.kind === "agent" && (
                  <TaskControls sessionId={sessionId} taskId={selected.task_id} ready={!readOnly && !error} />
                )}
                {selected.kind === "agent" &&
                  (features.includes(TRANSCRIPT_FEATURE) ? (
                    <Transcript
                      key={selected.invocation_id}
                      sessionId={sessionId}
                      taskId={selected.task_id}
                      invocationId={selected.invocation_id}
                      terminal={isTerminal(selected)}
                      revision={JSON.stringify([revision, selected])}
                    />
                  ) : (
                    <p className="text-sm text-muted-foreground">
                      Update the server to read subagent transcripts.
                    </p>
                  ))}
              </>
            )}
          </>
        ) : (
          <>
            {data?.workflows.map((workflow) => (
              <button
                key={workflow.run_id}
                className="flex min-h-11 items-start justify-between gap-2 rounded-lg border p-3 text-left text-sm focus-visible:outline-2 focus-visible:outline-ring"
                onClick={() => select(workflowSelection(workflow))}
              >
                <span className="min-w-0 break-words">
                  <span className="block font-medium">{workflow.display_name}</span>
                  <span className="text-xs text-muted-foreground">
                    Workflow · {workflow.phase ?? "Not started"} · {workflow.usage.agents_admitted}/
                    {workflow.agent_budget} agents
                  </span>
                </span>
                <StateBadge state={workflow.status} />
              </button>
            ))}
            {data?.workflows.length === 0 && (
              <p className="text-xs text-muted-foreground">
                No workflow runs reported by this server.
              </p>
            )}
            {data && rows.length === 0 && (
              <p className="text-sm text-muted-foreground">
                No tasks yet. Subagents and background commands appear here when this session starts
                them.
              </p>
            )}
            <ol className="flex min-w-0 flex-col gap-2" aria-label="Task lineage">
              {rows.slice(0, shown).map(({ node, depth }) => {
                const agent = taskAgent(node.task, subagents)
                return (
                  <li
                    key={node.task.invocation_id}
                    className={INDENTS[Math.min(depth, INDENTS.length - 1)]}
                  >
                    <button
                      className="flex min-h-11 w-full flex-col gap-2 rounded-lg border p-3 text-left text-sm hover:bg-accent/50 focus-visible:outline-2 focus-visible:outline-ring"
                      onClick={() => select(node.task.task_id)}
                    >
                      <span className="flex w-full items-start justify-between gap-2">
                        <span className="min-w-0 break-words font-medium">{node.task.label}</span>
                        <StateBadge state={node.task.state} />
                      </span>
                      <span className="text-xs text-muted-foreground">
                        {node.task.kind} · {elapsed(node.task)}
                        {node.task.background && ` · ${IN_BACKGROUND_FACT}`}
                        {depth > 0 && " · child task"}
                        {node.missingParent && " · parent not listed"}
                      </span>
                      {agent?.model && (
                        <span className="text-xs text-muted-foreground">{agent.model}</span>
                      )}
                      {!!node.task.reports?.length && (
                        <span className="text-xs">{node.task.reports.length} reports</span>
                      )}
                      {agent?.activity && (
                        <span className="line-clamp-2 text-xs text-muted-foreground">
                          {agent.activity}
                        </span>
                      )}
                    </button>
                  </li>
                )
              })}
            </ol>
            {rows.length > shown && (
              <Button
                variant="outline"
                className="min-h-11"
                onClick={() => setShown(shown + PAGE_ENTRIES)}
              >
                Show more tasks · {rows.length - shown} remaining
              </Button>
            )}
            <RemoteCommissions sessionId={sessionId} />
          </>
        )}
      </div>
    </div>
  )
}

/** The sidebar's first sessions, each opening on this panel to inspect its tasks. */
function NoSession() {
  const sessions = shownOrder(useOrganized()).slice(0, LISTED_SESSIONS)
  const hover = useHoverCards()
  return (
    <HoverCardsContext.Provider value={hover.cards}>
      <div
        className="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto p-2"
        data-testid="tasks-no-session"
        {...hover.list}
        onClickCapture={(event) => {
          const id = (event.target as Element).closest(SESSION_ROW)?.getAttribute("data-session-id")
          if (id) saveLayout(localStorage, id, { panel: TASKS_PANEL })
        }}
      >
        <p className="px-2 pt-2 text-sm text-muted-foreground">{OPEN_SESSION}</p>
        {sessions.length > 0 && (
          <SidebarMenu className="rounded-md bg-sidebar p-1 text-sidebar-foreground">
            {sessions.map((session) => (
              <SessionRow key={session.id} session={session} />
            ))}
          </SidebarMenu>
        )}
      </div>
    </HoverCardsContext.Provider>
  )
}

export default function OrchestrationPanel() {
  const sessionId = useApp((state) => state.activeSessionId)
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(LIST_FEATURE))
  const connection = useApp((state) => chatConnectionOf(state, sessionNode(state, sessionId), sessionId === null ? undefined : state.sessions[sessionId]?.instance))
  const readiness = useApp((state) =>
    sessionId ? state.sessions[sessionId]?.readiness : undefined
  )
  if (!sessionId) return <NoSession />
  if (connection !== "open" || readiness === "loading")
    return (
      <p role="status" className="p-4 text-sm text-muted-foreground">
        Waiting for the session to reconnect…
      </p>
    )
  if (!supported) return <p className="p-4 text-sm text-muted-foreground">{TASK_REFUSAL}</p>
  if (readiness !== "ready")
    return (
      <p className="p-4 text-sm text-muted-foreground">Reopen this session to inspect its tasks.</p>
    )
  return <ConnectedPanel key={`${sessionId}:${readiness}`} sessionId={sessionId} />
}
