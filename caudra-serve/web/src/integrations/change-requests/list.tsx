import { useEffect, useRef, useState } from "react"
import { cn } from "cn"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Button } from "#web/components/ui/button"
import { useShell } from "#web/components/shell"
import { useApp } from "@/store"
import { Section } from "#web/workbench/source-control/parts"
import { IntegrationFailure } from "../parts"
import { connectionForHost } from "@/integrations/connection"
import type { Capabilities, ChangeRequest, Repo } from "@/integrations/schema"
import { useIntegrations } from "../use-integrations"
import { ChangeRequestChip } from "./chip"
import { useOpenChangeRequest, useOpenPullRequests } from "./open"
import { RequestPills, stateIcon } from "./summary"
import type { CreationContext } from "./create"
import { RowQuickActions, useCloseSweep } from "./quick-actions"
import { requestKey } from "./sweep-model"

export function ChangeRequestList({ host, repo, onOpen, capabilities }: Repo & { onOpen?: () => void; capabilities?: Capabilities }) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const openAll = useOpenPullRequests()
  const [state, setState] = useState<"open" | "closed" | "all">("open")
  const [items, setItems] = useState<ChangeRequest[]>([])
  const [cursor, setCursor] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const generation = useRef(0)
  const [attempt, setAttempt] = useState(0)
  const refresh = () => setAttempt(value => value + 1)
  const rows = capabilities ? items.map(request => ({ ref: { host, repo, number: request.number }, request, capabilities })) : []
  const sweep = useCloseSweep(rows, refresh)
  const noun = capabilities?.change_request_noun ?? "change request"
  const sigil = capabilities?.change_request_sigil ?? "#"
  useEffect(() => {
    const current = ++generation.current
    setItems([])
    setCursor(null)
    setBusy(true)
    setError(null)
    void client.changeRequests({ host, repo }, { state }).then(page => {
      if (generation.current === current) { setItems(page.items); setCursor(page.next_cursor) }
    }, error => { if (generation.current === current) setError(error) }).finally(() => { if (generation.current === current) setBusy(false) })
    return () => { generation.current++ }
  }, [client, host, repo, state, attempt])
  const more = async () => {
    if (cursor === null || busy) return
    const current = generation.current
    setBusy(true)
    setError(null)
    try {
      const page = await client.changeRequests({ host, repo }, { state, cursor })
      if (generation.current === current) {
        setItems(previous => [...previous, ...page.items.filter(item => !previous.some(existing => existing.number === item.number))])
        setCursor(page.next_cursor)
      }
    } catch (error) { if (generation.current === current) setError(error) }
    finally { if (generation.current === current) setBusy(false) }
  }
  return <div className="space-y-2 px-2 py-1">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <select aria-label={`${noun[0]!.toUpperCase()}${noun.slice(1)} state`} value={state} onChange={event => { const value = event.target.value; if (value === "open" || value === "closed" || value === "all") setState(value) }} className="h-7 rounded-md border bg-background px-2 text-xs pointer-coarse:min-h-11">
        <option value="open">Open</option><option value="closed">Closed</option><option value="all">All</option>
      </select>
      <Button variant="link" size="xs" className="h-auto p-0 pointer-coarse:min-h-11" onClick={() => { openAll({ host, repo }); onOpen?.() }}>All {noun}s</Button>
    </div>
    {error !== null && <IntegrationFailure error={error} onRetry={refresh} />}
    {sweep.selected && <p role="status" className="text-xs">{sweep.selected.length} selected to close. Release to close them. Escape cancels.</p>}
    <ul className="space-y-1">{items.map(request => {
      const key = requestKey({ host, repo, number: request.number })
      const Icon = stateIcon(request)
      return <li key={request.number} data-close-key={key} className={cn("rounded-md", sweep.selected?.includes(key) && "bg-destructive/10 ring-1 ring-destructive")} onPointerEnter={() => sweep.enter(key)}>
      <Button variant="ghost" className="h-auto w-full flex-wrap justify-start gap-1.5 whitespace-normal py-1.5 text-left pointer-coarse:min-h-11" onClick={() => { open({ host, repo, number: request.number }); onOpen?.() }}>
        <Icon aria-hidden className="text-muted-foreground" /><span>{sigil}{request.number} {request.title}</span><RequestPills request={request} open={false} />
      </Button>
      {capabilities && sweep.visible && <RowQuickActions item={{ ref: { host, repo, number: request.number }, request, capabilities }} sweep={sweep} refresh={refresh} />}
    </li>})}</ul>
    {busy && <p role="status" className="text-xs text-muted-foreground">Loading {noun}s…</p>}
    {!busy && error === null && items.length === 0 && <EmptyState compact className="text-xs">No {noun}s.</EmptyState>}
    {cursor !== null && <Button variant="outline" size="sm" disabled={busy} className="pointer-coarse:min-h-11" onClick={() => { void more() }}>Load more</Button>}
  </div>
}

export function RepoPullRequests({ host, repo, branch, initiallyExpanded = false, onOpen, creation }: Repo & { branch: string | null; initiallyExpanded?: boolean; onOpen?: () => void; creation?: CreationContext }) {
  const { data, error } = useIntegrations()
  const { openIntegrations } = useShell()
  const [expanded, setExpanded] = useState(initiallyExpanded)
  const connection = connectionForHost(data, host)
  if (error) return <IntegrationFailure error={error} />
  if (!data) return null
  if (!connection) return <Button variant="link" className="h-auto justify-start whitespace-normal px-2 text-left text-xs pointer-coarse:min-h-11" onClick={openIntegrations}>Connect {host} to view change requests</Button>
  const capabilities = data.integrations.find(descriptor => descriptor.id === connection.integration)?.capabilities
  if (!capabilities?.change_requests) return null
  const noun = capabilities.change_request_noun ?? "change request"
  return <div className="border-b py-1">
    {branch && <ChangeRequestChip host={host} repo={repo} branch={branch} onOpen={onOpen} creation={capabilities.create_change_requests ? creation : undefined} capabilities={capabilities} />}
    <Section title={`${noun[0]!.toUpperCase()}${noun.slice(1)}s`} open={expanded} toggle={() => setExpanded(value => !value)}>
      {expanded && <ChangeRequestList host={host} repo={repo} onOpen={onOpen} capabilities={capabilities} />}
    </Section>
  </div>
}
