import { useEffect, useId, useRef, useState } from "react"
import { useShallow } from "zustand/react/shallow"
import { ChevronRightIcon, CircleAlertIcon, FolderDownIcon, LoaderCircleIcon, RotateCwIcon, XIcon } from "lucide-react"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { isAbsolute } from "@/lib/paths"
import { randomId } from "@/lib/random-id"
import { FolderPicker } from "#web/projects/folder-picker"
import { machineReachable, nodeLabel, remoteMachines, useApp } from "@/store"
import { IntegrationFailure } from "../parts"
import type { RepositorySummary } from "@/integrations/schema"
import { useIntegrations } from "../use-integrations"
import { repositoryConnections } from "./model"

const SEARCH_DELAY = 250
export const CLONE_FROM_SERVICE = "Clone from a service"
export const PARENT_DIRECTORY = "Parent directory"
export const BROWSE = "Browse…"
export const CLONE_INTO = "Clone into"
export const MORE_OPTIONS = "More options"
export const FOLDER_NAME = "Folder name (optional)"
export const CLONING = "Cloning…"
export const CLONE_FAILED = "Failed"
const CLONE_DETAIL = "Git clones with this machine's credentials."
const CHOOSE = "Choose"

/** The services the page can clone from, none until one is connected. */
function useCloneConnections() {
  const { data } = useIntegrations()
  return repositoryConnections(data)
}

/** Asks for a repository to clone, once a service to clone from is connected. */
export function CloneFromService({ onClick }: { onClick: () => void }) {
  if (!useCloneConnections().length) return null
  return <Button type="button" variant="ghost" className="pointer-coarse:min-h-11" onClick={onClick}>{CLONE_FROM_SERVICE}</Button>
}

/** Clones a repository a service lists into a folder of `node`, starting from `parent`. */
export function CloneForm({ node: initialNode, parent: initialParent, close }: { node: NodeId; parent: string; close: () => void }) {
  const connections = useCloneConnections()
  const client = useApp(state => state.integrationsClient)
  const clone = useApp(state => state.cloneProject)
  const [node, setNode] = useState(initialNode)
  const nodes = useApp(useShallow(state => [SELF_NODE, ...remoteMachines(state).map(machine => machine.id)]))
  const nodeNames = useApp(useShallow(state => nodes.map(node => nodeLabel(state, node))))
  const reachable = useApp(state => machineReachable(state, node))
  const [connection, setConnection] = useState(connections[0]?.connection.id ?? "")
  const [query, setQuery] = useState("")
  const [items, setItems] = useState<RepositorySummary[]>([])
  const [selected, setSelected] = useState<RepositorySummary | null>(null)
  const [cursor, setCursor] = useState<string | null>(null)
  const [parent, setParent] = useState(initialParent)
  const [browsing, setBrowsing] = useState(false)
  const parentId = useId()
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const version = useRef(0)
  const paging = useRef(false)
  useEffect(() => {
    if (!connection) return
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
  return <Dialog open onOpenChange={value => { if (!value) close() }}><DialogContent>
    <DialogHeader><DialogTitle>{CLONE_FROM_SERVICE}</DialogTitle><DialogDescription>{CLONE_DETAIL}</DialogDescription></DialogHeader>
    <DialogForm onSubmit={event => {
      event.preventDefault()
      if (!selected || !parent.trim() || !reachable) return
      void clone({ id: randomId(), https_url: selected.clone_urls.https, ssh_url: selected.clone_urls.ssh, parent: parent.trim(), ...(name.trim() ? { name: name.trim() } : {}) }, node)
      close()
    }}>
      <DialogBody className="space-y-3">
        <label className="grid gap-1 text-sm">Connection<select value={connection} onChange={event => setConnection(event.target.value)} className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11">{connections.map(({ connection, descriptor }) => <option key={connection.id} value={connection.id}>{descriptor.name} · {connection.host}</option>)}</select></label>
        <label className="grid gap-1 text-sm">Search repositories<Input value={query} onChange={event => setQuery(event.target.value)} /></label>
        <div className="max-h-48 space-y-1 overflow-auto" role="group" aria-label="Repositories">{items.map(item => <Button type="button" key={item.path} variant={selected?.path === item.path ? "secondary" : "ghost"} className="w-full justify-start pointer-coarse:min-h-11" aria-pressed={selected?.path === item.path} onClick={() => setSelected(item)}>{item.path}{item.private ? " · Private" : ""}</Button>)}</div>
        {busy && <p role="status" className="text-sm">Searching repositories…</p>}
        {!busy && !items.length && !error && <p className="text-sm text-muted-foreground">No repositories found.</p>}
        {cursor && <Button type="button" variant="ghost" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { void more() }}>Load more</Button>}
        <div className="grid gap-1 text-sm"><label htmlFor={parentId}>{PARENT_DIRECTORY}</label><div className="flex gap-1">
          <Input id={parentId} value={parent} onChange={event => setParent(event.target.value)} placeholder="Absolute path of a directory" required />
          <Button type="button" variant="outline" className="shrink-0 pointer-coarse:min-h-11" disabled={!reachable} onClick={() => setBrowsing(true)}>{BROWSE}</Button>
        </div></div>
        {nodes.length > 1 && <label className="grid gap-1 text-sm">Machine<select value={node} onChange={event => { const selected = nodes.find(node => node === event.target.value); if (selected) setNode(selected) }} className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11">{nodes.map((node, index) => <option key={node} value={node}>{nodeNames[index]}</option>)}</select></label>}
        <Collapsible className="flex flex-col gap-2">
          <CollapsibleTrigger asChild>
            <Button type="button" variant="ghost" size="sm" className="group self-start px-1 text-muted-foreground pointer-coarse:min-h-11">
              <ChevronRightIcon className="transition-transform duration-200 group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
              {MORE_OPTIONS}
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <label className="grid gap-1 text-sm">{FOLDER_NAME}<Input value={name} onChange={event => setName(event.target.value)} placeholder={selected?.path.split("/").at(-1)} /></label>
          </CollapsibleContent>
        </Collapsible>
        {error !== null && <IntegrationFailure error={error} />}
      </DialogBody>
      <DialogFooter><Button className="pointer-coarse:min-h-11" disabled={!selected || !parent.trim() || !reachable}>Clone</Button></DialogFooter>
    </DialogForm>
    {browsing && <FolderPicker node={node} title={CLONE_INTO} action={CHOOSE} {...(isAbsolute(parent.trim()) ? { start: parent.trim() } : {})} pick={async path => { setParent(path); return null }} close={() => setBrowsing(false)} />}
  </DialogContent></Dialog>
}

export function CloningProjects({ node }: { node: NodeId }) {
  const jobs = useApp(useShallow(state => Object.values(state.clones).filter(job => job.node === node)))
  const clone = useApp(state => state.cloneProject)
  const cancel = useApp(state => state.cancelClone)
  const dismiss = useApp(state => state.dismissClone)
  if (!jobs.length) return null
  return <ul className="flex flex-col gap-1.5 px-2 py-1 text-xs">{jobs.map(job => {
    const name = job.request.name ?? job.request.https_url.split("/").at(-1)?.replace(/\.git$/, "") ?? job.request.https_url
    const retry = () => { void clone(job.request, job.node, job.instance) }
    return <ListCard key={job.request.id} className="gap-2 p-2" icon={FolderDownIcon} title={name} data-testid="cloning-project"
      pills={job.running ? <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={CLONING} role="status" /> : job.error && <StatusPill size="sm" tone="error" icon={CircleAlertIcon} label={CLONE_FAILED} />}
      aside={job.running
        ? <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={() => { void cancel(job.request.id) }}>Cancel</Button>
        : job.error && <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={retry}><RotateCwIcon />Retry</Button>}
      menu={!job.running && <RowMenu label={`Actions for ${name}`} actions={[{ label: "Retry", icon: RotateCwIcon, onSelect: retry }, { label: "Dismiss", icon: XIcon, onSelect: () => dismiss(job.request.id) }]} />}
    >
      {job.error && <p role="alert" className="break-words text-destructive">{job.error}</p>}
    </ListCard>
  })}</ul>
}
