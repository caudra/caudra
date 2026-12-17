import { memo, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode, type Ref } from "react"
import type { Virtualizer } from "@tanstack/react-virtual"
import { cn } from "cn"
import { GitGraphIcon } from "lucide-react"

import { JUMP_TO_LATEST } from "@/chat/follow"
import { Button } from "#web/components/ui/button"
import { ContextMenu, ContextMenuCheckboxItem, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { SHORT_HASH } from "@/workbench/model"
import { onMiddleClick, openIntent, type OpenIntent } from "../../open"
import type { CommitActions } from "../graph/actions"
import { refLabels, relativeTime, type RefStates } from "../graph/format"
import { paint, ROW_HEIGHT, type RowGraph } from "../graph/lanes"
import { CommitMenuItems, Lanes, RangeMenu, RefBadges, RequestPills, SELECTED, Summary } from "../graph/row"
import { OriginChip } from "#web/sessions/origin-chip"
import { markRoom, SessionMarks } from "../graph/session-marks"
import { commitSessions } from "../graph/sessions"
import { OVERSCAN, type GraphCommit, type GraphItem } from "../graph/use-graph"
import { useVirtualRows } from "../../virtual-rows"
import { COLUMN_IDS, COLUMN_LABELS, fittedColumns, gridTemplate, handleSide, resizeColumn, toggleColumn, visibleColumns, type ColumnId, type ColumnSettings } from "./columns"
import { highlight, type Search } from "./search"

const ROW = "absolute left-0 grid w-full cursor-default items-center text-[13px] bg-(--row-bg) [--graph-halo:var(--row-bg)] [--row-bg:var(--background)]"
const SELECTED_UNFOCUSED = "[--row-bg:var(--muted)]"
const CELL = "min-w-0 truncate px-2"
const PAGE_FRACTION = 2
/** Mod and this key copy the selected commit's hash; with Shift, its message. */
const COPY_KEY = "c"

/** Scrolls the table to a row, once it is drawn. */
export type RowScroller = Pick<Virtualizer<HTMLDivElement, Element>, "scrollToIndex">
/** The row at the top of the view and how far it is scrolled past, or null at the newest commit. */
export type RowAnchor = { key: string; offset: number } | null

export const newerLabel = (count: number) => `${JUMP_TO_LATEST} · ${count} new`

type CommitTableProps = {
  label: string
  items: readonly GraphItem[]
  /** The key of each item. */
  keys: readonly string[]
  graphs: readonly RowGraph[]
  graphWidth: number
  columns: ColumnSettings
  setColumns: (columns: ColumnSettings) => void
  selected: number | null
  select: (index: number | null) => void
  /** Opens the row's commit, or the first file of the changes it stands for. */
  activate: (index: number, intent: OpenIntent) => void
  search: Search
  matches: ReadonlySet<number>
  markerLabel: (item: GraphItem) => string
  actions: (commit: GraphCommit) => CommitActions
  /** What opens the incoming or outgoing changes in a compare tab, null for a commit. */
  compareRange: (item: GraphItem) => (() => void) | null
  states: RefStates
  /** Asks for more items, once the rows in sight near the last. */
  more: () => void
  /** What scrolls the rows, which only the table draws again as they scroll. */
  ref?: Ref<RowScroller>
  rowId: (index: number) => string
  status: string | null
  /** What follows the last row. */
  footer?: ReactNode
  readAnchor: () => RowAnchor
  keepAnchor: (anchor: RowAnchor) => void
}

/** The commits as rows of columns, one selected, which the arrow keys move.
 * At the newest commit the view shows commits as they arrive; scrolled past
 * it, the view holds its rows still and offers a jump back to the newest. */
export function CommitTable(props: CommitTableProps) {
  const { label, items, keys, graphs, graphWidth, columns, setColumns, selected, select, activate, search, matches, markerLabel, actions, compareRange, states, more, ref, rowId, status, footer, readAnchor, keepAnchor } = props
  const [focused, setFocused] = useState(false)
  const [tableWidth, setTableWidth] = useState(0)
  const [newer, setNewer] = useState(0)
  const [opened] = useState(readAnchor)
  const table = useRef<HTMLDivElement>(null)
  const scroll = useRef<HTMLDivElement>(null)
  const held = useRef(opened)
  const seen = useRef(keys)
  const { virtualizer, shown, height } = useVirtualRows(scroll, keys, ROW_HEIGHT, OVERSCAN)
  useImperativeHandle(ref, () => virtualizer, [virtualizer])
  useLayoutEffect(() => {
    const previous = seen.current
    seen.current = keys
    const at = held.current
    const element = scroll.current
    const index = at === null ? -1 : keys.indexOf(at.key)
    if (at === null || element === null || index < 0) return
    const top = index * ROW_HEIGHT + at.offset
    if (element.scrollTop !== top) element.scrollTop = top
    if (previous === keys || previous.length === 0) return
    const before = new Set(previous)
    const added = keys.slice(0, index).filter(key => !before.has(key)).length
    if (added > 0) setNewer(count => count + added)
  }, [keys])
  const hold = (next: RowAnchor) => {
    held.current = next
    if (next === null) setNewer(0)
    keepAnchor(next)
  }
  const onScroll = () => {
    const top = scroll.current!.scrollTop
    const index = Math.min(Math.floor(top / ROW_HEIGHT), keys.length - 1)
    hold(top <= 0 || index < 0 ? null : { key: keys[index]!, offset: top - index * ROW_HEIGHT })
  }
  const toLatest = () => {
    hold(null)
    scroll.current!.scrollTop = 0
    table.current!.focus()
  }
  const last = shown.at(-1)?.index ?? -1
  useEffect(() => { if (last >= 0 && last >= keys.length - shown.length * 2) more() }, [last, keys.length, shown.length, more])
  useEffect(() => {
    const observer = new ResizeObserver(([entry]) => setTableWidth(Math.round(entry!.contentRect.width)))
    observer.observe(table.current!)
    return () => observer.disconnect()
  }, [])
  const chosen = visibleColumns(columns)
  const visible = useMemo(() => fittedColumns(columns, graphWidth, tableWidth), [columns, graphWidth, tableWidth])
  const template = gridTemplate(columns, visible, graphWidth)
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.target !== event.currentTarget) return
    const last = items.length - 1
    const page = Math.max(1, Math.floor((scroll.current?.clientHeight ?? 0) / ROW_HEIGHT / PAGE_FRACTION))
    const from = selected ?? -1
    const target = {
      ArrowDown: Math.min(last, from + 1),
      ArrowUp: Math.max(0, selected === null ? 0 : from - 1),
      Home: 0,
      End: last,
      PageDown: Math.min(last, Math.max(0, from) + page),
      PageUp: Math.max(0, from - page),
    }[event.key]
    if (target !== undefined && last >= 0) { event.preventDefault(); select(target); return }
    const commit = selected === null ? undefined : items[selected]?.commit
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === COPY_KEY && commit && !getSelection()?.toString()) {
      event.preventDefault()
      const { copyId, copyMessage } = actions(commit)
      if (event.shiftKey) copyMessage(); else copyId()
    }
    else if (event.key === "Enter" && selected !== null) { event.preventDefault(); activate(selected, openIntent(event, true)) }
    else if (event.key === "Escape" && selected !== null) { event.preventDefault(); select(null) }
  }
  return <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
    <div ref={table} role="grid" aria-label={label} aria-rowcount={items.length + 1} tabIndex={0} aria-activedescendant={selected === null ? undefined : rowId(selected)}
      className="flex min-h-0 min-w-0 flex-1 flex-col outline-none" onKeyDown={onKeyDown} onFocus={() => setFocused(true)} onBlur={() => setFocused(false)}>
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <div role="row" aria-rowindex={1} className="grid h-6 shrink-0 items-center overflow-hidden border-b text-xs text-muted-foreground [scrollbar-gutter:stable]" style={{ gridTemplateColumns: template }}>
            {visible.map(id => <HeaderCell key={id} id={id} side={handleSide(visible, id)} resize={width => setColumns(resizeColumn(columns, id, width))} />)}
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent className="w-44">
          {COLUMN_IDS.map(id => {
            const shown = chosen.includes(id)
            return <ContextMenuCheckboxItem key={id} checked={shown} disabled={shown && chosen.length === 1} onSelect={event => event.preventDefault()} onCheckedChange={() => setColumns(toggleColumn(columns, id))}>{COLUMN_LABELS[id]}</ContextMenuCheckboxItem>
          })}
        </ContextMenuContent>
      </ContextMenu>
      <div ref={scroll} role="rowgroup" onScroll={onScroll} className="relative min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain [overflow-anchor:none] [scrollbar-gutter:stable]">
        {status && <p className="wb-empty">{status}</p>}
        <div className="relative" style={{ height }}>
          {shown.map(virtual => {
            const item = items[virtual.index]
            if (!item) return null
            return <CommitTableRow key={virtual.key} index={virtual.index} item={item} graph={graphs[virtual.index]!} top={virtual.start} template={template} visible={visible} focused={focused && selected === virtual.index}
              current={selected === virtual.index} select={select} activate={activate} search={matches.has(virtual.index) ? search : null} markerLabel={markerLabel} actions={actions} compareRange={compareRange} states={states} rowId={rowId} />
          })}
        </div>
        {footer && <div role="row"><div role="gridcell">{footer}</div></div>}
      </div>
    </div>
    {newer > 0 && <Button size="sm" variant="secondary" className="absolute top-8 left-1/2 z-10 -translate-x-1/2 shadow-sm pointer-coarse:min-h-11" onClick={toLatest}>{newerLabel(newer)}</Button>}
  </div>
}

function HeaderCell({ id, side, resize }: { id: ColumnId; side: "left" | "right" | null; resize: (width: number) => void }) {
  const start = (event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault()
    const handle = event.currentTarget
    const origin = event.clientX
    const width = handle.parentElement!.getBoundingClientRect().width
    const sign = side === "right" ? 1 : -1
    handle.setPointerCapture(event.pointerId)
    const move = (moved: globalThis.PointerEvent) => resize(width + sign * (moved.clientX - origin))
    const end = () => { handle.removeEventListener("pointermove", move); handle.removeEventListener("pointerup", end); handle.removeEventListener("pointercancel", end) }
    handle.addEventListener("pointermove", move)
    handle.addEventListener("pointerup", end)
    handle.addEventListener("pointercancel", end)
  }
  return <div role="columnheader" className={cn("relative flex h-full min-w-0 items-center", id === "graph" ? "justify-center" : "px-2")}>
    {id === "graph" ? <GitGraphIcon role="img" aria-label={COLUMN_LABELS[id]} className="size-3.5 shrink-0" /> : <span className="truncate">{COLUMN_LABELS[id]}</span>}
    {side && <div role="separator" aria-orientation="vertical" aria-label={`Resize ${COLUMN_LABELS[id]} column`} onPointerDown={start}
      className={cn("absolute inset-y-0 z-10 w-1.5 cursor-col-resize touch-none after:absolute after:inset-y-1 after:left-1/2 after:w-px after:bg-border hover:after:bg-ring", side === "right" ? "-right-0.75" : "-left-0.75")} />}
  </div>
}

type RowProps = Pick<CommitTableProps, "select" | "activate" | "markerLabel" | "actions" | "compareRange" | "states" | "rowId"> & {
  index: number
  item: GraphItem
  graph: RowGraph
  top: number
  template: string
  visible: ColumnId[]
  /** Whether the row is selected in the focused table. */
  focused: boolean
  current: boolean
  /** The search, when the row matches it. */
  search: Search | null
}

const CommitTableRow = memo(function CommitTableRow({ index, item, graph, top, template, visible, focused, current, select, activate, search, markerLabel, actions, compareRange, states, rowId }: RowProps) {
  const { commit, row } = item
  const labels = commit ? refLabels(commit.refs, states, states.requests.merged.get(commit.id)) : []
  const requests = commit ? states.requests.open.get(commit.id) : undefined
  const working = commit ? commitSessions(commit.refs, states.sessions) : []
  const text = (value: string) => search ? highlight(value, search).map((segment, at) => segment.match ? <mark key={at} className="rounded-xs bg-amber-300/60 text-inherit dark:bg-amber-400/40">{segment.text}</mark> : segment.text) : value
  const cell = (id: ColumnId) => {
    switch (id) {
      case "graph": return <div key={id} role="gridcell" className="h-full min-w-0 overflow-hidden"><Lanes {...graph} /></div>
      case "message": return <div key={id} role="gridcell" className="flex min-w-0 items-center gap-1.5 px-2">
        {commit ? <><RefBadges labels={labels} color={paint(row.color)} defaultBranch={states.defaultBranch} actions={actions(commit)} /><RequestPills requests={requests} /><OriginChip origin={item.origin} /><SessionMarks sessions={working} /><Summary labels={labels} requests={requests?.length} markRoom={markRoom(working, !!item.origin)}>{text(commit.summary)}</Summary></>
          : <span className="truncate text-muted-foreground italic">{markerLabel(item)}</span>}
      </div>
      case "author": return <div key={id} role="gridcell" className={cn(CELL, !current && "text-muted-foreground")}>{commit && text(commit.author)}</div>
      case "date": return <div key={id} role="gridcell" className={cn(CELL, !current && "text-muted-foreground")} title={commit ? new Date(commit.committed * 1000).toLocaleString() : undefined}>{commit && relativeTime(commit.committed)}</div>
      case "commit": return <div key={id} role="gridcell" className={cn(CELL, "font-mono text-xs", !current && "text-muted-foreground")}>{commit?.id.slice(0, SHORT_HASH)}</div>
    }
  }
  const line = <div id={rowId(index)} role="row" aria-rowindex={index + 2} aria-selected={current} aria-label={commit?.summary ?? markerLabel(item)} data-commit={commit?.id} data-dense
    className={cn(ROW, current ? (focused ? cn(SELECTED, "outline-1 -outline-offset-1 outline-ring") : SELECTED_UNFOCUSED) : "hover:[--row-bg:var(--accent)] data-[state=open]:[--row-bg:var(--accent)]")}
    style={{ top, height: ROW_HEIGHT, gridTemplateColumns: template }}
    onClick={() => select(index)} onDoubleClick={event => activate(index, openIntent(event, false))} onAuxClick={onMiddleClick(intent => activate(index, intent))}>
    {visible.map(cell)}
  </div>
  if (!commit) {
    const compare = compareRange(item)
    return compare ? <RangeMenu compare={compare}>{line}</RangeMenu> : line
  }
  return <LazyContextMenu content={<ContextMenuContent className="w-52"><CommitMenuItems id={commit.id} actions={actions(commit)} /></ContextMenuContent>}>{line}</LazyContextMenu>
})
