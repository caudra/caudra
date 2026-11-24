import { useMemo, type SyntheticEvent } from "react"
import { useShallow } from "zustand/react/shallow"

import { BadgeStack, MAX_LAYERS, stackLabel } from "#web/components/badge-stack"
import { nodeOf } from "@/lib/node"
import { useKept } from "@/lib/use-kept"
import type { Worktree } from "@/projects/api"
import { usePlaceActivity } from "#web/projects/use-place-activity"
import { ActivityMark } from "#web/sessions/activity-mark"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { Glyph, TONES } from "#web/sessions/session-row"
import { projectsOf, useApp } from "@/store"
import { pillsOn, repositoryCheckouts, sessionsIn, type BranchSession, type BranchSessions } from "./sessions"

const SESSIONS_NOUN = "sessions"
const WORKTREE_ACTIVITY = "Sessions in this worktree: "
const MARK = "flex size-4 shrink-0 items-center justify-center rounded-full hover:bg-accent [&_svg]:size-3"
const DISC = "flex size-4 items-center justify-center rounded-full bg-(--stack-surface) [&_svg]:size-3"
/** The room, in rem, a `Summary` leaves an icon-sized mark, a stack of them before its layers, each layer's peek, and the stack's count. */
const MARK_ROOM = 1.25
const STACK_ROOM = 1.375
const LAYER_ROOM = 0.4375
const COUNT_ROOM = 1.25

/** The sessions at work in the checkouts of `worktree`'s repository, kept
 * current as their statuses change, and as the rows of those sessions alone do. */
export function useBranchSessions(worktree: Worktree): BranchSessions {
  const node = nodeOf(worktree)
  const trees = useApp(useKept(state => repositoryCheckouts(projectsOf(state, node) ?? [], worktree)))
  const pills = useApp(useShallow(state => pillsOn(state, node)))
  const known = useApp(useShallow(state => Object.fromEntries(Object.keys(pills).map(id => [id, state.known[id]!]))))
  return useMemo(() => sessionsIn(trees, worktree, known, pills), [trees, worktree, known, pills])
}

/** What the sessions in `worktree` itself do, as one mark. */
export function WorktreeActivity({ worktree }: { worktree: Worktree }) {
  return <ActivityMark activity={usePlaceActivity(worktree)} prefix={WORKTREE_ACTIVITY} />
}

/** The room, in rem, a commit's marks take: its sessions at work, stacked past one, and the session that made it. */
export function markRoom(sessions: readonly BranchSession[], origin: boolean): number {
  const layers = Math.min(sessions.length - 1, MAX_LAYERS)
  const more = sessions.length - 1 - layers
  const marks = sessions.length === 0 ? 0 : sessions.length === 1 ? MARK_ROOM : STACK_ROOM + layers * LAYER_ROOM + (more > 0 ? COUNT_ROOM : 0)
  return marks + (origin ? MARK_ROOM : 0)
}

const sessionTitle = ({ session }: BranchSession) => session.title || session.name
const stop = (event: SyntheticEvent) => event.stopPropagation()

/** The sessions at work on a commit's branches, each a mark in its sidebar
 * colour that opens it in a tab of its own. More than one pile up in a stack
 * that fans out into each. */
export function SessionMarks({ sessions }: { sessions: readonly BranchSession[] }) {
  const open = useApp(state => state.open)
  const [first, ...rest] = sessions
  if (!first) return null
  const mark = (found: BranchSession) => <button key={found.session.id} type="button" className={MARK} title={`${sessionTitle(found)}\n${ATTENTION_LABELS[found.pill]}`}
    aria-label={`Open session ${sessionTitle(found)}, ${ATTENTION_LABELS[found.pill]}`} data-testid="graph-session" data-attention={found.pill}
    onDoubleClick={stop} onClick={event => { stop(event); open(found.session, "tab") }}>
    <Glyph pill={found.pill} pinned={false} />
  </button>
  if (rest.length === 0) return mark(first)
  const disc = (found: BranchSession) => <span className={DISC}><Glyph pill={found.pill} pinned={false} /></span>
  const layers = rest.slice(0, MAX_LAYERS)
  return <BadgeStack label={stackLabel(sessions.map(sessionTitle), SESSIONS_NOUN)} shape="dot" front={disc(first)} back={layers.map(disc)} more={rest.length - layers.length}>
    {() => sessions.map(mark)}
  </BadgeStack>
}

/** The sessions at work on a commit's branches, one line each, as a hover card lists them. */
export function SessionLines({ sessions }: { sessions: readonly BranchSession[] }) {
  const open = useApp(state => state.open)
  if (sessions.length === 0) return null
  return <div className="flex flex-col items-start gap-0.5">
    {sessions.map(found => <button key={found.session.id} type="button" className="flex max-w-full items-center gap-1.5 rounded px-1 hover:bg-accent [&_svg]:size-3"
      title="Open in a new tab" onClick={() => open(found.session, "tab")}>
      <Glyph pill={found.pill} pinned={false} />
      <span className="truncate">{sessionTitle(found)}</span>
      <span className={TONES[found.pill]}>{ATTENTION_LABELS[found.pill]}</span>
    </button>)}
  </div>
}
