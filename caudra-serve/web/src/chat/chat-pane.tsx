import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react"
import { createPortal } from "react-dom"
import { useDefaultLayout } from "react-resizable-panels"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"

import { MODEL_OPTION } from "@/acp/wire"
import type { EditRequest } from "@/acp/changes"

import { Composer } from "#web/composer/composer"
import { HeldPrompts } from "#web/composer/held-prompts"
import { turnAnnouncement } from "#web/chat/announce"
import { AttentionSeat } from "#web/chat/attention-seat"
import { PlanReady } from "#web/chat/plan-ready"
import { ChatActions, offersSideQuestion } from "#web/chat/chat-actions"
import { ChildView } from "#web/chat/children/child-view"
import { ParentContext, useParentSource } from "#web/chat/children/source"
import { ShellView } from "#web/chat/shells/shell-view"
import { CiteSelection } from "#web/chat/cite"
import { brief } from "@/chat/budget"
import { InterruptedBanner } from "#web/chat/interrupted-banner"
import { MessageList } from "#web/chat/message-list"
import { revealKeys, type CallSite } from "@/chat/reveal"
import { NO_TODOS, todosOf } from "@/chat/todos/model"
import { TodoPanel } from "#web/chat/todos/panel"
import { SessionControlsPanel, type ControlsSection } from "#web/controls/button"
import { ServicesContext, useEarlierHistory, usePicked, useSessionTranscript, type ChatServices } from "@/chat/transcript"
import { TurnFooter } from "#web/chat/turn/footer"
import type { ChatSession, Transcript } from "@/chat/types"
import { Notice } from "#web/components/surfaces/notice"
import { useSideViewMode } from "#web/components/surfaces/side-view"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { closedNotice, REOPEN } from "@/headless/composer"
import { sessionOn } from "@/nodes/routing"
import { HeldBanner } from "#web/sessions/held-banner"
import { StoppedBanner } from "#web/sessions/stopped-banner"
import { OpenHooks } from "#web/status/activity-chips"
import { StatusStrip } from "#web/status/strip"
import { WaitActions } from "#web/status/wait-actions"
import {
  chatConnectionOf,
  linkEndedText,
  machineOf,
  openChildOf,
  openShellOf,
  sessionNode,
  sessionWritable,
  spacesRefusal,
  useApp,
  type Reach,
} from "@/store"

export { omittedNote, omittedSettingsNote } from "#web/composer/pickers"
const BtwPanel = lazy(() => import("#web/btw/panel"))
const CWD_PLACEHOLDER = "/path/to/project"
const MAIN_PANEL = "main-chat"
const SIDE_PANEL = "side-chat"
const CHAT_PANELS = [MAIN_PANEL, SIDE_PANEL]
const MAIN_ONLY = [MAIN_PANEL]
export const LOADING_SESSION = "Loading the session…"
export const UNTITLED_SESSION = "New session"
const CONNECT_AGAIN = "Connect again"
const RECONNECTING_CHAT = "Reconnecting to the chat…"
/** What progress frames change, which the meters read on their own. */
const PREFILL_KEYS: ReadonlySet<keyof ChatSession> = new Set(["prefill", "childPrefill"])
const TRANSCRIPT_KEYS: Record<keyof Transcript, true> = { entities: true, turns: true, openCalls: true, revision: true }
const STREAMED_KEYS: ReadonlySet<keyof ChatSession> = new Set([...PREFILL_KEYS, ...Object.keys(TRANSCRIPT_KEYS) as (keyof Transcript)[]])

interface DirectoryFormProps {
  action: string
  testId: string
  onOpen: (cwd: string) => void
}

function DirectoryForm({ action, testId, onOpen }: DirectoryFormProps) {
  const [cwd, setCwd] = useState("")
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (cwd.trim() !== "") {
      onOpen(cwd.trim())
    }
  }
  return (
    <form className="flex w-full max-w-xl items-center gap-2" onSubmit={submit}>
      <Input
        value={cwd}
        onChange={(event) => setCwd(event.target.value)}
        placeholder={CWD_PLACEHOLDER}
        aria-label="Project directory"
        data-testid="cwd"
      />
      <Button type="submit" disabled={cwd.trim() === ""} data-testid={testId}>
        {action}
      </Button>
    </form>
  )
}

/** The server does not list the session the address names, so the user
 * says where it runs; the address never does. */
function MissingSession({ sessionId }: { sessionId: string }) {
  const openIn = useApp((state) => state.openIn)
  return (
    <div className="flex flex-col gap-2 rounded-lg border px-3 py-2 text-sm" data-testid="missing-session">
      <p className="text-muted-foreground">
        The server does not list this session. Pick the project directory it runs in.
      </p>
      <DirectoryForm action="Open session" testId="open-session" onOpen={(cwd) => openIn(sessionId, cwd)} />
    </div>
  )
}

/** The server closed the session so its worktree could be removed; reopening
 * loads it from where it moved. */
function ClosedBanner({ sessionId, worktree }: { sessionId: string; worktree: string }) {
  const reopen = useApp((state) => state.reopen)
  return (
    <Notice
      tone="info"
      role="status"
      data-testid="closed-session"
      action={
        <Button size="sm" variant="outline" onClick={() => reopen(sessionId)} data-testid="reopen-session">
          {REOPEN}
        </Button>
      }
    >
      {closedNotice(worktree)}
    </Notice>
  )
}

/** The tab's name for `session`: its title's start, or a stand-in while
 * it has no title or an empty one. */
export function sessionTitle({ title }: Pick<ChatSession, "title">): string {
  return brief(title || UNTITLED_SESSION)
}

/** The side question panel, which loads the first time it opens. It is fixed
 * to the page, so it mounts outside the status strip that holds its button. */
function SideQuestionPanel({ sessionId }: { sessionId: string }) {
  const supported = useApp((state) => offersSideQuestion(state, sessionId))
  const open = useApp((state) => state.btwOpen === sessionId)
  const [loaded, setLoaded] = useState(open)
  if (open && !loaded) setLoaded(true)
  if (!supported || !loaded) return null
  return (
    <Suspense fallback={null}>
      <BtwPanel sessionId={sessionId} />
    </Suspense>
  )
}

function TurnAnnouncer({ session }: { session: ChatSession }) {
  const [said, setSaid] = useState("")
  const previous = useRef({ running: session.turn !== null, asks: session.asks.length })
  useEffect(() => {
    const next = turnAnnouncement(session, previous.current.running, previous.current.asks)
    if (next !== null) setSaid(next)
    previous.current = { running: session.turn !== null, asks: session.asks.length }
  }, [session])
  return (
    <p role="status" className="sr-only" data-testid="turn-announcement">
      {said}
    </p>
  )
}

/** What the open session's machine means for it while the page cannot
 * change it. */
export const MACHINE_NOTICES: Partial<Record<Reach, string>> = {
  revoked: "This server revoked this machine and never links it again, so this session stays read-only here.",
  offline: "This machine is offline. Prompts and approvals work again once it links, and your draft stays here.",
  paused: "This machine paused control from this server. Your draft stays here until it resumes.",
}

function Session({ session }: { session: ChatSession }) {
  const running = session.turn !== null
  const writable = useApp((state) => sessionWritable(state, session.id))
  const ready = writable && session.readiness === "ready"
  const outputPage = useApp((state) => state.outputPage)
  const stopChild = useApp((state) => state.stopChild)
  const editDiff = useApp((state) => state.editDiff)
  const answer = useApp((state) => state.answer)
  const transcript = useSessionTranscript(session.id)
  const earlier = useEarlierHistory(session)
  const showDecisions = useApp(state => state.sessionControls[session.id]?.showDecisions ?? true)
  const services = useMemo<ChatServices>(
    () => ({
      sessionId: session.id,
      showDecisions,
      outputPage: (id, handle, offset) => outputPage(session.id, id, handle, offset),
      stopChild: ready ? (id, kind) => stopChild(session.id, id, kind) : undefined,
      editDiff: (request: EditRequest) => editDiff(session.id, request),
    }),
    [session.id, outputPage, stopChild, editDiff, ready, showDecisions]
  )
  const turnFooter = useCallback(
    (messageId: string) => (
      <div className="turn-end">
        <TurnFooter sessionId={session.id} messageId={messageId} />
      </div>
    ),
    [session.id]
  )
  const revealing = useApp((state) => state.chatReveal[session.id])
  const target = useApp((state) => revealing && "reopen" in revealing ? state.sessions[session.id] : undefined)
  const revealedInChat = useApp((state) => state.revealedInChat)
  const reveal = useMemo<CallSite | null>(() => {
    if (revealing === undefined) return null
    if (!("reopen" in revealing)) return revealing.lane === null ? revealing : null
    const { reopen } = revealing
    return target ? { lane: null, keys: revealKeys(target, reopen), expand: reopen.kind === "shell" && reopen.shell?.subagent === undefined } : null
  }, [target, revealing])
  const revealed = useCallback(() => revealedInChat(session.id), [revealedInChat, session.id])
  useEffect(() => {
    if (reveal?.keys.length === 0 && session.readiness !== "loading") revealed()
  }, [reveal, session.readiness, revealed])
  const [controls, setControls] = useState<{ section?: ControlsSection } | null>(null)
  const actions = useMemo(
    () => <ChatActions sessionId={session.id} node={session.node} cwd={session.cwd} openControls={() => setControls({})} />,
    [session.id, session.node, session.cwd]
  )
  const openHooks = useCallback(() => setControls({ section: "hooks" }), [])
  const parent = useParentSource(session.id)
  const openChild = useApp((state) => state.openChild)
  const child = useApp((state) => openChildOf(state, session.id))
  const guidance = useMemo(() => ({ text: "" }), [session.id, child])
  const shell = useApp((state) => openShellOf(state, session.id))
  const [pane, setPane] = useState<HTMLDivElement | null>(null)
  const mode = useSideViewMode(pane)
  const side = child !== null || shell !== null
  const seatInChild = side && mode !== "split"
  // A side view shown over the conversation keeps it mounted and inert beneath
  // its opaque view, so the conversation reads on from where it was once the
  // view closes. Hiding it instead would leave its buttons unfocusable for
  // a frame after, while their visibility transitions back.
  const covered = side && mode === "inplace"
  const split = side && mode === "split"
  const layout = useDefaultLayout({ id: "caudra-chat-split", panelIds: split ? CHAT_PANELS : MAIN_ONLY })
  const todoPanel = useId()
  const [statusSlot, setStatusSlot] = useState<HTMLDivElement | null>(null)
  const [queueSlot, setQueueSlot] = useState<HTMLSpanElement | null>(null)
  const todos = useApp((state) => child === null ? todosOf(state.sessions[session.id], null) : NO_TODOS)
  const items = usePicked(transcript, ({ entities }) => session.asks.length ? entities : session.entities)
  const seat = (
    <fieldset disabled={!writable} className="contents">
      <AttentionSeat sessionId={session.id} asks={session.asks} subagents={session.subagents} items={items} answer={answer} openChild={(subagentId) => openChild(session.id, subagentId)} shownChild={child} />
      <PlanReady sessionId={session.id} />
    </fieldset>
  )
  const sideSeat = seatInChild ? seat : undefined
  const sideActions = covered ? actions : undefined
  const childView = side && (
    <OpenHooks value={openHooks}>
      {child !== null ? (
        <ChildView key={child} sessionId={session.id} subagentId={child} mode={mode} ready={ready} seat={sideSeat} actions={sideActions} guidance={guidance} />
      ) : (
        shell !== null && <ShellView key={`${shell.lane ?? ""}:${shell.callId}`} sessionId={session.id} shell={shell} mode={mode} ready={ready} seat={sideSeat} actions={sideActions} />
      )}
    </OpenHooks>
  )
  return (
    <ParentContext value={parent}>
      <div ref={setPane} className="flex min-h-0 flex-1 flex-col" data-testid="chat" data-session-id={session.id} data-busy={running}>
        <SideQuestionPanel sessionId={session.id} />
        {controls && <SessionControlsPanel sessionId={session.id} section={controls.section} close={() => setControls(null)} />}
        <ResizablePanelGroup orientation="horizontal" className="relative min-h-0 flex-1" defaultLayout={layout.defaultLayout} onLayoutChanged={split ? layout.onLayoutChanged : undefined}>
          <ResizablePanel id={MAIN_PANEL} minSize={split ? "420px" : 0} className="flex min-h-0 flex-col" inert={covered} data-testid="parent-lane">
            <ServicesContext value={services}>
              <MessageList transcript={transcript} sessionId={session.id} earlier={earlier} running={running} turnFooter={turnFooter} reveal={reveal?.keys} expand={reveal?.expand} onRevealed={revealed} />
            </ServicesContext>
            <TodoPanel id={todoPanel} items={todos} task={null} />
            <div className="flex flex-col gap-2 px-4 empty:hidden">
              {session.readiness === "held" && session.blockedBy !== null && (
                <HeldBanner session={session} holder={session.blockedBy} />
              )}
              {session.readiness === "closed" && session.closedFor !== null && <ClosedBanner sessionId={session.id} worktree={session.closedFor} />}
              {session.readiness === "stopped" && <StoppedBanner sessionId={session.id} />}
              {session.interrupted !== null && <InterruptedBanner interrupted={session.interrupted} />}
              {session.missing && <MissingSession sessionId={session.id} />}
              {session.catchingUp && (
                <p className="text-xs text-muted-foreground" role="status" data-testid="catching-up">
                  Catching up…
                </p>
              )}
              {!seatInChild && seat}
              <HeldPrompts sessionId={session.id} />
              <ChatWaitActions session={session} ready={ready} />
            </div>
            <Composer session={session} ready={ready} statusRef={setStatusSlot} queueSummaryIn={queueSlot} />
            {statusSlot &&
              createPortal(
                <OpenHooks value={openHooks}>
                  <StatusStrip session={session} todoPanel={todoPanel} todos={todos} queueRef={setQueueSlot} actions={covered ? undefined : actions} />
                </OpenHooks>,
                statusSlot
              )}
          </ResizablePanel>
          {split && <ResizableHandle withHandle aria-label="Resize side conversation" />}
          {split && (
            <ResizablePanel id={SIDE_PANEL} minSize="360px" defaultSize="45%" className="flex min-h-0 flex-col">
              {childView}
            </ResizablePanel>
          )}
          {covered && childView}
        </ResizablePanelGroup>
        <TurnAnnouncer session={session} />
        {mode === "sheet" && childView}
        <CiteSelection sessionId={session.id} />
      </div>
    </ParentContext>
  )
}

/** What the reader can do about the conversation's own request while it waits. It reads the prefill
 * from the store itself, so a progress frame draws only this. */
function ChatWaitActions({ session, ready }: { session: ChatSession; ready: boolean }) {
  const prefill = useApp((state) => state.sessions[session.id]?.prefill)
  const model = session.configOptions.find((option) => option.id === MODEL_OPTION)?.currentValue
  return <WaitActions sessionId={session.id} model={typeof model === "string" ? model : ""} prefill={prefill} ready={ready} />
}

/** Whether `next` differs from `shown` only in `ignored`. */
function changedOnlyIn(shown: ChatSession, next: ChatSession, ignored: ReadonlySet<keyof ChatSession>): boolean {
  const keys = Object.keys(next) as (keyof ChatSession)[]
  return keys.length === Object.keys(shown).length && keys.every((key) => ignored.has(key) || shown[key] === next[key])
}

/** `sessionId`'s session, the same object across progress frames, so they never draw the pane again. */
function useShownSession(sessionId: string): ChatSession | null {
  const shown = useRef<ChatSession | null>(null)
  return useApp((state) => {
    const next = state.sessions[sessionId] ?? null
    if (shown.current === next) return next
    if (next === null || shown.current === null || !changedOnlyIn(shown.current, next, STREAMED_KEYS)) shown.current = next
    return shown.current
  })
}

/** The chat of `sessionId`, with what keeps it from working now. */
export function ChatPane({ sessionId }: { sessionId: string }) {
  const session = useShownSession(sessionId)
  const error = useApp((state) => session?.failure ?? (state.activeSessionId === sessionId ? state.chatError : null))
  const node = useApp((state) => sessionNode(state, sessionId))
  const connection = useApp((state) => chatConnectionOf(state, sessionOn(node, sessionId)))
  const ended = useApp((state) => linkEndedText(state, sessionOn(node, sessionId)))
  const reach = useApp((state) => machineOf(state, node, sessionId)?.reach ?? "online")
  const notice = useApp((state) => (reach === "blocked" ? spacesRefusal(state, node) : MACHINE_NOTICES[reach]))
  const reconnectNode = useApp((state) => state.reconnectNode)
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="px-4 pt-2 empty:hidden">
        {notice ? (
          <Notice tone={reach === "revoked" ? "warning" : "info"} role="status" data-testid="machine-notice" data-reach={reach}>
            {notice}
          </Notice>
        ) : ended !== null ? (
          <Notice
            tone="warning"
            role="alert"
            data-testid="link-ended"
            action={
              <Button size="sm" variant="outline" onClick={() => reconnectNode(sessionOn(node, sessionId))} data-testid="reconnect-node">
                {CONNECT_AGAIN}
              </Button>
            }
          >
            {ended}
          </Notice>
        ) : (
          (error || connection === "reconnecting") && (
            <Notice tone={connection === "reconnecting" ? "info" : "danger"} role="status" data-testid="chat-status">
              {connection === "reconnecting" ? RECONNECTING_CHAT : error}
            </Notice>
          )
        )}
      </div>
      {session === null ? (
        <p role="status" className="p-6 text-sm text-muted-foreground" data-testid="chat-loading">
          {LOADING_SESSION}
        </p>
      ) : (
        <Session session={session} />
      )}
    </div>
  )
}
