import { useState, type SubmitEvent } from "react"

import { GENERAL } from "@/spaces/api"
import { scopedName, splitName } from "@/spaces/names"
import { MESSAGING, type WorkGroup } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { matches } from "./memberships"
import { type MessagingProps, useMailRequest, useReadNames } from "./model"
import { GROUP_SPACE, SpaceField } from "./space-field"

const GROUPS = `${MESSAGING}/groups`
const ACTIONS = { create: "Create group", edit: "Save changes", pause: "Pause group", resume: "Resume group", delete: "Delete group" }
const WARNINGS = {
  create: "Each new matching post will queue one item, even if nobody has joined yet. A full backlog blocks matching posts.",
  edit: "Patterns affect future posts only. The limits apply to the existing queue too. A full backlog blocks matching posts.",
  pause: "Members cannot claim new work. The group still queues matching posts and current leases continue.",
  resume: "Members may claim queued work again. This can start billable turns.",
  delete: "This permanently removes the group, its finished work and attempt history. It does not edit memberships. If you reuse the name, those members can take work again.",
}
const DEFAULTS = { concurrency: 1, max_attempts: 3, max_backlog: 1000 }
const MAX_TOPICS = 8

export type GroupAction = { action: keyof typeof ACTIONS; group?: WorkGroup }

export function workError(error: unknown) {
  if (!(error instanceof Error)) return String(error)
  try {
    const { detail } = JSON.parse(error.message)
    if (typeof detail === "string") return detail
  } catch { /* The server can also return plain text. */ }
  return error.message
}

export function GroupEditor({ edit, close, data, refresh, go }: Pick<MessagingProps, "data" | "refresh" | "go"> & { edit: GroupAction; close: () => void }) {
  const { action, group } = edit
  const request = useMailRequest()
  const read = useReadNames()
  const [space, setSpace] = useState(splitName(group?.name ?? "").space)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [input, setInput] = useState(group?.patterns.join(", ") ?? "")
  const patterns = [...new Set(input.split(/[,\s]+/).filter(Boolean))]
  const policy = group?.policy ?? DEFAULTS
  const editing = action === "create" || action === "edit"
  const topics = editing ? data.topics.filter(topic => patterns.some(pattern => matches(scopedName(space, pattern), topic.name))) : []

  async function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const limits = {
      concurrency: Number(form.get("concurrency")),
      max_attempts: Number(form.get("max_attempts")),
      max_backlog: Number(form.get("max_backlog")),
    }
    setBusy(true)
    setError("")
    try {
      if (!group) {
        const created = await request<WorkGroup>(GROUPS, { name: form.get("name"), space: space === GENERAL ? undefined : space, patterns, policy: limits })
        go({ group: created.name, node: undefined, status: undefined })
      } else {
        const path = `${GROUPS}/${encodeURIComponent(group.name)}`
        if (action === "delete") {
          await request(path, { expected: group }, "DELETE")
          go({ group: undefined, status: undefined })
        } else {
          const change = editing ? { patterns, ...limits } : { paused: action === "pause" }
          await request(path, { expected: group, change }, "PATCH")
        }
      }
      close()
    } catch (reason) {
      setError(workError(reason))
    } finally {
      refresh()
      setBusy(false)
    }
  }

  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle className="break-all">{action === "edit" ? "Edit group" : ACTIONS[action]} {read(group?.name ?? "")}</DialogTitle>
        <DialogDescription>{WARNINGS[action]}</DialogDescription>
      </DialogHeader>
      <DialogForm onSubmit={submit}>
        <DialogBody>
          {editing && <fieldset className="grid gap-3 text-sm" disabled={busy}>
            {!group && <label>Group name<Input required name="name" pattern="[a-z0-9][a-z0-9\-]{0,31}" placeholder="ci-workers" /></label>}
            {!group && <SpaceField value={space} onChange={setSpace} hint={GROUP_SPACE} testId="group-space" />}
            <label>Topic patterns, separated by commas<Input required value={input} onChange={event => setInput(event.target.value)} placeholder="ci.*, builds.**" /></label>
            <p className="break-words text-muted-foreground">{topics.length} known topics match{topics.length ? `: ${topics.slice(0, MAX_TOPICS).map(topic => splitName(topic.name).name).join(", ")}${topics.length > MAX_TOPICS ? "…" : ""}` : "."}</p>
            <label>Concurrent leases<Input name="concurrency" type="number" min={1} max={16} required defaultValue={policy.concurrency} /></label>
            <label>Attempts per item<Input name="max_attempts" type="number" min={1} max={10} required defaultValue={policy.max_attempts} /></label>
            <label>Backlog limit<Input name="max_backlog" type="number" min={1} max={1000} required defaultValue={policy.max_backlog} /></label>
          </fieldset>}
          {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={close}>Back</Button>
          <Button type="submit" variant={action === "delete" ? "destructive" : "default"} disabled={busy || (editing && !patterns.length)}>{ACTIONS[action]}</Button>
        </DialogFooter>
      </DialogForm>
    </DialogContent>
  </Dialog>
}
