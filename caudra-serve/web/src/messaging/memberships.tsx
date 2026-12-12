import { useState } from "react"

import type { Participant, Snapshot, WorkGroup } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { useMailRequest, type MessagingProps } from "./model"

export const SELECT = "min-h-8 max-w-full min-w-0 rounded-lg border border-input bg-background px-2 text-sm pointer-coarse:min-h-11"
export const NO_CONTROL = "Read-only session. Remote changes need mail and mail:control on the owning process."
const LIMIT = 16
const ACTIONS = {
  subscribe: "Subscribe", unsubscribe: "Unsubscribe", join: "Join group", leave: "Leave group", broadcasts: "Receive broadcasts",
}

export type Agent = Snapshot["agents"][number]
export interface Recipient {
  id: string
  name: string
  node: string
  machine: string
  live?: Participant
  agent?: Agent
}

export function recipients(data: Snapshot): Recipient[] {
  const agents = new Map(data.agents.map(agent => [agent.agent.id, agent]))
  const rows: Recipient[] = data.participants.map(live => {
    const agent = live.agent ? agents.get(live.agent) : undefined
    if (agent) agents.delete(agent.agent.id)
    return { id: agent?.agent.id ?? live.instance, name: live.name || live.session, machine: live.machine, node: live.node, live, agent }
  })
  for (const [id, agent] of agents) {
    const node = agent.agent.node
    const machine = data.machines.find(m => m.node === node)?.machine ?? node
    rows.push({ id, name: agent.alias ? `@${agent.alias.alias}` : id, machine, node, agent })
  }
  return rows
}

export function validTopic(value: string, wildcards = false) {
  const parts = value.split(".")
  return value.length <= 128 && parts.length <= 8 && parts.every((part, i) =>
    /^[a-z0-9][a-z0-9_-]*$/.test(part) || (wildcards && (part === "*" || (part === "**" && i === parts.length - 1))))
}

export function matches(pattern: string, name: string) {
  const parts = name.split(".")
  const segments = pattern.split(".")
  if (segments.at(-1) === "**" ? parts.length < segments.length : parts.length !== segments.length) return false
  return segments.every((part, i) => part === "*" || part === "**" || part === parts[i])
}

export function matchingGroups(groups: WorkGroup[], topic: string) {
  return groups.filter(group => group.patterns.some(pattern => matches(pattern, topic)))
}

export type Memberships = Partial<Pick<Participant, "topics" | "groups" | "broadcasts">>
type Action = keyof typeof ACTIONS
type Change = { action: Action; value: string }
export interface Selection extends Partial<Change> {
  targets: Recipient[]
  topic?: string
}

function values({ action, value }: Change) {
  return action === "subscribe" || action === "unsubscribe" ? [...new Set(value.split(",").map(p => p.trim()))] : [value]
}

function delta(current: Memberships | undefined, change: Change) {
  if (!current) return
  const { action, value } = change
  if (action === "broadcasts") {
    const broadcasts = value === "true"
    if (broadcasts !== !!current.broadcasts) return { broadcasts }
    return
  }
  const key = action === "join" || action === "leave" ? "groups" : "topics"
  const existing = current[key] ?? []
  const requested = values(change)
  const adding = action === "subscribe" || action === "join"
  const next = adding ? [...new Set([...existing, ...requested])] : existing.filter(v => !requested.includes(v))
  if (next.length === existing.length) return
  return key === "groups" ? { groups: next } : { topics: next }
}

function plan(target: Recipient, change: Change, applyLive: boolean) {
  const saved = delta(target.agent?.revision?.definition, change)
  const live = delta(target.live, change)
  const active = (!target.agent || applyLive) && target.live?.control ? live : undefined
  const limit = [saved, active].some(d => (d?.topics?.length ?? d?.groups?.length ?? 0) > LIMIT)
  return { target, saved, live, active, limit, ready: !limit && !!(saved || active) }
}

type Plan = ReturnType<typeof plan>

function Coverage({ data, current, next, change }: {
  data: Snapshot; current: Memberships; next?: Memberships; change: Change
}) {
  const { action, value } = change
  if (action === "broadcasts") return null
  const before = current.topics ?? []
  const after = next?.topics ?? before
  const groups = next?.groups ?? current.groups ?? []
  const group = action === "join" || action === "leave"
  const patterns = values(change)
  const topics = new Set(data.topics.map(t => t.name).filter(name => group || patterns.some(pattern => matches(pattern, name))))
  if (!group) for (const pattern of patterns) if (!pattern.includes("*")) topics.add(pattern)
  const changed: string[] = []
  const covered: string[] = []
  if (!group) for (const name of topics) {
    const was = before.some(p => matches(p, name))
    const now = after.filter(p => matches(p, name))
    if (was !== !!now.length) changed.push(name)
    else if (was) covered.push(`${name} via ${now.filter(p => before.includes(p)).join(", ")}`)
  }
  const overlap = data.groups.filter(g => groups.includes(g.name) && (!group || g.name === value) &&
    [...topics].some(name => after.some(p => matches(p, name)) && g.patterns.some(p => matches(p, name))))
  return <>
    {changed.length > 0 && <p>{action === "unsubscribe" ? "Loses" : "Adds"} coverage: {changed.join(", ")}</p>}
    {covered.length > 0 && <p>Still covered: {covered.join("; ")}</p>}
    {overlap.length > 0 && <p>May receive both a notification and work for {overlap.map(g => g.name).join(", ")}.</p>}
  </>
}

function Preview({ item, change, data }: { item: Plan; change: Change; data: Snapshot }) {
  const { target: { agent, live }, saved, active, limit } = item
  const definition = agent?.revision?.definition
  function summary(current: Memberships) {
    if (change.action === "broadcasts") return change.value === "true" ? "Broadcasts on" : "Broadcasts off"
    const changed = values(change).filter(value => delta(current, { action: change.action, value }))
    return `${ACTIONS[change.action]} ${changed.join(", ")}`
  }
  return <div className="space-y-1 text-xs text-muted-foreground">
    {limit && <p role="alert">Skipped. Limit of {LIMIT} patterns or groups. Remove one first.</p>}
    {!limit && definition && <div>Next wake: {saved ? summary(definition) : "unchanged"}
      <Coverage data={data} current={definition} next={saved} change={change} />
    </div>}
    {!limit && live && <div>Active now: {active ? summary(live) : "unchanged"}
      <Coverage data={data} current={live} next={active} change={change} />
    </div>}
    {live && !live.control && <p>{NO_CONTROL}</p>}
  </div>
}

type Result = { target: Recipient; message: string; retry?: boolean }
type Applied = { revision: string; changed: boolean; saved: "saved" | "pending" | "ephemeral" | "failed"; save_error?: string | null }

async function apply(request: ReturnType<typeof useMailRequest>, item: Plan, change: Change): Promise<Result> {
  const { target, saved, active } = item
  const { agent, live } = target
  const revision = agent?.revision
  const messages: string[] = []
  try {
    if (saved && revision && agent) {
      await request(`/api/agents/${encodeURIComponent(agent.agent.id)}`, {
        revision: revision.revision, definition: { ...revision.definition, ...saved },
      }, "PATCH")
      messages.push("Saved for next wake.")
    }
    if (live && active) {
      let expected = live.revision
      for (const value of values(change)) {
        if (!delta(live, { ...change, value })) continue
        const result = await request<Applied>("/api/messaging/membership", {
          instance: live.instance, revision: expected, action: change.action, value,
        })
        expected = result.revision
        messages.push(`${value}: ${result.changed ? "Applied now." : "Already active."}`)
        if (result.saved === "saved") messages.push("Session saved.")
        if (result.saved === "pending") messages.push("Session save pending.")
        if (result.saved === "ephemeral") messages.push("Temporary session. Changes won't persist.")
        if (result.saved === "failed") messages.push(`Session save failed. ${result.save_error ?? ""}`)
      }
    } else if (item.live) messages.push("Active session unchanged.")
    return { target, message: messages.join(" ") }
  } catch (error) {
    messages.push(error instanceof Error ? error.message : String(error))
    return { target, message: messages.join(" "), retry: true }
  }
}

export function MembershipEditor({ data, refresh, selection, close }: Pick<MessagingProps, "data" | "refresh"> & {
  selection: Selection; close: () => void
}) {
  const request = useMailRequest()
  const [targets, setTargets] = useState(selection.targets)
  const [action, setAction] = useState<Action>(selection.action ?? "subscribe")
  const [input, setInput] = useState(selection.value ?? selection.topic ?? "")
  const [applyLive, setApplyLive] = useState(true)
  const [busy, setBusy] = useState(false)
  const [results, setResults] = useState<Result[]>([])
  const [submitted, setSubmitted] = useState<Snapshot>()
  const failed = results.filter(r => r.retry)
  const value = input.trim()
  const change = { action, value }
  const group = action === "join" || action === "leave"
  const patterns = targets.flatMap(t => [t.live, t.agent?.revision?.definition].flatMap(m => m?.topics ?? []))
  const choices = group ? data.groups.map(g => g.name) : data.topics.map(t => t.name)
  const valid = group || action === "broadcasts" ? !!value : values(change).every(pattern => validTopic(pattern, true))
  const plans = targets.map(t => plan(t, change, applyLive))
  const ready = plans.filter(p => p.ready)

  async function submit() {
    setBusy(true)
    const outcomes: Result[] = []
    for (const item of ready) outcomes.push(await apply(request, item, change))
    setResults(outcomes)
    setSubmitted(data)
    refresh()
    setBusy(false)
  }

  const current = recipients(data)
  const unresolved = failed.flatMap(({ target }) => current.filter(t => t.id === target.id && t.live?.instance === target.live?.instance))
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="sm:max-w-xl" showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle>Change memberships</DialogTitle>
        <DialogDescription>{results.length ? "Results by participant" : "Review each change before applying it. Editing a sleeping agent does not wake it."}</DialogDescription>
      </DialogHeader>
      <DialogBody className="space-y-3 wrap-anywhere">
        {results.length ? <div role="status" className="divide-y">
          {results.map(({ target, message, retry }) => <div key={target.id} className="py-2">
            <p className="font-medium">{target.name} · {target.machine} · {target.live?.session ?? target.id}</p>
            <p className={retry ? "text-destructive" : "text-muted-foreground"}>{message}</p>
          </div>)}
          {failed.length > unresolved.length && <p className="pt-2">A selected participant disconnected or changed instance. Select it again to edit.</p>}
        </div> : <fieldset disabled={busy} className="min-w-0 space-y-3">
          <div className="flex flex-wrap gap-2">
            <select className={SELECT} aria-label="Membership action" value={action} onChange={event => {
              const next = event.target.value as Action
              setAction(next)
              setInput(next === "broadcasts" ? "true" : selection.topic ?? "")
            }}>
              {Object.entries(ACTIONS).map(([key, label]) => (!selection.topic || key === "subscribe" || key === "unsubscribe") &&
                <option key={key} value={key}>{label}</option>)}
            </select>
            {action === "broadcasts" ? <select className={SELECT} aria-label="Broadcasts" value={value} onChange={e => setInput(e.target.value)}>
              <option value="true">On</option><option value="false">Off</option>
            </select> : selection.topic ? <select aria-label="Topic pattern" className={SELECT} value={value} onChange={e => setInput(e.target.value)}>
              <option>{selection.topic}</option>
              {action === "unsubscribe" && [...new Set(patterns)].filter(p => p !== selection.topic && matches(p, selection.topic!)).map(p => <option key={p}>{p}</option>)}
            </select> : <>
              <Input className="min-w-32 flex-1" list="membership-options" aria-label={group ? "Group" : "Topic pattern"} placeholder={group ? "Group name" : "ci.failures, release.**"} value={input} onChange={e => setInput(e.target.value)} />
              <datalist id="membership-options">{[...new Set(group ? choices : [...patterns, ...choices])].map(v => <option key={v} value={v} />)}</datalist>
            </>}
          </div>
          {!selection.topic && !group && action !== "broadcasts" && <p className="text-xs text-muted-foreground">Separate patterns with commas. * matches one segment and a final ** matches one or more.</p>}
          {!valid && value && <p role="alert">Use 1 to 8 lowercase segments per pattern. Each starts with a letter or digit, or is a wildcard.</p>}
          {targets.some(t => t.agent && t.live?.control) && <label className="flex items-center gap-2">
            <input type="checkbox" checked={applyLive} onChange={e => setApplyLive(e.target.checked)} /> Also apply to running agents
          </label>}
          <p className="text-xs text-muted-foreground">New subscriptions can catch up on retained messages. Future mail and group work may wake agents and start billable turns.</p>
          {value.includes("*") && <p>Wildcards also affect future topics. {action === "unsubscribe" && "Removing this pattern affects every match, not just one topic."}</p>}
          <div className="divide-y border-y">
            {plans.map(item => <div key={item.target.id} className="space-y-1 py-2">
              <p className="font-medium">{item.target.name} · {item.target.machine} · {item.target.live?.session ?? item.target.id}</p>
              {valid && <Preview item={item} change={change} data={data} />}
            </div>)}
          </div>
        </fieldset>}
      </DialogBody>
      <DialogFooter>
        <Button variant="outline" disabled={busy} onClick={close}>{results.length ? "Done" : "Cancel"}</Button>
        {results.length === 0 && <Button disabled={!valid || !ready.length || busy} onClick={submit}>
          {busy ? "Applying…" : `Apply to ${ready.length}`}
        </Button>}
        {unresolved.length > 0 && <Button disabled={submitted === data} onClick={() => {
          setTargets(unresolved)
          setResults([])
        }}>Review unresolved</Button>}
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
