import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react"
import { SearchQuery } from "@codemirror/search"
import { CaseSensitiveIcon, ChevronDownIcon, ChevronUpIcon, RegexIcon, WholeWordIcon, XIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { findMatches, type DiffMode } from "./find"
import type { DiffModel } from "./model"

const OPTIONS = [
  { key: "caseSensitive", label: "Match case", Icon: CaseSensitiveIcon },
  { key: "wholeWord", label: "Whole word", Icon: WholeWordIcon },
  { key: "regexp", label: "Regular expression", Icon: RegexIcon },
] as const
const TARGET = "min-h-11 min-w-11"

export function useDiffFind(old: string, next: string, model: DiffModel, mode: DiffMode) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState(() => new SearchQuery({ search: "" }))
  const [index, setIndex] = useState(0)
  const [revision, setRevision] = useState(0)
  const input = useRef<HTMLInputElement>(null)
  const origin = useRef<HTMLElement | null>(null)
  const result = useMemo(() => findMatches(old, next, model, mode, open ? query : new SearchQuery({ search: "" })), [old, next, model, mode, open, query])
  const current = Math.min(index, Math.max(0, result.matches.length - 1))
  const show = (target = document.activeElement) => {
    if (!open) origin.current = target instanceof HTMLElement ? target : null
    setOpen(true)
    input.current?.focus()
    input.current?.select()
    setRevision(value => value + 1)
  }
  const close = () => {
    setOpen(false)
    const target = origin.current?.isConnected ? origin.current : input.current?.closest(".dv")?.querySelector<HTMLElement>(".cm-content")
    target?.focus()
  }
  const update = (query: SearchQuery) => { setQuery(query); setIndex(0); setRevision(value => value + 1) }
  const step = (direction: number) => {
    if (!result.matches.length) return
    setIndex((current + direction + result.matches.length) % result.matches.length)
    setRevision(value => value + 1)
  }
  const keyDown = (event: KeyboardEvent) => {
    const mod = /Mac|iPhone|iPad/.test(navigator.platform) ? event.metaKey : event.ctrlKey
    if (mod && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "f") show()
    else if (open && event.key === "Escape") close()
    else if (open && (event.key === "F3" || (event.key === "Enter" && event.target === input.current))) step(event.shiftKey ? -1 : 1)
    else return
    event.preventDefault()
    event.stopPropagation()
  }
  useEffect(() => { if (open) { input.current?.focus(); input.current?.select() } }, [open])
  return { open, query, input, result, current, match: result.matches[current], revision, show, close, update, step, keyDown }
}

export function FindBar({ find }: { find: ReturnType<typeof useDiffFind> }) {
  const { query, result, current } = find
  return <div role="search" aria-label="Find in diff" className="dv-find flex min-w-0 flex-wrap items-center gap-1 max-sm:basis-full">
    <input ref={find.input} aria-label="Find in diff" aria-invalid={result.invalid} placeholder="Find in diff" value={query.search}
      className="min-h-11 w-36 min-w-28 flex-1 rounded border bg-background px-2 text-base text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
      onChange={event => find.update(new SearchQuery({ ...query, search: event.target.value }))} />
    {OPTIONS.map(({ key, label, Icon }) => <Button key={key} variant="ghost" size="icon-sm" className={TARGET} aria-label={label} title={label} aria-pressed={query[key]} onClick={() => find.update(new SearchQuery({ ...query, [key]: !query[key] }))}><Icon /></Button>)}
    <div className="flex items-center gap-1">
      <span role="status" aria-live="polite" className="whitespace-nowrap px-1">{result.invalid ? "Invalid regular expression" : `${result.matches.length ? current + 1 : 0} of ${result.matches.length}${result.capped ? "+" : ""}`}</span>
      <Button variant="ghost" size="icon-sm" className={TARGET} aria-label="Previous match" title="Previous match (Shift+Enter)" disabled={!result.matches.length} onClick={() => find.step(-1)}><ChevronUpIcon /></Button>
      <Button variant="ghost" size="icon-sm" className={TARGET} aria-label="Next match" title="Next match (Enter)" disabled={!result.matches.length} onClick={() => find.step(1)}><ChevronDownIcon /></Button>
      <Button variant="ghost" size="icon-sm" className={TARGET} aria-label="Close find" title="Close find (Escape)" onClick={find.close}><XIcon /></Button>
    </div>
  </div>
}
