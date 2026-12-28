import { useEffect, useState } from "react"

import { useApp } from "@/store"
import { MESSAGING, type WorkGroup } from "@/store/messaging"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { SELECT } from "./memberships"
import { type MessagingProps, useMailRequest, useReadNames } from "./model"
import { workError } from "./work-editor"

const WORK = `${MESSAGING}/work`
const STATES = ["pending", "leased", "pausing", "paused", "completed", "failed", "cancelled"] as const
const ACTIONS = { pause: "Pause item", retry: "Retry item", cancel: "Cancel item" }
const CONSEQUENCES = {
  pause: "The item stays out of the queue until you retry it. It still counts toward the backlog.",
  retry: "This restores the full attempt limit and queues the item again. A worker can start a billable turn.",
  cancel: "The item leaves the queue. This does not undo work already done.",
}

type Action = keyof typeof ACTIONS
type Owner = { session: string; name: string | null; handle: string | null }
type Attempt = { attempt: number; owner: Owner; started_ms: number; ended_ms: number | null; outcome: string | null; detail: string | null }
type Item = {
  name: string; state: typeof STATES[number]; seq: number; topic: string; changed: number; created_ms: number
  owner: Owner | null; lease_until_ms: number | null; available_ms: number; attempts: number; max_attempts: number
}
type Page = { items: Item[]; next: string | null }
type Detail = { item: Item; reason: string | null; result: string | null; attempts: Attempt[] }
type Navigation = Pick<MessagingProps, "go" | "refresh">

function when(ms: number) {
  return new Date(ms).toLocaleString()
}

function worker(owner: Owner) {
  return owner.handle ? `@${owner.handle}` : owner.name || owner.session
}

function useWorkRead<T>(path: string): { value?: T; error?: string } {
  const request = useMailRequest()
  const updated = useApp(state => state.messaging.updated)
  const [result, setResult] = useState<{ path: string; value?: T; error?: string }>()
  useEffect(() => {
    let current = true
    void request<T>(path).then(value => {
      if (current) setResult({ path, value })
    }, error => {
      if (current) setResult({ path, error: workError(error) })
    })
    return () => { current = false }
  }, [path, request, updated])
  return result?.path === path ? result : {}
}

function WorkItem({ name, close, go, refresh }: Navigation & { name: string; close: () => void }) {
  const request = useMailRequest()
  const read = useReadNames()
  const path = `${WORK}/${encodeURIComponent(name)}`
  const { value: detail, error } = useWorkRead<Detail>(path)
  const [confirmation, setConfirmation] = useState<{ action: Action; changed: number }>()
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState("")
  const item = detail?.item
  const state = item?.state
  const stale = confirmation && confirmation.changed !== item?.changed

  function ask(action: Action) {
    setFailure("")
    if (item) setConfirmation({ action, changed: item.changed })
  }
  async function confirm() {
    if (!confirmation || stale || busy) return
    setBusy(true)
    try {
      await request(`${path}/${confirmation.action}`, { changed: confirmation.changed })
      close()
    } catch (reason) {
      setFailure(workError(reason))
      setConfirmation(undefined)
    } finally {
      setBusy(false)
      refresh()
    }
  }

  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle className="break-all">{name}</DialogTitle>
        <DialogDescription>{state ?? (error ? "Unavailable" : "Loading…")}</DialogDescription>
      </DialogHeader>
      <DialogBody className="grid gap-3 text-sm [overflow-wrap:anywhere]">
        {error && <p role="alert">{error}</p>}
        {item && detail && <>
          <div>
            <p>{read(item.topic)} · Queued {when(item.created_ms)}</p>
            <p>{item.attempts} of {item.max_attempts} attempts since queueing or retry</p>
            {item.state === "pending" && <p>Available from {when(item.available_ms)}</p>}
            {item.owner && <p>Worker: {worker(item.owner)}{item.lease_until_ms && ` · Lease until ${when(item.lease_until_ms)}`}</p>}
            <Button className="mt-2" size="sm" variant="outline" disabled={busy} onClick={() => go({ view: "activity", seq: item.seq })}>Open publication</Button>
          </div>
          {detail.reason && <p className="whitespace-pre-wrap">Reason: {detail.reason}</p>}
          {detail.result && <p className="whitespace-pre-wrap">Result: {detail.result}</p>}
          <h4 className="font-medium">Attempt history</h4>
          {detail.attempts.length === 0 && <p>No worker has claimed this item.</p>}
          {detail.attempts.map(attempt => <div key={attempt.attempt} className="border-t pt-2">
            <p>#{attempt.attempt} · {worker(attempt.owner)} · {attempt.outcome ?? "In progress"}</p>
            <p className="text-xs text-muted-foreground">{when(attempt.started_ms)}{attempt.ended_ms && ` to ${when(attempt.ended_ms)}`}</p>
            {attempt.detail && <p className="whitespace-pre-wrap">{attempt.detail}</p>}
          </div>)}
          {confirmation && <div role="status" className="space-y-2 border-t pt-3">
            <p>{CONSEQUENCES[confirmation.action]}</p>
            {confirmation.action === "retry" && detail.attempts.length > 0 && <p className="font-medium">A previous worker claimed this item. Retrying may repeat its effects.</p>}
            {stale && <p role="alert">This item changed. Go back and review its current state.</p>}
          </div>}
          {failure && <p role="alert" className="text-destructive">{failure}</p>}
        </>}
      </DialogBody>
      <DialogFooter className="flex-wrap">
        {confirmation ? <>
          <Button variant="outline" disabled={busy} onClick={() => setConfirmation(undefined)}>Back</Button>
          <Button variant={confirmation.action === "cancel" ? "destructive" : "default"} disabled={busy || stale} onClick={confirm}>Confirm {confirmation.action}</Button>
        </> : <>
          {state === "pending" && <Button variant="outline" onClick={() => ask("pause")}>{ACTIONS.pause}</Button>}
          {(state === "paused" || state === "failed" || state === "cancelled") && <Button onClick={() => ask("retry")}>{ACTIONS.retry}</Button>}
          {(state === "pending" || state === "paused" || state === "failed") && <Button variant="outline" onClick={() => ask("cancel")}>{ACTIONS.cancel}</Button>}
        </>}
      </DialogFooter>
    </DialogContent>
  </Dialog>
}

export function Queue({ group, status, go, refresh }: Navigation & { group: WorkGroup; status?: string }) {
  const read = useReadNames()
  const [pages, setPages] = useState<string[]>([])
  const [selected, setSelected] = useState<string>()
  const params = new URLSearchParams({ group: group.name })
  if (status && STATES.some(state => state === status)) params.set("status", status)
  const before = pages.at(-1)
  if (before) params.set("before", before)
  const { value: page, error } = useWorkRead<Page>(`${WORK}?${params}`)
  const next = page?.next
  return <section className="space-y-2">
    <Sticky className="-mx-4 -mt-1 mb-1 flex flex-wrap items-center justify-between gap-2 px-4 py-1">
      <h4 className="font-medium">Work items</h4>
      <select aria-label="Work status" value={params.get("status") ?? ""} className={SELECT} onChange={event => go({ status: event.target.value || undefined })}>
        <option value="">All states</option>
        {STATES.map(state => <option key={state}>{state}</option>)}
      </select>
    </Sticky>
    {error && <p role="alert">{error}</p>}
    {!page && !error && <p role="status">Loading work…</p>}
    {page?.items.length === 0 && <p>No work items match.</p>}
    <div className="divide-y">
      {page?.items.map(item => <button key={item.name} className="grid w-full gap-1 rounded px-2 py-2 text-left hover:bg-muted" onClick={() => setSelected(item.name)}>
        <span className="flex flex-wrap justify-between gap-1 font-medium"><span>{item.name}</span><span>{item.state}</span></span>
        <span className="text-xs text-muted-foreground">{read(item.topic)} · {item.attempts}/{item.max_attempts} attempts{item.owner && ` · ${worker(item.owner)}`}{item.lease_until_ms && ` · Lease until ${when(item.lease_until_ms)}`}</span>
      </button>)}
    </div>
    <div className="flex gap-2">
      {before && <Button size="sm" variant="outline" onClick={() => setPages(pages.slice(0, -1))}>Newer items</Button>}
      {next && <Button size="sm" variant="outline" onClick={() => setPages([...pages, next])}>Older items</Button>}
    </div>
    {selected && <WorkItem name={selected} go={go} refresh={refresh} close={() => setSelected(undefined)} />}
  </section>
}
