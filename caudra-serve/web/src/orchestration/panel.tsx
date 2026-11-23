import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from "react"
import { useRouterState } from "@tanstack/react-router"
import { cn } from "cn"
import {
  ArrowLeftIcon,
  BotIcon,
  ChevronRightIcon,
  ChevronsDownIcon,
  CircleCheckIcon,
  CircleDotIcon,
  CircleIcon,
  CopyIcon,
  ListFilterIcon,
  ListTodoIcon,
  MessagesSquareIcon,
  RefreshCwIcon,
  SquareTerminalIcon,
  WorkflowIcon,
  type LucideIcon
} from "lucide-react"

import { OPEN_CONVERSATION } from "@/chat/children/words"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import { BoundedText } from "#web/chat/show-more"
import { useChildMenu } from "#web/chat/subagent-card"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { SidebarMenu } from "#web/components/ui/sidebar"
import { SaidLine } from "#web/controls/parts"
import { useAskAboutTask } from "#web/controls/task-controls"
import { HoverCardsContext, useHoverCards } from "#web/hooks/use-hover-cards"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { copy } from "#web/lib/clipboard"
import { saveLayout } from "#web/lib/layout"
import { usePanel } from "#web/router"
import { shownOrder } from "@/sessions/organization"
import { SESSION_ROW, SessionRow } from "#web/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import { chatConnectionOf, openChildOf, openShellOf, sessionFeatures, sessionNode, StoreContext, useApp } from "@/store"
import {
  BACK_TO_TASKS,
  BACKGROUND,
  FOREGROUND,
  LIST_FEATURE,
  LOADING_TASKS,
  NO_TASKS,
  READ_ONLY_TASKS,
  REFRESH_TASKS,
  TASKS_LABEL,
  TRANSCRIPT_FEATURE,
  TRANSCRIPT_TAIL_FEATURE,
  agentBudget,
  branchRuns,
  elapsed,
  flattened,
  isTerminal,
  lineage,
  selectedTask,
  selectsWorkflow,
  stateText,
  taskState,
  taskAgent,
  workflowSelection,
  type Task,
  type TaskNode,
  type Workflow
} from "@/orchestration/model"
import { useTaskList } from "@/orchestration/use-task-list"
import { ModeMark } from "./mode-mark"
import { offered, TASK_MENU, useTaskActions } from "./task-actions"
import { RemoteCommissions } from "#web/watch/remote-commissions"
import { conversationOf, pastRunOf, sameShellTask, shellOfTask } from "@/orchestration/target"

const PAGE_ENTRIES = 50
/** How many settled branches show before they fold under Recent. */
const RECENT_SHOWN = 5
const TEXT_STYLE = "max-h-64 overflow-auto whitespace-pre-wrap break-words text-xs"
const INDENTS = ["", "ml-3 border-l pl-2", "ml-6 border-l pl-2", "ml-9 border-l pl-2"]
const CARD_STYLE =
  "relative transition-colors hover:bg-accent/50 motion-reduce:transition-none aria-[current=true]:border-primary/50 aria-[current=true]:bg-accent/40"
/** The title's button covers its card, so the whole card opens the row. */
const OPENER_STYLE =
  "min-w-0 text-left after:absolute after:inset-0 after:rounded-xl focus-visible:outline-none focus-visible:after:outline-2 focus-visible:after:outline-ring"
const GROUP_TITLE = "text-xs font-medium tracking-wide text-muted-foreground uppercase"
const ROW = "data-task-row"
const BACK = "data-back-to-tasks"
export const OPEN_SESSION = "Open a session to inspect its tasks."
export const REFRESH = "Refresh"
export const RUNNING_ONLY = "Running"
export const RECENT = "Recent"
export const COPY_TASK_ID = "Copy task ID"
export const TASK_MISSING = "This task is not in the session's task list. The server may no longer keep it."
const RUNNING_ONLY_TIP = "Show only what still runs"
const NOTHING_RUNNING = "Nothing is running."
const TASK_ID = "Task ID"
const WORKFLOWS = "Workflows"
const DETAILS = "Details"
const PARENT_NOT_LISTED = "parent not listed"
const PHASE_HISTORY = "Phase history"
export const WORKFLOW_USAGE = "Usage"
export const WORKFLOW_AGENTS = "Agents"
export const WORKFLOW_LOGS = "Logs"
const SETTLED_RUNS: ReadonlySet<string> = new Set(["completed", "cancelled", "failed"])
const SHELL_TASK = "shell"
const KINDS: Record<string, { icon: LucideIcon; label: string }> = {
  agent: { icon: BotIcon, label: "Subagent" },
  shell: { icon: SquareTerminalIcon, label: "Command" }
}
const PHASES = {
  visited: { icon: CircleCheckIcon, label: "visited" },
  current: { icon: CircleDotIcon, label: "current" },
  pending: { icon: CircleIcon, label: "pending" }
} as const
const NO_SUBAGENTS: readonly Subagent[] = []
/** The task addresses whose conversation opened since the page loaded, each
 * `session:selection`: an address opens once, so a refresh, a remount or a
 * phone coming back to the panel never opens what the reader closed. */
const openedAddresses = new Set<string>()
const LISTED_SESSIONS = 8
const TASKS_PANEL = "tasks"
const TASK_REFUSAL =
  "This server does not support the Tasks panel. Update Caudra on the server to use it."

function facts(...parts: (string | false | null | undefined)[]): string {
  return parts.filter(Boolean).join(" · ")
}

function kindOf(task: Task): { icon: LucideIcon; label: string } {
  return KINDS[task.kind] ?? { icon: ListTodoIcon, label: task.kind }
}

function StatePill({ state }: { state: string }) {
  return <StatusPill size="sm" tone={stateTone(state)} label={stateText(state)} />
}

/** A titled part of the details, closed unless `open` says otherwise. */
function Fold({ title, open, onOpenChange, children }: { title: string; open?: boolean; onOpenChange?: (open: boolean) => void; children: ReactNode }) {
  return (
    <Collapsible className="flex flex-col gap-2" open={open} onOpenChange={onOpenChange}>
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
      <CollapsibleContent className="flex flex-col gap-2">{children}</CollapsibleContent>
    </Collapsible>
  )
}

function ShowMore({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <Button variant="outline" size="sm" className="self-start pointer-coarse:min-h-11" onClick={onClick}>
      <ChevronsDownIcon />
      {label}
    </Button>
  )
}

function TaskScroll({ scroller, children }: { scroller?: RefObject<HTMLDivElement | null>; children: ReactNode }) {
  return (
    <div
      ref={scroller}
      data-task-scroll
      data-testid="task-scroll"
      className="flex min-h-0 min-w-0 flex-1 flex-col gap-4 overflow-y-auto overscroll-contain p-3 pb-[max(1rem,env(safe-area-inset-bottom))]"
    >
      {children}
    </div>
  )
}

/** The sticky head of a task's or workflow's details: the way back to the
 * list, then its name, state and menu. */
function DetailHeader({ back, icon: Icon, title, pill, menu }: { back: () => void; icon?: LucideIcon; title?: string; pill?: ReactNode; menu?: ReactNode }) {
  return (
    <header className="@container flex min-h-11 shrink-0 items-center gap-2 border-b px-2 py-1">
      <Button
        variant="ghost"
        size="sm"
        className="shrink-0 pointer-coarse:min-h-11 pointer-coarse:min-w-11"
        aria-label={BACK_TO_TASKS}
        title={BACK_TO_TASKS}
        onClick={back}
        {...{ [BACK]: true }}
      >
        <ArrowLeftIcon />
        <span className="hidden @xs:inline">{TASKS_LABEL}</span>
      </Button>
      {Icon && <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />}
      <h2 className="min-w-0 flex-1 truncate text-sm font-medium" title={title}>
        {title}
      </h2>
      {pill}
      {menu}
    </header>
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
      <p className="text-xs text-muted-foreground">
        {facts(workflow.workflow_name, `${budget.used}/${budget.limit} agents`)}
      </p>
      {workflow.pause_message && <Notice tone="warning">{workflow.pause_message}</Notice>}
      {workflow.error && <Notice tone="danger">{workflow.error}</Notice>}
      <ol className="flex flex-col gap-1.5 text-sm" aria-label="Workflow phases">
        {workflow.phases.map((phase, index) => {
          const step = phase === workflow.phase ? "current" : workflow.phase_history.some((entry) => entry.title === phase) ? "visited" : "pending"
          const { icon: Icon, label } = PHASES[step]
          return (
            <li
              key={`${phase}:${index}`}
              aria-current={step === "current" ? "step" : undefined}
              className={cn("flex items-center gap-2", step === "current" ? "font-medium" : "text-muted-foreground")}
            >
              <Icon aria-hidden className={cn("size-4 shrink-0", step === "current" && "text-primary")} />
              <span className="min-w-0 break-words">{phase}</span>
              <span className="sr-only"> ({label})</span>
            </li>
          )
        })}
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
          <ul aria-label="Workflow agents" className="flex flex-col gap-1">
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
                <li key={index} className="flex min-w-0 items-center gap-2 text-xs">
                  {id ? (
                    <Button variant="ghost" size="sm" className="min-w-0 flex-1 justify-start pointer-coarse:min-h-11" onClick={() => select(id)}>
                      <BotIcon />
                      <span className="truncate">{label}</span>
                    </Button>
                  ) : (
                    <span className="flex min-h-8 min-w-0 flex-1 items-center gap-2 px-3">
                      <BotIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                      <span className="truncate">{label}</span>
                    </span>
                  )}
                  {typeof row.state === "string" && <StatePill state={row.state} />}
                </li>
              )
            })}
          </ul>
          {workflow.roster.length > PAGE_ENTRIES && (
            <p className="text-xs text-muted-foreground">More agents appear in the task list.</p>
          )}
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
            {workflow.logs.length > logs && <ShowMore label="Show more logs" onClick={() => setLogs(logs + PAGE_ENTRIES)} />}
          </section>
        </Fold>
      )}
      {workflow.result_preview && (
        <BoundedText className={TEXT_STYLE} text={workflow.result_preview} />
      )}
    </section>
  )
}

/** Opens the conversation of `task`, at its exact run, where it has one, or
 * with `output` the output of the command it runs, and shows `selection` in
 * the panel, or the chat with the view over it on a phone. */
function useOpenTask(sessionId: string, tasks: readonly Task[]): (task: Task, selection?: string, output?: boolean) => void {
  const store = useContext(StoreContext)!
  const { setPanel } = usePanel()
  const phone = usePhoneLayout()
  return useCallback(
    (task: Task, selection?: string, output = true) => {
      const state = store.getState()
      const session = state.sessions[sessionId]
      const key = conversationOf(task, session, sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE))
      const shell = output ? shellOfTask(task, tasks, session?.subagents ?? NO_SUBAGENTS) : null
      if (key !== null) state.openChild(sessionId, key, pastRunOf(task, key))
      else if (shell !== null) state.openShell(sessionId, shell)
      setPanel(phone && (key !== null || shell !== null) ? "chat" : TASKS_PANEL, selection === undefined ? {} : { task: selection })
    },
    [store, sessionId, tasks, setPanel, phone]
  )
}

function TaskRow({ task, agent, depth, missingParent, current, onOpen }: { task: Task; agent: Subagent | undefined; depth: number; missingParent: boolean; current: boolean; onOpen: () => void }) {
  const kind = kindOf(task)
  return (
    <li className={INDENTS[Math.min(depth, INDENTS.length - 1)]}>
      <ListCard
        as="div"
        icon={kind.icon}
        className={CARD_STYLE}
        aria-current={current || undefined}
        title={
          <button type="button" className={OPENER_STYLE} onClick={onOpen} {...{ [ROW]: task.invocation_id }}>
            {task.label}
          </button>
        }
        pills={
          <>
            <StatePill state={task.state} />
            <ModeMark background={task.background} />
          </>
        }
        meta={
          <span className="w-full truncate">
            <span className="sr-only">{kind.label} · </span>
            {facts(elapsed(task), agent?.model, agent?.activity, missingParent && PARENT_NOT_LISTED)}
          </span>
        }
      />
    </li>
  )
}

function WorkflowRow({ workflow, onOpen }: { workflow: Workflow; onOpen: () => void }) {
  return (
    <ListCard
      icon={WorkflowIcon}
      className={CARD_STYLE}
      title={
        <button type="button" className={OPENER_STYLE} onClick={onOpen} {...{ [ROW]: workflowSelection(workflow) }}>
          {workflow.display_name}
        </button>
      }
      pills={<StatePill state={workflow.status} />}
      meta={
        <span className="w-full truncate">
          {facts(workflow.phase ?? "Not started", `${workflow.usage.agents_admitted}/${workflow.agent_budget} agents`)}
        </span>
      }
    />
  )
}

/** The details of `task` under a head that stays: its facts, then what it
 * answered and reported, a way into its conversation where none is open, and
 * its menu. Its stop and move to the background go through `services`. */
function TaskDetail({
  sessionId,
  task,
  agent,
  ready,
  opened,
  open,
  back,
  notices
}: {
  sessionId: string
  task: Task
  agent: Subagent | undefined
  ready: boolean
  opened: boolean
  open: (task: Task) => void
  back: () => void
  notices: ReactNode
}) {
  const subagent = task.kind === "agent"
  const active = ready && !isTerminal(task)
  const kind = kindOf(task)
  const [said, say] = useState<string | null>(null)
  const menu = useChildMenu({ sessionId, id: task.task_id, kind: subagent ? "subagent" : "task", active, background: task.background }, say)
  const { retryNow, switchModel, said: answered, dialog } = useTaskActions(sessionId, task.task_id, active)
  const { ask, dialog: asking } = useAskAboutTask(sessionId, task.task_id, ready && subagent)
  const copyId: RowAction = { label: COPY_TASK_ID, icon: CopyIcon, onSelect: () => copy(task.task_id, TASK_ID) }
  const actions = offered(...menu.actions, subagent && active ? retryNow : null, subagent && active ? switchModel : null, copyId, ask)
  const shell = task.kind === SHELL_TASK
  const opens = useApp((state) => shell || conversationOf(task, state.sessions[sessionId], sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE)) !== null)
  return (
    <>
      <DetailHeader
        back={back}
        icon={kind.icon}
        title={task.label}
        pill={<StatePill state={task.state} />}
        menu={<RowMenu label={TASK_MENU} actions={actions} testId="task-menu" />}
      />
      <TaskScroll>
        {notices}
        <section className="flex min-w-0 flex-col gap-3" aria-label="Task details" data-testid="task-detail">
          <p className="text-xs text-muted-foreground">{facts(kind.label, task.background ? BACKGROUND : FOREGROUND, elapsed(task))}</p>
          {opens && !opened && (
            <Button size="sm" className="self-start pointer-coarse:min-h-11" onClick={() => open(task)}>
              {shell ? <SquareTerminalIcon /> : <MessagesSquareIcon />}
              {shell ? OPEN_OUTPUT : OPEN_CONVERSATION}
            </Button>
          )}
          {said && (
            <p role="alert" className="text-sm">
              {said}
            </p>
          )}
          <SaidLine said={answered} />
          {agent?.error && <Notice tone="danger">{agent.error}</Notice>}
          {task.result_preview && <BoundedText className={TEXT_STYLE} text={task.result_preview} />}
          {task.result_truncated && <p className="text-xs text-muted-foreground">Result preview truncated.</p>}
          {task.reports?.length ? (
            <Fold title={`Reports (${task.reports.length})`}>
              <BoundedText className={TEXT_STYLE} text={task.reports.join("\n\n")} />
              {task.reports_truncated && <p className="text-xs text-muted-foreground">The server truncated earlier reports.</p>}
            </Fold>
          ) : null}
          {(agent?.model || agent?.tokens != null) && (
            <Fold title={DETAILS}>
              <DetailList>
                {agent?.model && <DetailRow name="Model">{agent.model}</DetailRow>}
                {agent?.tokens != null && <DetailRow name="Tokens">{agent.tokens.toLocaleString()}</DetailRow>}
              </DetailList>
            </Fold>
          )}
        </section>
      </TaskScroll>
      {menu.confirm}
      {dialog}
      {asking}
    </>
  )
}

/** Where the list stood when a row opened its details, so Back returns there. */
interface ListSpot {
  top: number
  row: string
}

function ConnectedPanel({ sessionId }: { sessionId: string }) {
  const { search, setPanel } = usePanel()
  const subagents = useApp((state) => state.sessions[sessionId]?.subagents ?? NO_SUBAGENTS)
  const readiness = useApp((state) => state.sessions[sessionId]?.readiness)
  const tail = useApp((state) => sessionFeatures(state, sessionId).includes(TRANSCRIPT_TAIL_FEATURE))
  const stopChild = useApp((state) => state.stopChild)
  const { list: data, error, refresh } = useTaskList(sessionId)
  const [refreshing, setRefreshing] = useState(false)
  const [runningOnly, setRunningOnly] = useState(false)
  const [recentOpen, setRecentOpen] = useState(false)
  const [shown, setShown] = useState(PAGE_ENTRIES)
  const panel = useRef<HTMLDivElement>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const spot = useRef<ListSpot | null>(null)
  const linked = useRef<string | undefined>(undefined)
  const tasks = useMemo(() => data?.tasks.map((task) => taskState(task, tail ? undefined : taskAgent(task, subagents))) ?? [], [data, subagents, tail])
  const roots = useMemo(() => lineage(tasks), [tasks])
  const selection = search.task
  const selected = selection === undefined ? undefined : selectedTask(tasks, selection)
  const workflow = selection === undefined ? undefined : data?.workflows.find((workflow) => selectsWorkflow(workflow, selection))
  const openRun = useApp((state) => {
    const key = openChildOf(state, sessionId)
    const shell = openShellOf(state, sessionId)
    const transcripts = sessionFeatures(state, sessionId).includes(TRANSCRIPT_FEATURE)
    const opened = (task: Task) =>
      key === null ? shell !== null && sameShellTask(shellOfTask(task, tasks, subagents), shell) : conversationOf(task, state.sessions[sessionId], transcripts) === key
    return key === null && shell === null ? null : (tasks.find(opened)?.invocation_id ?? null)
  })
  const link = useRouterState({ select: (state) => (state.location.state.openTask === true ? state.location.state.__TSR_key : undefined) })
  const open = useOpenTask(sessionId, tasks)
  const select = (task?: string) => setPanel(TASKS_PANEL, { task })
  const openRow = (task: Task, row: string) => {
    openedAddresses.add(`${sessionId}:${row}`)
    open(task, row)
  }
  const choose = (row: string, task?: Task) => {
    spot.current = { top: scroller.current?.scrollTop ?? 0, row }
    if (task) openRow(task, row)
    else select(row)
  }
  const pick = (id: string) => {
    const task = selectedTask(tasks, id)
    if (task) openRow(task, task.invocation_id)
    else select(id)
  }
  const services = useMemo<ChatServices>(() => ({ stopChild: (id, kind) => stopChild(sessionId, id, kind) }), [sessionId, stopChild])
  useEffect(() => {
    if (selection === undefined || selected === undefined) return
    const address = `${sessionId}:${selection}`
    const linkedNow = link !== undefined && link !== linked.current
    if (!linkedNow && openedAddresses.has(address)) return
    linked.current = link
    openedAddresses.add(address)
    open(selected, undefined, false)
  }, [sessionId, selection, link, selected, open])
  useLayoutEffect(() => {
    const from = spot.current
    if (from === null) return
    if (selection !== undefined) {
      if (document.activeElement === document.body) panel.current?.querySelector<HTMLElement>(`[${BACK}]`)?.focus()
      return
    }
    spot.current = null
    if (scroller.current) scroller.current.scrollTop = from.top
    scroller.current?.querySelector<HTMLElement>(`[${ROW}="${CSS.escape(from.row)}"]`)?.focus({ preventScroll: true })
  }, [selection])
  const readOnly = readiness !== "ready"
  const ready = !readOnly && !error
  const notices = (
    <>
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
    </>
  )
  const back = () => select()
  const row = ({ node, depth }: { node: TaskNode; depth: number }) => (
    <TaskRow
      key={node.task.invocation_id}
      task={node.task}
      agent={taskAgent(node.task, subagents)}
      depth={depth}
      missingParent={node.missingParent}
      current={node.task.invocation_id === openRun}
      onOpen={() => choose(node.task.invocation_id, node.task)}
    />
  )
  let view: ReactNode
  if (selection !== undefined) {
    view = selected ? (
      <ServicesContext value={services}>
        <TaskDetail
          key={selected.invocation_id}
          sessionId={sessionId}
          task={selected}
          agent={taskAgent(selected, subagents)}
          ready={ready}
          opened={selected.invocation_id === openRun}
          open={(task) => open(task)}
          back={back}
          notices={notices}
        />
      </ServicesContext>
    ) : (
      <>
        <DetailHeader back={back} icon={workflow && WorkflowIcon} title={workflow?.display_name} pill={workflow && <StatePill state={workflow.status} />} />
        <TaskScroll>
          {notices}
          {workflow ? <WorkflowDetails key={workflow.run_id} workflow={workflow} select={pick} /> : data && <p className="text-sm text-muted-foreground">{TASK_MISSING}</p>}
        </TaskScroll>
      </>
    )
  } else {
    const running = roots.filter(branchRuns)
    const settled = runningOnly ? [] : roots.filter((node) => !branchRuns(node)).sort((a, b) => b.task.updated_at - a.task.updated_at)
    const settledRows = flattened(settled)
    const folds = settled.length > RECENT_SHOWN
    const workflows = data?.workflows.filter((run) => !runningOnly || !SETTLED_RUNS.has(run.status)) ?? []
    const more = settledRows.length > shown && <ShowMore label={`Show more tasks · ${settledRows.length - shown} remaining`} onClick={() => setShown(shown + PAGE_ENTRIES)} />
    view = (
      <>
        <div className="@container flex min-h-9 shrink-0 items-center gap-1 border-b px-2 py-1">
          <Button
            variant="ghost"
            size="xs"
            className="rounded-sm pointer-coarse:min-h-11 aria-pressed:bg-accent aria-pressed:text-accent-foreground"
            aria-pressed={runningOnly}
            title={RUNNING_ONLY_TIP}
            onClick={() => setRunningOnly(!runningOnly)}
          >
            <ListFilterIcon />
            {RUNNING_ONLY}
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            className="ml-auto pointer-coarse:size-11"
            aria-label={REFRESH}
            title={REFRESH_TASKS}
            onClick={() => {
              setRefreshing(true)
              void refresh().finally(() => setRefreshing(false))
            }}
          >
            <RefreshCwIcon className={cn((refreshing || (!data && !error)) && "animate-spin motion-reduce:animate-none")} />
          </Button>
        </div>
        <TaskScroll scroller={scroller}>
          {notices}
          {workflows.length > 0 && (
            <section className="flex min-w-0 flex-col gap-2" aria-label={WORKFLOWS}>
              <h3 className={GROUP_TITLE}>{WORKFLOWS}</h3>
              <ul className="flex min-w-0 flex-col gap-2">
                {workflows.map((run) => (
                  <WorkflowRow key={run.run_id} workflow={run} onOpen={() => choose(workflowSelection(run))} />
                ))}
              </ul>
            </section>
          )}
          {data && workflows.length === 0 && running.length === 0 && settled.length === 0 && (
            <EmptyState compact>{runningOnly ? NOTHING_RUNNING : NO_TASKS}</EmptyState>
          )}
          <ol className="flex min-w-0 flex-col gap-2 empty:hidden" aria-label="Task lineage">
            {flattened(running).map(row)}
            {!folds && settledRows.slice(0, shown).map(row)}
          </ol>
          {folds ? (
            <Fold title={`${RECENT} (${settled.length})`} open={recentOpen} onOpenChange={setRecentOpen}>
              <ol className="flex min-w-0 flex-col gap-2" aria-label={RECENT}>
                {settledRows.slice(0, shown).map(row)}
              </ol>
              {more}
            </Fold>
          ) : (
            more
          )}
          <RemoteCommissions sessionId={sessionId} />
        </TaskScroll>
      </>
    )
  }
  return (
    <div ref={panel} className="flex min-h-0 min-w-0 flex-1 flex-col" data-testid="orchestration-panel">
      {view}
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
