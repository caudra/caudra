import type {
  PlanEntryStatus,
  SessionConfigOption,
  SessionConfigSelectOption,
} from "@agentclientprotocol/sdk"
import { SquareTerminalIcon } from "lucide-react"
import { useState, type FormEvent, type KeyboardEvent, type ReactNode } from "react"

import { omittedCount } from "@/acp/meta"
import { MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import { AskCard } from "@/chat/ask-card"
import { brief } from "@/chat/budget"
import { InterruptedBanner } from "@/chat/interrupted-banner"
import { MessageList } from "@/chat/message-list"
import type { ChatSession, Subagent } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Textarea } from "@/components/ui/textarea"
import { baseName } from "@/lib/paths"
import { HeldBanner } from "@/sessions/held-banner"
import { terminalRefusal, useApp } from "@/store"

const PICKERS = [MODEL_OPTION, MODE_OPTION, PERMISSIONS_OPTION]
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
const PROMPT_PLACEHOLDER = "Ask Caudra. Enter sends, Shift+Enter adds a line."
const STEER_PLACEHOLDER = "Steer the running turn. Enter sends."
export const HELD_PLACEHOLDER = "Read-only while it is open in a terminal."
export const CLOSED_PLACEHOLDER = "Closed. Reopen it to go on."
const CWD_PLACEHOLDER = "/path/to/project"
export const UNTITLED_SESSION = "New session"

type SelectOption = Extract<SessionConfigOption, { type: "select" }>

export const omittedNote = (count: number, groups: boolean) =>
  `… ${count} more ${groups ? "groups " : ""}not shown in the browser`
export const omittedSettingsNote = (count: number) => `${count} more settings not shown in the browser`

function Choice({ choice }: { choice: SessionConfigSelectOption }) {
  return <SelectItem value={choice.value}>{choice.name}</SelectItem>
}

/** What the host left out of a list, said where the list ends and never
 * offered as a choice. */
function Omitted({ meta, groups = false }: { meta: unknown; groups?: boolean }) {
  const count = omittedCount(meta)
  return (
    count !== null && (
      <SelectLabel className="text-muted-foreground" data-testid="picker-omitted">
        {omittedNote(count, groups)}
      </SelectLabel>
    )
  )
}

function Picker({ option, ready }: { option: SelectOption; ready: boolean }) {
  const setOption = useApp((state) => state.setOption)
  return (
    <Select
      value={option.currentValue}
      disabled={!ready}
      onValueChange={(value) => void setOption(option.id, value)}
    >
      <SelectTrigger size="sm" aria-label={option.name} data-testid={`picker-${option.id}`}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {option.options.map((entry) =>
          "group" in entry ? (
            <SelectGroup key={entry.group}>
              {entry.options.map((choice) => (
                <Choice key={choice.value} choice={choice} />
              ))}
              <Omitted meta={entry._meta} />
            </SelectGroup>
          ) : (
            <Choice key={entry.value} choice={entry} />
          )
        )}
        {omittedCount(option._meta) !== null && (
          <SelectGroup>
            <Omitted meta={option._meta} groups={option.options.some((entry) => "group" in entry)} />
          </SelectGroup>
        )}
      </SelectContent>
    </Select>
  )
}

function Pickers({ options, omitted, ready }: { options: SessionConfigOption[]; omitted: number | null; ready: boolean }) {
  const shown = PICKERS.flatMap((id) =>
    options.filter((option): option is SelectOption => option.id === id && option.type === "select")
  )
  return (
    <div className="flex flex-wrap items-center gap-2">
      {shown.map((option) => (
        <Picker key={option.id} option={option} ready={ready} />
      ))}
      {omitted !== null && (
        <span className="text-xs text-muted-foreground" data-testid="settings-omitted">
          {omittedSettingsNote(omitted)}
        </span>
      )}
    </div>
  )
}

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
          <span className="min-w-0 flex-1 truncate">{row.label}</span>
          {row.activity && row.state === "working" && (
            <span className="truncate text-muted-foreground">{row.activity}</span>
          )}
          {row.tokens !== null && <span className="text-muted-foreground">{row.tokens} tokens</span>}
        </li>
      ))}
    </ul>
  )
}

interface PromptBoxProps {
  running: boolean
  ready: boolean
  /** Why the session takes no prompt at all: another process holds it, or
   * the server closed it. */
  locked: string | null
}

/** Why `session` takes no prompt until something changes, if it does not. */
function lockedBecause(session: ChatSession): string | null {
  switch (session.readiness) {
    case "held":
      return HELD_PLACEHOLDER
    case "closed":
      return CLOSED_PLACEHOLDER
    default:
      return null
  }
}

function PromptBox({ running, ready, locked }: PromptBoxProps) {
  const send = useApp((state) => state.send)
  const stop = useApp((state) => state.stop)
  const [text, setText] = useState("")
  const submit = () => {
    if (text.trim() !== "" && ready && send(text)) {
      setText("")
    }
  }
  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault()
      submit()
    }
  }
  return (
    <form
      className="sticky bottom-0 flex shrink-0 items-end gap-2 border-t bg-background p-3"
      onSubmit={(event) => {
        event.preventDefault()
        submit()
      }}
    >
      <Textarea
        value={text}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={onKeyDown}
        disabled={locked !== null}
        placeholder={locked ?? (running ? STEER_PLACEHOLDER : PROMPT_PLACEHOLDER)}
        className="max-h-48 min-h-10 flex-1 resize-none"
        data-testid="prompt"
        aria-label="Message"
        enterKeyHint="send"
      />
      {running && locked === null && (
        <Button type="button" variant="destructive" onClick={stop} disabled={!ready} data-testid="stop">
          Stop
        </Button>
      )}
      <Button type="submit" disabled={!ready || text.trim() === ""} data-testid="send">
        {running ? "Steer" : "Send"}
      </Button>
    </form>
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
      {OPEN_IN_TERMINAL}
    </Button>
  )
}

/** The header's name for `session`: its title's start, or a stand-in while
 * it has no title or an empty one. */
export function sessionTitle({ title }: Pick<ChatSession, "title">): string {
  return brief(title || UNTITLED_SESSION)
}

function Session({ session }: { session: ChatSession }) {
  const running = session.turn !== null
  const ready = useApp((state) => state.chatConnection === "open") && session.readiness === "ready"
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="chat" data-busy={running}>
      <header className="flex flex-wrap items-center gap-3 border-b px-4 py-2">
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium" data-testid="session-title">
            {sessionTitle(session)}
          </p>
          <p className="truncate font-mono text-xs text-muted-foreground" data-testid="session-cwd">
            {session.cwd ?? (session.missing ? "Directory unknown" : "Looking up the session…")}
          </p>
        </div>
        <Pickers options={session.configOptions} omitted={session.configOmitted} ready={ready} />
        <OpenInTerminal session={session} />
      </header>
      <MessageList items={session.items} />
      <div className="flex flex-col gap-2 px-4 empty:hidden">
        {session.readiness === "held" && session.heldBy !== null && (
          <HeldBanner session={session} holder={session.heldBy} />
        )}
        {session.readiness === "closed" && session.closedFor !== null && <ClosedBanner worktree={session.closedFor} />}
        {session.interrupted !== null && <InterruptedBanner interrupted={session.interrupted} />}
        {session.missing && <MissingSession />}
        {session.catchingUp && (
          <p className="text-xs text-muted-foreground" role="status" data-testid="catching-up">
            Catching up…
          </p>
        )}
        <Plan session={session} />
        <Subagents rows={session.subagents} />
        {session.asks.map((ask) => (
          <AskCard key={String(ask.requestId)} ask={ask} />
        ))}
        {running && session.asks.length === 0 && (
          <p className="text-xs text-muted-foreground" role="status" data-testid="working">
            Working…
          </p>
        )}
      </div>
      <PromptBox running={running} ready={ready} locked={lockedBecause(session)} />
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
  const connection = useApp((state) => state.chatConnection)
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {(error || connection === "reconnecting") && (
        <p role="status" className="border-b px-4 py-1 text-xs text-muted-foreground" data-testid="chat-status">
          {connection === "reconnecting" ? "Reconnecting to the chat…" : error}
        </p>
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
