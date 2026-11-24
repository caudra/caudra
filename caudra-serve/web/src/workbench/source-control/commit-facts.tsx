import type { ReactNode } from "react"
import { cn } from "cn"
import { CopyIcon, ExternalLinkIcon, GitCommitVerticalIcon, MoreHorizontalIcon } from "lucide-react"

import { BadgeStack, stackLabel } from "#web/components/badge-stack"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { copy } from "#web/lib/clipboard"
import { OriginChip, type OriginTarget } from "#web/sessions/origin-chip"
import { SHORT_HASH } from "@/workbench/model"
import { openOnHost, openOnLabel } from "./commit-detail"
import { relativeTime, type Ref } from "./graph/format"
import { Badge, FRONT_WIDTH, PillLayer, REFS_NOUN } from "./graph/row"
import { SessionLines } from "./graph/session-marks"
import type { BranchSession } from "./graph/sessions"

export const COPY_COMMIT_ID = "Copy Commit ID"
/** What a parent past a shallow clone's edge reads, in place of a link. */
export const NOT_CLONED = "(not in this shallow clone)"
export const ACTIVE_SESSIONS = "Active sessions"
export const COMMIT_ACTIONS = "Commit actions"
const URL_PATTERN = /(https?:\/\/[^\s<>()]+)/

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

/** `text` with its web addresses as links. */
export function Linked({ text }: { text: string }) {
  return text.split(URL_PATTERN).map((part, index) => index % 2 === 1
    ? <a key={index} href={part} target="_blank" rel="noreferrer" className="text-primary underline-offset-2 hover:underline">{part}</a>
    : part)
}

/** A commit's icon, its summary, and who made it when, with its refs. A `page` gives the summary room to wrap; a pane keeps it to one line. */
export function CommitSummary({ commit, color, actions, page = false }: { commit: Commit & { summary: string; refs: readonly Ref[] }; color: string; actions: ReactNode; page?: boolean }) {
  const committed = new Date(commit.committed * 1000)
  return <div className="flex min-w-0 items-start gap-2">
    <GitCommitVerticalIcon aria-hidden className={cn("shrink-0 text-muted-foreground", page ? "mt-1 size-5" : "mt-0.5 size-4")} />
    <div className="min-w-0 flex-1">
      {page ? <h2 className="text-base font-semibold break-words whitespace-pre-wrap"><Linked text={commit.summary} /></h2>
        : <h3 className="truncate text-[13px] font-semibold" title={commit.summary}>{commit.summary}</h3>}
      <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
        <span className="max-w-full truncate">{commit.author}</span>
        <time dateTime={committed.toISOString()} title={committed.toLocaleString()}>{relativeTime(commit.committed)}</time>
        <code className="font-mono">{commit.id.slice(0, SHORT_HASH)}</code>
        <RefPill refs={commit.refs} color={color} />
      </p>
    </div>
    <span className="flex shrink-0 items-center">{actions}</span>
  </div>
}

/** The first of `refs` as a pill, with the rest stacked behind it. */
function RefPill({ refs, color }: { refs: readonly Ref[]; color: string }) {
  const [first, ...rest] = refs
  if (!first) return null
  const badge = (ref: Ref, className?: string) => <Badge key={`${ref.kind}:${ref.name}`} reference={ref} color={color} className={className} />
  if (rest.length === 0) return badge(first, cn(FRONT_WIDTH, "shrink-0"))
  return <BadgeStack label={stackLabel(refs.map(ref => ref.name), REFS_NOUN)} shape="pill" className="shrink-0" front={badge(first, cn(FRONT_WIDTH, "shrink-0"))} back={rest.map(() => <PillLayer color={color} />)} more={rest.length}>
    {() => refs.map(ref => badge(ref))}
  </BadgeStack>
}

/** A commit's page on its code host, its hash to copy, and its parents, in a menu. */
export function CommitMenu({ commit, webUrl, verb, go }: { commit: Commit; webUrl: string | null; verb: string; go: (id: string) => void }) {
  const parents = commit.boundary ? [] : commit.parents
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size="icon-xs" className="rounded-sm pointer-coarse:size-11" aria-label={COMMIT_ACTIONS} title={COMMIT_ACTIONS}><MoreHorizontalIcon /></Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-52">
      {webUrl && <DropdownMenuItem onSelect={() => openOnHost(webUrl)}><ExternalLinkIcon />{openOnLabel(webUrl)}</DropdownMenuItem>}
      <DropdownMenuItem onSelect={() => copy(commit.id, "Commit ID")}><CopyIcon />{COPY_COMMIT_ID}</DropdownMenuItem>
      {parents.length > 0 && <DropdownMenuSeparator />}
      {parents.map(parent => <DropdownMenuItem key={parent} onSelect={() => go(parent)}><GitCommitVerticalIcon />{verb} parent <code className="font-mono">{parent.slice(0, SHORT_HASH)}</code></DropdownMenuItem>)}
    </DropdownMenuContent>
  </DropdownMenu>
}

/** A commit's author, date, hash, parents, origin and sessions, as rows of its details. */
export function CommitFacts({ commit, verb, go, origin, sessions, children }: CommitFactsProps) {
  return <DetailList>
    <DetailRow name="Author"><span className="block truncate">{commit.author} <a className="text-muted-foreground hover:underline" href={`mailto:${commit.email}`}>&lt;{commit.email}&gt;</a></span></DetailRow>
    <DetailRow name="Date">{new Date(commit.committed * 1000).toLocaleString()} <span className="text-muted-foreground">({relativeTime(commit.committed)})</span></DetailRow>
    <DetailRow name="Commit"><code className="font-mono break-all">{commit.id}</code></DetailRow>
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
