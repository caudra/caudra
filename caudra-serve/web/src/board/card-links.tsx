import { useEffect, useState, type ReactNode } from "react"
import { cn } from "cn"
import { ChevronRightIcon, GitCommitHorizontalIcon, GitBranchIcon, GitBranchPlusIcon, GitPullRequestIcon, LinkIcon, PlayIcon, XIcon } from "lucide-react"

import { UNTITLED } from "@/sessions/send-to"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Input } from "#web/components/ui/input"
import { Popover, PopoverContent, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useOpenChangeRequest } from "#web/integrations/change-requests/open"
import { projectGroup, worktreeGroup, worktreeName, type Worktree } from "@/projects/api"
import { sessionLabel, sessionsApi } from "@/sessions/api"
import { nodeOf } from "@/lib/node"
import { projectsOf, useApp } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { SHORT_HASH } from "@/workbench/model"
import { useOpenInTab } from "#web/workbench/open"
import { originTarget } from "#web/workbench/source-control/graph/origin"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import type { Board, BoardApi, BoardCard, CardCommit, CardRef, CardSession } from "@/board/api"
import { START_IN_NEW_WORKTREE, START_SESSION } from "./lane"
import { activityOf, changeRequestRef, checkoutSessions, commitGroups, LINK_HOW, type Activity, type CheckoutSession, type CommitGroup } from "./model"
import { PickList } from "./pick-list"
import { useSettledSessions } from "./use-board"

const ACTIVITY: Record<Activity, string> = { working: "Working", waiting: "Waiting for you", open: "Open" }
/** How many sessions, or groups of commits, show before Show all. */
export const COLLAPSED_ROWS = 5
/** How many commits of one session, or pinned commits, show before Show all. */
export const COLLAPSED_COMMITS = 12
export const SHOW_FEWER = "Show fewer"
const CHIPS = "flex flex-wrap gap-1"
const REF_KINDS = { branch: "Branch", change_request: "Change request" } as const
type AddedKind = keyof typeof REF_KINDS

export function showAll(count: number, noun: string): string {
  return `Show all ${count} ${noun}`
}

export function commitsLabel(count: number): string {
  return count === 1 ? "1 commit" : `${count} commits`
}

type CardLinksProps = {
  card: BoardCard
  /** The commits the linked sessions made, null while they are read. */
  commits: CardCommit[] | null
  api: BoardApi
  client: ReturnType<typeof workbenchClient>
  tree: Worktree
  apply: (board: Board) => void
  /** Starts a session from the card. */
  start: (fresh: boolean) => void
  /** Closes the card, then runs `go`, as anything opened from it shows elsewhere. */
  leave: (go: () => void) => void
}

/** What a card is linked to: sessions, the commits they made and those
 * pinned, and branches and change requests. Changes apply at once. */
export function CardLinks({ card, commits, api, client, tree, apply, start, leave }: CardLinksProps) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const open = useApp(state => state.open)
  const openInTab = useOpenInTab()
  const openChangeRequest = useOpenChangeRequest()
  const change = (run: () => Promise<Board>) => {
    if (busy) return
    setBusy(true)
    setError(null)
    run().then(apply, (failure: unknown) => setError(errorMessage(failure))).finally(() => setBusy(false))
  }
  const openSession = (made: { session: string; title: string; cwd: string }) => leave(() => open(originTarget(made, client), "tab"))
  const openCommit = (commit: string) => leave(() => openInTab.commit(worktreeRefOf(tree), commit))
  const pinned = card.refs.filter(ref => ref.kind === "commit")
  const others = card.refs.filter(ref => ref.kind !== "commit")
  const groups = commits === null ? null : commitGroups(commits)
  const fewCommits = (commits?.length ?? 0) <= COLLAPSED_ROWS
  const commitCount = commits === null ? undefined : new Set([...commits.map(made => made.commit), ...pinned.map(ref => ref.value)]).size

  return <div className="space-y-4" data-testid="card-links">
    <Section title="Sessions" count={card.sessions.length} actions={<>
      <Button type="button" size="xs" variant="outline" disabled={busy} onClick={() => start(false)}><PlayIcon />{START_SESSION}</Button>
      <Button type="button" size="xs" variant="outline" disabled={busy} onClick={() => start(true)}><GitBranchPlusIcon />{START_IN_NEW_WORKTREE}</Button>
      <LinkSession tree={tree} linked={card.sessions} disabled={busy} link={session => change(() => api.linkSession(card.id, session))} />
    </>}>
      {card.sessions.length === 0 ? <Empty>No linked sessions.</Empty>
        : <ShowMore items={card.sessions} limit={COLLAPSED_ROWS} noun="sessions">
          {link => <Row key={link.session} remove={{ label: `Unlink ${link.title || UNTITLED}`, run: () => change(() => api.unlinkSession(card.id, link.session)), disabled: busy }}>
            <button type="button" className="min-w-0 truncate text-left hover:underline" aria-label={`Open session ${link.title || UNTITLED}`} onClick={() => openSession(link)}>{link.title || UNTITLED}</button>
            <SessionState session={link.session} />
            <span className="shrink-0 text-xs text-muted-foreground">{LINK_HOW[link.how]}</span>
          </Row>}
        </ShowMore>}
    </Section>
    <Section title="Commits" count={commitCount}>
      <p className="text-xs text-muted-foreground">Made in linked sessions</p>
      {groups === null ? <Empty>Loading commits…</Empty> : groups.length === 0 ? <Empty>None yet.</Empty>
        : <ShowMore items={groups} limit={COLLAPSED_ROWS} noun="sessions">
          {group => <SessionCommits key={group.session} group={group} initiallyOpen={fewCommits}
            openSession={() => openSession(group)} openCommit={openCommit} />}
        </ShowMore>}
      <p className="text-xs text-muted-foreground">Pinned</p>
      {pinned.length === 0 ? <Empty>None. Pin one from its commit page.</Empty>
        : <ShowMore items={pinned} limit={COLLAPSED_COMMITS} noun="pinned commits" className={CHIPS}>
          {ref => <CommitChip key={ref.value} commit={ref.value} open={openCommit}
            remove={{ label: `Unpin ${ref.value.slice(0, SHORT_HASH)}`, run: () => change(() => api.removeRef(card.id, ref)), disabled: busy }} />}
        </ShowMore>}
    </Section>
    <Section title="Branches and change requests">
      {others.length > 0 && <ul className="flex flex-wrap gap-1" aria-label="References">
        {others.map(ref => <li key={`${ref.kind}:${ref.value}`} className="inline-flex max-w-full items-center rounded-full border pl-1.5 text-xs">
          <RefLabel reference={ref} open={request => leave(() => openChangeRequest(request))} remote={tree.remote} />
          <Button type="button" variant="ghost" size="icon-xs" aria-label={`Remove ${ref.value}`} disabled={busy} onClick={() => change(() => api.removeRef(card.id, ref))}><XIcon /></Button>
        </li>)}
      </ul>}
      <AddRef disabled={busy} add={ref => change(() => api.addRef(card.id, ref))} />
    </Section>
    {error && <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{error}</p>}
  </div>
}

/** The commits the card's linked sessions made, read again as the board's
 * `clock` or the sessions of `tree`'s node change. */
export function useCardCommits(api: BoardApi, card: string, clock: number, tree: Worktree): CardCommit[] | null {
  const sessions = useSettledSessions(nodeOf(tree))
  const [commits, setCommits] = useState<CardCommit[] | null>(null)
  useEffect(() => {
    let current = true
    api.cardCommits(card).then(found => { if (current) setCommits(found) }, (failure: unknown) => {
      if (current) setCommits([])
      console.debug("Caudra did not read the card's commits", failure)
    })
    return () => { current = false }
  }, [api, card, clock, sessions])
  return commits
}

function Section({ title, count, actions, children }: { title: string; count?: number; actions?: ReactNode; children: ReactNode }) {
  return <section aria-label={title} className="space-y-1.5">
    <div className="flex flex-wrap items-center gap-2">
      <h3 className="flex flex-1 items-baseline gap-1.5 text-sm font-medium">
        {title}
        {count !== undefined && count > 0 && <span className="text-xs font-normal tabular-nums text-muted-foreground" aria-label={`${count} in all`}>{count}</span>}
      </h3>
      {actions}
    </div>
    {children}
  </section>
}

/** The first `limit` of `items`, and a button that shows the rest. */
function ShowMore<T>({ items, limit, noun, className, children }: { items: T[]; limit: number; noun: string; className?: string; children: (item: T) => ReactNode }) {
  const [all, setAll] = useState(false)
  return <>
    <div className={className}>{(all ? items : items.slice(0, limit)).map(children)}</div>
    {items.length > limit && <Button type="button" variant="link" size="xs" className="h-auto px-0 text-muted-foreground pointer-coarse:min-h-11" aria-expanded={all} onClick={() => setAll(!all)}>
      {all ? SHOW_FEWER : showAll(items.length, noun)}
    </Button>}
  </>
}

/** The commits one linked session made, behind a toggle that names it and counts them. */
function SessionCommits({ group, initiallyOpen, openSession, openCommit }: { group: CommitGroup; initiallyOpen: boolean; openSession: () => void; openCommit: (commit: string) => void }) {
  const title = group.title || UNTITLED
  return <Collapsible defaultOpen={initiallyOpen} className="group/commits">
    <div className="flex min-h-8 min-w-0 items-center gap-1 text-sm">
      <CollapsibleTrigger asChild>
        <Button type="button" variant="ghost" size="icon-xs" className="pointer-coarse:size-11" aria-label={`Commits of ${title}`}>
          <ChevronRightIcon className="transition-transform group-data-[state=open]/commits:rotate-90" />
        </Button>
      </CollapsibleTrigger>
      <button type="button" className="min-w-0 truncate text-left hover:underline" aria-label={`Open session ${title}`} onClick={openSession}>{title}</button>
      <span className="flex-1" />
      <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{commitsLabel(group.commits.length)}</span>
    </div>
    <CollapsibleContent className="space-y-1 pb-1 pl-7">
      <ShowMore items={group.commits} limit={COLLAPSED_COMMITS} noun="commits" className={CHIPS}>
        {commit => <CommitChip key={commit} commit={commit} open={openCommit} />}
      </ShowMore>
    </CollapsibleContent>
  </Collapsible>
}

function CommitChip({ commit, open, remove }: { commit: string; open: (commit: string) => void; remove?: { label: string; run: () => void; disabled: boolean } }) {
  return <span className={cn("inline-flex items-center rounded-full border pl-1.5", !remove && "pr-1.5")}>
    <CommitButton commit={commit} open={open} />
    {remove && <Button type="button" variant="ghost" size="icon-xs" aria-label={remove.label} disabled={remove.disabled} onClick={remove.run}><XIcon /></Button>}
  </span>
}

function Empty({ children }: { children: ReactNode }) {
  return <p className="text-sm text-muted-foreground">{children}</p>
}

function Row({ remove, children }: { remove?: { label: string; run: () => void; disabled: boolean }; children: ReactNode }) {
  return <div className="flex min-h-8 min-w-0 items-center gap-2 text-sm">
    {children}
    <span className="flex-1" />
    {remove && <Button type="button" variant="ghost" size="icon-xs" aria-label={remove.label} disabled={remove.disabled} onClick={remove.run}><XIcon /></Button>}
  </div>
}

function CommitButton({ commit, open }: { commit: string; open: (commit: string) => void }) {
  return <button type="button" className="inline-flex shrink-0 items-center gap-1 font-mono text-xs hover:underline" aria-label={`Open commit ${commit.slice(0, SHORT_HASH)}`} onClick={() => open(commit)}>
    <GitCommitHorizontalIcon aria-hidden className="size-3.5" />{commit.slice(0, SHORT_HASH)}
  </button>
}

function SessionState({ session }: { session: string }) {
  const activity = useApp(state => activityOf(state.statuses[session]))
  return activity && <span className="shrink-0 rounded-full bg-muted px-1.5 text-xs" data-testid="session-activity">{ACTIVITY[activity]}</span>
}

/** A branch, or a change request that opens in its tab where the text names
 * one, else on its page when it is a link. */
function RefLabel({ reference, remote, open }: { reference: CardRef; remote: Worktree["remote"]; open: (request: NonNullable<ReturnType<typeof changeRequestRef>>) => void }) {
  if (reference.kind === "branch") return <span className="inline-flex min-w-0 items-center gap-1"><GitBranchIcon aria-hidden className="size-3 shrink-0" /><span className="truncate">{reference.value}</span></span>
  const request = changeRequestRef(reference.value, remote)
  const label = <><GitPullRequestIcon aria-hidden className="size-3 shrink-0" /><span className="truncate">{reference.value}</span></>
  if (request) return <button type="button" className="inline-flex min-w-0 items-center gap-1 hover:underline" onClick={() => open(request)}>{label}</button>
  if (URL.canParse(reference.value)) return <a className="inline-flex min-w-0 items-center gap-1 hover:underline" href={reference.value} target="_blank" rel="noopener noreferrer">{label}</a>
  return <span className="inline-flex min-w-0 items-center gap-1">{label}</span>
}

function AddRef({ disabled, add }: { disabled: boolean; add: (ref: CardRef) => void }) {
  const [kind, setKind] = useState<AddedKind>("branch")
  const [value, setValue] = useState("")
  const submit = () => {
    if (!value.trim()) return
    add({ kind, value: value.trim() })
    setValue("")
  }
  return <div className="flex gap-2">
    <Select value={kind} disabled={disabled} onValueChange={next => setKind(next as AddedKind)}>
      <SelectTrigger aria-label="Reference kind" className="w-40 shrink-0"><SelectValue /></SelectTrigger>
      <SelectContent>{Object.entries(REF_KINDS).map(([id, name]) => <SelectItem key={id} value={id}>{name}</SelectItem>)}</SelectContent>
    </Select>
    <Input aria-label={`Add ${REF_KINDS[kind].toLowerCase()}`} placeholder={kind === "branch" ? "feature/login" : "URL or owner/repo#12"} value={value} disabled={disabled} className="h-8 text-sm"
      onChange={event => setValue(event.target.value)}
      onKeyDown={event => {
        if (event.key !== "Enter" || event.nativeEvent.isComposing) return
        event.preventDefault()
        submit()
      }} />
    <Button type="button" size="sm" variant="outline" disabled={disabled || !value.trim()} onClick={submit}>Add</Button>
  </div>
}

/** Picks a session of any checkout of the worktree's repository to link,
 * newest first, each named with its checkout. */
function LinkSession({ tree, linked, disabled, link }: { tree: Worktree; linked: CardSession[]; disabled: boolean; link: (session: string) => void }) {
  const [open, setOpen] = useState(false)
  const [sessions, setSessions] = useState<CheckoutSession[] | null>(null)
  const project = useApp(state => projectsOf(state, nodeOf(tree))?.find(item => item.worktrees?.some(other => other.id === tree.id)))
  useEffect(() => {
    if (!open) return
    let current = true
    const api = sessionsApi(fetch, localStorage, nodeOf(tree))
    // The main checkout's group lists every checkout's sessions, so it reads last and names only the rest.
    const checkouts = project?.worktrees?.toSorted((a, b) => Number(a.main) - Number(b.main)).map(worktree => ({ checkout: worktreeName(worktree), group: worktree.main ? projectGroup(project) : worktreeGroup(worktree) }))
      ?? [{ checkout: worktreeName(tree), group: worktreeGroup(tree) }]
    void Promise.allSettled(checkouts.map(async ({ checkout, group }) => ({ checkout, sessions: (await api.grouped(group.sessions)).sessions }))).then(read => {
      for (const failed of read) if (failed.status === "rejected") console.debug("Caudra did not list a checkout's sessions to link", failed.reason)
      if (current) setSessions(checkoutSessions(read.flatMap(result => result.status === "fulfilled" ? [result.value] : [])))
    })
    return () => { current = false }
  }, [open, project, tree])
  const items = sessions?.filter(({ session }) => !linked.some(link => link.session === session.id)).map(({ session, checkout }) => ({ id: session.id, label: sessionLabel(session, null), detail: checkout }))
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger asChild><Button type="button" size="xs" variant="outline" disabled={disabled}><LinkIcon />Link session…</Button></PopoverTrigger>
    <PopoverContent align="end" className="w-80" showCloseButton>
      <PopoverHeader><PopoverTitle>Sessions</PopoverTitle></PopoverHeader>
      <PickList popover label="Sessions" items={items ?? null} empty="No other sessions in this repository" pick={session => { setOpen(false); link(session) }} />
    </PopoverContent>
  </Popover>
}
