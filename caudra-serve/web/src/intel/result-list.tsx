import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ChevronDownIcon, ChevronRightIcon } from "lucide-react"
import { groupByPath } from "./problems"

const ROW_HEIGHT = 56
const VIRTUAL_THRESHOLD = 64
type Item = { id: string; path: string; label: ReactNode; detail?: ReactNode; reveal: () => void }
type Row = { id: string; path: string; group: true; count: number } | (Item & { group: false })

export function ResultList({ items, label }: { items: Item[]; label: string }) {
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set())
  const [active, setActive] = useState(0)
  const scroll = useRef<HTMLDivElement>(null)
  const id = useId()
  const rows = useMemo(() => groupByPath(items).flatMap<Row>(({ path, items }) => [
    { id: `group:${path}`, path, group: true, count: items.length },
    ...collapsed.has(path) ? [] : items.map(item => ({ ...item, group: false as const })),
  ]), [items, collapsed])
  const virtual = rows.length > VIRTUAL_THRESHOLD
  const virtualizer = useVirtualizer({ count: rows.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: 4, getItemKey: index => rows[index].id, enabled: virtual })
  const selected = Math.min(active, rows.length - 1)
  const visible = virtual ? virtualizer.getVirtualItems() : rows.map((row, index) => ({ index, key: row.id, start: index * ROW_HEIGHT }))
  const toggle = (path: string) => setCollapsed(previous => { const next = new Set(previous); if (!next.delete(path)) next.add(path); return next })
  const choose = (row: Row) => { if (row.group) toggle(row.path); else row.reveal() }
  useEffect(() => {
    if (selected < 0) return
    if (virtual) virtualizer.scrollToIndex(selected)
    else scroll.current?.querySelector(`[data-result="${selected}"]`)?.scrollIntoView({ block: "nearest" })
  }, [selected, virtual])
  return <div ref={scroll} role="tree" aria-label={label} tabIndex={0} className="min-h-0 flex-1 overflow-auto outline-none focus-visible:ring-1 focus-visible:ring-ring"
    aria-activedescendant={visible.some(item => item.index === selected) ? `${id}-${selected}` : undefined}
    onKeyDown={event => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
        event.preventDefault()
        setActive(event.key === "Home" ? 0 : event.key === "End" ? rows.length - 1 : Math.max(0, Math.min(rows.length - 1, selected + (event.key === "ArrowDown" ? 1 : -1))))
      } else if (event.key === "Enter" && rows[selected]) { event.preventDefault(); choose(rows[selected]) }
      else if ((event.key === "ArrowLeft" || event.key === "ArrowRight") && rows[selected]?.group) { event.preventDefault(); toggle(rows[selected].path) }
    }}>
    <div style={virtual ? { height: virtualizer.getTotalSize(), position: "relative" } : undefined}>
      {visible.map(({ index, key, start }) => {
        const row = rows[index]
        return <button id={`${id}-${index}`} key={key} data-result={index} role="treeitem" aria-level={row.group ? 1 : 2} aria-expanded={row.group ? !collapsed.has(row.path) : undefined} aria-selected={index === selected} tabIndex={-1}
          className="flex w-full flex-col justify-center gap-1 px-3 text-left text-xs hover:bg-accent aria-selected:bg-accent" style={{ height: ROW_HEIGHT, ...virtual ? { position: "absolute", top: start } as const : {} }}
          onFocus={() => setActive(index)} onClick={() => { setActive(index); scroll.current?.focus(); choose(row) }}>
          {row.group ? <span className="flex items-center gap-2">{collapsed.has(row.path) ? <ChevronRightIcon className="size-4 shrink-0" /> : <ChevronDownIcon className="size-4 shrink-0" />}<span className="truncate">{row.path}</span><span>({row.count})</span></span>
            : <><span className="w-full truncate pl-4">{row.label}</span>{row.detail && <span className="w-full truncate pl-4 font-mono text-muted-foreground">{row.detail}</span>}</>}
        </button>
      })}
    </div>
  </div>
}
