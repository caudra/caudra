import { useEffect, useRef, useState, type ReactNode } from "react"
import { ArrowLeftIcon, BotIcon, MailIcon, MessagesSquareIcon, NetworkIcon, PlusIcon, XIcon } from "lucide-react"

import { SELF_NODE } from "@/lib/node"
import { spaceBefore } from "@/spaces/text"
import { useApp } from "@/store"
import type { ActivityPage, Snapshot } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { useOpenSession } from "#web/router"
import { SpaceLine } from "#web/spaces/space-line"
import { AgentEditor, type AgentAction } from "./agent-editor"
import { MembershipEditor, NO_CONTROL, placeOf, recipients, SELECT, type Memberships, type Recipient, type Selection } from "./memberships"
import { useMailRequest, useReadNames, type MessagingProps } from "./model"

const MAX_RECENT = 5
export const ROW = "flex w-full min-w-0 items-center gap-2 p-3 text-left hover:bg-muted/60 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-current:bg-accent"

export function Directory({ children, selected, back, detail }: {
  children: ReactNode; selected?: string; back: () => void; detail: ReactNode
}) {
  const panel = useRef<HTMLElement>(null)
  const list = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!selected) return
    const button = list.current?.querySelector<HTMLButtonElement>("button[aria-current=true]")
    panel.current?.focus()
    return () => { button?.focus({ preventScroll: true }) }
  }, [selected])
  return <div className={selected ? "grid items-start gap-4 text-sm lg:grid-cols-[minmax(0,4fr)_minmax(0,5fr)]" : "text-sm"}>
    <div ref={list} className={selected ? "min-w-0 space-y-3 max-lg:hidden" : "space-y-3"}>{children}</div>
    {selected && <aside key={selected} tabIndex={-1} ref={panel} className="min-w-0 space-y-4 rounded-xl border p-4 wrap-anywhere outline-none lg:sticky lg:top-3 lg:max-h-[calc(100dvh-5rem)] lg:overflow-auto">
      <Button size="sm" variant="ghost" onClick={back}><ArrowLeftIcon /> Back</Button>
      {detail}
    </aside>}
  </div>
}

export function Recent({ go, topic, session, activity }: Pick<MessagingProps, "go"> & { topic?: string; session?: string; activity: ActivityPage }) {
  const request = useMailRequest()
  const read = useReadNames()
  const [page, setPage] = useState<ActivityPage>()
  const [error, setError] = useState("")
  const filter = topic ? `topic=${encodeURIComponent(topic)}` : `session=${encodeURIComponent(session ?? "")}`
  useEffect(() => {
    let current = true
    void request<ActivityPage>(`/api/messaging/activity?${filter}`).then(result => {
      if (current) { setPage(result); setError("") }
    }, reason => { if (current) setError(String(reason)) })
    return () => { current = false }
  }, [request, filter, activity])
  return <section className="space-y-2 border-t pt-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h3 className="font-medium">{topic ? "Recent posts and replies" : "Recent traffic"}</h3>
      <Button variant="outline" size="sm" onClick={() => go({ view: "activity", topic, session })}>All activity</Button>
    </div>
    {error ? <p role="alert">{error}</p> : !page ? <p role="status">Loading…</p> : page.items.length === 0 ? <p className="text-muted-foreground">No retained messages.</p> :
      page.items.slice(0, MAX_RECENT).map(item => <button key={item.seq} className="block w-full rounded-md p-1 text-left hover:bg-muted" onClick={() => go({ view: "activity", topic, session, seq: item.seq })}>
        <span className="font-medium">{item.sender}</span> · {item.parent_seq ? "Reply" : read(item.topic ?? item.kind)}
        {!!item.replies && ` · ${item.replies} replies`}
        <span className="block text-xs text-muted-foreground">{new Date(item.created_ms).toLocaleString()} · {item.statuses.join(", ") || "No recorded receipts"}{item.skipped > 0 && ` · ${item.skipped} skipped`}</span>
      </button>)}
  </section>
}

export function stateOf(target: Recipient, data: Snapshot) {
  const { agent, live } = target
  if (agent?.agent.lifecycle === "paused") return "Paused"
  if (agent?.revision?.definition.enabled === false) return "Disabled"
  if (live) return "Live"
  const machine = data.machines.find(m => m.node === target.node)
  return machine?.online && machine.mail ? "Sleeping" : "Unreachable"
}

function OpenSession({ session, node, hub }: { session: string; node: string; hub: string }) {
  const listed = useApp(state => state.known[session])
  const open = useOpenSession()
  if (!listed || (listed.node ?? SELF_NODE) !== (node === hub ? SELF_NODE : node)) return null
  return <Button variant="outline" size="sm" onClick={() => open(session)}>Open session</Button>
}

type Edit = (selection: Selection) => void

function MembershipList({ settings, title, target, edit, go }: Pick<MessagingProps, "go"> & {
  settings: Memberships; title: string; target: Recipient; edit: Edit
}) {
  const read = useReadNames()
  const { topics = [], groups = [], broadcasts = false } = settings
  const editable = settings === target.live ? target.live.control : !!target.agent?.revision
  return <section className="space-y-2 border-t pt-3">
    <h3 className="font-medium">{title}</h3>
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-muted-foreground">Topics · {topics.length}/16</span>
      {topics.map(pattern => <span className="inline-flex max-w-full items-center rounded-md bg-muted pl-2 text-xs" key={pattern}>
        {pattern.includes("*") ? <code className="pr-2">{read(pattern)}</code> : <button className="py-1 pr-2 hover:underline" onClick={() => go({ view: "topics", topic: pattern })}>{read(pattern)}</button>}
        {editable && <Button size="icon-xs" variant="ghost" aria-label={`Unsubscribe from ${read(pattern)}`} onClick={() => edit({ targets: [target], action: "unsubscribe", value: pattern })}><XIcon /></Button>}
      </span>)}
    </div>
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-muted-foreground">Groups · {groups.length}</span>
      {groups.map(group => <span key={group} className="inline-flex max-w-full items-center rounded-md bg-muted pl-2 text-xs">
        <button className="py-1 pr-2 hover:underline" onClick={() => go({ view: "work", group })}>{read(group)}</button>
        {editable && <Button variant="ghost" size="icon-xs" aria-label={`Leave ${read(group)}`} onClick={() => edit({ targets: [target], action: "leave", value: group })}><XIcon /></Button>}
      </span>)}
    </div>
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-muted-foreground">Broadcasts · {broadcasts ? "On" : "Off"}</span>
      {editable && <Button size="xs" variant="outline" onClick={() => edit({ targets: [target], action: "broadcasts", value: String(!broadcasts) })}>Turn {broadcasts ? "off" : "on"}</Button>}
    </div>
  </section>
}

function ParticipantDetail({ data, go, compose, target, edit, command }: MessagingProps & {
  target: Recipient; edit: Edit; command: (action: AgentAction) => void
}) {
  const read = useReadNames()
  const { live, agent, id, name, node } = target
  const session = live?.session ?? agent?.conversation?.session
  const definition = agent?.revision?.definition
  const budget = definition?.budget
  const state = stateOf(target, data)
  const handle = agent?.alias?.alias ?? live?.handle
  const status = data.machines.find(m => m.node === node)
  return <>
    <header className="space-y-1">
      <h2 className="text-base font-semibold">{name}</h2>
      <p>{read(placeOf(target))} · {state} {agent ? "agent" : "session"}{agent && live && " · Live conversation"}</p>
      {handle && name !== `@${handle}` && <p>@{handle}</p>}
      {agent && <code className="block text-xs">{agent.alias?.requires_agent_id ? `@${handle}#` : ""}{id}</code>}
      {session && <p className="text-xs text-muted-foreground">{session}</p>}
      {agent?.wake?.wakeable === false && !live ? <p>Wake unavailable: {agent.wake.reason || "The hub did not report a reason."}</p>
        : state === "Unreachable" && <p>{!status ? "Machine not linked." : !status.online ? "Machine offline." : "Machine lacks the mail grant."}</p>}
      {live && !live.control && <p className="text-muted-foreground">{NO_CONTROL}</p>}
    </header>
    <div className="flex flex-wrap gap-2">
      <Button size="sm" onClick={() => compose("direct", live?.instance ?? id)}><MailIcon /> Compose</Button>
      {live && <OpenSession session={live.session} node={node} hub={data.machines[0]?.node} />}
      <Button variant="outline" size="sm" onClick={() => go({ view: "map", participant: live?.instance ?? id })}><NetworkIcon /> Map</Button>
      {(live?.control || definition) && <Button variant="outline" size="sm" onClick={() => edit({ targets: [target] })}>Change memberships</Button>}
    </div>
    {live && <MembershipList title={`Active now · Inbound: ${live.inbound}`} target={target} settings={live} edit={edit} go={go} />}
    {definition && <MembershipList title={`Saved for next wake · Inbound: ${definition.inbound_policy}`} target={target} settings={definition} edit={edit} go={go} />}
    {agent && <section className="space-y-2 border-t pt-3">
      <h3 className="font-medium">Persistent agent</h3>
      {definition && <div className="space-y-1 text-xs text-muted-foreground">
        <p>{definition.cwd} · {definition.model ?? "Default model"} · Permissions: {definition.permission_ceiling}</p>
        <p>Wakes: {definition.wake.max_concurrent} concurrent, {definition.wake.per_hour} per hour</p>
        {budget && <p>Budget: {budget.daily_usd === undefined ? "No daily cap" : `$${budget.daily_usd}/day`} · {budget.max_hops} hops
          {budget.chain_usd !== undefined && ` · $${budget.chain_usd}/chain`}{budget.chain_turns && ` · ${budget.chain_turns} turns/chain`}</p>}
        {state === "Sleeping" && agent.wake?.wakeable !== false && <p>Mail may wake this agent, subject to wake grants and remaining budget.</p>}
      </div>}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" disabled={!definition} onClick={() => command({ action: "edit", agent })}>Edit agent</Button>
        <Button size="sm" variant="outline" onClick={() => command({ action: state === "Paused" ? "resume" : "pause", agent })}>{state === "Paused" ? "Resume" : "Pause"}</Button>
        {!agent.alias && <Button size="sm" variant="outline" onClick={() => command({ action: "reclaim", agent })}>Reclaim name</Button>}
        <Button size="sm" variant="destructive" onClick={() => command({ action: "retire", agent })}>Retire</Button>
      </div>
    </section>}
    {session && <Recent key={session} go={go} activity={data.activity} session={session} />}
  </>
}

export function Participants(props: MessagingProps) {
  const { data, search, go } = props
  const spaces = useApp(state => state.spaces)
  const read = useReadNames()
  const [query, setQuery] = useState("")
  const [checked, setChecked] = useState<string[]>([])
  const [selection, edit] = useState<Selection>()
  const [command, setCommand] = useState<AgentAction>()
  const all = recipients(data).filter(t => !search.node || t.node === search.node)
  const selected = search.participant ? all.find(t => t.id === search.participant || t.live?.instance === search.participant) : undefined
  const rows = all.filter(t => {
    const state = stateOf(t, data).toLowerCase()
    const session = t.live?.session ?? t.agent?.conversation?.session
    if (search.session && session !== search.session || search.status && search.status !== state) return false
    const fields = [t.name, read(placeOf(t)), t.node, t.id, t.live?.handle, session, t.agent?.alias?.alias, t.agent?.wake?.reason, state, t.agent ? "agent" : "session"]
    return fields.join(" ").toLowerCase().includes(query.trim().replace(/^@/, "").toLowerCase())
  })
  const editable = rows.filter(t => t.live?.control || t.agent?.revision)
  const targets = editable.filter(t => checked.includes(t.id))
  return <>
    <Directory selected={search.participant} back={() => go({ participant: undefined })} detail={selected ?
      <ParticipantDetail {...props} target={selected} edit={edit} command={setCommand} /> : <p role="status">This participant is no longer available in this scope.</p>}>
      <div className="flex flex-wrap gap-2">
        <Input type="search" className="min-w-36 flex-1" value={query} onChange={event => setQuery(event.target.value)} aria-label="Search participants" placeholder="Name, machine or status" />
        <select className={SELECT} value={search.status ?? ""} aria-label="Participant status" onChange={e => go({ status: e.target.value || undefined })}>
          <option value="">All states</option>
          {["Live", "Sleeping", "Paused", "Disabled", "Unreachable"].map(state => <option key={state} value={state.toLowerCase()}>{state}</option>)}
        </select>
        <Button variant="outline" onClick={() => setCommand({ action: "create" })}><PlusIcon /> New agent</Button>
      </div>
      {search.session && <Button size="sm" variant="secondary" onClick={() => go({ session: undefined })}>Clear session filter <XIcon /></Button>}
      <div className="divide-y rounded-xl border">
        <div className="flex min-h-11 flex-wrap items-center gap-2 px-3 py-1 text-xs text-muted-foreground">
          <input type="checkbox" aria-label="Select all editable participants" disabled={!editable.length} checked={!!targets.length && targets.length === editable.length} onChange={e => setChecked(e.target.checked ? editable.map(t => t.id) : [])} />
          {rows.length} participants
          {!!targets.length && <Button className="ml-auto" size="sm" onClick={() => edit({ targets })}>Change memberships ({targets.length})</Button>}
        </div>
        {rows.map(t => {
          const Icon = t.agent ? BotIcon : MessagesSquareIcon
          const state = stateOf(t, data)
          const handle = t.agent?.alias?.alias ?? t.live?.handle
          return <div key={t.id} className="flex items-center pl-3">
            <input type="checkbox" aria-label={`Select ${t.name} on ${read(placeOf(t))}`} disabled={!t.live?.control && !t.agent?.revision} checked={checked.includes(t.id)} onChange={e => setChecked(e.target.checked ? [...checked, t.id] : checked.filter(id => id !== t.id))} />
            <button className={ROW} aria-current={t === selected} onClick={() => go({ participant: t.id })}>
              <Icon className="size-4 shrink-0 text-muted-foreground" />
              <span className="grid min-w-0 flex-1"><span className="truncate font-medium">{t.name}</span>
                <SpaceLine space={spaceBefore(spaces, t.space)} rest={`${t.machine} · ${t.agent ? "Agent" : "Session"}${handle && t.name !== `@${handle}` ? ` · @${handle}` : t.live ? ` · ${t.live.session}` : ""}`} className="text-xs text-muted-foreground" />
              </span>
              <span className="text-xs">{state}</span>
            </button>
          </div>
        })}
        {!rows.length && <p className="p-5 text-center text-muted-foreground">No participants match this view.</p>}
      </div>
    </Directory>
    {selection && <MembershipEditor {...props} selection={selection} close={() => edit(undefined)} />}
    {command && <AgentEditor {...props} command={command} close={() => setCommand(undefined)} />}
  </>
}
