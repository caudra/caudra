import { useEffect, useRef, useState, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"
import { ArchiveXIcon, ArrowLeftIcon, BotIcon, MailIcon, MessagesSquareIcon, NetworkIcon, PauseIcon, PencilIcon, PlayIcon, PlusIcon, XIcon } from "lucide-react"

import { SELF_NODE } from "@/lib/node"
import { ALL_SPACES } from "@/spaces/api"
import { countText, spaceBefore, spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"
import type { ActivityPage, Snapshot } from "@/store/messaging"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Sticky, StickyScope, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { useOpenSession } from "#web/router"
import { ItemPlace, useHeld, useItemMenu } from "#web/spaces/page-scope"
import { SpaceLine } from "#web/spaces/space-line"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { pathText } from "#web/spaces/switch"
import { AgentEditor, AgentFacts, messagesText, type AgentAction } from "./agent-editor"
import { topicWords } from "./agent-entry"
import { MembershipEditor, NO_CONTROL, placeOf, recipients, SELECT, type Memberships, type Recipient, type Selection } from "./memberships"
import { useMailRequest, useReadNames, type MessagingProps } from "./model"

const MAX_RECENT = 5
const LIST = "Agents and sessions"
const NO_AGENTS = "No agent here yet. An agent works in one folder and starts when a message comes in."
const NO_MATCH = "No agent or session matches."
/** Says of an agent that another space shares where it is changed. */
export const ownedBy = (space: string) => `It belongs to ${space}, where you can change it.`
const things = (count: number, one: string) => `${countText(count)} ${count === 1 ? one : `${one}s`}`
export const ROW = "flex w-full min-w-0 items-center gap-2 p-3 text-left hover:bg-muted/60 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-current:bg-accent"
/** What a row says of its thing, with the space below it where it has no room beside it. */
export const ROW_TEXT = "flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1"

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
    {selected && <aside key={selected} tabIndex={-1} ref={panel} className="min-w-0 space-y-4 rounded-xl border p-4 wrap-anywhere outline-none lg:sticky lg:top-3 lg:max-h-[calc(100dvh-5rem)] lg:overflow-auto lg:[--sticky-inset:-1rem]">
      <Button size="sm" variant="ghost" onClick={back}><ArrowLeftIcon /> Back</Button>
      <StickyScope>{detail}</StickyScope>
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

/** Tells why the memberships of a participant cannot change on the open page, null where they can. */
export function useReadOnly(): (target: Recipient) => string | null {
  const { view, sharedIn } = useHeld()
  return target => {
    if (view && sharedIn("agent", target.id)) return ownedBy(spaceLabel(view, target.space) ?? "")
    return target.live?.control || target.agent?.revision ? null : "Read-only · requires mail:control"
  }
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
  const { sharedIn } = useHeld()
  const { topics = [], groups = [], broadcasts = false } = settings
  const editable = !sharedIn("agent", target.id) && (settings === target.live ? target.live.control : !!target.agent?.revision)
  return <section className="space-y-2 border-t pt-3">
    <h3 className="font-medium">{title}</h3>
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-muted-foreground">Topics · {topics.length}/16</span>
      {topics.map(pattern => <span className="inline-flex max-w-full items-center rounded-md bg-muted pl-2 text-xs" key={pattern}>
        {pattern.includes("*") ? <span className="py-1 pr-2">{topicWords(read(pattern))}</span> : <button className="py-1 pr-2 hover:underline" onClick={() => go({ view: "topics", topic: pattern })}>{read(pattern)}</button>}
        {editable && <Button size="icon-xs" variant="ghost" aria-label={`Unsubscribe from ${topicWords(read(pattern))}`} onClick={() => edit({ targets: [target], action: "unsubscribe", value: pattern })}><XIcon /></Button>}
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

/** Says where an agent of another space is changed, and leads there. */
function ElsewhereNote({ agent }: { agent: string }) {
  const router = useRouter()
  const { view, itemOf } = useHeld()
  const home = view?.spaces.find(({ id }) => id === itemOf("agent", agent)?.home)
  if (!view || !home) return null
  return <div className="flex flex-wrap items-center gap-2">
    <p className="min-w-0 flex-1 text-muted-foreground">{ownedBy(pathText(view, home))}</p>
    <Button size="sm" variant="outline" onClick={() => void router.navigate({ to: pageAddress(pageNamed("agents"), home.id), search: { view: "participants", participant: agent } })}>Open in {home.name}</Button>
  </div>
}

function ParticipantDetail({ data, go, compose, target, edit, command }: MessagingProps & {
  target: Recipient; edit: Edit; command: (action: AgentAction) => void
}) {
  const read = useReadNames()
  const { live, agent, id, name, node } = target
  const session = live?.session ?? agent?.conversation?.session
  const definition = agent?.revision?.definition
  const away = useHeld().sharedIn("agent", id) && agent !== undefined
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
      {agent?.wake?.wakeable === false && !live ? <p>It does not start by itself. {agent.wake.reason}</p>
        : state === "Unreachable" && <p>{!status ? "Machine not linked." : !status.online ? "Machine offline." : "Machine lacks the mail grant."}</p>}
      {live && !live.control && <p className="text-muted-foreground">{NO_CONTROL}</p>}
    </header>
    <div className="flex flex-wrap gap-2">
      <Button size="sm" onClick={() => compose("direct", live?.instance ?? id)}><MailIcon /> Compose</Button>
      {live && <OpenSession session={live.session} node={node} hub={data.machines[0]?.node} />}
      <Button variant="outline" size="sm" onClick={() => go({ view: "map", participant: live?.instance ?? id })}><NetworkIcon /> Map</Button>
      {(live?.control || definition) && !away && <Button variant="outline" size="sm" onClick={() => edit({ targets: [target] })}>Change memberships</Button>}
    </div>
    {live && <MembershipList title={`Now listens to · New messages: ${messagesText(live.inbound)}`} target={target} settings={live} edit={edit} go={go} />}
    {definition && <MembershipList title="Listens to" target={target} settings={definition} edit={edit} go={go} />}
    {agent && <section className="space-y-2 border-t pt-3">
      <h3 className="font-medium">Settings</h3>
      {definition && <AgentFacts definition={definition} />}
      {away ? <ElsewhereNote agent={id} /> : <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" disabled={!definition} onClick={() => command({ action: "edit", agent })}>Edit agent</Button>
        <Button size="sm" variant="outline" onClick={() => command({ action: state === "Paused" ? "resume" : "pause", agent })}>{state === "Paused" ? "Resume" : "Pause"}</Button>
        {!agent.alias && <Button size="sm" variant="outline" onClick={() => command({ action: "reclaim", agent })}>Reclaim name</Button>}
        <Button size="sm" variant="destructive" onClick={() => command({ action: "retire", agent })}>Retire</Button>
      </div>}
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
  const held = useHeld()
  const readOnly = useReadOnly()
  const inSpaces = useItemMenu()
  const known = recipients(data).filter(t => !search.node || t.node === search.node)
  const all = [...held.pick("agent", known.filter(t => t.agent), t => t.id), ...known.filter(t => !t.agent)]
  const actionsOf = (agent: NonNullable<Recipient["agent"]>): RowAction[] => {
    const { id, lifecycle } = agent.agent
    const paused = lifecycle === "paused"
    const ask = (action: Exclude<AgentAction["action"], "create">) => () => setCommand({ action, agent })
    if (held.sharedIn("agent", id)) return inSpaces.actions("agent", id)
    return [
      { label: "Edit…", icon: PencilIcon, movesFocus: true, onSelect: ask("edit"), testId: "agent-edit" },
      { label: paused ? "Resume…" : "Pause…", icon: paused ? PlayIcon : PauseIcon, movesFocus: true, onSelect: ask(paused ? "resume" : "pause"), testId: "agent-pause" },
      ...inSpaces.actions("agent", id),
      { label: "Retire…", icon: ArchiveXIcon, movesFocus: true, destructive: true, onSelect: ask("retire"), testId: "agent-retire" },
    ]
  }
  const selected = search.participant ? all.find(t => t.id === search.participant || t.live?.instance === search.participant) : undefined
  const rows = all.filter(t => {
    const state = stateOf(t, data).toLowerCase()
    const session = t.live?.session ?? t.agent?.conversation?.session
    if (search.session && session !== search.session || search.status && search.status !== state) return false
    const fields = [t.name, read(placeOf(t)), t.node, t.id, t.live?.handle, session, t.agent?.alias?.alias, t.agent?.wake?.reason, state, t.agent ? "agent" : "session"]
    return fields.join(" ").toLowerCase().includes(query.trim().replace(/^@/, "").toLowerCase())
  })
  const editable = rows.filter(t => readOnly(t) === null)
  const targets = editable.filter(t => checked.includes(t.id))
  return <>
    <Directory selected={search.participant} back={() => go({ participant: undefined })} detail={selected ?
      <ParticipantDetail {...props} target={selected} edit={edit} command={setCommand} /> : <p role="status">This agent or session is not here any more.</p>}>
      <StickyStack className="z-20 -mx-4 -mt-1 mb-2 flex flex-col gap-3 px-4 py-1" header={<>
        <div className="flex flex-wrap gap-2">
          <Input type="search" className="min-w-36 flex-1" value={query} onChange={event => setQuery(event.target.value)} aria-label="Search agents and sessions" placeholder="Name or status" />
          <select className={SELECT} value={search.status ?? ""} aria-label="Status" onChange={e => go({ status: e.target.value || undefined })}>
            <option value="">All states</option>
            {["Live", "Sleeping", "Paused", "Disabled", "Unreachable"].map(state => <option key={state} value={state.toLowerCase()}>{state}</option>)}
          </select>
          <Button variant="outline" className="pointer-coarse:min-h-11" onClick={() => setCommand({ action: "create" })} data-testid="agent-new"><PlusIcon /> New agent</Button>
        </div>
        {search.session && <Button size="sm" variant="secondary" className="self-start" onClick={() => go({ session: undefined })}>Clear session filter <XIcon /></Button>}
      </>}>
        <section aria-label={LIST} tabIndex={-1} onFocus={inSpaces.keepFocus} className="divide-y rounded-xl border outline-none">
          <Sticky className="flex min-h-11 flex-wrap items-center gap-2 rounded-t-xl border-border px-3 py-1 text-xs text-muted-foreground data-stuck:rounded-none">
            <input type="checkbox" aria-label="Select all you can change" disabled={!editable.length} checked={!!targets.length && targets.length === editable.length} onChange={e => setChecked(e.target.checked ? editable.map(t => t.id) : [])} />
            {things(rows.filter(t => t.agent).length, "agent")}, {things(rows.filter(t => !t.agent).length, "session")}
            {!!targets.length && <Button className="ml-auto" size="sm" onClick={() => edit({ targets })}>Change memberships ({targets.length})</Button>}
          </Sticky>
          {rows.map(t => {
            const Icon = t.agent ? BotIcon : MessagesSquareIcon
            const state = stateOf(t, data)
            const handle = t.agent?.alias?.alias ?? t.live?.handle
            return <div key={t.id} className="flex items-center gap-1 pr-2 pl-3" data-testid="agent-row" data-agent={t.agent?.agent.id}>
              <input type="checkbox" aria-label={`Select ${t.name} on ${read(placeOf(t))}`} disabled={readOnly(t) !== null} checked={checked.includes(t.id)} onChange={e => setChecked(e.target.checked ? [...checked, t.id] : checked.filter(id => id !== t.id))} />
              <button className={ROW} aria-current={t === selected} onClick={() => go({ participant: t.id })}>
                <Icon className="size-4 shrink-0 text-muted-foreground" />
                <span className={ROW_TEXT}>
                  <span className="grid min-w-0 flex-1 basis-48"><span className="truncate font-medium">{t.name}</span>
                    <SpaceLine space={t.agent ? null : spaceBefore(spaces, t.space, held.view ? held.space?.id ?? ALL_SPACES : undefined)} rest={`${t.machine} · ${t.agent ? "Agent" : "Session"}${handle && t.name !== `@${handle}` ? ` · @${handle}` : t.live ? ` · ${t.live.session}` : ""}`} className="text-xs text-muted-foreground" />
                  </span>
                  {t.agent && <ItemPlace kind="agent" id={t.id} />}
                </span>
                <span className="text-xs">{state}</span>
              </button>
              {t.agent && <RowMenu label={`Actions for ${t.name}`} actions={actionsOf(t.agent)} testId="agent-menu" />}
              {!t.agent && <span aria-hidden className="size-7 shrink-0 pointer-coarse:size-11" />}
            </div>
          })}
          {!rows.length && <p className="p-5 text-center text-pretty text-muted-foreground">{all.length > 0 ? NO_MATCH : NO_AGENTS}</p>}
        </section>
      </StickyStack>
    </Directory>
    {inSpaces.dialogs}
    {selection && <MembershipEditor {...props} selection={selection} close={() => edit(undefined)} />}
    {command && <AgentEditor {...props} command={command} close={() => setCommand(undefined)} />}
  </>
}
