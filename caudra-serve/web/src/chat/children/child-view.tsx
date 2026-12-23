import { BotIcon, ChevronDownIcon, ChevronRightIcon } from "lucide-react"
import { Fragment, useCallback, useContext, useEffect, useId, useMemo, useRef, type ReactNode } from "react"

import { FIND_LANE, MessageList, type EarlierPage } from "#web/chat/message-list"
import { todosBefore, todosOf } from "@/chat/todos/model"
import { TodoChip, TodoPanel } from "#web/chat/todos/panel"
import { todoSource } from "#web/chat/todos/panel-setting"
import { TurnFooter } from "#web/chat/turn/footer"
import { ShowInChat } from "#web/chat/show-in-chat"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { SideView, type SideViewMode } from "#web/components/surfaces/side-view"
import { StatusPill, stateTone, type PillTone } from "#web/components/surfaces/status-pill"
import { Guide } from "#web/orchestration/guide"
import { GUIDE_FEATURE, TRANSCRIPT_TAIL_FEATURE, type Task } from "@/orchestration/model"
import { pastRunOf, taskOfKey } from "@/orchestration/target"
import { useTaskList } from "@/orchestration/use-task-list"
import { ActivityTrigger } from "#web/status/activity-chips"
import { PrefillActivity } from "#web/status/prefill-activity"
import { WaitActions } from "#web/status/wait-actions"
import { chatOpenFor, sessionFeatures, sessionWritable, useApp } from "@/store"

import { ChildHeadMenu } from "./child-head-menu"
import { ChildFacts, ChildTime, ChildUsage, OPENS_CHILD } from "./delegation-card"
import { dockBlock } from "@/chat/children/dock"
import type { Standing } from "@/chat/children/standing"
import { earlierThan } from "@/chat/children/reconcile"
import { childPath, childShown, listedChild, type ChildShown } from "@/chat/children/session"
import { childTranscript, ParentContext, useParent, useStanding, useSubagent } from "./source"
import { UnreadGuidance } from "./unread-guidance"
import {
  CLOSE_CONVERSATION,
  CONVERSATION_FAILED,
  CONVERSATION_NEEDS_UPDATE,
  CONVERSATION_UNAVAILABLE,
  conversationLabel,
  LOADING_CONVERSATION,
  DOCK_REASONS,
  NO_MESSAGES,
  TRY_AGAIN,
} from "@/chat/children/words"

const SUBAGENT_DETAILS = "Subagent details"
const SHOWN_TEXT: Record<Exclude<ChildShown, "rows">, string> = {
  loading: LOADING_CONVERSATION,
  empty: NO_MESSAGES,
  failed: CONVERSATION_FAILED,
  unavailable: CONVERSATION_UNAVAILABLE,
  "needs-update": CONVERSATION_NEEDS_UPDATE,
}

/** A child's own turns end on what they used and the way to copy the reply,
 * as the parent's do. What a turn changed is the parent's to list. */
function childTurnFooter(messageId: string) {
  return (
    <div className="turn-end">
      <TurnFooter messageId={messageId} />
    </div>
  )
}

/** A step of the way down to a child: its id and what it is called. */
type Step = Pick<Subagent, "id" | "label">

function sameSteps(a: readonly Step[], b: readonly Step[]): boolean {
  return a.length === b.length && a.every((step, index) => step.id === b[index].id && step.label === b[index].label)
}

/** The children of `sessionId` above `subagentId`, outermost first, each a
 * step back up to its own conversation. */
export function AncestorSteps({ sessionId, subagentId }: { sessionId: string; subagentId: string }) {
  const ancestors = useParent((session) => (session === undefined ? [] : childPath(session, subagentId).slice(0, -1).map(({ id, label }) => ({ id, label }))), sameSteps)
  const openChild = useApp((state) => state.openChild)
  return ancestors.map((step) => (
    <Fragment key={step.id}>
      <Button type="button" variant="ghost" size="sm" className="child-step min-h-11 md:min-h-8" title={step.label || step.id} onClick={() => openChild(sessionId, step.id)}>
        <span className="min-w-0 truncate">{step.label || step.id}</span>
      </Button>
      <ChevronRightIcon className="child-step-separator" aria-hidden />
    </Fragment>
  ))
}

/** Where the child's request stands before its answer, and its todo list's
 * progress, on a row of its own over the composer that keeps its height
 * while empty, as the parent's strip does, so nothing moves or hides as the
 * bar comes and goes. */
function ChildStrip({ subagentId, todos }: { subagentId: string; todos: ReactNode }) {
  const prefill = useParent((session) => session?.childPrefill[subagentId])
  return (
    <div className="status-strip" data-testid="child-prefill">
      <div className="status-lane chat-lane">
        <PrefillActivity prefill={prefill} />
        {todos}
      </div>
    </div>
  )
}

/** What the reader can do about the child's request while it waits. */
function ChildWaitActions({ sessionId, subagentId, taskId, ready }: { sessionId: string; subagentId: string; taskId: string; ready: boolean }) {
  const prefill = useParent((session) => session?.childPrefill[subagentId])
  const model = useParent((session) => session?.subagents.find((row) => row.id === subagentId)?.model ?? "")
  return <WaitActions sessionId={sessionId} taskId={taskId} model={model} prefill={prefill} ready={ready} />
}

/** Reads the child's earlier pages, one at a time, while none it holds has
 * its todo list and the start is not reached. A read that failed is not
 * asked again. */
function useTodosReadBack(sessionId: string, subagentId: string) {
  const before = useParent((session) => todosBefore(session, subagentId))
  const readEarlier = useApp((state) => state.readEarlier)
  const asked = useRef<number | null>(null)
  useEffect(() => {
    if (before === null || before === asked.current) return
    asked.current = before
    readEarlier(sessionId, subagentId)
  }, [before, readEarlier, sessionId, subagentId])
}

/** The task the session lists for the conversation `key` where it holds no
 * row of it, as for a task in the background or a past run, read again each
 * time the session's tasks change. */
function useListedTask(sessionId: string, key: string, needed: boolean): Task | undefined {
  const { list } = useTaskList(sessionId, needed)
  return needed && list !== null ? taskOfKey(list.tasks, key) : undefined
}

function standingTone(standing: Standing): PillTone {
  if (standing.tone === "failed") return "error"
  if (standing.tone !== null) return "warn"
  return stateTone(standing.execution)
}

/** Why the composer under `subagent`'s conversation takes no guidance now, or null while it does. */
function useDockBlock(sessionId: string, subagent: Subagent | undefined, past: boolean) {
  const readiness = useParent((session) => session?.readiness)
  const open = useApp((state) => chatOpenFor(state, sessionId))
  const guides = useApp((state) => sessionFeatures(state, sessionId).includes(GUIDE_FEATURE))
  const writable = useApp((state) => sessionWritable(state, sessionId))
  return dockBlock({ state: subagent?.state ?? null, stopping: subagent?.stopping === true, past, open, readiness, guides, writable })
}

/** Why the view shows no rows: it loads, the conversation is empty, or it cannot be read here. */
function ShownLine({ shown, retry }: { shown: Exclude<ChildShown, "rows">; retry: () => void }) {
  return (
    <div className="child-shown" role="status" data-testid="child-shown" data-shown={shown}>
      <p>{SHOWN_TEXT[shown]}</p>
      {shown === "failed" && (
        <Button type="button" variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={retry}>
          {TRY_AGAIN}
        </Button>
      )}
    </div>
  )
}

/** The conversation of the child `subagentId` of `sessionId`, as its own
 * list, with its composer, `seat` where the parent's seat cannot show, and
 * the parent chat's `actions` in its head where it covers the parent's strip.
 * `subagentId` is the key the conversation is kept under: a child's id, a
 * listed task's, or a past run's. A child the session holds no row of stands
 * on the row its listed task makes. On a phone it is a
 * dialog over the page, which keeps focus inside it. */
export function ChildView({ sessionId, subagentId, mode, ready, seat, actions, guidance }: { sessionId: string; subagentId: string; mode: SideViewMode; ready: boolean; seat?: ReactNode; actions?: ReactNode; guidance?: { text: string } }) {
  const parent = useContext(ParentContext)!
  const row = useSubagent(subagentId)
  const task = useListedTask(sessionId, subagentId, row === undefined)
  const subagent = useMemo(() => row ?? (task && listedChild(task)), [row, task])
  const past = row === undefined && task !== undefined && pastRunOf(task, subagentId) !== undefined
  const standing = useStanding(subagentId, subagent)
  const tail = useApp((state) => sessionFeatures(state, sessionId).includes(TRANSCRIPT_TAIL_FEATURE))
  const shown = useParent((session) => childShown(session, subagentId, tail))
  const earlierAt = useParent((session) => {
    const conversation = session?.childConversations[subagentId]
    return conversation === undefined ? null : earlierThan(conversation)
  })
  const readingEarlier = useParent((session) => session?.childConversations[subagentId]?.history.reading?.earlier === true)
  const failed = useParent((session) => session?.childConversations[subagentId]?.history.failed === true)
  const openChild = useApp((state) => state.openChild)
  const readEarlier = useApp((state) => state.readEarlier)
  const outputPage = useApp((state) => state.outputPage)
  const stopChild = useApp((state) => state.stopChild)
  const editDiff = useApp((state) => state.editDiff)
  const childSessionId = subagent?.childSessionId ?? `${sessionId}/${task?.task_id ?? subagentId}`
  const showDecisions = useApp(state => state.sessionControls[sessionId]?.showDecisions ?? true)
  const transcript = useMemo(() => childTranscript(parent, subagentId), [parent, subagentId])
  const services = useMemo<ChatServices>(
    () => ({
      sessionId: childSessionId,
      rootSessionId: sessionId,
      childConversation: true,
      lane: subagentId,
      showDecisions,
      outputPage: (id, handle, offset) => outputPage(childSessionId, id, handle, offset),
      stopChild: ready ? (id, kind) => stopChild(sessionId, id, kind) : undefined,
      editDiff: (request) => editDiff(sessionId, request),
    }),
    [childSessionId, sessionId, subagentId, outputPage, stopChild, editDiff, ready, showDecisions]
  )
  const read = useCallback(() => readEarlier(sessionId, subagentId), [readEarlier, sessionId, subagentId])
  const earlier = useMemo<EarlierPage | null>(() => (earlierAt === null ? null : { reading: readingEarlier, failed, read }), [earlierAt, readingEarlier, failed, read])
  const close = useCallback(() => openChild(sessionId, null), [openChild, sessionId])
  const reveal = useApp((state) => {
    const revealing = state.chatReveal[sessionId]
    return revealing !== undefined && !("reopen" in revealing) && revealing.lane === subagentId ? revealing : undefined
  })
  const revealedInChat = useApp((state) => state.revealedInChat)
  const revealed = useCallback(() => revealedInChat(sessionId), [revealedInChat, sessionId])
  useTodosReadBack(sessionId, subagentId)
  const label = subagent?.label || subagentId
  const todos = useParent((session) => todosOf(session, subagentId))
  const todoPanel = useId()
  const working = subagent?.state === "working"
  const actionTaskId = subagent?.id ?? subagentId
  const block = useDockBlock(sessionId, subagent, past)
  const head = (
    <>
      <Popover>
        <PopoverTrigger asChild>
          <Button type="button" variant="ghost" size="sm" className="gap-1 px-1 pointer-coarse:min-h-11" title={SUBAGENT_DETAILS} data-testid="child-details">
            <span className="sr-only">{SUBAGENT_DETAILS}</span>
            <StatusPill size="sm" tone={standingTone(standing)} live={standing.execution === "running"} label={standing.word} data-testid="child-state" />
            {subagent && mode !== "sheet" && <ChildTime subagent={subagent} />}
            <ChevronDownIcon aria-hidden />
          </Button>
        </PopoverTrigger>
        <PopoverContent align="end" aria-label={SUBAGENT_DETAILS} className="child-details max-w-[calc(100vw-1rem)] gap-1 overflow-y-auto [overflow-wrap:anywhere]">
          <div className="flex flex-wrap items-center empty:hidden">
            <AncestorSteps sessionId={sessionId} subagentId={subagentId} />
          </div>
          <p className="font-medium">{label}</p>
          {subagent && mode === "sheet" && <ChildTime subagent={subagent} />}
          {subagent && <ChildFacts subagent={subagent} />}
          {subagent && <ChildUsage subagent={subagent} />}
        </PopoverContent>
      </Popover>
      <ShowInChat sessionId={sessionId} target={{ kind: "subagent", id: subagentId }} mode={mode} testId="child-show-in-chat" />
      {subagent && <ChildHeadMenu sessionId={sessionId} subagent={subagent} actionable={ready && working && !past} ready={ready} />}
      <div className="child-session">
        {mode !== "split" && <ActivityTrigger sessionId={sessionId} />}
        {actions}
      </div>
    </>
  )
  return (
    <SideView
      mode={mode}
      close={close}
      closeLabel={CLOSE_CONVERSATION}
      openers={`[${OPENS_CHILD}="${CSS.escape(subagentId)}"]`}
      label={conversationLabel(label)}
      icon={BotIcon}
      title={label}
      head={head}
      marks={{ "data-testid": "child-view", "data-child": subagentId, [FIND_LANE]: true }}
    >
      {shown === "rows" ? (
        <ServicesContext value={services}>
          <MessageList key={childSessionId} transcript={transcript} sessionId={childSessionId} rootSessionId={sessionId} scope={childSessionId} running={working} turnFooter={childTurnFooter} earlier={earlier} reveal={reveal?.keys} expand={reveal?.expand} onRevealed={revealed} />
        </ServicesContext>
      ) : (
        <ShownLine shown={shown} retry={read} />
      )}
      <TodoPanel id={todoPanel} items={todos} task={label} />
      {seat !== undefined && <div className="child-bar">{seat}</div>}
      <UnreadGuidance sessionId={sessionId} taskId={actionTaskId} />
      <div className="child-bar"><ChildWaitActions sessionId={sessionId} subagentId={subagentId} taskId={actionTaskId} ready={ready} /></div>
      {(working || todos.length > 0) && <ChildStrip subagentId={subagentId} todos={<TodoChip panel={todoPanel} source={todoSource(sessionId, subagentId)} items={todos} task={label} />} />}
      <Guide sessionId={sessionId} taskId={actionTaskId} reason={block === null ? null : DOCK_REASONS[block]} draft={guidance} />
    </SideView>
  )
}
