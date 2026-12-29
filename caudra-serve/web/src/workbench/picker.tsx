import { useEffect, useMemo, useRef, useState } from "react"

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { SearchLink } from "#web/lib/layout"
import type { Worktree } from "@/projects/api"
import { sendSearch } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import type { Socket } from "@/transport/socket"
import { useOpenInTab } from "./open"
import { Replacements } from "./replace"
import type { SearchRequest, WorkbenchEvent } from "@/workbench/schema"
import { keyOf, useNoWorktreeReason, useWorkbenchClient, useWorktree, worktreeRefOf } from "./use-worktree"
import { WorktreeChoice } from "./worktree-choice"
import "./workbench.css"

const SEARCH_DELAY = 180
const MAX_HITS = 5000
type Hit = Extract<WorkbenchEvent, { type: "hit" }>
export type PickerKind = "quick" | "search"

export default function WorkbenchPicker({ kind, link, close }: { kind: PickerKind; link?: SearchLink; close: () => void }) {
  const worktree = useWorktree()
  const reason = useNoWorktreeReason()
  const [busy, setBusy] = useState(false)
  const title = kind === "quick" ? "Quick open" : "Search project"
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="workbench wb-picker flex max-h-[85dvh] flex-col sm:max-w-xl" showCloseButton={!busy}>
      <DialogHeader><DialogTitle>{title}</DialogTitle><DialogDescription className="break-all">{worktree ? worktree.root : reason}</DialogDescription></DialogHeader>
      {worktree ? <Picker key={keyOf(worktree)} worktree={worktree} kind={kind} link={link} close={close} busy={busy} setBusy={setBusy} /> : <WorktreeChoice />}
    </DialogContent>
  </Dialog>
}

function Picker({ worktree, kind, link = {}, close, busy, setBusy }: { worktree: Worktree; kind: PickerKind; link?: SearchLink; close: () => void; busy: boolean; setBusy: (busy: boolean) => void }) {
  const client = useWorkbenchClient(worktree.id, worktree.node)
  const openInTab = useOpenInTab()
  const [query, setQuery] = useState(link.search ?? "")
  const [replacing, setReplacing] = useState(false)
  const [replacement, setReplacement] = useState("")
  const [ignored, setIgnored] = useState(link.ignored ?? false)
  const [options, setOptions] = useState<Pick<SearchRequest, "regex" | "case_sensitive" | "whole_word" | "include" | "exclude">>(
    { regex: link.regex, case_sensitive: link.case, whole_word: link.word, include: link.include, exclude: link.exclude })
  const [paths, setPaths] = useState<string[]>([])
  const [hits, setHits] = useState<Hit[]>([])
  const [phase, setPhase] = useState("Type to search")
  const [error, setError] = useState<string | null>(null)
  const [selection, setSelection] = useState(0)
  const run = useRef(0)
  const socket = useRef<Socket | null>(null)
  const results = useRef<HTMLDivElement>(null)
  const groups = useMemo(() => {
    const grouped = new Map<string, Hit[]>()
    for (const hit of hits) grouped.set(hit.path, [...grouped.get(hit.path) ?? [], hit])
    return grouped
  }, [hits])
  const locations = kind === "quick" ? paths.map(path => ({ path, line: 1 })) : [...groups.values()].flat()
  const open = (path: string, line = 1) => { openInTab.file(worktreeRefOf(worktree), path, { line }); close() }
  const replacementRequest = { query, replacement, include_ignored: ignored, ...options }

  useEffect(() => {
    const id = ++run.current
    setSelection(0)
    setPaths([])
    setHits([])
    setError(null)
    if (replacing) return
    if (kind === "search" && !query) { setPhase("Type to search"); return }
    setPhase("Searching…")
    let disposed = false
    let connection: Socket | undefined
    let frame: number | undefined
    let pending: Hit[] = []
    const flush = () => {
      frame = undefined
      if (!disposed && run.current === id) {
        const batch = pending
        pending = []
        setHits(hits => [...hits, ...batch].slice(0, MAX_HITS))
      }
    }
    const timer = setTimeout(() => {
      if (kind === "quick") {
        void client.quickOpen(query, ignored).then(paths => {
          if (!disposed) { setPaths(paths); setPhase(paths.length === 0 ? "No matching files" : `${paths.length} files`) }
        }).catch(error => { if (!disposed) { setError(errorMessage(error)); setPhase("Search failed") } })
        return
      }
      void client.connect("search", event => {
        if (disposed || run.current !== id) return
        if (event.type === "ready") {
          if (connection) sendSearch(connection, { op: "search", id, query, include_ignored: ignored, ...options })
        } else if (event.type === "hit" && event.id === id) {
          pending.push(event)
          frame ??= requestAnimationFrame(flush)
        } else if (event.type === "done" && event.id === id) {
          flush()
          setPhase(event.truncated ? "Result limit reached. Narrow your search." : event.cancelled ? "Search cancelled" : "Search complete")
        } else if (event.type === "error") { setError(event.error); setPhase("Search failed") }
      }, window.location.origin).then(next => {
        connection = next
        socket.current = next
        if (disposed) { next.close(); return }
        next.addEventListener("close", () => { if (!disposed) { setPhase("Search disconnected"); setError("The search connection closed. Change the query to retry.") } })
      }).catch(error => { if (!disposed) { setError(errorMessage(error)); setPhase("Search failed") } })
    }, SEARCH_DELAY)
    return () => {
      disposed = true
      clearTimeout(timer)
      if (frame !== undefined) cancelAnimationFrame(frame)
      if (connection?.readyState === WebSocket.OPEN) sendSearch(connection, { op: "cancel", id })
      connection?.close()
      if (socket.current === connection) socket.current = null
    }
  }, [client, kind, query, ignored, options, replacing])
  useEffect(() => { results.current?.querySelector(`[data-result="${selection}"]`)?.scrollIntoView({ block: "nearest" }) }, [selection])

  let index = 0
  return <>
    <fieldset disabled={busy} className="grid shrink-0 gap-3">
    <div className="flex items-center gap-2">
      {kind === "search" && <button className="wb-action shrink-0 border" aria-label={replacing ? "Hide replace" : "Show replace"} aria-expanded={replacing} onClick={() => setReplacing(value => !value)}>{replacing ? "−" : "+"}</button>}
    <Input autoFocus aria-label={kind === "quick" ? "File name" : "Search query"} value={query} placeholder={kind === "quick" ? "Find a file…" : "Search file contents…"} onChange={event => setQuery(event.target.value)} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false}
      onKeyDown={event => {
        if (replacing) return
        if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setSelection(current => Math.max(0, Math.min(locations.length - 1, current + (event.key === "ArrowDown" ? 1 : -1)))) }
        if (event.key === "Enter" && locations[selection]) { event.preventDefault(); open(locations[selection].path, locations[selection].line) }
      }} />
    </div>
    {replacing && <div className="flex flex-col gap-1"><Input aria-label="Replacement text" placeholder="Replace with…" value={replacement} onChange={event => setReplacement(event.target.value)} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} />{options.regex && <p className="text-xs text-muted-foreground">Capture groups use $1 or {"${name}"}. Use $$ for a literal $.</p>}</div>}
    <div className="flex flex-wrap gap-x-4 text-xs">
      {kind === "search" && ([['regex', 'Regex'], ['case_sensitive', 'Match case'], ['whole_word', 'Whole word']] as const).map(([key, label]) => <label className="flex min-h-11 items-center gap-2" key={key}><input type="checkbox" checked={options[key] ?? false} onChange={event => setOptions(options => ({ ...options, [key]: event.target.checked }))} />{label}</label>)}
      <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={ignored} onChange={event => setIgnored(event.target.checked)} />Include ignored</label>
    </div>
    {kind === "search" && <div className="flex gap-2"><Input aria-label="Include glob" placeholder="Include, e.g. **/*.rs" value={options.include ?? ""} onChange={event => setOptions(options => ({ ...options, include: event.target.value }))} /><Input aria-label="Exclude glob" placeholder="Exclude, e.g. target/**" value={options.exclude ?? ""} onChange={event => setOptions(options => ({ ...options, exclude: event.target.value }))} /></div>}
    </fieldset>
    {replacing ? <Replacements key={JSON.stringify(replacementRequest)} hostKey={keyOf(worktree)} client={client} request={replacementRequest} busy={busy} setBusy={setBusy} close={close} /> : <>
    <div className="flex items-center justify-between text-xs text-muted-foreground"><span role="status">{phase}{hits.length > 0 ? ` · ${hits.length} matches` : ""}</span>{kind === "search" && phase === "Searching…" && <button className="wb-action" onClick={() => { if (socket.current?.readyState === WebSocket.OPEN) sendSearch(socket.current, { op: "cancel", id: run.current }) }}>Cancel search</button>}</div>
    {error && <p role="alert" className="wb-error">{error}</p>}
    <div ref={results} className="min-h-0 overflow-auto overscroll-contain has-[h3]:scroll-pt-8" aria-label="Search results">
      {kind === "quick" ? paths.map((path, index) => <button key={path} data-result={index} className={`block min-h-11 w-full truncate rounded px-3 text-left text-sm ${selection === index ? "bg-accent" : "hover:bg-accent"}`} onClick={() => open(path)}>{path}</button>) : [...groups].map(([path, hits]) => <section key={path} className="mb-3">
        <h3 className="sticky top-0 truncate bg-popover py-2 text-xs font-medium" title={path}>{path}</h3>
        {hits.map(hit => {
          const position = index++
          const chars = [...hit.text]
          return <button key={`${hit.line}:${hit.start}:${hit.end}`} data-result={position} className={`flex min-h-11 w-full items-start gap-3 rounded px-2 py-3 text-left font-mono text-xs ${selection === position ? "bg-accent" : "hover:bg-accent"}`} onClick={() => open(hit.path, hit.line)}>
            <span className="text-muted-foreground">{hit.line}</span><span className="min-w-0 break-all">{chars.slice(0, hit.start).join("")}<mark>{chars.slice(hit.start, hit.end).join("")}</mark>{chars.slice(hit.end).join("")}</span>
          </button>
        })}
      </section>)}
    </div>
    </>}
  </>
}
