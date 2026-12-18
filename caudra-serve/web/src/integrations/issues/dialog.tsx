import { useCallback, useEffect, useId, useState } from "react"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useShell } from "#web/components/shell"
import { useApp } from "@/store"
import { useWorkbenchClient, useWorktree } from "#web/workbench/use-worktree"
import { IntegrationFailure } from "../parts"
import { issueConnections, sameHost } from "@/integrations/connection"
import { useIntegrations } from "../use-integrations"
import { useIntegrationRead } from "../use-read"
import { ISSUE_REPOSITORY_REQUIRED } from "./model"
import { IssueSearch } from "./search"

type Remote = { host: string; path: string } | null

export function IssuePicker({ remote, close, busy, onBusyChange }: { remote: Remote; close: () => void; busy: boolean; onBusyChange: (busy: boolean) => void }) {
  const id = useId()
  const { data, error } = useIntegrations()
  const selected = useApp(state => state.issueConnection)
  const select = useApp(state => state.setIssueConnection)
  const { openIntegrations } = useShell()
  const connections = data ? issueConnections(data) : []
  const connection = connections.find(connection => connection.id === selected) ?? connections[0]
  useEffect(() => { if (connection && selected !== connection.id) select(connection.id) }, [connection, selected, select])
  const repo = sameHost(connection?.host, remote?.host) ? remote?.path : undefined
  const descriptor = data?.integrations.find(descriptor => descriptor.id === connection?.integration)
  return <div className="space-y-4">
    {error && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading integrations…</p>}
    {data && connections.length === 0 && <><p>Connect a service that supports issues to search here.</p><Button onClick={openIntegrations}>Open Integrations</Button></>}
    {connection && <>
      <label htmlFor={`${id}-connection`}>Connection</label>
      <select id={`${id}-connection`} value={connection.id} disabled={busy} onChange={event => select(event.target.value)} className="block h-11 w-full rounded border bg-background px-3">
        {connections.map(connection => <option key={connection.id} value={connection.id}>{data?.integrations.find(descriptor => descriptor.id === connection.integration)?.name} · {connection.host}{connection.account ? ` · ${connection.account.login}` : ""}</option>)}
      </select>
      {descriptor?.capabilities.issues_need_repository && !repo ? <p>{ISSUE_REPOSITORY_REQUIRED}</p>
        : <IssueSearch key={`${connection.id}:${repo ?? ""}`} connection={connection.id} repo={repo} close={close} busy={busy} onBusyChange={onBusyChange} />}
    </>}
  </div>
}

export default function IssuesDialog({ close, onCloseAutoFocus }: { close: () => void; onCloseAutoFocus: (event: Event) => void }) {
  const worktree = useWorktree()
  const client = useWorkbenchClient(worktree?.id ?? "", worktree?.node)
  const load = useCallback(() => client.status(), [client])
  const { data, error } = useIntegrationRead(load, worktree !== null && !worktree.folder)
  const [busy, setBusy] = useState(false)
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent showCloseButton={!busy} className="sm:max-w-4xl" onCloseAutoFocus={onCloseAutoFocus}
      onEscapeKeyDown={event => { if (event.target instanceof Element && event.target.closest('[data-slot="place-picker"]')) event.preventDefault() }}>
      <DialogHeader><DialogTitle>Find an issue</DialogTitle><DialogDescription>Search connected services and bring an issue into a session.</DialogDescription></DialogHeader>
      <DialogBody className="space-y-4">
        {error !== null && <IntegrationFailure error={error} />}
        <IssuePicker remote={data?.remote ?? null} close={close} busy={busy} onBusyChange={setBusy} />
      </DialogBody>
    </DialogContent>
  </Dialog>
}
