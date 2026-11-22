import { useCallback, useEffect, useRef, useState, type FormEvent } from "react"
import { useShallow } from "zustand/react/shallow"
import { CHANGE_REQUEST_COMPOSE_FEATURE } from "@/acp/meta"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { MarkdownTextarea } from "../markdown-textarea"
import { IntegrationContentProvider } from "../content"
import { everyProject, featuresOf, sessionFeatures, useApp } from "@/store"
import { nodeOf } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import type { workbenchClient } from "@/workbench/client"
import type { GitRefs } from "@/workbench/schema"
import type { GitRunner } from "#web/workbench/source-control/use-git"
import { keyOf } from "#web/workbench/use-worktree"
import { IntegrationFailure } from "../parts"
import { IntegrationError, type Capabilities, type ChangeRequest, type Repo } from "@/integrations/schema"
import { useIntegrationRead } from "../use-read"
import { baseRevision, branchPrefill, composeSession, needsPush, pushRemote, replacementNeeded } from "./create-model"
import { useInlineConfirm } from "./use-inline-confirm"
import { newestChangeRequest } from "./model"
import { useOpenChangeRequest } from "./open"
import { requestNames } from "./naming"

export const unpublishedBranch = (noun: string) => `This branch has no upstream and must be pushed before creating a ${noun}.`
export const unpushedCommits = (noun: string) => `This branch has unpushed commits and must be pushed before creating a ${noun}.`
const GIT_BUSY = "Wait for the current Git operation to finish."
const NO_TEMPLATES = { files: [], directories: [], preferred: null }

export type CreationContext = { client: ReturnType<typeof workbenchClient>; refs: GitRefs | null; git: GitRunner; worktree?: Worktree }
type Props = Repo & { branch: string; context: CreationContext; refresh: () => void; existing: ChangeRequest | null; capabilities?: Capabilities }

export function CreateRequest({ host, repo, branch, context, refresh, existing, capabilities }: Props) {
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.repository({ host, repo }), [client, host, repo])
  const { data, error } = useIntegrationRead(load, !existing)
  const [open, setOpen] = useState(false)
  const { noun } = requestNames(capabilities)
  if (existing) return null
  if (error) return <IntegrationFailure error={error} />
  if (!data?.can_create || branch === data.default_branch || !context.refs || context.refs.current !== branch) return null
  return <>
    <Button variant="ghost" className="w-full justify-start text-xs pointer-coarse:min-h-11" disabled={!!context.git.running} onClick={() => setOpen(true)}>Create {noun}</Button>
    {open && <CreateRequestForm host={host} repo={repo} branch={branch} context={context} defaultBranch={data.default_branch} close={() => setOpen(false)} refresh={refresh} capabilities={capabilities} />}
  </>
}

export function CreateRequestForm({ host, repo, branch, context, defaultBranch, close, refresh, capabilities }: Omit<Props, "existing"> & { defaultBranch: string; close: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const open = useOpenChangeRequest()
  const { noun, sigil } = requestNames(capabilities)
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
  const projects = useApp(useShallow(everyProject))
  const named = (tree: Worktree) => context.worktree ? keyOf(tree) === keyOf(context.worktree) : tree.id === context.client.worktreeId
  const tree = projects.flatMap(project => project.worktrees ?? []).find(named) ?? context.worktree ?? null
  const session = useApp(useShallow(state => composeSession(tree, state.activeSessionId, state.sessions, state.known)))
  const supported = useApp(state => session !== null && (state.sessions[session.id] ? sessionFeatures(state, session.id) : featuresOf(state, nodeOf(session), session.instance)).includes(CHANGE_REQUEST_COMPOSE_FEATURE))
  const compose = useApp(state => state.composeChangeRequest)
  const [templates, setTemplates] = useState<{ name: string; path: string; body: string }[]>([])
  const [template, setTemplate] = useState("")
  const [generating, setGenerating] = useState(false)
  const generation = useRef<AbortController | null>(null)
  const original = useRef({ title: "", body: "" })
  const fields = useRef({ title, body })
  fields.current = { title, body }
  const [generated, setGenerated] = useState<{ title: string; body: string } | null>(null)
  const applyGenerated = (text: { title: string; body: string }) => {
    setTitle(text.title); setBody(text.body); original.current = text
    edited.current = { title: true, body: true }; setGenerated(null)
  }
  const replace = useInlineConfirm(() => { if (generated) applyGenerated(generated) })
  useEffect(() => () => generation.current?.abort(), [])
  const generate = async () => {
    if (!session || !supported || generation.current) return
    const controller = new AbortController()
    generation.current = controller
    setGenerating(true); setGenerated(null); setError(null)
    try {
      const text = await compose(session, { base: baseRevision(context.refs, base), head: branch, noun, ...(template ? { template: templates.find(item => item.path === template)?.body } : {}) }, controller.signal)
      if (controller.signal.aborted) return
      if (replacementNeeded(fields.current, original.current)) setGenerated(text)
      else applyGenerated(text)
    } catch (error) { if (!controller.signal.aborted) setError(error) }
    finally { if (generation.current === controller) { generation.current = null; setGenerating(false) } }
  }
  const push = context.refs !== null && needsPush(context.refs)
  const revision = baseRevision(context.refs, base)
  const locations = capabilities?.change_request_templates ?? NO_TEMPLATES
  useEffect(() => {
    let disposed = false
    setLoading(true)
    void Promise.all([
      branchPrefill(context.client, branch, baseRevision(context.refs, defaultBranch)).catch(() => ({ title: "", body: "" })),
      locations.files.length || locations.directories.length ? context.client.templates(revision, locations) : Promise.resolve({ items: [] }),
    ]).then(([prefill, found]) => {
      if (disposed) return
      setTemplates(found.items); setTemplate(found.items[0]?.path ?? "")
      const text = { title: prefill.title, body: found.items[0]?.body ?? prefill.body }
      if (!edited.current.title) { setTitle(text.title); original.current.title = text.title }
      if (!edited.current.body) { setBody(text.body); original.current.body = text.body }
    }, error => { if (!disposed) setError(error) }).finally(() => { if (!disposed) setLoading(false) })
    return () => { disposed = true }
  }, [context.client, context.refs, defaultBranch, branch, revision, locations])
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (pending.current || loading || generating || !title.trim() || !base.trim() || !context.refs || context.git.running) return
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
  return <IntegrationContentProvider host={host} repo={repo} capabilities={capabilities}><Dialog open onOpenChange={value => { if (!value && !busy) close() }}>
    <DialogContent showCloseButton={!busy} className="sm:max-w-xl">
      <DialogHeader><DialogTitle>Create {noun}</DialogTitle><DialogDescription>Propose the commits on {branch} for review.</DialogDescription></DialogHeader>
      <DialogForm onSubmit={event => { void submit(event) }}>
        <DialogBody className="space-y-3">
          <fieldset disabled={busy} className="space-y-3">
            <label className="block space-y-1">Base branch<Input value={base} disabled={generating} onChange={event => { setGenerated(null); setBase(event.target.value) }} required /></label>
            <label className="block space-y-1">Title<Input value={title} onChange={event => { edited.current.title = true; setTitle(event.target.value) }} required /></label>
            {templates.length > 1 && <label className="grid gap-1 text-sm">Template<select className="h-9 rounded-md border bg-background px-2 pointer-coarse:min-h-11" value={template} disabled={generating} onChange={event => {
              const selected = templates.find(item => item.path === event.target.value)
              setTemplate(event.target.value)
              if (selected) { setBody(selected.body); original.current.body = selected.body; edited.current.body = true }
            }}>{templates.map(item => <option key={item.path} value={item.path}>{item.name}</option>)}</select></label>}
            <label className="block space-y-1">Description<MarkdownTextarea aria-label="Description" value={body} onValueChange={body => { edited.current.body = true; setBody(body) }} rows={6} /></label>
            <div className="flex items-center gap-2">
              <span title={!session ? "Open a session in this worktree to generate text" : !supported ? "This session does not support generating text" : undefined}><Button type="button" variant="outline" className="pointer-coarse:min-h-11" disabled={!session || !supported || !base || loading || generating} onClick={() => { void generate() }}>{generating ? "Generating…" : "Generate"}</Button></span>
              {generating && <Button type="button" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => { generation.current?.abort(); generation.current = null; setGenerating(false) }}>Cancel</Button>}
            </div>
            {generated && <div className="flex flex-wrap items-center gap-2 text-sm"><span>Replace the title and description you wrote?</span><Button type="button" variant="outline" className="pointer-coarse:min-h-11" ref={replace.ref} onClick={replace.onClick} onBlur={replace.onBlur}>{replace.armed ? "Confirm replace?" : "Replace"}</Button><Button type="button" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setGenerated(null)}>Keep mine</Button></div>}
            <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={draft} onChange={event => setDraft(event.target.checked)} />Draft</label>
          </fieldset>
          {loading && <p role="status" className="text-xs text-muted-foreground">Reading branch commits…</p>}
          {push && <p className="text-sm">{context.refs?.upstream?.tip ? unpushedCommits(noun) : unpublishedBranch(noun)}</p>}
          {error !== null && <IntegrationFailure error={error} />}
        </DialogBody>
        <DialogFooter>
          {existing && <Button type="button" variant="outline" className="pointer-coarse:min-h-11" onClick={() => { open({ host, repo, number: existing.number }); refresh(); close() }}>Open existing {noun} {sigil}{existing.number}</Button>}
          <Button type="submit" className="pointer-coarse:min-h-11" disabled={busy || loading || generating || !!context.git.running || !title.trim() || !base.trim()}>{busy ? "Creating…" : push ? "Push and create" : `Create ${noun}`}</Button>
        </DialogFooter>
      </DialogForm>
    </DialogContent>
  </Dialog></IntegrationContentProvider>
}
