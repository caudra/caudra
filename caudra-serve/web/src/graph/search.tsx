import { useId, useState, type KeyboardEvent } from "react"
import { SearchIcon } from "lucide-react"

import { Input } from "#web/components/ui/input"
import { nodeName, typeName } from "@/graph/focus"
import type { GraphNode, Hits, Outline } from "@/graph/schema"
import { NO_HITS } from "./graph-words"
import { useRead } from "./use-read"

const MAX_HITS = 20

type SearchProps = {
  /** The hits for `text`, cancelled by `signal`. */
  search: (text: string, limit: number, signal: AbortSignal) => Promise<Hits>
  /** Changes whenever the same text could find other hits: another view, revision or version. */
  scope: string
  outline: Outline | null
  label: string
  placeholder: string
  /** Called with the hit picked, and whether Shift asks to add it to what is picked already. */
  pick: (node: GraphNode, add: boolean) => void
  hint?: string
  testId?: string
}

/** A search box whose ranked hits list below it as a combobox: arrows move through them, Enter
 * picks one and Shift+Enter adds it, Escape closes the list. */
export function GraphSearch({ search, scope, outline, label, placeholder, pick, hint, testId }: SearchProps) {
  const [text, setText] = useState("")
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(0)
  const list = useId()
  const described = useId()
  const query = text.trim()
  const hits = useRead(query ? JSON.stringify([scope, query]) : null, signal => search(query, MAX_HITS, signal))
  const items = hits.kind === "ready" ? hits.data.items : []
  const expanded = open && query !== "" && hits.kind !== "idle"
  const choose = (index: number, add: boolean) => {
    const hit = items[index]
    if (!hit) return
    pick(hit.node, add)
    if (!add) {
      setText("")
      setOpen(false)
    }
  }
  const keyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      setOpen(true)
      if (items.length) setActive(current => (current + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length)
    } else if (event.key === "Enter" && expanded) {
      event.preventDefault()
      choose(active, event.shiftKey)
    } else if (event.key === "Escape" && expanded) {
      event.preventDefault()
      setOpen(false)
    }
  }
  return <div className="relative min-w-48 flex-1" data-testid={testId}>
    <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
    <Input
      role="combobox" aria-label={label} aria-expanded={expanded} aria-controls={list} aria-autocomplete="list"
      aria-activedescendant={expanded && items[active] ? `${list}-${active}` : undefined} aria-describedby={hint ? described : undefined}
      className="h-8 pl-7 text-sm pointer-coarse:h-11" placeholder={placeholder} value={text} autoComplete="off" spellCheck={false}
      onChange={event => { setText(event.target.value); setActive(0); setOpen(true) }} onKeyDown={keyDown} onFocus={() => setOpen(true)}
      onBlur={event => { if (!event.currentTarget.parentElement?.contains(event.relatedTarget)) setOpen(false) }}
    />
    {hint && <span id={described} className="sr-only">{hint}</span>}
    <ul id={list} role="listbox" aria-label={label} hidden={!expanded} className="absolute inset-x-0 top-full z-30 mt-1 max-h-72 overflow-y-auto rounded-md border bg-popover p-1 text-sm shadow-md">
      {items.map((hit, index) => <li
        key={hit.node.id} id={`${list}-${index}`} role="option" aria-selected={index === active} tabIndex={-1}
        className="flex cursor-pointer items-baseline gap-2 rounded px-2 py-1 aria-selected:bg-accent pointer-coarse:py-2.5"
        onMouseDown={event => event.preventDefault()} onMouseEnter={() => setActive(index)} onClick={event => choose(index, event.shiftKey)}
      >
        <span className="min-w-0 truncate">{nodeName(hit.node)}</span>
        <span className="ml-auto shrink-0 truncate text-xs text-muted-foreground">{hit.node.types.map(type => typeName(outline, type)).join(", ")}</span>
      </li>)}
      {hits.kind === "ready" && items.length === 0 && <li role="presentation" className="px-2 py-1 text-muted-foreground">{NO_HITS}</li>}
      {hits.kind === "failed" && <li role="presentation" className="px-2 py-1 text-destructive">{hits.error}</li>}
    </ul>
  </div>
}
