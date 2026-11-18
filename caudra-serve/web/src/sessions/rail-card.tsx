import { cn } from "cn"
import { CpuIcon, LoaderCircleIcon, SquareTerminalIcon } from "lucide-react"

import { doneCount, todosOf } from "@/chat/todos/model"
import { modelsOf } from "@/chat/machine/selectors"
import { newestShell, type ChatTarget } from "@/chat/reveal"
import { formatTokens } from "@/chat/turn/facts"
import { useNow } from "@/hooks/use-now"
import { nodeOf } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { useRevealInChat } from "@/sessions/reveal"
import { age, ATTENTION_LABELS, PLACE_HUES, placeHue, type Attention } from "@/sessions/organization"
import { modelShortName, placeRoot, TONES, useSessionLabel } from "@/sessions/session-row"
import { moreSubagents, SessionHolder, shellsLabel, STOPPING, useSessionStatus } from "@/status/session-status"
import { Gauge } from "@/status/strip"
import { projectsOf, useApp } from "@/store"

/** The most subagents a card names before it counts the rest. */
export const CARD_SUBAGENTS = 3
const CONTEXT = "Context"
export const FIRST_PROMPT = "First prompt"
export const LAST_PROMPT = "Last prompt"
const DETAIL = "flex min-w-0 items-center gap-1.5 text-muted-foreground [&_svg]:size-3 [&_svg]:shrink-0"
const JUMP = "min-w-0 truncate text-left underline decoration-muted-foreground/50 underline-offset-4 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"

function Prompt({ label, text, testId }: { label: string; text: string; testId: string }) {
  return (
    <p className="line-clamp-3 break-words whitespace-pre-wrap text-muted-foreground" data-testid={testId}>
      <span className="font-medium text-foreground">{label}: </span>
      {text}
    </p>
  )
}

export function planProgress(done: number, total: number): string {
  return `${done} of ${total} ${total === 1 ? "step" : "steps"}`
}

/** A session in more words than its row or rail icon: its status, its
 * first and last prompts, its model, what it runs, how far its plan and
 * context are when the page has it loaded, and where it is. */
export function RailCard({ session, pill, onReveal }: { session: ListedSession; pill: Attention | null; onReveal: () => void }) {
  const now = useNow()
  const status = useSessionStatus(session.id)
  const revealInChat = useRevealInChat()
  const reveal = (target: ChatTarget) => {
    onReveal()
    revealInChat(session, target)
  }
  const plan = useApp((state) => todosOf(state.sessions[session.id], null))
  const usage = useApp((state) => state.sessions[session.id]?.usage ?? null)
  const place = useApp((state) => placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
  const listed = status?.subagents.slice(0, CARD_SUBAGENTS) ?? []
  const more = status === undefined ? 0 : status.subagents.length - listed.length + status.more
  const shells = status?.shells ?? 0
  const done = doneCount(plan)
  const updated = session.updatedAt && age(session.updatedAt, now)
  const title = useSessionLabel(session)
  const hue = useApp((state) => placeHue(nodeOf(session), placeRoot(state, session)))
  const model = useApp((state) =>
    session.model ? modelShortName(session.model, modelsOf(state, nodeOf(session), session.instance)) : null
  )
  const first = session.firstPrompt?.trim()
  const last = session.lastPrompt?.trim()
  return (
    <div className="flex flex-col gap-1.5 text-xs" data-testid="rail-card">
      <p className="flex items-baseline gap-2">
        <span className="min-w-0 flex-1 font-medium break-words">{title}</span>
        {pill && <span className={cn("shrink-0", TONES[pill])}>{ATTENTION_LABELS[pill]}</span>}
      </p>
      {status?.stopping && <p className="text-muted-foreground">{STOPPING}</p>}
      {first && <Prompt label={FIRST_PROMPT} text={first} testId="card-first-prompt" />}
      {last && last !== first && <Prompt label={LAST_PROMPT} text={last} testId="card-last-prompt" />}
      {model && (
        <p className={DETAIL} data-testid="card-model">
          <CpuIcon aria-hidden />
          <span className="truncate">{model}</span>
        </p>
      )}
      {(listed.length > 0 || more > 0) && (
        <ul className="flex flex-col gap-0.5" data-testid="card-subagents">
          {listed.map((subagent) => (
            <li key={subagent.id} className={DETAIL}>
              <LoaderCircleIcon aria-hidden className="animate-spin" />
              <button type="button" className={JUMP} onClick={() => reveal({ kind: "subagent", id: subagent.id })}>
                {subagent.name}
              </button>
            </li>
          ))}
          {more > 0 && <li className="pl-4.5 text-muted-foreground">{moreSubagents(more)}</li>}
        </ul>
      )}
      {shells > 0 && (
        <p className={DETAIL} data-testid="card-shells">
          <SquareTerminalIcon aria-hidden />
          <button type="button" className={JUMP} onClick={() => reveal({ kind: "shell", shell: newestShell(status) })}>
            {shellsLabel(shells)}
          </button>
        </p>
      )}
      {plan.length > 0 && (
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
        <span aria-hidden className={cn("size-2 shrink-0 rounded-full", PLACE_HUES[hue])} data-testid="card-place-hue" />
        <span className="truncate">{place}</span>
        <SessionHolder id={session.id} node={nodeOf(session)} />
        {updated && <span className="ml-auto shrink-0 tabular-nums">{updated}</span>}
      </p>
    </div>
  )
}
