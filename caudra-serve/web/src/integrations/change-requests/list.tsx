import { useEffect, useRef, useState } from "react"
import { Button } from "@/components/ui/button"
import { useShell } from "@/components/shell"
import { useApp } from "@/store"
import { Section } from "@/workbench/source-control/parts"
import { IntegrationFailure } from "../parts"
import type { ChangeRequest, Repo } from "../schema"
import { useIntegrations } from "../use-integrations"
import { ChangeRequestChip } from "./chip"
import { useOpenChangeRequest } from "./open"
import { RequestBadges } from "./summary"
import type { CreationContext } from "./create"

export function ChangeRequestList({ host, repo, onOpen }: Repo & { onOpen?: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const [state, setState] = useState<"open" | "closed" | "all">("open")
  const [items, setItems] = useState<ChangeRequest[]>([])
  const [cursor, setCursor] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const generation = useRef(0)
  const [attempt, setAttempt] = useState(0)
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
    <label className="flex items-center gap-2 text-xs">State
      <select aria-label="Pull request state" value={state} onChange={event => setState(event.target.value as typeof state)} className="min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
        <option value="open">Open</option><option value="closed">Closed</option><option value="all">All</option>
      </select>
    </label>
    {error !== null && <><IntegrationFailure error={error} /><Button variant="outline" onClick={() => setAttempt(value => value + 1)}>Retry</Button></>}
    <ul className="space-y-1">{items.map(request => <li key={request.number}>
      <Button variant="ghost" className="h-auto w-full flex-wrap justify-start gap-1 whitespace-normal text-left pointer-coarse:min-h-11" onClick={() => { open({ host, repo, number: request.number }); onOpen?.() }}>
        <span>#{request.number} {request.title}</span><RequestBadges request={request} />
      </Button>
    </li>)}</ul>
    {busy && <p role="status" className="text-xs text-muted-foreground">Loading pull requests…</p>}
    {!busy && error === null && items.length === 0 && <p className="text-xs text-muted-foreground">No pull requests.</p>}
    {cursor !== null && <Button variant="outline" disabled={busy} className="pointer-coarse:min-h-11" onClick={() => { void more() }}>Load more</Button>}
  </div>
}

export function RepoPullRequests({ host, repo, branch, initiallyExpanded = false, onOpen, creation }: Repo & { branch: string | null; initiallyExpanded?: boolean; onOpen?: () => void; creation?: CreationContext }) {
  const { data, error } = useIntegrations()
  const { openIntegrations } = useShell()
  const [expanded, setExpanded] = useState(initiallyExpanded)
  const connection = data?.connections.find(connection => connection.host === host)
  if (error) return <IntegrationFailure error={error} />
  if (!data) return null
  if (!connection) return <Button variant="link" className="h-auto justify-start whitespace-normal px-2 text-left text-xs pointer-coarse:min-h-11" onClick={openIntegrations}>Connect {host} to view pull requests</Button>
  const capabilities = data.integrations.find(descriptor => descriptor.id === connection.integration)?.capabilities
  if (!capabilities?.change_requests) return null
  return <div className="border-b py-1">
    {branch && <ChangeRequestChip host={host} repo={repo} branch={branch} onOpen={onOpen} creation={capabilities.create_change_requests ? creation : undefined} />}
    <Section title="Pull requests" open={expanded} toggle={() => setExpanded(value => !value)}>
      {expanded && <ChangeRequestList host={host} repo={repo} onOpen={onOpen} />}
    </Section>
  </div>
}
