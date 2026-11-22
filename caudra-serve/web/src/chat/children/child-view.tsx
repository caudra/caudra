import { ChevronLeftIcon, ChevronRightIcon, XIcon } from "lucide-react"
import { Fragment, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ElementType, type ReactNode, type RefObject } from "react"

import { FIND_LANE, MessageList, type EarlierPage } from "#web/chat/message-list"
import { todosBefore, todosOf } from "@/chat/todos/model"
import { TodoChip, TodoPanel } from "#web/chat/todos/panel"
import { todoSource } from "#web/chat/todos/panel-setting"
import { Qualifier } from "#web/chat/tools/header"
import { TurnFooter } from "#web/chat/turn/footer"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import type { Subagent } from "@/chat/types"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetContent, SheetTitle } from "#web/components/ui/sheet"
import { TASK_CONTROL_FEATURES, TaskControls } from "#web/controls/task-controls"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { Guide } from "#web/orchestration/guide"
import { LIST_FEATURE, TRANSCRIPT_TAIL_FEATURE, type GuideTarget, type Task } from "@/orchestration/model"
import { pastRunOf, taskOfKey } from "@/orchestration/target"
import { PrefillMeter } from "#web/status/prefill"
import { sessionFeatures, useApp } from "@/store"

import { BackgroundChild } from "./background-child"
import { ChildFacts, ChildTime, ChildUsage, OPENS_CHILD, StandingIcons } from "./delegation-card"
import { earlierThan } from "@/chat/children/reconcile"
import { childPath, childShown, listedChild, type ChildShown } from "@/chat/children/session"
import { childTranscript, ParentContext, projectedTranscript, useParent, useStanding, useSubagent } from "./source"
import { UnreadGuidance } from "./unread-guidance"
import {
  BACK_TO_MAIN,
  CLOSE_CONVERSATION,
  CONVERSATION_FAILED,
  CONVERSATION_NEEDS_UPDATE,
  CONVERSATION_UNAVAILABLE,
  conversationLabel,
  LOADING_CONVERSATION,
  NO_MESSAGES,
  STOP_CHILD,
  STOP_FAILED,
  STOPPING_CHILD,
  TASK_CONTROLS,
  TRY_AGAIN,
} from "@/chat/children/words"

/** How wide the pane must be to show a child's conversation beside its parent's. */
export const SPLIT_MIN_PX = 1100
const ESCAPE = "Escape"
/** What answers Escape itself, so it never also closes the child's conversation. */
const OWNS_ESCAPE = '[role="menu"], [role="listbox"], [role="dialog"], [role="search"], [data-radix-popper-content-wrapper]'
/** The pane the conversation shows in, whose Escape closes one shown over its parent. */
const CHAT_PANE = '[data-testid="chat"]'
const CLOSES_VIEW = "data-closes-child"
const SHEET = '[data-mode="sheet"]'
const CHILD_VIEW = '[data-testid="child-view"]'
const SHOWN_TEXT: Record<Exclude<ChildShown, "rows" | "calls">, string> = {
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

/** Beside the parent where the pane is wide, over it where it is not, and
 * the whole screen on a phone. */
export type ChildMode = "split" | "inplace" | "sheet"

/** Where a child's conversation shows in the pane `pane`, as wide as it is now. */
export function useChildMode(pane: HTMLElement | null): ChildMode {
  const phone = useSmallScreen()
  const [wide, setWide] = useState(false)
  useLayoutEffect(() => {
    if (pane === null) return
    const observer = new ResizeObserver(([entry]) => setWide(entry.contentRect.width >= SPLIT_MIN_PX))
    observer.observe(pane)
    return () => observer.disconnect()
  }, [pane])
  return phone ? "sheet" : wide ? "split" : "inplace"
}

/** Guidance for a running child, the ways to stop it or move it to the background, and the controls that
 * target it where the session has any. A refused guide says so and keeps its
 * text; nothing else is sent. The controls fold above the field, so the
 * buttons end the composer level with the parent's. */
export function ChildComposer({ sessionId, subagent, ready }: { sessionId: string; subagent: Subagent; ready: boolean }) {
  const stopChild = useApp((state) => state.stopChild)
  const controls = useApp((state) => sessionFeatures(state, sessionId).some((feature) => TASK_CONTROL_FEATURES.includes(feature)))
  const [error, setError] = useState<string | null>(null)
  const stopping = subagent.stopping === true
  const target: GuideTarget = { task_id: subagent.id, kind: "agent", state: stopping ? "cancelling" : "running" }
  const stop = () => {
    setError(null)
    stopChild(sessionId, subagent.id, "subagent").catch((failure: unknown) => setError(failure instanceof Error ? failure.message : STOP_FAILED))
  }
  return (
    <div className="child-composer" data-testid="child-composer">
      {controls && (
        <details className="child-controls">
          <summary>{TASK_CONTROLS}</summary>
          <TaskControls sessionId={sessionId} taskId={subagent.id} ready={ready} />
        </details>
      )}
      <Guide
        compact
        sessionId={sessionId}
        task={target}
        disabled={!ready}
        actions={
          <>
            <BackgroundChild sessionId={sessionId} subagentId={subagent.id} className="min-h-11" say={setError} />
            <Button type="button" variant="outline" className="min-h-11" disabled={!ready || stopping} onClick={stop}>
              {stopping ? STOPPING_CHILD : STOP_CHILD}
            </Button>
          </>
        }
      />
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}

/** What the child's provider has read of its prompt, and its todo list's
 * progress, on a row of its own over the composer that keeps its height
 * while empty, as the parent's strip does, so nothing moves or hides as the
 * bar comes and goes. */
function ChildStrip({ subagentId, todos }: { subagentId: string; todos: ReactNode }) {
  const progress = useParent((session) => session?.childPrefill[subagentId]?.progress ?? null)
  const perSecond = useParent((session) => session?.childPrefill[subagentId]?.rate.perSecond ?? null)
  return (
    <div className="status-strip" data-testid="child-prefill">
      <div className="status-lane chat-lane">
        {progress !== null && (
          <span className="status-activity" data-activity="working">
            <span className="status-dot" aria-hidden />
            <PrefillMeter progress={progress} perSecond={perSecond} />
          </span>
        )}
        {todos}
      </div>
    </div>
  )
}

function focusClose(view: HTMLElement | null) {
  view?.querySelector<HTMLElement>(`[${CLOSES_VIEW}]`)?.focus()
}

/** Moves focus to the view's own close button as it opens, and back to what
 * opened it as it closes, unless the reader moved focus elsewhere meanwhile
 * or another conversation took it. The opener may have gone or been hidden
 * by the list, so the card's own visible opener stands in for it. Focus goes
 * back once the commit is done, when the parent lane is no longer inert. The
 * sheet mounts its content later, so it focuses its close button itself. */
function useFocusHandoff(view: RefObject<HTMLElement | null>, subagentId: string) {
  useLayoutEffect(() => {
    const active = document.activeElement
    const opener = active instanceof HTMLElement && active !== document.body && active.closest(CHILD_VIEW) === null ? active : null
    const chat = view.current?.closest(CHAT_PANE) ?? document
    focusClose(view.current)
    return () => {
      const focused = document.activeElement
      if (focused !== null && focused !== document.body && focused.closest(CHILD_VIEW) === null) return
      queueMicrotask(() => {
        if (document.activeElement?.closest(CHILD_VIEW)) return
        const openers = chat.querySelectorAll<HTMLElement>(`[${OPENS_CHILD}="${CSS.escape(subagentId)}"]`)
        const target = [opener, ...openers].find((candidate) => candidate?.isConnected && candidate.checkVisibility({ visibilityProperty: true }))
        target?.focus()
      })
    }
  }, [view, subagentId])
}

/** A field holding a draft, which Escape leaves alone, as the main composer does. */
function holdsDraft(target: Element | null): boolean {
  return (target instanceof HTMLTextAreaElement || target instanceof HTMLInputElement) && target.value !== ""
}

/** Whether Escape on `target` closes the view `view` shown as `mode`: from
 * anywhere in its pane while it covers its parent, and only from inside it
 * while it sits beside. Something that answers Escape itself, or a field
 * holding a draft, keeps it. */
export function escapeCloses(target: Element | null, view: HTMLElement | null, mode: Exclude<ChildMode, "sheet">): boolean {
  if (target?.closest(OWNS_ESCAPE) || holdsDraft(target)) return false
  if (mode === "split") return view?.contains(target) === true
  return target === document.body || view?.closest(CHAT_PANE)?.contains(target) === true
}

/** Whether the sheet stays open on the Escape its dialog heard from `target`:
 * something inside it answers Escape, or a field in it holds a draft. */
export function sheetKeepsEscape(target: Element | null): boolean {
  const owner = target?.closest(OWNS_ESCAPE) ?? null
  return (owner !== null && !owner.matches(SHEET)) || holdsDraft(target)
}

/** Closes the view on an Escape that `escapeCloses` lets through. The sheet's dialog answers its own. */
function useEscapeCloses(view: RefObject<HTMLElement | null>, mode: ChildMode, close: () => void) {
  useEffect(() => {
    if (mode === "sheet") return
    const closes = (event: KeyboardEvent) => {
      if (event.key !== ESCAPE || event.defaultPrevented || event.isComposing) return
      if (escapeCloses(event.target instanceof Element ? event.target : null, view.current, mode)) close()
    }
    document.addEventListener("keydown", closes)
    return () => document.removeEventListener("keydown", closes)
  }, [view, mode, close])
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
  const listTasks = useApp((state) => state.listTasks)
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const lists = useApp((state) => sessionFeatures(state, sessionId).includes(LIST_FEATURE))
  const [task, setTask] = useState<Task>()
  useEffect(() => {
    if (!needed || !lists) return
    let current = true
    listTasks(sessionId)
      .then((list) => current && setTask(taskOfKey(list.tasks, key)))
      .catch(() => undefined)
    return () => {
      current = false
    }
  }, [listTasks, sessionId, key, needed, lists, revision])
  return needed ? task : undefined
}

/** Why the view shows no rows: it loads, the conversation is empty, or it cannot be read here. */
function ShownLine({ shown, retry }: { shown: Exclude<ChildShown, "rows" | "calls">; retry: () => void }) {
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
 * on the row its listed task makes, and one whose conversation this page
 * cannot read shows the calls its parent was told of. On a phone it is a
 * dialog over the page, which keeps focus inside it. */
export function ChildView({ sessionId, subagentId, mode, ready, seat, actions }: { sessionId: string; subagentId: string; mode: ChildMode; ready: boolean; seat?: ReactNode; actions?: ReactNode }) {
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
  const calls = shown === "calls"
  const rowsSessionId = calls ? sessionId : childSessionId
  const showDecisions = useApp(state => state.sessionControls[sessionId]?.showDecisions ?? true)
  const transcript = useMemo(() => (calls ? projectedTranscript : childTranscript)(parent, subagentId), [calls, parent, subagentId])
  const services = useMemo<ChatServices>(
    () => ({
      sessionId: rowsSessionId,
      rootSessionId: sessionId,
      childConversation: true,
      showDecisions,
      outputPage: (id, handle, offset) => outputPage(rowsSessionId, id, handle, offset),
      stopChild: ready ? (id, kind) => stopChild(sessionId, id, kind) : undefined,
      editDiff: (request) => editDiff(sessionId, request),
    }),
    [rowsSessionId, sessionId, outputPage, stopChild, editDiff, ready, showDecisions]
  )
  const read = useCallback(() => readEarlier(sessionId, subagentId), [readEarlier, sessionId, subagentId])
  const earlier = useMemo<EarlierPage | null>(() => (earlierAt === null ? null : { reading: readingEarlier, failed, read }), [earlierAt, readingEarlier, failed, read])
  const view = useRef<HTMLDivElement>(null)
  const close = useCallback(() => openChild(sessionId, null), [openChild, sessionId])
  const sheet = mode === "sheet"
  useFocusHandoff(view, subagentId)
  useEscapeCloses(view, mode, close)
  useTodosReadBack(sessionId, subagentId)
  const label = subagent?.label || subagentId
  const todos = useParent((session) => todosOf(session, subagentId))
  const todoPanel = useId()
  const working = subagent?.state === "working"
  const Title: ElementType = sheet ? SheetTitle : "h2"
  const body = (
    <>
      <header className="child-head">
        {mode === "split" ? (
          <Button type="button" variant="ghost" size="icon-sm" aria-label={CLOSE_CONVERSATION} title={CLOSE_CONVERSATION} onClick={close} {...{ [CLOSES_VIEW]: true }}>
            <XIcon />
          </Button>
        ) : (
          <Button type="button" variant="ghost" size="sm" className="min-h-11 md:min-h-8" onClick={close} data-testid="back-to-main" {...{ [CLOSES_VIEW]: true }}>
            <ChevronLeftIcon />
            {BACK_TO_MAIN}
          </Button>
        )}
        <AncestorSteps sessionId={sessionId} subagentId={subagentId} />
        <span className="child-name tool-header" data-tone={standing.tone ?? undefined}>
          <StandingIcons standing={standing} />
          <Title className="delegation-label" title={label}>{label}</Title>
          <span data-testid="child-state" className="contents">
            <Qualifier text={standing.word} hidden />
          </span>
          {subagent && <ChildTime subagent={subagent} />}
        </span>
        {subagent && <ChildFacts subagent={subagent} />}
        {subagent && <ChildUsage subagent={subagent} />}
        {actions}
      </header>
      {shown === "rows" || calls ? (
        <ServicesContext value={services}>
          <MessageList key={rowsSessionId} transcript={transcript} sessionId={rowsSessionId} rootSessionId={sessionId} scope={childSessionId} running={working} turnFooter={calls ? undefined : childTurnFooter} earlier={calls ? null : earlier} />
        </ServicesContext>
      ) : (
        <ShownLine shown={shown} retry={read} />
      )}
      <TodoPanel id={todoPanel} items={todos} task={label} />
      {seat !== undefined && <div className="child-bar">{seat}</div>}
      <UnreadGuidance sessionId={sessionId} taskId={subagent?.id ?? subagentId} />
      {(working || todos.length > 0) && <ChildStrip subagentId={subagentId} todos={<TodoChip panel={todoPanel} source={todoSource(sessionId, subagentId)} items={todos} task={label} />} />}
      {subagent?.state === "working" && !past && <ChildComposer sessionId={sessionId} subagent={subagent} ready={ready} />}
    </>
  )
  const marks = { "data-mode": mode, "data-testid": "child-view", "data-child": subagentId, [FIND_LANE]: true }
  if (sheet) {
    return (
      <Sheet open onOpenChange={(open) => open || close()}>
        <SheetContent
          ref={view}
          side="bottom"
          showCloseButton={false}
          aria-describedby={undefined}
          className="child-view"
          onOpenAutoFocus={(event) => {
            event.preventDefault()
            focusClose(view.current)
          }}
          onCloseAutoFocus={(event) => event.preventDefault()}
          onEscapeKeyDown={(event) => sheetKeepsEscape(event.target instanceof Element ? event.target : null) && event.preventDefault()}
          {...marks}
        >
          {body}
        </SheetContent>
      </Sheet>
    )
  }
  return (
    <section ref={view} className="child-view" role="region" aria-label={conversationLabel(label)} {...marks}>
      {body}
    </section>
  )
}
