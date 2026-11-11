import { useCallback, useEffect, useRef, useState, type FormEvent } from "react"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { useApp } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import type { GitRefs } from "@/workbench/schema"
import type { GitRunner } from "@/workbench/source-control/use-git"
import { IntegrationFailure } from "../parts"
import { IntegrationError, type ChangeRequest, type Repo } from "../schema"
import { useIntegrationRead } from "../use-read"
import { baseRevision, branchPrefill, needsPush, pushRemote } from "./create-model"
import { newestChangeRequest } from "./model"
import { useOpenChangeRequest } from "./open"

export const UNPUBLISHED_BRANCH = "This branch has no upstream and must be pushed before creating a pull request."
export const UNPUSHED_COMMITS = "This branch has unpushed commits and must be pushed before creating a pull request."
const GIT_BUSY = "Wait for the current Git operation to finish."

export type CreationContext = { client: ReturnType<typeof workbenchClient>; refs: GitRefs | null; git: GitRunner }
type Props = Repo & { branch: string; context: CreationContext; refresh: () => void; existing: ChangeRequest | null }

export function CreateRequest({ host, repo, branch, context, refresh, existing }: Props) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.repository({ host, repo }), [client, host, repo])
  const { data, error } = useIntegrationRead(load, !existing)
  const [open, setOpen] = useState(false)
  if (existing) return null
  if (error) return <IntegrationFailure error={error} />
  if (!data?.can_create || branch === data.default_branch || !context.refs || context.refs.current !== branch) return null
  return <>
    <Button variant="ghost" className="w-full justify-start text-xs" disabled={!!context.git.running} onClick={() => setOpen(true)}>Create pull request</Button>
    {open && <CreateRequestForm host={host} repo={repo} branch={branch} context={context} defaultBranch={data.default_branch} close={() => setOpen(false)} refresh={refresh} />}
  </>
}

export function CreateRequestForm({ host, repo, branch, context, defaultBranch, close, refresh }: Omit<Props, "existing"> & { defaultBranch: string; close: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const [base, setBase] = useState(defaultBranch)
  const [title, setTitle] = useState("")
  const [body, setBody] = useState("")
  const [draft, setDraft] = useState(false)
  const [busy, setBusy] = useState(false)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [existing, setExisting] = useState<ChangeRequest | null>(null)
  const edited = useRef({ title: false, body: false })
  const pending = useRef(false)
  const push = context.refs !== null && needsPush(context.refs)
  const revision = baseRevision(context.refs, defaultBranch)
  useEffect(() => {
    let disposed = false
    setLoading(true)
    void branchPrefill(context.client, branch, revision).then(prefill => {
      if (disposed) return
      if (!edited.current.title) setTitle(prefill.title)
      if (!edited.current.body) setBody(prefill.body)
    }, () => {}).finally(() => { if (!disposed) setLoading(false) })
    return () => { disposed = true }
  }, [context.client, branch, revision])
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (pending.current || loading || !title.trim() || !base.trim() || !context.refs || context.git.running) return
    pending.current = true
    setBusy(true)
    setError(null)
    setExisting(null)
    try {
      if (push) {
        let failure: unknown = new Error(GIT_BUSY)
        const pushed = await context.git.run("Push", async () => {
          try { return await context.client.push({ remote: pushRemote(context.refs!), set_upstream: true, force: false }) }
          catch (error) { failure = error; throw error }
        })
        if (!pushed) throw failure
      }
      const created = await client.createChangeRequest({ host, repo }, { head: branch, base: base.trim(), title: title.trim(), body, draft })
      refresh()
      open({ host, repo, number: created.number })
      close()
    } catch (error) {
      setError(error)
      if (error instanceof IntegrationError && error.reason === "conflict") {
        try { setExisting(newestChangeRequest((await client.changeRequests({ host, repo }, { branch, state: "open" })).items)) } catch {}
      }
    } finally { pending.current = false; setBusy(false) }
  }
  return <Dialog open onOpenChange={value => { if (!value && !busy) close() }}>
    <DialogContent showCloseButton={!busy} className="max-h-[90dvh] overflow-auto sm:max-w-xl">
      <DialogHeader><DialogTitle>Create pull request</DialogTitle><DialogDescription>Propose the commits on {branch} for review.</DialogDescription></DialogHeader>
      <form className="space-y-3" onSubmit={event => { void submit(event) }}>
        <fieldset disabled={busy} className="space-y-3">
          <label className="block space-y-1">Base branch<Input value={base} onChange={event => setBase(event.target.value)} required /></label>
          <label className="block space-y-1">Title<Input value={title} onChange={event => { edited.current.title = true; setTitle(event.target.value) }} required /></label>
          <label className="block space-y-1">Description<Textarea value={body} onChange={event => { edited.current.body = true; setBody(event.target.value) }} rows={6} /></label>
          <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={draft} onChange={event => setDraft(event.target.checked)} />Draft</label>
        </fieldset>
        {loading && <p role="status" className="text-xs text-muted-foreground">Reading branch commits…</p>}
        {push && <p className="text-sm">{context.refs?.upstream?.tip ? UNPUSHED_COMMITS : UNPUBLISHED_BRANCH}</p>}
        {error !== null && <IntegrationFailure error={error} />}
        {existing && <Button type="button" variant="outline" onClick={() => { open({ host, repo, number: existing.number }); refresh(); close() }}>Open existing pull request #{existing.number}</Button>}
        <Button type="submit" disabled={busy || loading || !!context.git.running || !title.trim() || !base.trim()}>{busy ? "Creating…" : push ? "Push and create" : "Create pull request"}</Button>
      </form>
    </DialogContent>
  </Dialog>
}
