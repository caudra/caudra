import { useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from "react"
import { ChevronRightIcon, RefreshCwIcon } from "lucide-react"

import { UnreadGuidance } from "#web/chat/children/unread-guidance"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import { BoundedText } from "#web/chat/show-more"
import type { Subagent } from "@/chat/types"
import { CopyButton } from "#web/components/surfaces/copy-value"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { SidebarMenu } from "#web/components/ui/sidebar"
import { SaidLine } from "#web/controls/parts"
import { HoverCardsContext, useHoverCards } from "#web/hooks/use-hover-cards"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { saveLayout } from "#web/lib/layout"
import { usePanel } from "#web/router"
import { shownOrder } from "@/sessions/organization"
import { SESSION_ROW, SessionRow } from "#web/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import { chatConnectionOf, sessionFeatures, sessionNode, StoreContext, useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"
import {
  ACTIVE_STATES,
  IN_BACKGROUND_FACT,
  LIST_FEATURE,
  LOADING_TASKS,
  NO_TASKS,
  READ_ONLY_TASKS,
  REFRESH_TASKS,
  TASKS_LABEL,
  TRANSCRIPT_FEATURE,
  TRANSCRIPT_TAIL_FEATURE,
  agentBudget,
  elapsed,
  flattened,
  lineage,
  selectsTask,
  selectsWorkflow,
  stateText,
  stopTaskText,
  taskState,
  taskAgent,
  workflowSelection,
  type Task,
  type Workflow
} from "@/orchestration/model"
import { AskAboutTask } from "#web/controls/task-controls"
import { offered, TASK_MENU, useTaskActions } from "./task-actions"
import { useRemote } from "./use-remote"
import { RemoteCommissions } from "#web/watch/remote-commissions"
import { conversationOf, pastRunOf } from "@/orchestration/target"

const PAGE_ENTRIES = 50
const TEXT_STYLE = "max-h-64 overflow-auto whitespace-pre-wrap break-words text-xs"
const INDENTS = ["pl-0", "pl-3", "pl-6", "pl-9"]
const ROW_STYLE =
  "flex min-h-11 w-full flex-col gap-1 rounded-lg border p-3 text-left text-sm transition-colors hover:bg-accent/50 focus-visible:outline-2 focus-visible:outline-ring motion-reduce:transition-none"
export const OPEN_SESSION = "Open a session to inspect its tasks."
export const REFRESH = "Refresh"
const PARENT_NOT_LISTED = "parent not listed"
const PHASE_HISTORY = "Phase history"
export const WORKFLOW_USAGE = "Usage"
export const WORKFLOW_AGENTS = "Agents"
export const WORKFLOW_LOGS = "Logs"
const NO_SUBAGENTS: readonly Subagent[] = []
const LISTED_SESSIONS = 8
const TASKS_PANEL = "tasks"
/** The task each session's address last selected, whose conversation opened
 * once: the panel mounting again, as on a phone coming back to it, opens it no more. */
const resolvedLinks = new Map<string, string>()
const TASK_REFUSAL =
  "This server does not support the Tasks panel. Update Caudra on the server to use it."

function facts(...parts: (string | false | null | undefined)[]): string {
  return parts.filter(Boolean).join(" · ")
}

function StatePill({ state }: { state: string }) {
  return <StatusPill size="sm" tone={stateTone(state)} label={stateText(state)} />
}

/** A titled part of the details, closed until asked for. */
function Fold({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Collapsible className="flex flex-col gap-2">
      <CollapsibleTrigger asChild>
        <Button
          variant="ghost"
          size="sm"
          className="group self-start px-1 text-xs font-medium tracking-wide text-muted-foreground uppercase pointer-coarse:min-h-11"
        >
          <ChevronRightIcon className="transition-transform duration-200 group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
          {title}
        </Button>
      </CollapsibleTrigger>
      <CollapsibleContent>{children}</CollapsibleContent>
    </Collapsible>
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
    <>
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
        {stopTaskText(task, busy)}
      </Button>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </>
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
      <div className="flex flex-col gap-0.5">
        <div className="flex items-start justify-between gap-2">
          <h3 className="min-w-0 break-words font-medium">{workflow.display_name}</h3>
          <StatePill state={workflow.status} />
        </div>
        <p className="text-xs text-muted-foreground">
          {facts(workflow.workflow_name, `${budget.used}/${budget.limit} agents`)}
        </p>
      </div>
      {workflow.pause_message && <Notice tone="warning">{workflow.pause_message}</Notice>}
      {workflow.error && <Notice tone="danger">{workflow.error}</Notice>}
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
        <Fold title={PHASE_HISTORY}>
          <ol className="flex flex-col gap-2 border-l pl-3 text-xs" aria-label={PHASE_HISTORY}>
            {workflow.phase_history.slice(-PAGE_ENTRIES).map((phase, index) => (
              <li key={`${phase.started_at}:${index}`}>
                {phase.title} ·{" "}
                <time dateTime={new Date(phase.started_at * 1000).toISOString()}>
                  {new Date(phase.started_at * 1000).toLocaleTimeString()}
                </time>
              </li>
            ))}
          </ol>
        </Fold>
      )}
      <Fold title={WORKFLOW_USAGE}>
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
      </Fold>
      {workflow.roster.length > 0 && (
        <Fold title={`${WORKFLOW_AGENTS} (${workflow.roster.length})`}>
          <section aria-label="Workflow agents" className="flex flex-col gap-1">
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
                  {typeof row.state === "string" && <StatePill state={row.state} />}
                </div>
              )
            })}
            {workflow.roster.length > PAGE_ENTRIES && (
              <p className="text-xs text-muted-foreground">More agents appear in the task list.</p>
            )}
          </section>
        </Fold>
      )}
      {workflow.logs.length > 0 && (
        <Fold title={`${WORKFLOW_LOGS} (${workflow.logs.length})`}>
          <section className="flex flex-col gap-2 text-xs" aria-label="Workflow logs">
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
        </Fold>
      )}
      {workflow.result_preview && (
        <BoundedText className={TEXT_STYLE} text={workflow.result_preview} />
      )}
    </section>
  )
}

/** Opens the conversation of `task`, at its exact run, where it has one,
 * over the chat on a phone. */
function useOpenTask(sessionId: string): (task: Task) => void {
  const store = useContext(StoreContext)!
  const { setPanel } = usePanel()
  const phone = usePhoneLayout()
  return useCallback(
    (task: Task) => {
      const state = store.getState()
      const key = conversationOf(task, state.sessions[sessionId], sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE))
      if (key === null) return
      state.openChild(sessionId, key, pastRunOf(task, key))
      if (phone) setPanel("chat")
    },
    [store, sessionId, setPanel, phone]
  )
}

function TaskDetail({
  sessionId,
  task,
  agent,
  disabled,
  refresh,
  onCancelled
}: {
  sessionId: string
  task: Task
  agent: Subagent | undefined
  disabled: boolean
  refresh: () => void
  onCancelled: () => void
}) {
  const { background, retryNow, switchModel, said, dialog } = useTaskActions(sessionId, task.task_id, !disabled)
  const actions = offered(background, retryNow, switchModel)
  const subagent = task.kind === "agent"
  const opens = useApp((state) => conversationOf(task, state.sessions[sessionId], sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE)) !== null)
  const open = useOpenTask(sessionId)
  return (
    <>
      <section className="flex min-w-0 flex-col gap-3" aria-label="Task details" data-testid="task-detail">
        <div className="flex items-start gap-2">
          <h3 className="min-w-0 flex-1 break-words font-medium">{task.label}</h3>
          <StatePill state={task.state} />
          {subagent && actions.length > 0 && <RowMenu label={TASK_MENU} actions={actions} testId="task-menu" />}
        </div>
        {opens && (
          <Button variant="outline" className="min-h-11 self-start" onClick={() => open(task)}>
            {OPEN_CONVERSATION}
          </Button>
        )}
        {agent?.activity && <p className="text-sm">{agent.activity}</p>}
        <DetailList>
          <DetailRow name="ID">
            <span className="flex items-center gap-1">
              <code className="min-w-0 break-all font-mono">{task.task_id}</code>
              <CopyButton text={task.task_id} what="Task ID" label="Copy task ID" />
            </span>
          </DetailRow>
          <DetailRow name="Kind">{facts(task.kind, task.background && IN_BACKGROUND_FACT)}</DetailRow>
          <DetailRow name="Elapsed">{elapsed(task)}</DetailRow>
          {agent?.model && <DetailRow name="Model">{agent.model}</DetailRow>}
          {agent?.tokens != null && <DetailRow name="Tokens">{agent.tokens.toLocaleString()}</DetailRow>}
        </DetailList>
        {task.reports?.length ? (
          <Fold title={`Reports (${task.reports.length})`}>
            <BoundedText className={TEXT_STYLE} text={task.reports.join("\n\n")} />
            {task.reports_truncated && <p className="text-xs text-muted-foreground">The server truncated earlier reports.</p>}
          </Fold>
        ) : null}
        {task.result_preview && <BoundedText className={TEXT_STYLE} text={task.result_preview} />}
        {task.result_truncated && <p className="text-xs text-muted-foreground">Result preview truncated.</p>}
        <StopTask
          key={task.invocation_id}
          sessionId={sessionId}
          task={task}
          disabled={disabled}
          refresh={refresh}
          onCancelled={onCancelled}
        />
        <SaidLine said={said} />
      </section>
      {subagent && (
        <>
          <UnreadGuidance sessionId={sessionId} taskId={task.task_id} />
          <AskAboutTask sessionId={sessionId} taskId={task.task_id} ready={!disabled} />
          {dialog}
        </>
      )}
    </>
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
  const select = (task?: string) => setPanel("tasks", { task })
  const open = useOpenTask(sessionId)
  const loaded = readiness !== undefined && readiness !== "loading"
  useEffect(() => {
    if (selection === undefined) resolvedLinks.delete(sessionId)
    if (selection === undefined || data === null || !loaded || resolvedLinks.get(sessionId) === selection) return
    resolvedLinks.set(sessionId, selection)
    if (selected) open(selected)
  }, [sessionId, selection, data, loaded, selected, open])
  const readOnly = readiness !== "ready"
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="orchestration-panel">
      <header className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1">
        <h2 className="text-sm font-medium">{TASKS_LABEL}</h2>
        <Button variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={REFRESH} title={REFRESH_TASKS} onClick={refresh}>
          <RefreshCwIcon />
        </Button>
      </header>
      <div
        data-task-scroll
        data-testid="task-scroll"
        className="flex min-h-0 min-w-0 flex-1 flex-col gap-4 overflow-y-auto overscroll-contain p-3 pb-[max(1rem,env(safe-area-inset-bottom))]"
      >
        {readOnly && (
          <Notice tone="info" role="status">
            {READ_ONLY_TASKS}
          </Notice>
        )}
        {error && (
          <Notice tone="danger" role="alert">
            {error}
          </Notice>
        )}
        {!data && !error && (
          <p role="status" className="text-sm text-muted-foreground">
            {LOADING_TASKS}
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
              <TaskDetail
                key={selected.task_id}
                sessionId={sessionId}
                task={selected}
                agent={taskAgent(selected, subagents)}
                disabled={readOnly || !!error}
                refresh={refresh}
                onCancelled={() =>
                  setCancelling((previous) => new Set([...previous, selected.invocation_id]))
                }
              />
            )}
          </>
        ) : (
          <>
            {data?.workflows.map((workflow) => (
              <button
                key={workflow.run_id}
                className={ROW_STYLE}
                onClick={() => select(workflowSelection(workflow))}
              >
                <span className="flex w-full items-start justify-between gap-2">
                  <span className="min-w-0 break-words font-medium">{workflow.display_name}</span>
                  <StatePill state={workflow.status} />
                </span>
                <span className="truncate text-xs text-muted-foreground">
                  {facts(
                    "Workflow",
                    workflow.phase ?? "Not started",
                    `${workflow.usage.agents_admitted}/${workflow.agent_budget} agents`
                  )}
                </span>
              </button>
            ))}
            {data && rows.length === 0 && (
              <p className="text-sm text-muted-foreground">{NO_TASKS}</p>
            )}
            <ol className="flex min-w-0 flex-col gap-2" aria-label="Task lineage">
              {rows.slice(0, shown).map(({ node, depth }) => {
                const agent = taskAgent(node.task, subagents)
                return (
                  <li
                    key={node.task.invocation_id}
                    className={INDENTS[Math.min(depth, INDENTS.length - 1)]}
                  >
                    <button className={ROW_STYLE} onClick={() => select(node.task.task_id)}>
                      <span className="flex w-full items-start justify-between gap-2">
                        <span className="min-w-0 break-words font-medium">{node.task.label}</span>
                        <StatePill state={node.task.state} />
                      </span>
                      <span className="truncate text-xs text-muted-foreground">
                        {facts(
                          node.task.kind,
                          elapsed(node.task),
                          node.task.background && IN_BACKGROUND_FACT,
                          agent?.model,
                          node.missingParent && PARENT_NOT_LISTED
                        )}
                      </span>
                      {agent?.activity && (
                        <span className="line-clamp-1 text-xs text-muted-foreground">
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
