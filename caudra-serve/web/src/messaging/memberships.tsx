import { useState } from "react"

import { GENERAL, type SpaceId } from "@/spaces/api"
import { bareMemberships, scopedName, splitName } from "@/spaces/names"
import type { Participant, Snapshot, Topic, WorkGroup } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { useMailRequest, useReadNames, type MessagingProps } from "./model"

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
  space: SpaceId
  live?: Participant
  agent?: Agent
}

export function recipients(data: Snapshot): Recipient[] {
  const agents = new Map(data.agents.map(agent => [agent.agent.id, agent]))
  const rows: Recipient[] = data.participants.map(live => {
    const agent = live.agent ? agents.get(live.agent) : undefined
    if (agent) agents.delete(agent.agent.id)
    return { id: agent?.agent.id ?? live.instance, name: live.name || live.session, machine: live.machine, node: live.node, space: live.space ?? GENERAL, live, agent }
  })
  for (const [id, agent] of agents) {
    const node = agent.agent.node
    const machine = data.machines.find(m => m.node === node)?.machine ?? node
    rows.push({ id, name: agent.alias ? `@${agent.alias.alias}` : id, machine, node, space: agent.space ?? GENERAL, agent })
  }
  return rows
}

/** Where `target` works, for `useReadNames`: its machine in its space. */
export const placeOf = ({ space = GENERAL, machine }: Pick<Participant, "space" | "machine">) => scopedName(space, machine)

export function validTopic(value: string, wildcards = false) {
  const { name } = splitName(value)
  const parts = name.split(".")
  return name.length <= 128 && parts.length <= 8 && parts.every((part, i) =>
    /^[a-z0-9][a-z0-9_-]*$/.test(part) || (wildcards && (part === "*" || (part === "**" && i === parts.length - 1))))
}

export function matches(pattern: string, topic: string) {
  const [own, other] = [splitName(pattern), splitName(topic)]
  if (own.space !== other.space) return false
  const parts = other.name.split(".")
  const segments = own.name.split(".")
  if (segments.at(-1) === "**" ? parts.length < segments.length : parts.length !== segments.length) return false
  return segments.every((part, i) => part === "*" || part === "**" || part === parts[i])
}

/** Every name a subscription can have for `topic`: its own, and the ones in the spaces it is shared with. */
export const namesOf = ({ name, also = [] }: Pick<Topic, "name" | "also">) => [name, ...also]

/** Whether a subscription to `pattern` gets the posts on `topic`. The patterns of a group take only topics of its own space,
 * so `matches` is enough for them. */
export const reaches = (pattern: string, topic: Pick<Topic, "name" | "also">) => namesOf(topic).some(name => matches(pattern, name))

/** A pattern of `group`, which the hub lists by its bare name, by `scopedName`. */
export const patternOf = (group: Pick<WorkGroup, "name">, pattern: string) => scopedName(splitName(group.name).space, pattern)

export function matchingPatterns(group: WorkGroup, topic: string) {
  return group.patterns.filter(pattern => matches(patternOf(group, pattern), topic))
}

export function matchingGroups(groups: WorkGroup[], topic: string) {
  return groups.filter(group => matchingPatterns(group, topic).length)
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

/** `change` for a target of `space`, where its topics and groups are the ones of that space. */
function changeIn(space: SpaceId, change: Change): Change {
  if (change.action === "broadcasts") return change
  return { ...change, value: values(change).map(value => scopedName(space, splitName(value).name)).join(",") }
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

function plan(target: Recipient, wanted: Change, applyLive: boolean) {
  const change = changeIn(target.space, wanted)
  const saved = delta(target.agent?.revision?.definition, change)
  const live = delta(target.live, change)
  const active = (!target.agent || applyLive) && target.live?.control ? live : undefined
  const limit = [saved, active].some(d => (d?.topics?.length ?? d?.groups?.length ?? 0) > LIMIT)
  return { target, change, saved, live, active, limit, ready: !limit && !!(saved || active) }
}

type Plan = ReturnType<typeof plan>

function Coverage({ data, current, next, change }: {
  data: Snapshot; current: Memberships; next?: Memberships; change: Change
}) {
  const read = useReadNames()
  const { action, value } = change
  if (action === "broadcasts") return null
  const before = current.topics ?? []
  const after = next?.topics ?? before
  const groups = next?.groups ?? current.groups ?? []
  const group = action === "join" || action === "leave"
  const patterns = values(change)
  const topics: Pick<Topic, "name" | "also">[] = data.topics.filter(topic => group || patterns.some(pattern => reaches(pattern, topic)))
  if (!group) for (const name of patterns) if (!name.includes("*") && !topics.some(topic => reaches(name, topic))) topics.push({ name })
  const changed: string[] = []
  const covered: string[] = []
  if (!group) for (const topic of topics) {
    const was = before.some(p => reaches(p, topic))
    const now = after.filter(p => reaches(p, topic))
    if (was !== !!now.length) changed.push(topic.name)
    else if (was) covered.push(`${topic.name} via ${now.filter(p => before.includes(p)).join(", ")}`)
  }
  const overlap = data.groups.filter(g => groups.includes(g.name) && (!group || g.name === value) &&
    topics.some(topic => after.some(p => reaches(p, topic)) && matchingPatterns(g, topic.name).length))
  return <>
    {changed.length > 0 && <p>{action === "unsubscribe" ? "Loses" : "Adds"} coverage: {read(changed.join(", "))}</p>}
    {covered.length > 0 && <p>Still covered: {read(covered.join("; "))}</p>}
    {overlap.length > 0 && <p>May receive both a notification and work for {read(overlap.map(g => g.name).join(", "))}.</p>}
  </>
}

function Preview({ item, data }: { item: Plan; data: Snapshot }) {
  const read = useReadNames()
  const { target: { agent, live }, change, saved, active, limit } = item
  const definition = agent?.revision?.definition
  function summary(current: Memberships) {
    if (change.action === "broadcasts") return change.value === "true" ? "Broadcasts on" : "Broadcasts off"
    const changed = values(change).filter(value => delta(current, { action: change.action, value }))
    return `${ACTIONS[change.action]} ${read(changed.join(", "))}`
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

async function apply(request: ReturnType<typeof useMailRequest>, item: Plan): Promise<Result> {
  const { target, change, saved, active } = item
  const { agent, live } = target
  const revision = agent?.revision
  const messages: string[] = []
  try {
    if (saved && revision && agent) {
      await request(`/api/agents/${encodeURIComponent(agent.agent.id)}`, {
        revision: revision.revision, definition: bareMemberships({ ...revision.definition, ...saved }),
      }, "PATCH")
      messages.push("Saved for next wake.")
    }
    if (live && active) {
      let expected = live.revision
      for (const value of values(change)) {
        if (!delta(live, { ...change, value })) continue
        const { name } = splitName(value)
        const result = await request<Applied>("/api/messaging/membership", {
          instance: live.instance, revision: expected, action: change.action, value: name,
        })
        expected = result.revision
        messages.push(`${name}: ${result.changed ? "Applied now." : "Already active."}`)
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
  const read = useReadNames()
  const [targets, setTargets] = useState(selection.targets)
  const [action, setAction] = useState<Action>(selection.action ?? "subscribe")
  const [input, setInput] = useState(selection.topic ? selection.value ?? selection.topic : splitName(selection.value ?? "").name)
  const [applyLive, setApplyLive] = useState(true)
  const [busy, setBusy] = useState(false)
  const [results, setResults] = useState<Result[]>([])
  const [submitted, setSubmitted] = useState<Snapshot>()
  const failed = results.filter(r => r.retry)
  const value = input.trim()
  const change = { action, value }
  const group = action === "join" || action === "leave"
  const patterns = targets.flatMap(t => [t.live, t.agent?.revision?.definition].flatMap(m => m?.topics ?? []))
  const known = group ? data.groups.map(g => g.name) : [...patterns, ...data.topics.flatMap(namesOf)]
  const topic = data.topics.find(t => t.name === selection.topic)
  const choices = [...new Set(known.map(splitName).filter(({ space }) => targets.some(t => t.space === space)).map(({ name }) => name))]
  const valid = group || action === "broadcasts" ? !!value : values(change).every(pattern => validTopic(pattern, true))
  const plans = targets.map(t => plan(t, change, applyLive))
  const ready = plans.filter(p => p.ready)

  async function submit() {
    setBusy(true)
    const outcomes: Result[] = []
    for (const item of ready) outcomes.push(await apply(request, item))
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
            <p className="font-medium">{target.name} · {read(placeOf(target))} · {target.live?.session ?? target.id}</p>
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
              <option value={selection.topic}>{read(selection.topic)}</option>
              {action === "unsubscribe" && topic && [...new Set(patterns)].filter(p => p.includes("*") && reaches(p, topic)).map(p => <option key={p} value={p}>{read(p)}</option>)}
            </select> : <>
              <Input className="min-w-32 flex-1" list="membership-options" aria-label={group ? "Group" : "Topic pattern"} placeholder={group ? "Group name" : "ci.failures, release.**"} value={input} onChange={e => setInput(e.target.value)} />
              <datalist id="membership-options">{choices.map(v => <option key={v} value={v} />)}</datalist>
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
              <p className="font-medium">{item.target.name} · {read(placeOf(item.target))} · {item.target.live?.session ?? item.target.id}</p>
              {valid && <Preview item={item} data={data} />}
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
