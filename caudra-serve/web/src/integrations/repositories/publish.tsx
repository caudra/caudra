import { useEffect, useRef, useState } from "react"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { baseName } from "@/lib/paths"
import type { Worktree } from "@/projects/api"
import { useApp, watchFields } from "@/store"
import { useWorkbenchClient } from "#web/workbench/use-worktree"
import { IntegrationFailure } from "../parts"
import type { Owner, RepositorySummary } from "@/integrations/schema"
import { orderedOwners, publishConnections, publishFailure } from "./model"

export type Destination = ReturnType<typeof publishConnections>[number]
type Published = { repository: RepositorySummary; remote: string; added: boolean }

export const PUBLISH_TO = "Publish to"
const useDestinations = watchFields("integrations", "refreshIntegrations")

/** Where `tree` can be published, none while there is no tree to publish. */
export function usePublishDestinations(tree: Worktree | undefined): Destination[] {
  const data = useDestinations(state => state.integrations)
  const refresh = useDestinations(state => state.refreshIntegrations)
  const wanted = tree !== undefined
  useEffect(() => { if (wanted) void refresh() }, [wanted, refresh])
  return tree ? publishConnections(data, tree.remote) : []
}

export function PublishRepository({ tree }: { tree: Worktree }) {
  const destinations = usePublishDestinations(tree)
  const [destination, setDestination] = useState<Destination | null>(null)
  return <>
    {destinations.map(item => <Button key={item.connection.id} variant="ghost" size="sm" className="w-full justify-start text-xs pointer-coarse:min-h-11" title={item.connection.host} onClick={() => setDestination(item)}>{PUBLISH_TO} {item.descriptor.name}</Button>)}
    {destination && <PublishForm tree={tree} destination={destination} close={() => setDestination(null)} />}
  </>
}

export function PublishForm({ tree, destination: { connection, descriptor }, close }: { tree: Worktree; destination: Destination; close: () => void }) {
  const hub = useApp(state => state.integrationsClient)
  const client = useWorkbenchClient(tree.id, tree.node)
  const refresh = useApp(state => state.refreshProjects)
  const [owners, setOwners] = useState<Owner[]>([])
  const [owner, setOwner] = useState("")
  const [name, setName] = useState(baseName(tree.root))
  const [privateRepo, setPrivate] = useState(true)
  const [description, setDescription] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [created, setCreated] = useState<Published | null>(null)
  const pending = useRef(false)
  useEffect(() => {
    let live = true
    void hub.owners(connection.id).then(result => {
      if (!live) return
      const owners = orderedOwners(result.items)
      setOwners(owners); setOwner(owners[0]?.id ?? "")
    }, error => { if (live) setError(error) })
    return () => { live = false }
  }, [hub, connection.id])
  const publish = async () => {
    if (pending.current) return
    pending.current = true; setBusy(true); setError(null)
    let progress = created
    try {
      if (!progress) {
        const refs = await client.refs()
        const remote = refs.remote_names.includes("origin") ? descriptor.id : "origin"
        if (refs.remote_names.includes(remote)) throw new Error(`Remote "${remote}" already exists. Choose another connection to publish this project.`)
        const repository = await hub.createRepository(connection.id, { owner, name: name.trim(), private: privateRepo, description: description.trim() || null })
        progress = { repository, remote, added: false }
        setCreated(progress)
      }
      if (progress.added) {
        await client.push({ remote: progress.remote, set_upstream: true })
      } else {
        const result = await client.publish({ https_url: progress.repository.clone_urls.https, ssh_url: progress.repository.clone_urls.ssh, remote: progress.remote })
        progress = { ...progress, remote: result.remote, added: true }
        setCreated(progress)
        if (!result.pushed) throw new Error(publishFailure(progress.repository.path, result.remote, result.output))
      }
      await refresh()
      close()
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      setError(progress && !progress.added ? new Error(`Created ${progress.repository.path}, but could not publish this checkout: ${message}`) : progress && created?.added ? new Error(publishFailure(progress.repository.path, progress.remote, message)) : error)
    } finally { pending.current = false; setBusy(false) }
  }
  return <Dialog open onOpenChange={value => { if (!value && !busy) close() }}><DialogContent showCloseButton={!busy}>
    <DialogHeader><DialogTitle>{PUBLISH_TO} {descriptor.name}</DialogTitle><DialogDescription>Create a repository on {connection.host} and push this checkout.</DialogDescription></DialogHeader>
    <DialogForm onSubmit={event => { event.preventDefault(); void publish() }}>
      <DialogBody className="space-y-3">
        <fieldset disabled={busy || created !== null} className="space-y-3">
          <label className="grid gap-1 text-sm">Owner<select className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11" value={owner} onChange={event => setOwner(event.target.value)}>{owners.map(owner => <option key={owner.id} value={owner.id}>{owner.login}</option>)}</select></label>
          <label className="grid gap-1 text-sm">Repository name<Input value={name} onChange={event => setName(event.target.value)} required /></label>
          <label className="grid gap-1 text-sm">Description (optional)<Input value={description} onChange={event => setDescription(event.target.value)} /></label>
          <label className="flex min-h-11 items-center gap-2 text-sm"><input type="checkbox" checked={privateRepo} onChange={event => setPrivate(event.target.checked)} />Private</label>
        </fieldset>
        {error !== null && <IntegrationFailure error={error} />}
      </DialogBody>
      <DialogFooter><Button className="pointer-coarse:min-h-11" disabled={busy || !owner || !name.trim()}>{busy ? "Publishing…" : created?.added ? "Retry push" : created ? "Retry publish" : "Publish"}</Button></DialogFooter>
    </DialogForm>
  </DialogContent></Dialog>
}
