import type { PlanEntryStatus } from "@agentclientprotocol/sdk"
import { MessageSquareIcon, SquareTerminalIcon } from "lucide-react"
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react"

import { BTW_FEATURE } from "@/acp/btw"
import type { EditRequest } from "@/acp/changes"
import { TurnChanges, useTurnEndRefresh } from "@/changes/turn-changes"

import { Composer } from "@/composer/composer"
import { turnAnnouncement } from "@/chat/announce"
import { AskCard } from "@/chat/ask-card"
import { CiteSelection } from "@/chat/cite"
import { brief } from "@/chat/budget"
import { InterruptedBanner } from "@/chat/interrupted-banner"
import { MessageList } from "@/chat/message-list"
import { CardContext } from "@/chat/cards"
import { SessionControls, SessionControlsPanel } from "@/controls/button"
import type { ChatSession, Subagent, ToolItem } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { baseName } from "@/lib/paths"
import { MachineChip } from "@/nodes/machine"
import { HeldBanner } from "@/sessions/held-banner"
import { SessionTitle } from "@/sessions/session-title"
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
import { TaskLink } from "@/orchestration/task-link"

export { HELD_PLACEHOLDER, CLOSED_PLACEHOLDER } from "@/composer/composer"
export { omittedNote, omittedSettingsNote } from "@/composer/pickers"
const PLAN_MARKS: Record<PlanEntryStatus, string> = {
  pending: "○",
  in_progress: "◐",
  completed: "●",
}
const SUBAGENT_LABELS: Record<Subagent["state"], string> = {
  working: "Working",
  completed: "Done",
  failed: "Failed",
  stopped: "Stopped",
}
const BtwPanel = lazy(() => import("@/btw/panel"))
const CWD_PLACEHOLDER = "/path/to/project"
export const UNTITLED_SESSION = "New session"

function Plan({ session }: { session: ChatSession }) {
  if (session.plan.length === 0) {
    return null
  }
  return (
    <ol className="flex flex-col gap-0.5 rounded-lg border px-3 py-2 text-xs" data-testid="plan">
      {session.plan.map((entry, index) => (
        <li key={index} data-status={entry.status} className="flex gap-2">
          <span aria-hidden>{PLAN_MARKS[entry.status]}</span>
          <span className={entry.status === "completed" ? "text-muted-foreground line-through" : ""}>
            {entry.content}
          </span>
        </li>
      ))}
    </ol>
  )
}

function Subagents({ rows }: { rows: Subagent[] }) {
  if (rows.length === 0) {
    return null
  }
  return (
    <ul className="flex flex-col gap-1 text-xs" data-testid="subagents">
      {rows.map((row) => (
        <li key={row.id} className="flex items-center gap-2" data-testid="subagent" data-state={row.state}>
          <Badge variant={row.state === "failed" ? "destructive" : "secondary"}>
            {SUBAGENT_LABELS[row.state]}
          </Badge>
          <span className="min-w-0 flex-1 truncate">
            <TaskLink taskId={row.id}>{row.label}</TaskLink>
          </span>
          {row.activity && row.state === "working" && (
            <span className="truncate text-muted-foreground">{row.activity}</span>
          )}
          {row.tokens !== null && <span className="text-muted-foreground">{row.tokens} tokens</span>}
        </li>
      ))}
    </ul>
  )
}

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
function MissingSession() {
  const openIn = useApp((state) => state.openIn)
  return (
    <div className="flex flex-col gap-2 rounded-lg border px-3 py-2 text-sm" data-testid="missing-session">
      <p className="text-muted-foreground">
        The server does not list this session. Pick the project directory it runs in.
      </p>
      <DirectoryForm action="Open session" testId="open-session" onOpen={openIn} />
    </div>
  )
}

export const REOPEN = "Reopen"

export function closedNotice(worktree: string): string {
  return `This chat closed so its worktree, ${baseName(worktree)}, could be removed.`
}

/** The server closed the session so its worktree could be removed; reopening
 * loads it from where it moved. */
function ClosedBanner({ worktree }: { worktree: string }) {
  const reopen = useApp((state) => state.reopen)
  return (
    <div className="flex items-center gap-2 rounded-lg border px-3 py-2 text-sm" role="status" data-testid="closed-session">
      <p className="min-w-0 flex-1 text-muted-foreground">{closedNotice(worktree)}</p>
      <Button size="sm" variant="outline" onClick={reopen} data-testid="reopen-session">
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
  const context = useMemo(() => {
    const childTools = new Map<string, ToolItem[]>()
    for (const item of session.items) {
      if (item.type !== "tool" || !item.call.subagentId) continue
      const tools = childTools.get(item.call.subagentId) ?? []
      tools.push(item)
      childTools.set(item.call.subagentId, tools)
    }
    return { sessionId: session.id, outputPage: (id: string, handle: string, offset: number) => outputPage(session.id, id, handle, offset), stopChild: ready ? (id: string, kind: "subagent" | "task") => stopChild(session.id, id, kind) : undefined, editDiff: (request: EditRequest) => editDiff(session.id, request), childTools }
  }, [session.id, session.items, outputPage, stopChild, editDiff, ready])
  const turnFooter = useCallback(
    (messageId: string) => <TurnChanges sessionId={session.id} messageId={messageId} />,
    [session.id]
  )
  useTurnEndRefresh(session.id, session.items, running)
  const [controlsOpen, setControlsOpen] = useState(false)
  const totals = useMemo(() => session.items.reduce((sum, item) => item.type === "usage" ? { tokens: sum.tokens + item.event.usage.input_tokens + item.event.usage.output_tokens, cost: sum.cost + (item.event.costUsd ?? 0), priced: sum.priced + (item.event.costUsd === null ? 0 : 1), turns: sum.turns + 1 } : sum, { tokens: 0, cost: 0, priced: 0, turns: 0 }), [session.items])
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="chat" data-busy={running}>
      <header className="chat-header border-b px-4 py-1">
        <div className="@container flex flex-wrap items-center gap-x-3 gap-y-1">
          <div className="flex min-w-0 flex-1 basis-40 items-center gap-2 @max-md:pointer-coarse:basis-full">
            <SessionTitle id={session.id} title={session.title} cwd={session.cwd} />
            <MachineChip node={session.node} sessionId={session.id} />
            <p className="min-w-0 flex-1 basis-24 truncate font-mono text-xs text-muted-foreground" title={session.cwd ?? undefined} data-testid="session-cwd">
              {session.cwd ?? (session.missing ? "Directory unknown" : "Looking up the session…")}
            </p>
          </div>
          <SideQuestion sessionId={session.id} />
          <SessionControls sessionId={session.id} open={() => setControlsOpen(true)} />
          <OpenInTerminal session={session} />
          {totals.turns > 0 && <details className="relative text-xs"><summary className="py-1.5">Usage</summary><div className="absolute right-0 z-20 mt-1 w-56 rounded-lg border bg-popover p-3 shadow-md"><p>{totals.turns} reported turns</p><p>{totals.tokens.toLocaleString()} tokens{totals.priced > 0 && ` · $${totals.cost.toFixed(4)}`}</p>{totals.priced < totals.turns && <p>Some turns have no reported price.</p>}{session.usage && <p>Context · {session.usage.used.toLocaleString()} / {session.usage.size.toLocaleString()}</p>}</div></details>}
        </div>
        <SideQuestionPanel sessionId={session.id} />
        {controlsOpen && <SessionControlsPanel sessionId={session.id} close={() => setControlsOpen(false)} />}
      </header>
      <CardContext value={context}><MessageList key={session.id} items={session.items} sessionId={session.id} running={running} turnFooter={turnFooter} /></CardContext>
      <div className="flex flex-col gap-2 px-4 empty:hidden">
        {session.readiness === "held" && session.blockedBy !== null && (
          <HeldBanner session={session} holder={session.blockedBy} />
        )}
        {session.readiness === "closed" && session.closedFor !== null && <ClosedBanner worktree={session.closedFor} />}
        {session.interrupted !== null && <InterruptedBanner interrupted={session.interrupted} />}
        {session.missing && <MissingSession />}
        {session.catchingUp && (
          <p className="text-xs text-muted-foreground" role="status" data-testid="catching-up">
            Catching up…
          </p>
        )}
        {!session.items.some((item) => item.type === "plan") && <Plan session={session} />}
        {!session.items.some((item) => item.type === "subagent") && <Subagents rows={session.subagents} />}
        <fieldset disabled={!writable} className="contents">
          {session.asks.map((ask) => (
            <AskCard key={String(ask.requestId)} ask={ask} />
          ))}
        </fieldset>
        {running && session.asks.length === 0 && (
          <p className="text-xs text-muted-foreground" role="status" data-testid="working">
            Working…
          </p>
        )}
      </div>
      <TurnAnnouncer key={session.id} session={session} />
      <Composer key={session.id} session={session} ready={ready} />
      <CiteSelection sessionId={session.id} />
    </div>
  )
}

/** The open session, or `intro` and a field to open one in a directory. */
export function ChatPane({ intro }: { intro: ReactNode }) {
  const session = useApp((state) =>
    state.activeSessionId === null ? null : (state.sessions[state.activeSessionId] ?? null)
  )
  const newSession = useApp((state) => state.newSession)
  const error = useApp((state) => session?.failure ?? state.chatError)
  const node = useApp((state) => sessionNode(state, state.activeSessionId))
  const connection = useApp((state) => chatConnectionOf(state, node, session?.instance))
  const ended = useApp((state) => linkEndedText(state, node, session?.instance))
  const reach = useApp((state) => machineOf(state, node, state.activeSessionId)?.reach ?? "online")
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
        <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center text-sm">
          {intro}
          <p className="text-muted-foreground">Start a session in a project directory.</p>
          <DirectoryForm action="New session" testId="new-session" onOpen={(cwd) => void newSession(cwd)} />
        </div>
      ) : (
        <Session session={session} />
      )}
    </div>
  )
}
