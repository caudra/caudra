import { useEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react"
import type { VirtualItem } from "@tanstack/react-virtual"
import { cn } from "cn"
import { CopyIcon, FileDiffIcon, FileIcon, FolderGit2Icon, FolderOpenIcon, GitMergeIcon, MinusIcon, PlusIcon, Undo2Icon } from "lucide-react"

import type { WorktreeRef } from "@/center/model"
import { FileTypeIcon } from "#web/components/file-icon"
import { Badge } from "#web/components/ui/badge"
import { ContextMenuContent, ContextMenuItem, ContextMenuSeparator } from "#web/components/ui/context-menu"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { OPEN_IN_MERGE_EDITOR, useOpenInTab } from "../open"
import type { GitStatus } from "@/workbench/schema"
import { copy } from "#web/lib/clipboard"
import { PinnedFolder, StickyBand, useStickyRows } from "../sticky-band"
import { useVirtualRows } from "../virtual-rows"
import { changeLines, changeTitle, GROUPS, lineDepth, linePaths, parentLine, STATUS_NAMES, toggled, type ChangeLine, type GroupKey } from "./model"
import { Action, Chevron, ChevronSpace, FileName, Indent, ON_HOVER, ROW, StatusLetter, TREE_START, treeMove, useRowHeight } from "./parts"

const OVERSCAN = 8
const LINE = "absolute left-0 w-full"
const DISCARD_KEYS = new Set(["Delete", "Backspace"])
export const NESTED_REPOSITORY = "Nested repository"

type GroupLine = Extract<ChangeLine, { kind: "group" }>
type ChangeItemLine = Extract<ChangeLine, { kind: "change" }>

type ChangeListProps = {
  status: GitStatus | null
  tree: boolean
  busy: boolean
  worktree: WorktreeRef
  /** Stages `paths`, or unstages them from Staged Changes. */
  stage: (group: GroupKey, paths: string[]) => void
  /** Asks to discard `paths`, which the confirmation calls `name`. */
  discard: (paths: string[], name: string) => void
  /** What scrolls above the rows. */
  head: ReactNode
}

/** Merge Changes, Staged Changes and Changes as one virtualized list with a
 * single tab stop. Arrows, Home and End move; Left and Right fold; Enter opens
 * the diff, or a conflict's merge editor, and Alt+Enter the file; Space stages or unstages; Delete discards. */
export function ChangeList({ status, tree, busy, worktree, stage, discard, head }: ChangeListProps) {
  const openInTab = useOpenInTab()
  const rowHeight = useRowHeight()
  const [collapsed, setCollapsed] = useState<ReadonlySet<GroupKey>>(new Set())
  const [closed, setClosed] = useState<Partial<Record<GroupKey, ReadonlySet<string>>>>({})
  const lines = useMemo(() => status ? changeLines(status, tree, collapsed, closed) : [], [status, tree, collapsed, closed])
  const scroll = useRef<HTMLDivElement>(null)
  const top = useRef<HTMLDivElement>(null)
  const [margin, setMargin] = useState(0)
  useEffect(() => {
    const element = top.current!
    const observer = new ResizeObserver(() => setMargin(element.offsetHeight))
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  const keys = useMemo(() => lines.map(line => line.key), [lines])
  const depths = useMemo(() => lines.map(lineDepth), [lines])
  const { virtualizer, shown: items, height } = useVirtualRows(scroll, keys, rowHeight, OVERSCAN, margin)
  useEffect(() => virtualizer.measure(), [virtualizer, rowHeight])
  const sticky = useStickyRows({ scroll, depths, rowHeight, margin })
  const [active, setActive] = useState<string | null>(null)
  const activeIndex = Math.max(0, lines.findIndex(line => line.key === active))
  const activeShown = items.some(item => item.index === activeIndex)
  const refocus = useRef<string[] | null>(null)

  const focusRow = (index: number) => {
    const target = Math.max(0, Math.min(lines.length - 1, index))
    if (!lines[target]) return
    setActive(lines[target].key)
    sticky.reveal(target)
    requestAnimationFrame(() => scroll.current?.querySelector<HTMLElement>(`[data-row="${target}"]`)?.focus())
  }
  useEffect(() => {
    const keys = refocus.current
    if (!keys || document.activeElement !== document.body) return
    refocus.current = null
    const key = keys.find(key => lines.some(line => line.key === key))
    focusRow(lines.findIndex(line => line.key === key))
  })

  const toggle = (line: ChangeLine) => {
    if (line.kind === "group") setCollapsed(previous => toggled(previous, line.group))
    else setClosed(previous => ({ ...previous, [line.group]: toggled(previous[line.group] ?? new Set(), line.row.path) }))
  }
  const openDiff = (line: ChangeItemLine, keep = false) => {
    if (line.row.kind === "file") openInTab.diff(worktree, line.row.path, line.group === "staged" ? "staged" : "working", { keep, from: line.row.from })
  }
  const openMerge = (line: ChangeItemLine) => openInTab.merge(worktree, line.row.path)
  /** A Merge Changes row opens in the merge editor, any other in its diff. */
  const openRow = (line: ChangeItemLine, keep = false) => {
    if (repository(line)) reveal(line)
    else if (line.group === "conflicts" && line.row.kind === "file") openMerge(line)
    else openDiff(line, keep)
  }
  /** A nested repository has no file to open, so only its folder is selected. */
  const reveal = (line: ChangeItemLine) => repository(line) ? openInTab.revealFolder(worktree, line.row.path) : openInTab.reveal(worktree, line.row.path)
  const stageLine = (line: ChangeLine) => stage(line.group, linePaths(line))
  const discardLine = (line: ChangeLine) => discard(linePaths(line), line.kind === "change" ? line.row.path : line.entries.length === 1 ? line.entries[0]!.path : `${line.entries.length} files`)
  const keepFocus = (index: number) => { refocus.current = [lines[index]!.key, lines[index + 1]?.key, lines[index - 1]?.key].filter(key => key !== undefined) }

  const onKeyDown = (event: KeyboardEvent, index: number) => {
    const line = lines[index]!
    const expanded = line.kind === "group" ? line.open : line.row.kind === "folder" ? line.row.open : undefined
    const file = line.kind === "change" && line.row.kind === "file" ? line : null
    const deleted = file?.row.kind === "file" && file.row.status === "D"
    const move = treeMove(event.key, index, lines.length)
    const ready = !busy && linePaths(line).length > 0
    let action: (() => void) | null = null
    if (move !== null) action = () => focusRow(move)
    else if (event.key === "ArrowRight" && expanded !== undefined) action = () => { if (expanded) focusRow(index + 1); else toggle(line) }
    else if (event.key === "ArrowLeft") action = () => { const parent = parentLine(lines, index); if (expanded) toggle(line); else if (parent >= 0) focusRow(parent) }
    else if (event.key === "Enter" && file) action = () => { if (!event.altKey) openRow(file); else if (!deleted) reveal(file) }
    else if (event.key === " ") action = () => { if (ready) { keepFocus(index); stageLine(line) } }
    else if (DISCARD_KEYS.has(event.key) && line.group === "unstaged") action = () => { if (ready) { keepFocus(index); discardLine(line) } }
    if (!action) return
    event.preventDefault()
    action()
  }

  const sections: { group: GroupKey; items: VirtualItem[] }[] = []
  for (const item of items) {
    const { group } = lines[item.index]!
    const last = sections.at(-1)
    if (last?.group === group) last.items.push(item)
    else sections.push({ group, items: [item] })
  }

  return <div ref={scroll} className="min-h-0 flex-1 overflow-auto overscroll-contain" data-testid="workbench-changes">
    <div ref={top}>{head}</div>
    <StickyBand placement={sticky.placement} rowHeight={rowHeight}>
      {(index, slot) => {
        const line = lines[index]!
        const revealLine = () => { sticky.pin(index, slot); focusRow(index) }
        const fold = () => { toggle(line); revealLine() }
        return line.kind === "group"
          ? <PinnedFolder path={line.label} label={line.label} depth={0} start={0} gap={2} icon={null} className="text-xs font-semibold"
            trailing={<CountBadge count={line.entries.length} />} onReveal={revealLine} onFold={fold} />
          : <PinnedFolder path={line.row.path} label={line.row.name} depth={line.row.depth} start={TREE_START} onReveal={revealLine} onFold={fold}
            menu={<ChangeMenu line={line} busy={busy} stage={() => stageLine(line)} discard={() => discardLine(line)} openChanges={() => openDiff(line, true)} openMerge={() => openMerge(line)} openFile={() => reveal(line)} />} />
      }}
    </StickyBand>
    <div className="relative" style={{ height }} tabIndex={activeShown || lines.length === 0 ? undefined : 0}
      onFocus={event => { if (event.target === event.currentTarget) focusRow(activeIndex) }}>
      {sections.map(({ group, items }) => {
        const start = items[0]!.start
        return <section key={group} aria-label={GROUPS.find(({ key }) => key === group)!.label} className={LINE} style={{ top: start - margin, height: items.at(-1)!.end - start }}>
          {items.map(item => {
            const line = lines[item.index]!
            const row = {
              index: item.index, style: { top: item.start - start, height: rowHeight }, tabbable: item.index === activeIndex, busy,
              onKeyDown: (event: KeyboardEvent) => onKeyDown(event, item.index), onFocus: () => setActive(line.key),
              toggle: () => toggle(line), stage: () => stageLine(line), discard: () => discardLine(line),
            }
            return line.kind === "group"
              ? <GroupHeader key={line.key} line={line} {...row} />
              : <ChangeItem key={line.key} line={line} tree={tree} {...row} open={(keep?: boolean) => openRow(line, keep)} openChanges={() => openDiff(line, true)} openMerge={() => openMerge(line)} openFile={() => reveal(line)} />
          })}
        </section>
      })}
    </div>
  </div>
}

type RowProps = {
  index: number
  style: CSSProperties
  tabbable: boolean
  busy: boolean
  onKeyDown: (event: KeyboardEvent) => void
  onFocus: () => void
  toggle: () => void
  stage: () => void
  discard: () => void
}

function GroupHeader({ line, index, style, tabbable, busy, onKeyDown, onFocus, toggle, stage, discard }: RowProps & { line: GroupLine }) {
  const { group, label, entries, open } = line
  return <div className={cn(ROW, LINE)} style={style}>
    <button data-row={index} tabIndex={tabbable ? 0 : -1} aria-expanded={open} className="flex h-full min-w-0 flex-1 items-center gap-0.5 text-left text-xs font-semibold"
      onClick={toggle} onKeyDown={onKeyDown} onFocus={onFocus}>
      <Chevron open={open} /><span className="truncate">{label}</span>
    </button>
    <span className={ON_HOVER}>
      {group === "unstaged" && <Action label="Discard All Changes" tabIndex={-1} disabled={busy || line.paths.length === 0} onClick={discard}><Undo2Icon /></Action>}
      {group === "staged"
        ? <Action label="Unstage All Changes" tabIndex={-1} disabled={busy} onClick={stage}><MinusIcon /></Action>
        : <Action label={`Stage All ${label}`} tabIndex={-1} disabled={busy || line.paths.length === 0} onClick={stage}><PlusIcon /></Action>}
    </span>
    <CountBadge count={entries.length} />
  </div>
}

type MenuProps = { line: ChangeItemLine; busy: boolean; stage: () => void; discard: () => void; openChanges: () => void; openMerge: () => void; openFile: () => void }
type ChangeItemProps = RowProps & MenuProps & { tree: boolean; open: (keep?: boolean) => void }

function CountBadge({ count }: { count: number }) {
  return <Badge variant="secondary" className="ml-1 h-4 min-w-4 rounded-full px-1 text-[10px] tabular-nums">{count}</Badge>
}

/** A change's commands, which open on a right-click on its row. */
function ChangeMenu({ line, busy, stage, discard, openChanges, openMerge, openFile }: MenuProps) {
  const { row, group } = line
  const staged = group === "staged"
  const conflicted = group === "conflicts"
  const nested = repository(line)
  const file = row.kind === "file" && !nested
  const changeable = linePaths(line).length > 0
  return <ContextMenuContent className="w-48">
    {file && conflicted && <ContextMenuItem onSelect={openMerge}><GitMergeIcon />{OPEN_IN_MERGE_EDITOR}</ContextMenuItem>}
    {file && <ContextMenuItem onSelect={openChanges}><FileDiffIcon />Open Changes</ContextMenuItem>}
    {file && <ContextMenuItem disabled={row.status === "D"} onSelect={openFile}><FileIcon />Open File</ContextMenuItem>}
    {nested && <ContextMenuItem onSelect={openFile}><FolderOpenIcon />Reveal in Files</ContextMenuItem>}
    {file && <ContextMenuSeparator />}
    {changeable && <ContextMenuItem disabled={busy} onSelect={stage}>{staged ? <MinusIcon /> : <PlusIcon />}{staged ? "Unstage" : conflicted ? "Stage (Mark Resolved)" : "Stage"}</ContextMenuItem>}
    {changeable && group === "unstaged" && <ContextMenuItem disabled={busy} variant="destructive" onSelect={discard}><Undo2Icon />Discard Changes…</ContextMenuItem>}
    {(changeable || nested) && <ContextMenuSeparator />}
    <ContextMenuItem onSelect={() => copy(row.path, "Path")}><CopyIcon />Copy Path</ContextMenuItem>
  </ContextMenuContent>
}

function ChangeItem({ line, tree, index, style, tabbable, busy, onKeyDown, onFocus, toggle, stage, discard, open, openChanges, openMerge, openFile }: ChangeItemProps) {
  const { row, group } = line
  const staged = group === "staged"
  const discardable = group === "unstaged"
  const nested = repository(line)
  const file = row.kind === "file" && !nested
  const missing = file && row.status === "D"
  const changeable = linePaths(line).length > 0
  const focus = { "data-row": index, tabIndex: tabbable ? 0 : -1, onKeyDown, onFocus }
  return <LazyContextMenu content={<ChangeMenu line={line} busy={busy} stage={stage} discard={discard} openChanges={openChanges} openMerge={openMerge} openFile={openFile} />}>
    <div className={cn(ROW, LINE)} style={style}>
      <Indent depth={row.depth} start={TREE_START} />
      {row.kind === "folder"
        ? <button {...focus} aria-expanded={row.open} className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px]" title={row.path} onClick={toggle}>
          <Chevron open={row.open} /><FileTypeIcon path={row.path} folder open={row.open} /><span className="truncate">{row.name}</span>
        </button>
        : nested
        ? <button {...focus} className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px]" aria-label={`${NESTED_REPOSITORY} ${row.path}`} title={`${row.path} • ${NESTED_REPOSITORY}`} onClick={() => open()} onDoubleClick={() => open(true)}>
          {tree && <ChevronSpace />}
          <FolderGit2Icon className="size-4 shrink-0 text-muted-foreground" />
          <span className="truncate">{row.name}</span>
        </button>
        : <button {...focus} className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px]" aria-label={`Git status ${row.status} ${row.path}`} title={`${changeTitle(row)} • ${STATUS_NAMES[row.status]}`} onClick={() => open()} onDoubleClick={() => open(true)}>
          {tree && <ChevronSpace />}
          <FileTypeIcon path={row.path} />
          <FileName row={row} />
        </button>}
      <span className={ON_HOVER}>
        {file && <Action label={`Open File ${row.path}`} tabIndex={-1} disabled={missing} onClick={openFile}><FileIcon /></Action>}
        {discardable && changeable && <Action label={`Discard ${row.path}`} tabIndex={-1} disabled={busy} onClick={discard}><Undo2Icon /></Action>}
        {changeable && <Action label={`${staged ? "Unstage" : "Stage"} ${row.path}`} tabIndex={-1} disabled={busy} onClick={stage}>{staged ? <MinusIcon /> : <PlusIcon />}</Action>}
      </span>
      {row.kind === "file" && <StatusLetter status={row.status} />}
    </div>
  </LazyContextMenu>
}

function repository(line: ChangeItemLine): boolean {
  return line.row.kind === "file" && !!line.row.repository
}
