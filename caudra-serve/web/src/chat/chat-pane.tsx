import { EllipsisVerticalIcon, MessageSquareIcon, SlidersHorizontalIcon, SquareTerminalIcon } from "lucide-react"
import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react"

import { BTW_FEATURE } from "@/acp/btw"
import type { EditRequest } from "@/acp/changes"
import { TurnChanges, useTurnEndRefresh } from "@/changes/turn-changes"

import { Composer } from "@/composer/composer"
import { turnAnnouncement } from "@/chat/announce"
import { AttentionSeat } from "@/chat/attention-seat"
import { ChildView, useChildMode } from "@/chat/children/child-view"
import { ParentContext, useParentSource } from "@/chat/children/source"
import { CiteSelection } from "@/chat/cite"
import { brief } from "@/chat/budget"
import { InterruptedBanner } from "@/chat/interrupted-banner"
import { MessageList } from "@/chat/message-list"
import { NO_TODOS, todosOf } from "@/chat/todos/model"
import { TodoPanel } from "@/chat/todos/panel"
import { SESSION_CONTROLS, SessionControls, SessionControlsPanel } from "@/controls/button"
import { ServicesContext, useSessionTranscript, type ChatServices } from "@/chat/transcript"
import { TurnFooter } from "@/chat/turn/footer"
import { lastPrompt } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { Input } from "@/components/ui/input"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { SESSION_MENU } from "@/lib/menu-labels"
import { baseName } from "@/lib/paths"
import { MachineChip } from "@/nodes/machine"
import { HeldBanner } from "@/sessions/held-banner"
import { SessionTitle } from "@/sessions/session-title"
import { StatusStrip } from "@/status/strip"
import {
  chatConnectionOf,
  linkEndedText,
  machineOf,
  sessionFeatures,
  sessionNode,
  sessionWritable,
  terminalRefusal,
  useApp,
  type AppState,
  type Reach,
} from "@/store"

export { HELD_PLACEHOLDER, CLOSED_PLACEHOLDER } from "@/composer/composer"
export { omittedNote, omittedSettingsNote } from "@/composer/pickers"
const BtwPanel = lazy(() => import("@/btw/panel"))
const CWD_PLACEHOLDER = "/path/to/project"
export const LOADING_SESSION = "Loading the session…"
export const UNTITLED_SESSION = "New session"
/** What progress frames change, which the meters read on their own. */
const PREFILL_KEYS: ReadonlySet<keyof ChatSession> = new Set(["prefill", "childPrefill"])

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

export const REOPEN = "Reopen"

export function closedNotice(worktree: string): string {
  return `This chat closed so its worktree, ${baseName(worktree)}, could be removed.`
}

/** The server closed the session so its worktree could be removed; reopening
 * loads it from where it moved. */
function ClosedBanner({ sessionId, worktree }: { sessionId: string; worktree: string }) {
  const reopen = useApp((state) => state.reopen)
  return (
    <div className="flex items-center gap-2 rounded-lg border px-3 py-2 text-sm" role="status" data-testid="closed-session">
      <p className="min-w-0 flex-1 text-muted-foreground">{closedNotice(worktree)}</p>
      <Button size="sm" variant="outline" onClick={() => reopen(sessionId)} data-testid="reopen-session">
        {REOPEN}
      </Button>
    </div>
  )
}

export const OPEN_IN_TERMINAL = "Open in terminal"

/** Opens the session in Caudra's terminal UI, in a browser terminal, once
 * nothing else holds it. */
function OpenInTerminal({ session }: { session: ChatSession }) {
  const openInTerminal = useApp((state) => state.openInTerminal)
  const refusal = useApp((state) => terminalRefusal(state, session))
  return (
    <Button
      size="sm"
      variant="outline"
      disabled={refusal !== null}
      title={refusal ?? OPEN_IN_TERMINAL}
      onClick={() => void openInTerminal(session.id)}
      data-testid="open-in-terminal"
    >
      <SquareTerminalIcon />
      <span className="@max-3xl:sr-only">{OPEN_IN_TERMINAL}</span>
    </Button>
  )
}

/** The header's name for `session`: its title's start, or a stand-in while
 * it has no title or an empty one. */
export function sessionTitle({ title }: Pick<ChatSession, "title">): string {
  return brief(title || UNTITLED_SESSION)
}

export const SIDE_QUESTION = "Side question"

const offersSideQuestion = (state: AppState, sessionId: string) => sessionFeatures(state, sessionId).includes(BTW_FEATURE)

function SideQuestion({ sessionId }: { sessionId: string }) {
  const supported = useApp((state) => offersSideQuestion(state, sessionId))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  if (!supported) return null
  return (
    <Button size="sm" variant="outline" title={SIDE_QUESTION} onClick={() => setBtwOpen(sessionId)} data-testid="open-btw">
      <MessageSquareIcon />
      <span className="@max-3xl:sr-only">{SIDE_QUESTION}</span>
    </Button>
  )
}

/** The phone's header buttons, in a menu that also shows the whole directory, so the header keeps one row. */
function SessionMenu({ session, openControls }: { session: ChatSession; openControls: () => void }) {
  const sideQuestion = useApp((state) => offersSideQuestion(state, session.id))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const openInTerminal = useApp((state) => state.openInTerminal)
  const refusal = useApp((state) => terminalRefusal(state, session))
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-sm" aria-label={SESSION_MENU}>
          <EllipsisVerticalIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="max-w-[calc(100vw-2rem)]">
        {session.cwd !== null && <DropdownMenuLabel className="font-mono text-xs font-normal break-all text-muted-foreground">{session.cwd}</DropdownMenuLabel>}
        {sideQuestion && (
          <DropdownMenuItem onSelect={() => setBtwOpen(session.id)} data-testid="open-btw">
            <MessageSquareIcon />
            {SIDE_QUESTION}
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={openControls} data-testid="open-controls">
          <SlidersHorizontalIcon />
          {SESSION_CONTROLS}
        </DropdownMenuItem>
        <DropdownMenuItem disabled={refusal !== null} onSelect={() => void openInTerminal(session.id)} data-testid="open-in-terminal">
          <SquareTerminalIcon />
          <span className="flex flex-col">
            {OPEN_IN_TERMINAL}
            {refusal !== null && <span className="text-xs text-muted-foreground">{refusal}</span>}
          </span>
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The side question panel, which loads the first time it opens. It is fixed
 * to the page, so it mounts outside the header row that sizes its button. */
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
  const services = useMemo<ChatServices>(
    () => ({
      sessionId: session.id,
      outputPage: (id, handle, offset) => outputPage(session.id, id, handle, offset),
      stopChild: ready ? (id, kind) => stopChild(session.id, id, kind) : undefined,
      editDiff: (request: EditRequest) => editDiff(session.id, request),
    }),
    [session.id, outputPage, stopChild, editDiff, ready]
  )
  const turnFooter = useCallback(
    (messageId: string) => (
      <>
        <TurnChanges sessionId={session.id} messageId={messageId} />
        <TurnFooter sessionId={session.id} messageId={messageId} />
      </>
    ),
    [session.id]
  )
  useTurnEndRefresh(session.id, lastPrompt(session.turns), running)
  const [controlsOpen, setControlsOpen] = useState(false)
  const phone = usePhoneLayout()
  const parent = useParentSource(session.id)
  const openChild = useApp((state) => state.openChild)
  const child = useApp((state) => state.openChildren[session.id] ?? null)
  const [pane, setPane] = useState<HTMLDivElement | null>(null)
  const mode = useChildMode(pane)
  const seatInChild = child !== null && mode !== "split"
  // A child shown over its parent keeps the parent mounted and inert beneath
  // its opaque view, so the parent reads on from where it was once the child
  // closes. Hiding the parent instead would leave its buttons unfocusable for
  // a frame after, while their visibility transitions back.
  const covered = child !== null && mode === "inplace"
  const todoPanel = useId()
  const todos = child === null ? todosOf(session, null) : NO_TODOS
  const seat = (
    <fieldset disabled={!writable} className="contents">
      <AttentionSeat sessionId={session.id} asks={session.asks} subagents={session.subagents} items={session.entities} answer={answer} openChild={(subagentId) => openChild(session.id, subagentId)} shownChild={child} />
    </fieldset>
  )
  const childView = child !== null && <ChildView key={child} sessionId={session.id} subagentId={child} mode={mode} ready={ready} seat={seatInChild ? seat : undefined} />
  return (
    <ParentContext value={parent}>
      <div ref={setPane} className="flex min-h-0 flex-1 flex-col" data-testid="chat" data-session-id={session.id} data-busy={running}>
        <header className="chat-header border-b px-4 py-1">
          <div className="@container flex flex-wrap items-center gap-x-3 gap-y-1">
            <div className="flex min-w-0 flex-1 basis-40 items-center gap-2">
              <SessionTitle id={session.id} title={session.title} cwd={session.cwd} />
              <MachineChip node={session.node} sessionId={session.id} />
              <p className="min-w-0 flex-1 basis-24 truncate font-mono text-xs text-muted-foreground" title={session.cwd ?? undefined} data-testid="session-cwd">
                {session.cwd ?? (session.missing ? "Directory unknown" : "Looking up the session…")}
              </p>
            </div>
            {phone ? (
              <SessionMenu session={session} openControls={() => setControlsOpen(true)} />
            ) : (
              <>
                <SideQuestion sessionId={session.id} />
                <SessionControls open={() => setControlsOpen(true)} />
                <OpenInTerminal session={session} />
              </>
            )}
          </div>
          <SideQuestionPanel sessionId={session.id} />
          {controlsOpen && <SessionControlsPanel sessionId={session.id} close={() => setControlsOpen(false)} />}
        </header>
        <div className="relative flex min-h-0 flex-1">
          <div className="flex min-h-0 min-w-0 flex-1 flex-col" inert={covered} data-testid="parent-lane">
            <ServicesContext value={services}>
              <MessageList transcript={transcript} sessionId={session.id} running={running} turnFooter={turnFooter} />
            </ServicesContext>
            <TodoPanel id={todoPanel} items={todos} task={null} />
            <div className="flex flex-col gap-2 px-4 empty:hidden">
              {session.readiness === "held" && session.blockedBy !== null && (
                <HeldBanner session={session} holder={session.blockedBy} />
              )}
              {session.readiness === "closed" && session.closedFor !== null && <ClosedBanner sessionId={session.id} worktree={session.closedFor} />}
              {session.interrupted !== null && <InterruptedBanner interrupted={session.interrupted} />}
              {session.missing && <MissingSession sessionId={session.id} />}
              {session.catchingUp && (
                <p className="text-xs text-muted-foreground" role="status" data-testid="catching-up">
                  Catching up…
                </p>
              )}
              {!seatInChild && seat}
            </div>
            <StatusStrip session={session} todoPanel={todoPanel} todos={todos} />
            <Composer session={session} ready={ready} />
          </div>
          {mode !== "sheet" && childView}
        </div>
        <TurnAnnouncer session={session} />
        {mode === "sheet" && childView}
        <CiteSelection sessionId={session.id} />
      </div>
    </ParentContext>
  )
}

/** Whether `next` differs from `shown` only in its prefills, which the meters read on their own. */
function onlyPrefillChanged(shown: ChatSession, next: ChatSession): boolean {
  const keys = Object.keys(next) as (keyof ChatSession)[]
  return keys.length === Object.keys(shown).length && keys.every((key) => PREFILL_KEYS.has(key) || shown[key] === next[key])
}

/** `sessionId`'s session, the same object across progress frames, so they never draw the pane again. */
function useShownSession(sessionId: string): ChatSession | null {
  const shown = useRef<ChatSession | null>(null)
  return useApp((state) => {
    const next = state.sessions[sessionId] ?? null
    if (next === null || shown.current === null || !onlyPrefillChanged(shown.current, next)) shown.current = next
    return shown.current
  })
}

/** The chat of `sessionId`, with what keeps it from working now. */
export function ChatPane({ sessionId }: { sessionId: string }) {
  const session = useShownSession(sessionId)
  const error = useApp((state) => session?.failure ?? (state.activeSessionId === sessionId ? state.chatError : null))
  const node = useApp((state) => sessionNode(state, sessionId))
  const connection = useApp((state) => chatConnectionOf(state, node, session?.instance))
  const ended = useApp((state) => linkEndedText(state, node, session?.instance))
  const reach = useApp((state) => machineOf(state, node, sessionId)?.reach ?? "online")
  const notice = MACHINE_NOTICES[reach]
  const reconnectNode = useApp((state) => state.reconnectNode)
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {notice !== undefined ? (
        <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground" data-testid="machine-notice" data-reach={reach}>
          {notice}
        </p>
      ) : ended !== null ? (
        <div role="alert" className="flex flex-wrap items-center gap-2 border-b px-4 py-1 text-xs" data-testid="link-ended">
          <span>{ended}</span>
          <Button size="sm" variant="outline" onClick={() => reconnectNode(node, session?.instance)} data-testid="reconnect-node">
            Connect again
          </Button>
        </div>
      ) : (
        (error || connection === "reconnecting") && (
          <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground" data-testid="chat-status">
            {connection === "reconnecting" ? "Reconnecting to the chat…" : error}
          </p>
        )
      )}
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
