import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { useApp } from "@/store"
import { IntegrationFailure, PersonLabel } from "../parts"
import type { Issue } from "@/integrations/schema"
import { IssueDetailPane } from "./detail"

export const ISSUE_SEARCH_DELAY = 250

export function IssueSearch({ connection, repo, close, busy, onBusyChange }: { connection: string; repo?: string; close: () => void; busy: boolean; onBusyChange: (busy: boolean) => void }) {
  const id = useId()
  const client = useApp(state => state.integrationsClient)
  const [query, setQuery] = useState("")
  const [search, setSearch] = useState("")
  const [items, setItems] = useState<Issue[]>([])
  const [cursor, setCursor] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [attempt, setAttempt] = useState(0)
  const [selection, setSelection] = useState(0)
  const [detail, setDetail] = useState<string | null>(null)
  const generation = useRef(0)
  const list = useRef<HTMLDivElement>(null)
  const waiting = query.trim() !== search
  useEffect(() => {
    const timer = setTimeout(() => setSearch(query.trim()), ISSUE_SEARCH_DELAY)
    return () => clearTimeout(timer)
  }, [query])
  useEffect(() => {
    const current = ++generation.current
    setItems([])
    setCursor(null)
    setError(null)
    setLoading(true)
    void client.issues(connection, { query: search, repo }).then(page => {
      if (generation.current === current) { setItems(page.items); setCursor(page.next_cursor) }
    }, error => { if (generation.current === current) setError(error) }).finally(() => { if (generation.current === current) setLoading(false) })
    return () => { generation.current++ }
  }, [client, connection, repo, search, attempt])
  useEffect(() => { list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" }) }, [selection])
  const more = async () => {
    if (!cursor || loading || waiting) return
    const current = generation.current
    setLoading(true)
    setError(null)
    try {
      const page = await client.issues(connection, { query: search, repo, cursor })
      if (generation.current === current) {
        setItems(previous => [...previous, ...page.items.filter(item => !previous.some(existing => existing.key === item.key))])
        setCursor(page.next_cursor)
      }
    } catch (error) { if (generation.current === current) setError(error) }
    finally { if (generation.current === current) setLoading(false) }
  }
  const keydown = (event: KeyboardEvent) => {
    if (waiting || busy || items.length === 0) return
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      setSelection(index => Math.max(0, Math.min(items.length - 1, index + (event.key === "ArrowDown" ? 1 : -1))))
    } else if (event.key === "Enter") {
      event.preventDefault()
      if (items[selection]) setDetail(items[selection].key)
    }
  }
  return <div className="space-y-4">
    <div className="space-y-1">
      <label htmlFor={`${id}-search`} className="text-sm">Search issues</label>
      <Input id={`${id}-search`} role="combobox" aria-expanded={items.length > 0 && !waiting} aria-controls={`${id}-results`} aria-autocomplete="list" aria-activedescendant={!waiting && items[selection] ? `${id}-result-${selection}` : undefined} value={query} disabled={busy} onChange={event => { setQuery(event.target.value); setSelection(0); setDetail(null) }} onKeyDown={keydown} placeholder="Search by key or text" />
      {!query.trim() && <p className="text-xs text-muted-foreground">Open issues assigned to you.</p>}
    </div>
    <div className={detail ? "grid min-w-0 gap-4 md:grid-cols-2" : "space-y-2"}>
      <div className="min-w-0 space-y-2">
        {error !== null && <><IntegrationFailure error={error} /><Button variant="outline" onClick={() => setAttempt(value => value + 1)}>Retry</Button></>}
        <div ref={list} id={`${id}-results`} role="listbox" aria-label="Issues" className="max-h-72 space-y-1 overflow-auto" onKeyDown={keydown}>
          {!waiting && items.map((issue, index) => <button type="button" role="option" key={issue.key} id={`${id}-result-${index}`} aria-selected={index === selection} tabIndex={-1} disabled={busy} className="w-full space-y-1 rounded border p-3 text-left text-sm aria-selected:bg-accent pointer-coarse:min-h-11" onClick={() => { setSelection(index); setDetail(issue.key) }}>
            <span className="block font-medium">{issue.key}: {issue.title}</span>
            <span className="flex flex-wrap items-center gap-2"><Badge variant={issue.done ? "secondary" : "outline"} className={issue.done ? "text-muted-foreground" : undefined}>{issue.state}</Badge>{issue.kind && <span>{issue.kind}</span>}</span>
            <span className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">{issue.assignee ? <PersonLabel person={issue.assignee} /> : "Unassigned"}<time dateTime={issue.updated_at}>{new Date(issue.updated_at).toLocaleString()}</time></span>
          </button>)}
        </div>
        {(waiting || loading) && <p role="status">Loading issues…</p>}
        {!waiting && !loading && error === null && items.length === 0 && <p>No issues found.</p>}
        {cursor && !waiting && <Button variant="outline" disabled={loading || busy} onClick={() => { void more() }}>Load more</Button>}
      </div>
      {detail && <IssueDetailPane key={detail} connection={connection} issueKey={detail} repo={repo} close={close} onBusyChange={onBusyChange} />}
    </div>
  </div>
}
