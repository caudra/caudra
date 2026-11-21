import { useMemo, type SyntheticEvent } from "react"
import { useShallow } from "zustand/react/shallow"

import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { nodeOf } from "@/lib/node"
import { useKept } from "@/lib/use-kept"
import type { Worktree } from "@/projects/api"
import { usePlaceActivity } from "#web/projects/use-place-activity"
import { ActivityMark } from "#web/sessions/activity-mark"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { Glyph, TONES } from "#web/sessions/session-row"
import { projectsOf, useApp } from "@/store"
import { pillsOn, repositoryCheckouts, sessionsIn, type BranchSession, type BranchSessions } from "./sessions"

/** How many sessions a commit marks before it counts the rest. */
export const MAX_MARKS = 3
const WORKTREE_ACTIVITY = "Sessions in this worktree: "
const MARK = "flex size-4 shrink-0 items-center justify-center rounded-full hover:bg-accent [&_svg]:size-3"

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

/** How many icon-sized marks a commit shows: its sessions at work, counted past `MAX_MARKS`, and the session that made it. */
export const markCount = (sessions: readonly BranchSession[], origin: boolean) => Math.min(sessions.length, MAX_MARKS + 1) + (origin ? 1 : 0)

const sessionTitle = ({ session }: BranchSession) => session.title || session.name
const stop = (event: SyntheticEvent) => event.stopPropagation()

/** The sessions at work on a commit's branches, each a mark in its sidebar
 * colour that opens it in a tab of its own, the rest counted. */
export function SessionMarks({ sessions }: { sessions: readonly BranchSession[] }) {
  const open = useApp(state => state.open)
  const shown = sessions.slice(0, MAX_MARKS)
  const hidden = sessions.slice(MAX_MARKS)
  return <>
    {shown.map(found => <button key={found.session.id} type="button" className={MARK} title={`${sessionTitle(found)}\n${ATTENTION_LABELS[found.pill]}`}
      aria-label={`Open session ${sessionTitle(found)}, ${ATTENTION_LABELS[found.pill]}`} data-testid="graph-session" data-attention={found.pill}
      onDoubleClick={stop} onClick={event => { stop(event); open(found.session, "tab") }}>
      <Glyph pill={found.pill} pinned={false} />
    </button>)}
    {hidden.length > 0 && <Tooltip>
      <TooltipTrigger asChild>
        <span aria-label={`${hidden.length} more sessions`} className="h-4 shrink-0 rounded-full border px-1.5 text-[11px] leading-[14px]">+{hidden.length}</span>
      </TooltipTrigger>
      <TooltipContent className="flex-col items-start">{hidden.map(found => <span key={found.session.id}>{sessionTitle(found)}</span>)}</TooltipContent>
    </Tooltip>}
  </>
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
