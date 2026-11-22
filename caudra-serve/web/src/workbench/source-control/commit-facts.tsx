import type { ReactNode } from "react"

import { CopyButton } from "#web/components/surfaces/copy-value"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { OriginChip, type OriginTarget } from "#web/sessions/origin-chip"
import { SHORT_HASH } from "@/workbench/model"
import { relativeTime } from "./graph/format"
import { SessionLines } from "./graph/session-marks"
import type { BranchSession } from "./graph/sessions"

export const COPY_COMMIT_ID = "Copy Commit ID"
/** What a parent past a shallow clone's edge reads, in place of a link. */
export const NOT_CLONED = "(not in this shallow clone)"
export const ACTIVE_SESSIONS = "Active sessions"

type Commit = { id: string; author: string; email: string; committed: number; parents: string[]; boundary: boolean }

type CommitFactsProps = {
  commit: Commit
  /** What a parent's link does, such as `Open` or `Select`, and where it goes. */
  verb: string
  go: (id: string) => void
  /** The session that made the commit. */
  origin?: OriginTarget
  /** The sessions at work on the commit's branches. */
  sessions: readonly BranchSession[]
  /** More rows, such as the board cards that name the commit. */
  children?: ReactNode
}

/** A commit's author, date, hash, parents, origin and sessions, as rows of its details. */
export function CommitFacts({ commit, verb, go, origin, sessions, children }: CommitFactsProps) {
  return <DetailList>
    <DetailRow name="Author"><span className="block truncate">{commit.author} <a className="text-muted-foreground hover:underline" href={`mailto:${commit.email}`}>&lt;{commit.email}&gt;</a></span></DetailRow>
    <DetailRow name="Date">{new Date(commit.committed * 1000).toLocaleString()} <span className="text-muted-foreground">({relativeTime(commit.committed)})</span></DetailRow>
    <DetailRow name="Commit">
      <span className="flex min-w-0 items-center gap-1">
        <code className="min-w-0 truncate font-mono" title={commit.id}>{commit.id}</code>
        <CopyButton text={commit.id} what="Commit ID" label={COPY_COMMIT_ID} />
      </span>
    </DetailRow>
    {commit.parents.length > 0 && <DetailRow name={commit.parents.length === 1 ? "Parent" : "Parents"}>
      <span className="flex flex-wrap items-center gap-1"><Parents parents={commit.parents} boundary={commit.boundary} verb={verb} go={go} /></span>
    </DetailRow>}
    {origin && <DetailRow name="Session"><span className="flex min-w-0"><OriginChip origin={origin} labelled /></span></DetailRow>}
    {sessions.length > 0 && <DetailRow name={ACTIVE_SESSIONS}><SessionLines sessions={sessions} /></DetailRow>}
    {children}
  </DetailList>
}

/** A commit's parents as links, or as plain hashes past a shallow clone's edge. */
function Parents({ parents, boundary, verb, go }: { parents: string[]; boundary: boolean; verb: string; go: (id: string) => void }) {
  if (boundary) return <>
    {parents.map(parent => <code key={parent} className="font-mono text-muted-foreground" title={parent}>{parent.slice(0, SHORT_HASH)}</code>)}
    <span className="text-muted-foreground">{NOT_CLONED}</span>
  </>
  return parents.map(parent => <button key={parent} className="rounded font-mono text-primary hover:underline" aria-label={`${verb} parent ${parent.slice(0, SHORT_HASH)}`} title={parent} onClick={() => go(parent)}>{parent.slice(0, SHORT_HASH)}</button>)
}
