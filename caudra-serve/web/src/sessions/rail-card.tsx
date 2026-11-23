import { cn } from "cn"
import { ClockIcon, CpuIcon, LoaderCircleIcon, SquareTerminalIcon } from "lucide-react"
import type { ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { modelsOf } from "@/chat/machine/selectors"
import { newestShell, type ChatTarget } from "@/chat/reveal"
import { formatTokens } from "@/chat/turn/facts"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { useNow } from "#web/hooks/use-now"
import { nodeOf } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { useRevealInChat } from "#web/sessions/reveal"
import { age, ATTENTION_LABELS, JUST_NOW, PLACE_HUES, placeHue, planOf, planProgress, type Attention } from "@/sessions/organization"
import { Glyph, modelShortName, placeRoot, useSessionLabel } from "#web/sessions/session-row"
import { moreSubagents, SessionHolder, shellsLabel, STOPPING, useSessionStatus } from "#web/status/session-status"
import { Gauge } from "#web/status/strip"
import { projectsOf, useApp } from "@/store"

/** The most subagents a card names before it counts the rest. */
export const CARD_SUBAGENTS = 3
const CONTEXT = "Context"
export const FIRST_PROMPT = "First prompt"
export const LAST_PROMPT = "Last prompt"
const DETAIL = "flex min-w-0 items-center gap-1.5 text-muted-foreground [&_svg]:size-3 [&_svg]:shrink-0"
const JUMP = "min-w-0 truncate text-left underline decoration-muted-foreground/50 underline-offset-4 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"
const BLOCK = "flex flex-col gap-1 border-t pt-2"
const PILL_TONES: Record<Attention, PillTone> = {
  approval: "warn",
  secret: "warn",
  input: "warn",
  plan: "warn",
  failed: "error",
  working: "busy",
  unseen: "ok",
}

/** When the session last changed, in words, from its {@link age}. */
export function updatedLabel(ago: string): string {
  return ago === JUST_NOW ? "Updated just now" : `Updated ${ago} ago`
}

function Prompt({ label, text, lines, testId }: { label: string; text: string; lines: string; testId: string }) {
  return (
    <p className={cn("break-words whitespace-pre-wrap text-muted-foreground", lines)} data-testid={testId}>
      <span className="font-medium text-foreground">{label}: </span>
      {text}
    </p>
  )
}

/** A block of the card under a thin rule, or nothing while it holds nothing. */
function Block({ children }: { children: ReactNode[] }) {
  return children.some(Boolean) ? <div className={BLOCK}>{children}</div> : null
}

/** A session in more words than its row or rail icon: its status, where it
 * runs, its model, when it changed, its last and first prompts, and what it
 * runs, how far its plan is, and its context when the page has it loaded. */
export function RailCard({ session, pill, onReveal }: { session: ListedSession; pill: Attention | null; onReveal: () => void }) {
  const now = useNow()
  const status = useSessionStatus(session.id)
  const revealInChat = useRevealInChat()
  const reveal = (target: ChatTarget) => {
    onReveal()
    revealInChat(session, target)
  }
  const plan = useApp(useShallow((state) => planOf(state, session.id)))
  const usage = useApp((state) => state.sessions[session.id]?.usage ?? null)
  const place = useApp((state) => placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
  const listed = status?.subagents.slice(0, CARD_SUBAGENTS) ?? []
  const more = status === undefined ? 0 : status.subagents.length - listed.length + status.more
  const shells = status?.shells ?? 0
  const updated = session.updatedAt && age(session.updatedAt, now)
  const title = useSessionLabel(session)
  const hue = useApp((state) => placeHue(nodeOf(session), placeRoot(state, session)))
  const model = useApp((state) =>
    session.model ? modelShortName(session.model, modelsOf(state, nodeOf(session), session.instance)) : null
  )
  const first = session.firstPrompt?.trim()
  const last = session.lastPrompt?.trim()
  const stopping = status?.stopping === true
  return (
    <div className="flex flex-col gap-2 text-xs" data-testid="rail-card">
      <div className="flex items-start gap-2">
        <span className="flex h-4 shrink-0 items-center [&_svg]:size-3.5">
          <Glyph pill={pill} pinned={session.pinned === true} />
        </span>
        <span className="line-clamp-2 min-w-0 flex-1 font-medium break-words">{title}</span>
        {(stopping || pill) && (
          <StatusPill
            size="sm"
            tone={stopping ? "muted" : PILL_TONES[pill!]}
            label={stopping ? STOPPING : ATTENTION_LABELS[pill!]}
            className="shrink-0"
            data-testid="card-status"
          />
        )}
      </div>
      <div className="flex flex-col gap-1">
        <p className={DETAIL}>
          <span aria-hidden className={cn("mx-0.5 size-2 shrink-0 rounded-full opacity-70", PLACE_HUES[hue])} data-testid="card-place-hue" />
          <span className="truncate">{place}</span>
        </p>
        <SessionHolder id={session.id} node={nodeOf(session)} />
        {model && (
          <p className={DETAIL} data-testid="card-model">
            <CpuIcon aria-hidden />
            <span className="truncate">{model}</span>
          </p>
        )}
        {updated && (
          <p className={DETAIL} data-testid="card-updated">
            <ClockIcon aria-hidden />
            <span className="tabular-nums">{updatedLabel(updated)}</span>
          </p>
        )}
      </div>
      <Block>
        {last && <Prompt label={LAST_PROMPT} text={last} lines="line-clamp-3" testId="card-last-prompt" />}
        {first && first !== last && <Prompt label={FIRST_PROMPT} text={first} lines="line-clamp-2" testId="card-first-prompt" />}
      </Block>
      <Block>
        {(listed.length > 0 || more > 0) && (
          <ul className="flex flex-col gap-0.5" data-testid="card-subagents">
            {listed.map((subagent) => (
              <li key={subagent.id} className={DETAIL}>
                <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />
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
        {plan && (
          <div className="flex items-center gap-2 text-muted-foreground" data-testid="card-plan">
            <span className="h-1 flex-1 overflow-hidden rounded-full bg-muted">
              <span className="block h-full rounded-full bg-primary/60" style={{ width: `${(plan.done / plan.total) * 100}%` }} />
            </span>
            <span className="shrink-0 tabular-nums">{planProgress(plan.done, plan.total)}</span>
          </div>
        )}
        {usage && (
          <p className={DETAIL} data-testid="card-context">
            {CONTEXT}
            <Gauge usage={usage} />
            {formatTokens(usage.used)} / {formatTokens(usage.size)}
          </p>
        )}
      </Block>
    </div>
  )
}
