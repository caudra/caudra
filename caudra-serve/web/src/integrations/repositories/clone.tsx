import { useEffect, useRef, useState } from "react"
import { useShallow } from "zustand/react/shallow"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { machineReachable, nodeLabel, remoteMachines, useApp } from "@/store"
import { IntegrationFailure } from "../parts"
import type { RepositorySummary } from "../schema"
import { useIntegrations } from "../use-integrations"
import { repositoryConnections } from "./model"

const SEARCH_DELAY = 250

export function CloneFromService({ node }: { node: NodeId }) {
  const { data } = useIntegrations()
  const connections = repositoryConnections(data)
  const [open, setOpen] = useState(false)
  if (!connections.length) return null
  return <>
    <Button type="button" variant="ghost" className="w-full justify-start text-xs pointer-coarse:min-h-11" onClick={() => setOpen(true)}>Clone from a service</Button>
    {open && <CloneForm node={node} connections={connections} close={() => setOpen(false)} />}
  </>
}

function CloneForm({ node: initialNode, connections, close }: { node: NodeId; connections: ReturnType<typeof repositoryConnections>; close: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const clone = useApp(state => state.cloneProject)
  const [node, setNode] = useState(initialNode)
  const nodes = useApp(useShallow(state => [SELF_NODE, ...remoteMachines(state).map(machine => machine.id)]))
  const nodeNames = useApp(useShallow(state => nodes.map(node => nodeLabel(state, node))))
  const reachable = useApp(state => machineReachable(state, node))
  const [connection, setConnection] = useState(connections[0]!.connection.id)
  const [query, setQuery] = useState("")
  const [items, setItems] = useState<RepositorySummary[]>([])
  const [selected, setSelected] = useState<RepositorySummary | null>(null)
  const [cursor, setCursor] = useState<string | null>(null)
  const [parent, setParent] = useState("")
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const version = useRef(0)
  const paging = useRef(false)
  useEffect(() => {
    const current = ++version.current
    setItems([]); setCursor(null); setSelected(null); setError(null); setBusy(true)
    const timer = setTimeout(() => {
      void client.repositories(connection, { query }).then(page => {
        if (current !== version.current) return
        setItems(page.items); setCursor(page.next_cursor)
      }, error => { if (current === version.current) setError(error) }).finally(() => { if (current === version.current) setBusy(false) })
    }, SEARCH_DELAY)
    return () => { clearTimeout(timer); version.current++ }
  }, [client, connection, query])
  const more = async () => {
    if (!cursor || paging.current) return
    const current = version.current
    paging.current = true; setBusy(true); setError(null)
    try {
      const page = await client.repositories(connection, { query, cursor })
      if (current === version.current) { setItems(items => [...new Map([...items, ...page.items].map(item => [item.path, item])).values()]); setCursor(page.next_cursor) }
    } catch (error) { if (current === version.current) setError(error) }
    finally { paging.current = false; if (current === version.current) setBusy(false) }
  }
  return <Dialog open onOpenChange={value => { if (!value) close() }}><DialogContent className="max-h-[90dvh] overflow-auto">
    <DialogHeader><DialogTitle>Clone from a service</DialogTitle><DialogDescription>Git uses this machine's credentials. Enter an absolute path to an allowed parent directory.</DialogDescription></DialogHeader>
    <form className="space-y-3" onSubmit={event => {
      event.preventDefault()
      if (!selected || !parent.trim() || !reachable) return
      void clone({ id: randomId(), https_url: selected.clone_urls.https, ssh_url: selected.clone_urls.ssh, parent: parent.trim(), ...(name.trim() ? { name: name.trim() } : {}) }, node)
      close()
    }}>
      <label className="grid gap-1 text-sm">Connection<select value={connection} onChange={event => setConnection(event.target.value)} className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11">{connections.map(({ connection, descriptor }) => <option key={connection.id} value={connection.id}>{descriptor.name} · {connection.host}</option>)}</select></label>
      <label className="grid gap-1 text-sm">Search repositories<Input value={query} onChange={event => setQuery(event.target.value)} /></label>
      <div className="max-h-48 space-y-1 overflow-auto" role="group" aria-label="Repositories">{items.map(item => <Button type="button" key={item.path} variant={selected?.path === item.path ? "secondary" : "ghost"} className="w-full justify-start pointer-coarse:min-h-11" aria-pressed={selected?.path === item.path} onClick={() => setSelected(item)}>{item.path}{item.private ? " · Private" : ""}</Button>)}</div>
      {busy && <p role="status" className="text-sm">Searching repositories…</p>}
      {!busy && !items.length && !error && <p className="text-sm text-muted-foreground">No repositories found.</p>}
      {cursor && <Button type="button" variant="ghost" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { void more() }}>Load more</Button>}
      <label className="grid gap-1 text-sm">Parent directory<Input value={parent} onChange={event => setParent(event.target.value)} placeholder="Absolute path of a directory" required /></label>
      <label className="grid gap-1 text-sm">Machine<select value={node} onChange={event => { const selected = nodes.find(node => node === event.target.value); if (selected) setNode(selected) }} className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11">{nodes.map((node, index) => <option key={node} value={node}>{nodeNames[index]}</option>)}</select></label>
      <label className="grid gap-1 text-sm">Folder name (optional)<Input value={name} onChange={event => setName(event.target.value)} placeholder={selected?.path.split("/").at(-1)} /></label>
      {error !== null && <IntegrationFailure error={error} />}
      <Button className="pointer-coarse:min-h-11" disabled={!selected || !parent.trim() || !reachable}>Clone</Button>
    </form>
  </DialogContent></Dialog>
}

export function CloningProjects({ node }: { node: NodeId }) {
  const jobs = useApp(useShallow(state => Object.values(state.clones).filter(job => job.node === node)))
  const clone = useApp(state => state.cloneProject)
  const cancel = useApp(state => state.cancelClone)
  const dismiss = useApp(state => state.dismissClone)
  return jobs.map(job => <div key={job.request.id} className="space-y-1 px-2 py-1 text-xs" data-testid="cloning-project">
    <p>{job.request.name ?? job.request.https_url.split("/").at(-1)?.replace(/\.git$/, "")}</p>
    {job.running && <p role="status">Cloning…</p>}
    {job.error && <p role="alert" className="break-words text-destructive">{job.error}</p>}
    {job.running ? <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={() => { void cancel(job.request.id) }}>Cancel</Button> : <>
      <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={() => { void clone(job.request, job.node, job.instance) }}>Retry</Button>
      <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={() => dismiss(job.request.id)}>Dismiss</Button>
    </>}
  </div>)
}
