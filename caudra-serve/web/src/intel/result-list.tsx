import { useEffect, useId, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ChevronDownIcon, ChevronRightIcon } from "lucide-react"
import { FileTypeIcon } from "#web/components/file-icon"
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { useTouchTargets } from "#web/hooks/use-mobile"
import { StickyBand, useStickyRows } from "#web/workbench/sticky-band"
import { groupByPath } from "./problems"

const ROW_HEIGHT = 24
const TOUCH_ROW_HEIGHT = 44
const VIRTUAL_THRESHOLD = 64
const LIST_MARGIN = 4
const RESULT_ROW = "flex w-full items-center gap-1.5 pr-3 text-left text-xs hover:bg-accent/60"
type Item = { id: string; path: string; label: ReactNode; detail?: ReactNode; icon?: ReactNode; reveal: () => void }
type Row<T extends Item> = { id: string; path: string; group: true; count: number } | (T & { group: false })
/** A row a menu or copy acts on: a file group, or one item in it. */
export type ResultTarget<T> = { path: string; item?: T }
const COPY_KEY = "c"

function GroupRow({ path, count, collapsed }: { path: string; count: number; collapsed: boolean }) {
  const slash = path.lastIndexOf("/")
  const Chevron = collapsed ? ChevronRightIcon : ChevronDownIcon
  return <>
    <Chevron aria-hidden className="size-4 shrink-0 text-muted-foreground" />
    <FileTypeIcon path={path} className="size-4 shrink-0" />
    <span className="shrink-0 font-medium">{path.slice(slash + 1)}</span>
    {slash > 0 && <span className="min-w-0 truncate text-muted-foreground">{path.slice(0, slash)}</span>}
    <span className="ml-auto shrink-0 rounded-full bg-muted px-1.5 text-[10px] leading-4 text-muted-foreground tabular-nums">{count}</span>
  </>
}

export function ResultList<T extends Item>({ items, label, menu, copy }: { items: T[]; label: string; menu?: (target: ResultTarget<T>) => ReactNode; copy?: (target: ResultTarget<T>) => void }) {
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set())
  const [active, setActive] = useState(0)
  const scroll = useRef<HTMLDivElement>(null)
  const id = useId()
  const rowHeight = useTouchTargets() ? TOUCH_ROW_HEIGHT : ROW_HEIGHT
  const rows = useMemo(() => groupByPath(items).flatMap<Row<T>>(({ path, items }) => [
    { id: `group:${path}`, path, group: true, count: items.length },
    ...collapsed.has(path) ? [] : items.map(item => ({ ...item, group: false as const })),
  ]), [items, collapsed])
  const depths = useMemo(() => rows.map(row => row.group ? 0 : 1), [rows])
  const sticky = useStickyRows({ scroll, depths, rowHeight, margin: LIST_MARGIN })
  const virtual = rows.length > VIRTUAL_THRESHOLD
  const virtualizer = useVirtualizer({ count: rows.length, getScrollElement: () => scroll.current, estimateSize: () => rowHeight, overscan: 4, getItemKey: index => rows[index].id, enabled: virtual })
  useEffect(() => { virtualizer.measure() }, [rowHeight])
  const selected = Math.min(active, rows.length - 1)
  const visible = virtual ? virtualizer.getVirtualItems() : rows.map((row, index) => ({ index, key: row.id, start: index * rowHeight }))
  const toggle = (path: string) => setCollapsed(previous => { const next = new Set(previous); if (!next.delete(path)) next.add(path); return next })
  const target = (row: Row<T>): ResultTarget<T> => row.group ? { path: row.path } : { path: row.path, item: row }
  const choose = (row: Row<T>) => { if (row.group) toggle(row.path); else row.reveal() }
  const withMenu = (row: Row<T>, button: ReactElement) => !menu ? button : <ContextMenu key={row.id}>
    <ContextMenuTrigger asChild>{button}</ContextMenuTrigger>
    <ContextMenuContent className="w-56" onCloseAutoFocus={event => { event.preventDefault(); scroll.current?.focus() }}>{menu(target(row))}</ContextMenuContent>
  </ContextMenu>
  useEffect(() => {
    if (selected >= 0) sticky.reveal(selected)
  }, [selected, virtual, rowHeight])
  return <div ref={scroll} role="tree" aria-label={label} tabIndex={0} className="min-h-0 flex-1 overflow-auto outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-ring"
    aria-activedescendant={visible.some(item => item.index === selected) ? `${id}-${selected}` : undefined}
    onKeyDown={event => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
        event.preventDefault()
        setActive(event.key === "Home" ? 0 : event.key === "End" ? rows.length - 1 : Math.max(0, Math.min(rows.length - 1, selected + (event.key === "ArrowDown" ? 1 : -1))))
      } else if (event.key === "Enter" && rows[selected]) { event.preventDefault(); choose(rows[selected]) }
      else if ((event.key === "ArrowLeft" || event.key === "ArrowRight") && rows[selected]?.group) { event.preventDefault(); toggle(rows[selected].path) }
      else if (copy && event.key.toLowerCase() === COPY_KEY && (event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && rows[selected]) { event.preventDefault(); copy(target(rows[selected])) }
    }}>
    <StickyBand placement={sticky.placement} rowHeight={rowHeight}>
      {(index, slot) => {
        const row = rows[index]
        if (!row.group) return null
        return withMenu(row, <button type="button" tabIndex={-1} data-sticky-row data-sticky-path={row.path}
          className={`${RESULT_ROW} h-full pl-2 in-[[data-slot=sheet-content]]:bg-popover`}
          onClick={() => { sticky.pin(index, slot); setActive(index); toggle(row.path); scroll.current?.focus() }}>
          <GroupRow path={row.path} count={row.count} collapsed={false} />
        </button>)
      }}
    </StickyBand>
    <div style={{ marginBlock: LIST_MARGIN, ...(virtual && { height: virtualizer.getTotalSize(), position: "relative" }) }}>
      {visible.map(({ index, key, start }) => {
        const row = rows[index]
        const button = <button id={`${id}-${index}`} key={key} data-result={index} role="treeitem" aria-level={row.group ? 1 : 2} aria-expanded={row.group ? !collapsed.has(row.path) : undefined} aria-selected={index === selected} tabIndex={-1}
          aria-label={row.group ? `${row.path} (${row.count})` : undefined}
          className={`${RESULT_ROW} aria-selected:bg-accent ${row.group ? "pl-2" : "pl-8"}`} style={{ height: rowHeight, ...virtual ? { position: "absolute", top: start } as const : {} }}
          onFocus={() => setActive(index)} onContextMenu={() => setActive(index)} onClick={() => { setActive(index); scroll.current?.focus(); choose(row) }}>
          {row.group ? <GroupRow path={row.path} count={row.count} collapsed={collapsed.has(row.path)} />
            : <>{row.icon}<span className="min-w-0 flex-1 truncate">{row.label}</span>{row.detail && <span className="shrink-0 text-muted-foreground tabular-nums">{row.detail}</span>}</>}
        </button>
        return withMenu(row, button)
      })}
    </div>
  </div>
}
