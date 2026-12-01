import { useState, type MouseEvent, type ReactElement, type ReactNode, type SyntheticEvent } from "react"
import { cn } from "cn"
import {
  CheckIcon, CherryIcon, ChevronsDownUpIcon, CloudDownloadIcon, CloudIcon, CopyIcon, FileClockIcon, FileDiffIcon, FileIcon, GitBranchIcon, GitBranchPlusIcon,
  GitCommitHorizontalIcon, GitCommitVerticalIcon, GitCompareArrowsIcon, GitGraphIcon, HistoryIcon, TagIcon, Trash2Icon, UnlinkIcon,
} from "lucide-react"

import type { CompareSide, WorktreeRef } from "@/center/model"
import { BadgeStack, stackLabel } from "#web/components/badge-stack"
import { FileTypeIcon } from "#web/components/file-icon"
import { Button } from "#web/components/ui/button"
import {
  ContextMenuContent, ContextMenuItem, ContextMenuLabel, ContextMenuSeparator, ContextMenuSub, ContextMenuSubContent, ContextMenuSubTrigger,
} from "#web/components/ui/context-menu"
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubContent,
  DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { useOpenChangeRequest } from "#web/integrations/change-requests/open"
import { copy } from "#web/lib/clipboard"
import { useApp } from "@/store"
import { HEAD, qualifiedRef } from "@/workbench/compare"
import { SHORT_HASH } from "@/workbench/model"
import { COMPARE_TITLES, CompareItems } from "../../compare-selection"
import { onMiddleClick, openIntent, useOpenInTab, type OpenIntent } from "../../open"
import { PinnedFolder } from "../../sticky-band"
import type { RangeFiles } from "@/workbench/schema"
import { OpenOnHostItem } from "../commit-detail"
import { changeTitle, type ChangeRow, type Status } from "../model"
import { Action, Chevron, ChevronSpace, FileName, Indent, ON_HOVER, StatusLetter } from "../parts"
import type { RemoteActions } from "../use-git"
import { NOT_IN_WORKTREE } from "../working-tree"
import { commitMessage, rootAt, type CommitActions, type FileCommands, type RefActions } from "./actions"
import { commitCount, isMerged, labelTitle, refLabels, relativeTime, requestName, requestTitle, type Label, type Ref, type RefStates } from "./format"
import { paint, ROW_HEIGHT, type GraphPath, type RowGraph } from "./lanes"
import type { GraphRequest } from "./requests"
import { OriginChip } from "#web/sessions/origin-chip"
import { markRoom, SessionLines, SessionMarks } from "./session-marks"
import { commitSessions } from "./sessions"
import type { GraphItem } from "./use-graph"

const HOVER_DELAY = 500
const VIEW_COMMIT = "View Commit"
const CLOSE_FILES = "Close Files"
export const COMPARE_WITH_CURRENT = "Compare with Current Branch"
export const COMPARE_WITH = "Compare with…"
export const COMPARE_WITH_HEAD = "Compare with HEAD"
export const COMPARE_WITH_WORKING_TREE = "Compare with Working Tree"
export const OPEN_COMPARISON = "Open Comparison"
const CARD_ACTION = "inline-flex items-center gap-1 rounded px-1 hover:bg-accent"
const DASH = "2 2"
/** The room, in rem, a `Summary` leaves its row's badges: one label, a label and its count, and each change request. */
const ONE_LABEL_ROOM = 2.75
const LABELS_ROOM = 4.5
const REQUEST_ROOM = 2.75
export const GRAPH_ROW = "flex items-center gap-1.5 pr-2 text-[13px] [--graph-halo:var(--background)] hover:bg-accent hover:[--graph-halo:var(--accent)]"
/** `GRAPH_ROW`'s `gap-1.5`, in pixels. */
const GRAPH_ROW_GAP = 6
/** How far an expanded commit's files start past its lanes, in pixels. */
export const FILE_INDENT = 12
const TREE_ROW = cn(GRAPH_ROW, "h-[22px] cursor-default outline-none focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring")
/** The selected commit's tint, as `--row-bg`, in the graph tab and in the panel's graph. */
export const SELECTED = "[--row-bg:color-mix(in_oklab,var(--graph-current)_20%,var(--background))]"
const CURRENT_ROW = cn(SELECTED, "bg-(--row-bg) [--graph-halo:var(--row-bg)]")

export type LaneLines = { width: number; paths: GraphPath[] }

export function Lanes({ width, paths, cx, circles }: { width: number; paths: GraphPath[]; cx?: number; circles?: RowGraph["circles"] }) {
  return <svg aria-hidden width={width} height={ROW_HEIGHT} className="shrink-0">
    {paths.map((path, index) => <path key={index} d={path.d} fill="none" stroke={paint(path.color)} strokeWidth={1} strokeLinecap="round" strokeDasharray={path.dashed ? DASH : undefined} />)}
    {cx !== undefined && circles?.map((circle, index) => <circle key={index} cx={cx} cy={ROW_HEIGHT / 2} r={circle.r} fill={paint(circle.fill)}
      stroke={circle.stroke && paint(circle.stroke)} strokeWidth={circle.strokeWidth} strokeDasharray={circle.dashed ? "4 2" : undefined} />)}
  </svg>
}

const REF_ICON = { head: GitBranchIcon, branch: GitBranchIcon, remote: CloudIcon, tag: TagIcon }

export function Badge({ reference, color, className, title, muted, children }: { reference: Ref; color: string; className?: string; title?: string; muted?: boolean; children?: ReactNode }) {
  const Icon = REF_ICON[reference.kind]
  const head = reference.kind === "head"
  return <span className={cn("flex h-4 min-w-0 shrink items-center gap-0.5 rounded-full border px-1.5 text-[11px] leading-none", head && "font-semibold", muted && "opacity-60", className)}
    style={head ? { backgroundColor: color, borderColor: color, color: "var(--background)" } : { borderColor: color }} title={title ?? reference.name}>
    <Icon className="size-3 shrink-0" style={head ? undefined : { color }} /><span className="truncate">{reference.name}</span>{children}
  </span>
}

/** A label's badge, marked with a cloud when its upstream shares its commit,
 * with its commits ahead of and behind its upstream otherwise, and with how
 * it stands against the default branch. */
export function LabelBadge({ label, color, defaultBranch, className }: { label: Label; color: string; defaultBranch: string | null; className?: string }) {
  const { ref, twin, upstream, base } = label
  const merged = isMerged(label)
  return <Badge reference={ref} color={color} className={className} title={labelTitle(label, defaultBranch)} muted={merged}>
    {twin && <CloudIcon aria-label={twin.name} className="size-3 shrink-0" />}
    {!!upstream?.ahead && <span className="shrink-0 tabular-nums">↑{commitCount(upstream.ahead)}</span>}
    {!!upstream?.behind && <span className="shrink-0 tabular-nums">↓{commitCount(upstream.behind)}</span>}
    {merged && <CheckIcon aria-label="Merged" className="size-3 shrink-0" />}
    {base?.state === "orphaned" && <UnlinkIcon aria-label="No common history" className="size-3 shrink-0" />}
  </Badge>
}

/** A commit's message, which leaves its ref badges, change requests and session marks only the room they need at their narrowest. */
export function Summary({ labels, requests = 0, markRoom = 0, className, children }: { labels: readonly Label[]; requests?: number; markRoom?: number; className?: string; children: ReactNode }) {
  const room = (labels.length === 0 ? 0 : labels.length > 1 ? LABELS_ROOM : ONE_LABEL_ROOM) + requests * REQUEST_ROOM + markRoom
  return <span className={cn("min-w-0 shrink-0 truncate", className)} style={{ maxWidth: `calc(100% - ${room}rem)` }}>{children}</span>
}

/** A blank pill in `color`, which stands for a ref behind a stack's front badge. */
export function PillLayer({ color }: { color: string }) {
  return <span className="h-4 w-full rounded-full border bg-(--stack-surface)" style={{ borderColor: color }} />
}

/** The open change requests whose head is a commit, each opening its tab. */
export function RequestPills({ requests = [] }: { requests?: readonly GraphRequest[] }) {
  const open = useOpenChangeRequest()
  const stop = (event: SyntheticEvent) => event.stopPropagation()
  return requests.map(found => {
    const { repo, request } = found
    const name = requestName(found)
    return <button key={`${repo.host}/${repo.repo}${name}`} type="button" title={requestTitle(found)} aria-label={`Open ${name}`}
      className="h-4 shrink-0 rounded-full border px-1.5 text-[11px] leading-[14px] tabular-nums hover:bg-accent" onDoubleClick={stop}
      onClick={event => { stop(event); open({ host: repo.host, repo: repo.repo, number: request.number }) }}>{name}</button>
  })
}

const EVERY_REF = "every"
/** How wide a lone label or a stack's front one grows. A fanned stack shows each label in full. */
export const FRONT_WIDTH = "max-w-40"
export const REFS_NOUN = "refs"

/** A commit's labels, which narrow before the `Summary` beside them does:
 * one as its badge, more as a stack that fans out into each. With `actions`,
 * a click on a fanned badge opens its menu, and a right-click on the stack
 * the menu of every label. A menu mounts only once first asked for, so
 * scrolling a graph past labelled rows costs no Radix menus. */
export function RefBadges({ labels, color, defaultBranch, actions, onMenu }: { labels: readonly Label[]; color: string; defaultBranch: string | null; actions?: CommitActions; onMenu?: () => void }) {
  const [menu, setMenu] = useState(false)
  const [armed, setArmed] = useState(false)
  const [target, setTarget] = useState<Label | typeof EVERY_REF>(EVERY_REF)
  const [first, ...rest] = labels
  if (!first) return null
  const show = (shown: Label | typeof EVERY_REF) => (event: MouseEvent) => { event.preventDefault(); event.stopPropagation(); onMenu?.(); setArmed(true); setTarget(shown); setMenu(true) }
  const single = target !== EVERY_REF ? target : rest.length === 0 ? first : null
  const badge = (label: Label, className?: string) => <LabelBadge label={label} color={color} defaultBranch={defaultBranch} className={className} />
  const badges = <span className={cn("flex shrink items-center", rest.length > 0 ? "min-w-16" : "min-w-9")} onContextMenu={actions && show(EVERY_REF)}>
    {rest.length === 0 ? badge(first, FRONT_WIDTH)
      : <BadgeStack label={stackLabel(labels.map(label => label.ref.name), REFS_NOUN)} shape="pill" front={badge(first, FRONT_WIDTH)} back={rest.map(() => <PillLayer color={color} />)} more={rest.length}>
        {close => labels.map(label => actions
          ? <button key={refKey(label.ref)} type="button" aria-haspopup="menu" className="flex min-w-0 rounded-full hover:bg-accent focus-visible:outline-1 focus-visible:outline-ring"
            onClick={event => { close(); show(label)(event) }} onContextMenu={event => { close(); show(label)(event) }}>{badge(label)}</button>
          : <span key={refKey(label.ref)} className="flex min-w-0">{badge(label)}</span>)}
      </BadgeStack>}
  </span>
  if (!actions || !armed) return badges
  const stop = (event: SyntheticEvent) => event.stopPropagation()
  return <DropdownMenu open={menu} onOpenChange={setMenu}>
    <DropdownMenuTrigger asChild onPointerDown={event => event.preventDefault()}>{badges}</DropdownMenuTrigger>
    <DropdownMenuContent align="start" className="w-56" onClick={stop} onKeyDown={stop} onContextMenu={stop}>
      {single
        ? <LabelItems label={single} actions={actions} heading />
        : labels.map(label => {
          const Icon = REF_ICON[label.ref.kind]
          return <DropdownMenuSub key={refKey(label.ref)}>
            <DropdownMenuSubTrigger><Icon /><span className="truncate">{label.ref.name}</span></DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="w-52"><LabelItems label={label} actions={actions} /></DropdownMenuSubContent>
          </DropdownMenuSub>
        })}
    </DropdownMenuContent>
  </DropdownMenu>
}

const refKey = (ref: Ref) => `${ref.kind}:${ref.name}`

/** A label's ref and its commands, then its upstream twin's, each headed
 * with its name where the menu does not already name it. */
function LabelItems({ label: { ref, twin }, actions, heading }: { label: Label; actions: CommitActions; heading?: boolean }) {
  return <>
    {(heading || twin) && <DropdownMenuLabel className="truncate">{ref.name}</DropdownMenuLabel>}
    <RefItems reference={ref} actions={actions.ref(ref)} worktree={actions.worktree} current={actions.current} />
    {twin && <>
      <DropdownMenuSeparator />
      <DropdownMenuLabel className="truncate">{twin.name}</DropdownMenuLabel>
      <RefItems reference={twin} actions={actions.ref(twin)} worktree={actions.worktree} current={actions.current} />
    </>}
  </>
}

const DELETE_LABEL = { head: "Delete Branch…", branch: "Delete Branch…", remote: "Delete Remote Branch…", tag: "Delete Tag…" }

/** A ref's commands. Compare with Current Branch reads the ref against the
 * checked-out branch, and Compare with… against a revision picked for the base. */
function RefItems({ reference, actions, worktree, current }: { reference: Ref; actions: RefActions; worktree: WorktreeRef; current: string | null }) {
  const { checkout, remove, fetch } = actions
  const open = useOpenInTab()
  const askRevision = useApp(state => state.setComparingRevision)
  const full = qualifiedRef(reference.kind === "head" ? "branch" : reference.kind, reference.name)
  const target = rootAt(worktree, full, reference.name)
  return <>
    <DropdownMenuItem onSelect={actions.copyName}><CopyIcon />Copy Name</DropdownMenuItem>
    <DropdownMenuItem disabled={!checkout} onSelect={() => checkout?.()}><GitBranchIcon />{reference.kind === "tag" ? "Checkout (Detached)…" : "Checkout"}</DropdownMenuItem>
    <DropdownMenuItem onSelect={actions.branchFrom}><GitBranchPlusIcon />Create Branch From…</DropdownMenuItem>
    {fetch && <DropdownMenuItem onSelect={fetch.run}><CloudDownloadIcon />Fetch {fetch.remote}</DropdownMenuItem>}
    <DropdownMenuSeparator />
    <DropdownMenuItem disabled={reference.kind === "head"} onSelect={() => open.compare(worktree, { rev: current === null ? HEAD : qualifiedRef("branch", current) }, { rev: full })}><GitCompareArrowsIcon />{COMPARE_WITH_CURRENT}</DropdownMenuItem>
    <DropdownMenuItem onSelect={() => askRevision(target)}><HistoryIcon />{COMPARE_WITH}</DropdownMenuItem>
    <CompareItems target={target} kind="dropdown" labels={COMPARE_TITLES} />
    <DropdownMenuSeparator />
    <DropdownMenuItem variant="destructive" disabled={!remove} onSelect={() => remove?.()}><Trash2Icon />{DELETE_LABEL[reference.kind]}</DropdownMenuItem>
  </>
}

type CommitRowProps = {
  item: GraphItem
  graph: RowGraph
  label?: string
  expanded?: boolean
  /** Whether the shown tab holds this commit. */
  current?: boolean
  toggle?: () => void
  detail?: RangeFiles
  loadDetail: () => void
  actions?: CommitActions
  states: RefStates
  /** Whether this row's hover card is the graph's one open card. */
  card?: boolean
  setCard?: (open: boolean) => void
  /** The commit's board cards, as a line of its hover card. */
  cards?: ReactNode
  /** Opens the incoming or outgoing changes in a compare tab. */
  compare?: (() => void) | null
}

/** A commit, or the incoming or outgoing changes, on the graph. A commit
 * shows its details on hover and its commands on right-click, and opens in
 * a commit tab on a double-click. */
export function CommitRow({ item: { row, commit, origin }, graph, label, expanded, current, toggle, detail, loadDetail, actions, states, card, setCard, cards, compare }: CommitRowProps) {
  const color = paint(row.color)
  const labels = commit ? refLabels(commit.refs, states, states.requests.merged.get(commit.id)) : []
  const requests = commit ? states.requests.open.get(commit.id) : undefined
  const working = commit ? commitSessions(commit.refs, states.sessions) : []
  const summary = commit?.summary ?? label
  const view = actions && ((intent?: OpenIntent) => { setCard?.(false); actions.view(intent) })
  const line = <div role="treeitem" aria-level={1} aria-expanded={expanded} aria-current={current || undefined} aria-label={summary} tabIndex={toggle ? 0 : -1} data-commit={commit?.id} data-dense
    className={cn(TREE_ROW, current ? CURRENT_ROW : expanded && "bg-accent/60")}
    onClick={toggle} onDoubleClick={event => view?.(openIntent(event, true))} onAuxClick={view && onMiddleClick(view)} onKeyDown={event => { if (toggle && (event.key === "Enter" || event.key === " ")) { event.preventDefault(); toggle() } }}>
    <Lanes {...graph} />
    {commit ? <span className="flex min-w-0 flex-1 items-center gap-1.5">
      <Summary labels={labels} requests={requests?.length} markRoom={markRoom(working, !!origin)}>{summary}</Summary>
      <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{commit.author}</span>
      <RefBadges labels={labels} color={color} defaultBranch={states.defaultBranch} actions={actions} onMenu={() => setCard?.(false)} />
      <RequestPills requests={requests} />
      <OriginChip origin={origin} />
      <SessionMarks sessions={working} />
    </span> : <span className="min-w-0 flex-1 truncate text-muted-foreground italic">{summary}</span>}
  </div>
  if (!commit) return compare ? <RangeMenu compare={compare}>{line}</RangeMenu> : line
  if (!actions) return line
  return <HoverCard open={card} openDelay={HOVER_DELAY} closeDelay={0} onOpenChange={open => { if (open) loadDetail(); setCard?.(open) }}>
    <LazyContextMenu content={<ContextMenuContent className="w-52"><CommitMenuItems id={commit.id} actions={actions} /></ContextMenuContent>}>
      <HoverCardTrigger asChild>{line}</HoverCardTrigger>
    </LazyContextMenu>
    <HoverCardContent side="right" align="start" className="w-80 space-y-2 text-xs data-closed:animate-none">
      <p className="font-medium break-words whitespace-pre-wrap">{commitMessage(commit)}</p>
      <p className="text-muted-foreground"><span className="text-foreground">{commit.author}</span> &lt;{commit.email}&gt;</p>
      {origin && <p className="flex items-center gap-1 text-muted-foreground">Made in <OriginChip origin={origin} labelled /></p>}
      <p className="text-muted-foreground">{relativeTime(commit.committed)} ({new Date(commit.committed * 1000).toLocaleString()})</p>
      {labels.length > 0 && <div className="flex flex-wrap gap-1">{labels.map(label => <LabelBadge key={refKey(label.ref)} label={label} color={color} defaultBranch={states.defaultBranch} />)}</div>}
      <SessionLines sessions={working} />
      {cards}
      <p className="flex flex-wrap items-center gap-2">
        <button className="rounded hover:underline" title={VIEW_COMMIT} onClick={() => view?.()}><code>{commit.id.slice(0, SHORT_HASH)}</code></button>
        <button className={CARD_ACTION} onClick={actions.copyId}><CopyIcon className="size-3" />Copy</button>
        <button className={CARD_ACTION} onClick={() => view?.()}><GitCommitHorizontalIcon className="size-3" />{VIEW_COMMIT}</button>
        {detail && <span className="ml-auto text-muted-foreground">{detail.files.length} {detail.files.length === 1 ? "file" : "files"}, <span className="text-(--git-added)">+{sum(detail, "additions")}</span> <span className="text-destructive">−{sum(detail, "deletions")}</span></span>}
      </p>
    </HoverCardContent>
  </HoverCard>
}

/** Where a shallow clone's history ends, with the commands that fetch more of it. */
export function ShallowNotice({ actions, busy }: { actions: RemoteActions; busy: boolean }) {
  return <div role="note" className="flex flex-wrap items-center gap-x-2 gap-y-1 px-3 py-1.5 text-xs text-muted-foreground">
    <span>History is shallow: older commits were not cloned</span>
    <span className="flex gap-1">
      <Button variant="outline" size="xs" disabled={busy} onClick={() => { void actions.fetchMore() }}>Fetch More</Button>
      <Button variant="outline" size="xs" disabled={busy} onClick={() => { void actions.fetchAll() }}>Fetch All</Button>
    </span>
  </div>
}

/** The commit menu, headed with the commit's short hash. Compare with HEAD
 * and Compare with Working Tree show what changed since the commit. */
export function CommitMenuItems({ id, actions }: { id: string; actions: CommitActions }) {
  const open = useOpenInTab()
  const since = (head: CompareSide) => open.compare(actions.worktree, { rev: id }, head, { direct: true })
  return <>
    <ContextMenuLabel className="font-mono text-xs text-muted-foreground">{id.slice(0, SHORT_HASH)}</ContextMenuLabel>
    <ContextMenuItem onSelect={() => actions.view()}><FileDiffIcon />Open Changes</ContextMenuItem>
    {actions.showInGraph && <ContextMenuItem onSelect={actions.showInGraph}><GitGraphIcon />Show in Graph</ContextMenuItem>}
    <OpenOnHostItem client={actions.client} id={id} />
    <ContextMenuSeparator />
    <ContextMenuItem onSelect={actions.copyId}><CopyIcon />Copy Commit ID</ContextMenuItem>
    <ContextMenuItem onSelect={actions.copyMessage}><CopyIcon />Copy Message</ContextMenuItem>
    {actions.tags.length > 1
      ? <ContextMenuSub>
        <ContextMenuSubTrigger><TagIcon />Copy Tag</ContextMenuSubTrigger>
        <ContextMenuSubContent className="max-w-80">{actions.tags.map(tag => <ContextMenuItem key={tag} onSelect={() => copy(tag, "Tag")}><span className="truncate">{tag}</span></ContextMenuItem>)}</ContextMenuSubContent>
      </ContextMenuSub>
      : <ContextMenuItem disabled={!actions.tags.length} onSelect={() => copy(actions.tags[0]!, "Tag")}><TagIcon />Copy Tag</ContextMenuItem>}
    <ContextMenuSeparator />
    <ContextMenuItem onSelect={actions.checkout}><GitCommitVerticalIcon />Checkout (Detached)…</ContextMenuItem>
    <ContextMenuItem onSelect={actions.branch}><GitBranchPlusIcon />Create Branch…</ContextMenuItem>
    <ContextMenuItem onSelect={actions.tag}><TagIcon />Create Tag…</ContextMenuItem>
    <ContextMenuItem onSelect={actions.cherryPick}><CherryIcon />Cherry Pick…</ContextMenuItem>
    <ContextMenuSeparator />
    <ContextMenuItem onSelect={() => since({ rev: HEAD })}><GitCompareArrowsIcon />{COMPARE_WITH_HEAD}</ContextMenuItem>
    <ContextMenuItem onSelect={() => since({})}><GitCompareArrowsIcon />{COMPARE_WITH_WORKING_TREE}</ContextMenuItem>
    <CompareItems target={rootAt(actions.worktree, id, id.slice(0, SHORT_HASH))} kind="context" labels={COMPARE_TITLES} />
  </>
}

/** The incoming or outgoing changes, whose menu opens them in a compare tab. */
export function RangeMenu({ compare, children }: { compare: () => void; children: ReactElement }) {
  return <LazyContextMenu content={<ContextMenuContent className="w-52">
    <ContextMenuItem onSelect={compare}><GitCompareArrowsIcon />{OPEN_COMPARISON}</ContextMenuItem>
  </ContextMenuContent>}>{children}</LazyContextMenu>
}

export function sum(detail: RangeFiles, key: "additions" | "deletions"): number {
  return detail.files.reduce((total, file) => total + (file.stats?.[key] ?? 0), 0)
}

/** What a capped list's line counts cover. */
export const SHOWN_ONLY = "Lines changed in the files shown"

export function filesChanged({ files, truncated, total }: RangeFiles): string {
  if (truncated) return `${files.length.toLocaleString()} of ${total.toLocaleString()} files changed`
  return files.length === 1 ? "1 file changed" : `${files.length.toLocaleString()} files changed`
}

export function shownNote({ files }: RangeFiles): string {
  return `Showing the first ${files.length.toLocaleString()} files`
}

/** How many files `detail` changed and their added and removed lines. */
export function ChangedCounts({ detail }: { detail: RangeFiles }) {
  const title = detail.truncated ? SHOWN_ONLY : undefined
  return <>
    <span className="font-semibold">{filesChanged(detail)}</span>
    <span className="text-(--git-added)" title={title}>+{sum(detail, "additions")}</span>
    <span className="text-destructive" title={title}>−{sum(detail, "deletions")}</span>
  </>
}

/** Opens a commit's file as it is now, shown on hover, unless the working tree lacks it. */
export function OpenFileAction({ path, commands }: { path: string; commands: FileCommands }) {
  return <span className={ON_HOVER} onClick={event => event.stopPropagation()} onDoubleClick={event => event.stopPropagation()} onKeyDown={event => event.stopPropagation()}>
    <Action label={`Open File ${path}`} reason={commands.present(path) ? null : NOT_IN_WORKTREE} onClick={event => commands.openFile(path, openIntent(event, false))}><FileIcon /></Action>
  </span>
}

/** A commit's file, whose change opens on click and whose commands open on right-click. */
export function CommitFileMenu({ file, commands, children }: { file: { path: string; from?: string; status: Status }; commands: FileCommands; children: ReactElement }) {
  return <LazyContextMenu content={<ContextMenuContent className="w-52">
    <ContextMenuItem onSelect={() => commands.openChanges(file, { keep: true })}><FileDiffIcon />Open Changes</ContextMenuItem>
    <ContextMenuItem disabled={!commands.present(file.path)} onSelect={() => commands.openFile(file.path)}><FileIcon />Open File</ContextMenuItem>
    <ContextMenuItem disabled={file.status === "D"} onSelect={() => commands.openAt(file.path)}><FileClockIcon />Open File at {commands.revision.slice(0, SHORT_HASH)}</ContextMenuItem>
    <ContextMenuSeparator />
    <ContextMenuItem onSelect={() => copy(file.path, "Path")}><CopyIcon />Copy Path</ContextMenuItem>
    {file.status !== "D" && <>
      <ContextMenuSeparator />
      <CompareItems target={commands.compareAt(file.path)} kind="context" labels={COMPARE_TITLES} />
    </>}
  </ContextMenuContent>}>{children}</LazyContextMenu>
}

/** A file of an expanded commit, indented past the commit's lanes, which run beside it. */
export function CommitFileRow({ row, lanes, tree, commands }: { row: Extract<ChangeRow, { kind: "file" }>; lanes: LaneLines; tree: boolean; commands: FileCommands }) {
  const open = (intent: OpenIntent) => commands.openChanges(row, intent)
  return <CommitFileMenu file={row} commands={commands}>
    <div role="treeitem" aria-level={row.depth + 2} tabIndex={0} aria-label={`${row.path}, ${row.status}`} title={changeTitle(row)} className={cn(TREE_ROW, "group/row")} data-dense
      onClick={event => open(openIntent(event, false))} onDoubleClick={event => open(openIntent(event, true))} onAuxClick={onMiddleClick(open)}
      onKeyDown={event => { if (event.key === "Enter") open(openIntent(event, true)) }}>
      <Lanes {...lanes} />
      <Indent depth={row.depth} start={FILE_INDENT} gap={GRAPH_ROW_GAP} />
      {tree && <ChevronSpace />}
      <FileTypeIcon path={row.path} />
      <FileName row={row} />
      <span className="flex-1" />
      <OpenFileAction path={row.path} commands={commands} />
      <StatusLetter status={row.status} />
    </div>
  </CommitFileMenu>
}

/** An expanded commit pinned over the graph while its files scroll under it: a press scrolls back
 * to it, and its button closes its files. */
export function PinnedCommit({ item: { commit }, graph, label, current, onReveal, onFold }: { item: GraphItem; graph: RowGraph; label: string; current: boolean; onReveal: () => void; onFold: () => void }) {
  const summary = commit?.summary ?? label
  return <div data-sticky-row data-sticky-path={commit?.id ?? label} title={summary} className={cn(TREE_ROW, current ? CURRENT_ROW : "bg-accent/60")} onClick={onReveal}>
    <Lanes {...graph} />
    <span className={cn("min-w-0 flex-1 truncate", !commit && "text-muted-foreground italic")}>{summary}</span>
    {commit && <span className="min-w-0 truncate text-xs text-muted-foreground">{commit.author}</span>}
    <Action label={CLOSE_FILES} tabIndex={-1} onClick={event => { event.stopPropagation(); onFold() }}><ChevronsDownUpIcon /></Action>
  </div>
}

/** A folder of an expanded commit's files pinned over the graph, beside the commit's lanes. */
export function PinnedCommitFolder({ row, lanes, onReveal, onFold }: { row: Extract<ChangeRow, { kind: "folder" }>; lanes: LaneLines; onReveal: () => void; onFold: () => void }) {
  return <PinnedFolder path={row.path} label={row.name} depth={row.depth} start={FILE_INDENT} indentGap={GRAPH_ROW_GAP} gap={GRAPH_ROW_GAP}
    lead={<Lanes {...lanes} />} className={TREE_ROW} onReveal={onReveal} onFold={onFold} />
}

/** A folder of an expanded commit's files, which folds them away. */
export function CommitFolderRow({ row, lanes, toggle }: { row: Extract<ChangeRow, { kind: "folder" }>; lanes: LaneLines; toggle: () => void }) {
  return <div role="treeitem" aria-level={row.depth + 2} aria-expanded={row.open} tabIndex={0} aria-label={row.path} title={row.path} className={TREE_ROW}
    onClick={toggle} onKeyDown={event => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); toggle() } }}>
    <Lanes {...lanes} />
    <Indent depth={row.depth} start={FILE_INDENT} gap={GRAPH_ROW_GAP} />
    <Chevron open={row.open} />
    <FileTypeIcon path={row.path} folder open={row.open} />
    <span className="min-w-0 flex-1 truncate">{row.name}</span>
  </div>
}
