import { Sticky } from "#web/components/surfaces/sticky"
import type { Outline } from "@/graph/schema"
import type { RowsQuery } from "@/graph/schema"
import { ALL_LINKS, ALL_OBJECTS, LINK_TYPES, OUTLINE_LABEL, TYPES } from "./graph-words"

export type TableQuery = Omit<RowsQuery, "view" | "window">
type Entry = Outline["types"][number]

const ROW = "flex w-full items-baseline gap-2 rounded px-2 py-0.5 text-left hover:bg-accent aria-pressed:bg-accent aria-pressed:font-medium focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:py-2.5"
const INDENT_REM = 0.75

/** The types `entries` declares under `parent`, the top ones under none. */
function childrenOf(entries: readonly Entry[], parent: string | null): Entry[] {
  const known = new Set(entries.map(entry => entry.id))
  return entries.filter(entry => (parent === null ? !entry.extends.some(id => known.has(id)) : entry.extends[0] === parent))
}

/** The schema at the view: the type tree and the link types, each with how many records it has.
 * Picking one filters the table to it. */
export function OutlineTree({ outline, query, show }: { outline: Outline; query: TableQuery; show: (query: TableQuery) => void }) {
  const kind = query.kind ?? "objects"
  const picked = (id: string) => query.types?.length === 1 && query.types[0] === id
  const row = (label: string, count: number, pressed: boolean, onClick: () => void, depth = 0) => (
    <button type="button" className={ROW} style={{ paddingLeft: `${0.5 + depth * INDENT_REM}rem` }} aria-pressed={pressed} onClick={onClick}>
      <span className="min-w-0 flex-1 truncate">{label}</span>
      <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{count.toLocaleString()}</span>
    </button>
  )
  const tree = (parent: string | null, depth: number, seen: ReadonlySet<string>) => {
    const children = childrenOf(outline.types, parent).filter(entry => !seen.has(entry.id))
    if (children.length === 0) return null
    return <ul role="group" className="space-y-px">
      {children.map(entry => <li key={entry.id}>
        {row(entry.label ?? entry.id, entry.count, kind === "objects" && picked(entry.id), () => show({ kind: "objects", types: [entry.id] }), depth)}
        {tree(entry.id, depth + 1, new Set([...seen, entry.id]))}
      </li>)}
    </ul>
  }
  return <nav aria-label={OUTLINE_LABEL} className="space-y-3 p-2 text-sm">
    <section>
      <Sticky className="-mx-2 px-4 pb-1"><h3 className="text-xs font-medium text-muted-foreground uppercase">{TYPES}</h3></Sticky>
      {row(ALL_OBJECTS, outline.objects, kind === "objects" && !query.types?.length, () => show({ kind: "objects" }))}
      {tree(null, 1, new Set())}
    </section>
    <section>
      <Sticky className="-mx-2 px-4 pb-1"><h3 className="text-xs font-medium text-muted-foreground uppercase">{LINK_TYPES}</h3></Sticky>
      {row(ALL_LINKS, outline.links, kind === "links" && !query.types?.length, () => show({ kind: "links" }))}
      <ul className="space-y-px">
        {outline.link_types.map(entry => <li key={entry.id}>{row(entry.label ?? entry.id, entry.count, kind === "links" && picked(entry.id), () => show({ kind: "links", types: [entry.id] }), 1)}</li>)}
      </ul>
    </section>
  </nav>
}
