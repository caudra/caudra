import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react"

import { Button } from "#web/components/ui/button"
import { plainText } from "@/graph/evidence"
import { nodeName, propName, typeName } from "@/graph/focus"
import type { GraphClient } from "@/graph/client"
import type { GraphTarget, Outline, Rows, View } from "@/graph/schema"
import {
  ANY, CLEAR_FILTERS, counted, COLUMN_DEGREE, COLUMN_ENDS, COLUMN_FACTS, COLUMN_LABEL, COLUMN_STATUS, COLUMN_TYPE, DESCENDING, FILTER_SOURCE, FILTER_STATUS,
  FILTER_TYPE, LINKS, LOADING_ROW, NO_ROWS, OBJECTS, RECORD_KIND, ROWS_LABEL, SORT_BY, SORTS, TRY_AGAIN, VALID_FROM, VALID_TO,
} from "./graph-words"
import type { TableQuery } from "./outline"
import { useVirtualRows } from "#web/workbench/virtual-rows"
import { shown, useRead } from "./use-read"

export type RowItem = Rows["page"]["items"][number]
type Facets = Rows["facets"]

export const PAGE_ROWS = 100
const ROW_HEIGHT = 32
const OVERSCAN = 10
const PAGE_KEYS = 10
const CONTROL = "h-8 min-w-0 rounded-md border bg-background px-2 text-xs pointer-coarse:h-11"

type TableProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  /** Changes whenever the rows could change: the file, the revision or the view. */
  scope: string
  outline: Outline | null
  query: TableQuery
  setQuery: (query: TableQuery) => void
  selected: readonly string[]
  /** Called with the row picked, and whether Shift asks to add it to the selection. */
  pick: (row: RowItem, add: boolean) => void
}

/** Every object or link the view shows that the filters keep, one page read at a time as the list
 * scrolls, with the counts of each filter's values. The list is a listbox: arrows, Page Up and
 * Down, Home and End move through it, Enter picks a row and Shift+Enter adds it. */
export function RecordsTable({ graph, target, view, scope, outline, query, setQuery, selected, pick }: TableProps) {
  const key = JSON.stringify([scope, query])
  const read = (offset: number, signal: AbortSignal) => graph.rows(target, { ...query, view, window: { limit: PAGE_ROWS, offset } }, { signal })
  const [nonce, setNonce] = useState(0)
  const first = useRead(`${key}#${nonce}`, signal => read(0, signal))
  const answer = shown(first)
  const [pages, setPages] = useState<{ key: string; rows: Record<number, RowItem[]> }>({ key, rows: {} })
  const pending = useRef(new Map<string, AbortController>())
  const scroller = useRef<HTMLDivElement>(null)
  const [active, setActive] = useState(0)
  const list = useId()
  const total = answer?.page.total ?? 0
  const keys = useMemo(() => Array.from({ length: total }, (_, index) => String(index)), [total])
  const { virtualizer, shown: items, height } = useVirtualRows(scroller, keys, ROW_HEIGHT, OVERSCAN)
  useEffect(() => {
    setActive(0)
    return () => {
      for (const cancel of pending.current.values()) cancel.abort()
      pending.current.clear()
    }
  }, [key])
  const rowAt = (index: number): RowItem | undefined => {
    const page = Math.floor(index / PAGE_ROWS)
    const rows = page === 0 ? answer?.page.items : pages.key === key ? pages.rows[page] : undefined
    return rows?.[index % PAGE_ROWS]
  }
  const firstPage = items[0] ? Math.floor(items[0].index / PAGE_ROWS) : 0
  const lastPage = items.at(-1) ? Math.floor(items.at(-1)!.index / PAGE_ROWS) : 0
  useEffect(() => {
    if (first.kind !== "ready") return
    for (let page = Math.max(1, firstPage); page <= lastPage; page++) {
      const id = `${key}:${page}`
      if (pending.current.has(id) || (pages.key === key && pages.rows[page])) continue
      const cancel = new AbortController()
      pending.current.set(id, cancel)
      read(page * PAGE_ROWS, cancel.signal).then(answer => {
        setPages(current => ({ key, rows: { ...current.key === key ? current.rows : {}, [page]: answer.page.items } }))
      }, () => undefined).finally(() => pending.current.delete(id))
    }
  }, [first.kind, firstPage, lastPage, key])
  const move = (index: number) => {
    const next = Math.max(0, Math.min(total - 1, index))
    setActive(next)
    virtualizer.scrollToIndex(next)
  }
  const keyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const steps: Record<string, number> = { ArrowDown: 1, ArrowUp: -1, PageDown: PAGE_KEYS, PageUp: -PAGE_KEYS, Home: -total, End: total }
    if (event.key in steps) {
      event.preventDefault()
      move(active + steps[event.key]!)
    } else if (event.key === "Enter" || event.key === " ") {
      const row = rowAt(active)
      if (!row) return
      event.preventDefault()
      pick(row, event.shiftKey || event.key === " ")
    }
  }
  const links = (query.kind ?? "objects") === "links"
  const chosen = new Set(selected)
  return <section className="flex min-h-0 flex-1 flex-col">
    <Filters query={query} setQuery={setQuery} facets={answer?.facets ?? null} outline={outline} />
    <div className="flex items-center justify-between gap-2 border-b px-3 py-1 text-xs text-muted-foreground">
      <span role="status">{answer ? counted(total, "record", "records") : LOADING_ROW}</span>
    </div>
    <div aria-hidden className="hidden grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,5rem)_minmax(0,1fr)_minmax(0,1.5fr)] gap-2 border-b px-3 py-1 text-xs text-muted-foreground @3xl:grid">
      <span>{COLUMN_LABEL}</span><span>{COLUMN_TYPE}</span><span>{COLUMN_STATUS}</span><span>{links ? COLUMN_ENDS : COLUMN_DEGREE}</span><span>{COLUMN_FACTS}</span>
    </div>
    {first.kind === "failed" && <div role="alert" className="wb-error">{first.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
    {first.kind === "ready" && total === 0 && <p className="wb-empty">{NO_ROWS}</p>}
    <div
      ref={scroller} id={list} role="listbox" aria-label={ROWS_LABEL} aria-multiselectable tabIndex={0} onKeyDown={keyDown}
      aria-activedescendant={total > 0 ? `${list}-${active}` : undefined}
      className="relative min-h-48 flex-1 overflow-y-auto focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
      data-testid="graph-rows"
    >
      <div style={{ height }} className="relative">
        {items.map(item => {
          const row = rowAt(item.index)
          const id = row?.record.id
          return <div
            key={item.key} id={`${list}-${item.index}`} role="option" aria-selected={id !== undefined && chosen.has(id)} aria-posinset={item.index + 1} aria-setsize={total}
            data-active={item.index === active || undefined}
            className="absolute inset-x-0 grid h-8 cursor-pointer grid-cols-[minmax(0,1fr)_auto] gap-x-2 border-b border-border/50 items-center px-3 text-sm aria-selected:bg-accent data-active:outline-1 data-active:-outline-offset-1 data-active:outline-ring @3xl:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,5rem)_minmax(0,1fr)_minmax(0,1.5fr)]"
            style={{ transform: `translateY(${item.start}px)` }}
            onClick={event => { if (row) { setActive(item.index); pick(row, event.shiftKey || event.metaKey || event.ctrlKey) } }}
          >
            {row ? <RowCells row={row} outline={outline} /> : <span className="text-muted-foreground">{LOADING_ROW}</span>}
          </div>
        })}
      </div>
    </div>
  </section>
}

/** What a record's label reads: an object's label or id, a link's type and ends. */
export function rowLabel(row: RowItem, outline: Outline | null): string {
  const record = row.record
  if (record.kind !== "link") return nodeName({ id: record.id, label: typeof record.label === "string" ? record.label : null })
  return typeName(outline, typeof record.type === "string" ? record.type : record.id)
}

function RowCells({ row, outline }: { row: RowItem; outline: Outline | null }) {
  const record = row.record
  const types = record.kind === "link" ? [] : Array.isArray(record.types) ? record.types.filter(type => typeof type === "string") : []
  const ends = row.ends.map(nodeName).join(" → ")
  const facts = row.facts.map(fact => `${propName(outline, fact.predicate)}: ${fact.values.map(value => plainText(value.value)).join(", ")}`).join("; ")
  return <>
    <span className="truncate font-medium">{rowLabel(row, outline)}</span>
    <span className="truncate text-xs text-muted-foreground @3xl:text-sm">{record.kind === "link" ? ends : types.map(type => typeName(outline, type)).join(", ")}</span>
    <span className="hidden truncate text-muted-foreground @3xl:block">{row.status ?? "—"}</span>
    <span className="hidden truncate text-muted-foreground tabular-nums @3xl:block">{record.kind === "link" ? ends : row.degree ? `${row.degree.out} / ${row.degree.in}` : "—"}</span>
    <span className="hidden truncate text-muted-foreground @3xl:block">{facts}</span>
  </>
}

function Filters({ query, setQuery, facets, outline }: { query: TableQuery; setQuery: (query: TableQuery) => void; facets: Facets | null; outline: Outline | null }) {
  const kind = query.kind ?? "objects"
  const set = (patch: Partial<TableQuery>) => setQuery(Object.fromEntries(Object.entries({ ...query, ...patch }).filter(([, value]) => value !== undefined && value !== "" && !(Array.isArray(value) && value.length === 0))))
  const facet = (label: string, values: Facets["types"], value: string | undefined, choose: (value: string | undefined) => void, name: (value: string) => string = value => value) =>
    <select aria-label={label} className={CONTROL} value={value ?? ""} onChange={event => choose(event.target.value || undefined)}>
      <option value="">{label}: {ANY}</option>
      {value !== undefined && !values.some(entry => entry.value === value) && <option value={value}>{name(value)}</option>}
      {values.map(entry => <option key={entry.value} value={entry.value}>{name(entry.value)} ({entry.count.toLocaleString()})</option>)}
    </select>
  const filtered = Boolean(query.types?.length || query.statuses?.length || query.source || query.valid_from || query.valid_to)
  return <div className="flex flex-wrap items-center gap-1.5 border-b px-3 py-1.5">
    <div role="group" aria-label={RECORD_KIND} className="flex rounded-md border p-0.5">
      {(["objects", "links"] as const).map(option => <button key={option} type="button" aria-pressed={kind === option}
        className="rounded px-2 py-0.5 text-xs aria-pressed:bg-accent aria-pressed:font-medium pointer-coarse:min-h-10"
        onClick={() => setQuery({ kind: option, sort: query.sort, descending: query.descending })}>{option === "objects" ? OBJECTS : LINKS}</button>)}
    </div>
    {facet(FILTER_TYPE, facets?.types ?? [], query.types?.[0], value => set({ types: value ? [value] : undefined }), value => typeName(outline, value))}
    {facet(FILTER_STATUS, facets?.statuses ?? [], query.statuses?.[0], value => set({ statuses: value ? [value] : undefined }))}
    {facet(FILTER_SOURCE, facets?.sources ?? [], query.source, value => set({ source: value }))}
    <label className="flex items-center gap-1 text-xs">{VALID_FROM}<input type="date" className={CONTROL} value={query.valid_from ?? ""} onChange={event => set({ valid_from: event.target.value || undefined })} /></label>
    <label className="flex items-center gap-1 text-xs">{VALID_TO}<input type="date" className={CONTROL} value={query.valid_to ?? ""} onChange={event => set({ valid_to: event.target.value || undefined })} /></label>
    <label className="flex items-center gap-1 text-xs">{SORT_BY}
      <select className={CONTROL} value={query.sort ?? "label"} onChange={event => set({ sort: event.target.value as TableQuery["sort"] })}>
        {Object.entries(SORTS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
      </select>
    </label>
    <label className="flex items-center gap-1 text-xs"><input type="checkbox" checked={query.descending ?? false} onChange={event => set({ descending: event.target.checked || undefined })} />{DESCENDING}</label>
    {filtered && <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setQuery({ kind, sort: query.sort, descending: query.descending })}>{CLEAR_FILTERS}</Button>}
  </div>
}
