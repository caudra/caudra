import { useEffect, useState } from "react"

import type { CommissionView } from "@/inbox/api"
import { assigneeOn, STATE_LABELS } from "@/inbox/model"
import { useApp } from "@/store"
import { splitName } from "@/spaces/names"
import type { WorkGroup } from "@/store/messaging"
import { Badge } from "#web/components/ui/badge"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { useHeld } from "#web/spaces/page-scope"
import { CommissionCard } from "#web/watch/commission-card"
import { WatchSteering } from "#web/watch/watch-parts"
import { MembershipEditor, recipients, type Recipient, type Selection, SELECT } from "./memberships"
import { useReadNames, type MessagingProps } from "./model"
import { Directory } from "./participants"
import { GroupEditor, type GroupAction } from "./work-editor"
import { Queue } from "./work-queue"

function Commission({ commission }: { commission: CommissionView }) {
  const view = useApp(state => state.commissionViews[commission.id])
  return <div className="flex flex-col gap-2 py-2">
    <CommissionCard id={commission.id} />
    <WatchSteering view={view && view.revision >= commission.revision ? view : commission} />
  </div>
}

/** The commissions that an agent of the page requests or works on. */
function Commissions({ data, search, go }: Pick<MessagingProps, "data" | "search" | "go">) {
  const { space } = useHeld()
  const listing = useApp(state => state.commissionListing)
  const error = useApp(state => state.inboxError)
  const refresh = useApp(state => state.refreshCommissions)
  const more = useApp(state => state.moreCommissions)
  const follow = useApp(state => state.followInbox)
  const [selected, setSelected] = useState<string>()
  useEffect(() => {
    void refresh()
    return follow()
  }, [refresh, follow])
  const machines = new Map(data.agents.map(({ agent }) => [agent.id, agent.node]))
  const isHere = ({ requester, assignee }: CommissionView) => space === null || machines.has(requester) || machines.has(assignee)
  const visible = listing?.items.filter(item => isHere(item) && (!search.node || (item.live?.node ?? machines.get(item.assignee)) === search.node))
  return <section className="space-y-2 border-t pt-4">
    <Sticky className="-mx-4 -mt-1 mb-1 flex flex-wrap items-center justify-between gap-2 px-4 py-1">
      <h3 className="font-medium">Commissions</h3>
      <Button variant="outline" size="sm" onClick={() => go({ view: "inbox", box: "review" })}>Needs review</Button>
    </Sticky>
    <p className="text-muted-foreground">An agent requests a specific assignee. Commissions do not use consumer groups.</p>
    {error && <p role="alert">{error}</p>}
    {!error && !listing && <p role="status">Loading commissions…</p>}
    {visible?.length === 0 && <p>No commissions in this scope{listing?.next ? " on these pages" : ""}.</p>}
    {visible?.map(item => <div key={item.id} className="border-t">
      <button className="flex w-full flex-wrap justify-between gap-1 py-2 text-left hover:underline" aria-expanded={selected === item.id} onClick={() => setSelected(selected === item.id ? undefined : item.id)}>
        <span>{assigneeOn(item, item.watch?.machine ?? null)} · {item.id}</span>
        <span>{item.approval === "pending" ? "Needs review" : STATE_LABELS[item.state]}</span>
      </button>
      {selected === item.id && <Commission commission={item} />}
    </div>)}
    {listing?.next && <Button variant="outline" size="sm" onClick={() => void more()}>Older commissions</Button>}
  </section>
}

function joined(member: Recipient, name: string) {
  return member.live?.groups.includes(name) || member.agent?.revision?.definition.groups?.includes(name)
}

function backlog({ counts }: WorkGroup) {
  return counts.pending + counts.active + counts.paused
}

function Members({ people, group, data, refresh, go }: Pick<MessagingProps, "data" | "refresh" | "go"> & { people: Recipient[]; group: WorkGroup }) {
  const [selection, setSelection] = useState<Selection>()
  const members = people.filter(person => joined(person, group.name))
  const joining = people.filter(({ space }) => space === splitName(group.name).space)
  const [target, setTarget] = useState("")
  const person = joining.find(member => member.id === target)
  return <section className="space-y-2">
    <Sticky className="-mx-4 -mt-1 mb-1 px-4 py-1"><h4 className="font-medium">Members in scope</h4></Sticky>
    {members.length === 0 && <p>No live or saved members in this scope.</p>}
    {members.map(member => {
      const live = member.live?.groups.includes(group.name)
      const saved = member.agent?.revision?.definition.groups?.includes(group.name)
      return <div className="flex flex-wrap items-center justify-between gap-2" key={member.id}>
        <div>
          <button className="text-left underline-offset-2 hover:underline" onClick={() => go({ view: "participants", participant: member.id })}>{member.name} · {member.machine}</button>
          <p className="text-xs text-muted-foreground">{live ? saved ? "Live and saved" : "Live only" : "Saved only"}</p>
        </div>
        <Button size="sm" variant="outline" onClick={() => setSelection({ action: "leave", value: group.name, targets: [member] })}>Remove</Button>
      </div>
    })}
    <div className="flex flex-wrap gap-2">
      <select className={`${SELECT} flex-1`} aria-label="Member to add" value={person?.id ?? ""} onChange={event => setTarget(event.target.value)}>
        <option value="">Choose a session or agent</option>
        {joining.map(member => <option key={member.id} value={member.id}>{member.name} · {member.machine} · {member.id}</option>)}
      </select>
      <Button size="sm" variant="outline" disabled={!person} onClick={() => person && setSelection({ action: "join", value: group.name, targets: [person] })}>Add member</Button>
    </div>
    {selection && <MembershipEditor data={data} refresh={refresh} selection={selection} close={() => setSelection(undefined)} />}
  </section>
}

export function Work({ data, search, go, refresh }: MessagingProps) {
  const read = useReadNames()
  const [edit, setEdit] = useState<GroupAction>()
  const people = recipients(data).filter(member => !search.node || member.node === search.node)
  const groups = data.groups.filter(group => !search.node || people.some(member => joined(member, group.name)))
  const current = data.groups.find(group => group.name === search.group)
  const counts = current?.counts
  const list = <div className="min-w-0 space-y-4 wrap-anywhere">
    <section className="space-y-4">
      <Sticky className="-mx-4 -mt-1 mb-3 flex flex-wrap items-center justify-between gap-2 px-4 py-1">
        <h3 className="font-medium">Consumer groups</h3>
        <Button size="sm" variant="outline" onClick={() => setEdit({ action: "create" })}>New group</Button>
      </Sticky>
      <p className="text-muted-foreground">Each matching post queues one item per group. One member at a time claims it. Topic subscribers get separate notifications.</p>
      {search.node && <p>Showing groups with members on this machine. Queues and changes apply across all machines.</p>}
      {groups.length === 0 && <p>{search.node ? "No groups with known members on this machine." : "No consumer groups yet."}</p>}
      <div className="divide-y">
        {groups.map(group => <button key={group.name} className="grid w-full gap-1 rounded px-2 py-3 text-left hover:bg-muted aria-current:bg-muted" aria-current={current === group} onClick={() => go({ group: group.name })}>
          <span className="flex flex-wrap items-center justify-between gap-2 font-medium">{read(group.name)}{group.paused && <Badge variant="secondary">Paused</Badge>}</span>
          <span className="font-mono text-xs">{group.patterns.join(", ")}</span>
          <span className="text-xs text-muted-foreground">{backlog(group)}/{group.policy.max_backlog} backlog · {group.counts.active} active · {group.counts.paused} paused · {group.counts.failed} failed</span>
        </button>)}
      </div>
    </section>
    <Commissions data={data} search={search} go={go} />
  </div>
  const detail = !current || !counts ? <p role="status">The group {read(search.group ?? "")} is no longer available.</p> : <>
    <div>
      <h3 className="text-base font-medium">{read(current.name)} · {current.paused ? "Paused" : "Active"}</h3>
      <p className="font-mono text-xs">{current.patterns.join(", ")}</p>
      <p className="mt-2">{backlog(current)}/{current.policy.max_backlog} backlog · {counts.pending} pending · {counts.active}/{current.policy.concurrency} active · {counts.paused} paused</p>
      <p>{current.policy.max_attempts} attempts per item · {counts.completed} completed · {counts.failed} failed · {counts.cancelled} cancelled</p>
      {search.node && <p className="text-muted-foreground">This queue and its controls cover all machines.</p>}
    </div>
    <div className="flex flex-wrap gap-2">
      <Button size="sm" variant="outline" onClick={() => setEdit({ action: "edit", group: current })}>Edit group</Button>
      <Button size="sm" variant="outline" onClick={() => setEdit({ action: current.paused ? "resume" : "pause", group: current })}>{current.paused ? "Resume group" : "Pause group"}</Button>
      <Button size="sm" variant="outline" onClick={() => go({ view: "map", group: current.name })}>View on map</Button>
      <Button size="sm" variant="destructive" disabled={backlog(current) > 0} onClick={() => setEdit({ action: "delete", group: current })}>Delete group</Button>
    </div>
    {backlog(current) > 0 && <p className="text-xs text-muted-foreground">Finish or cancel all outstanding items before deleting this group.</p>}
    <Members key={current.name} people={people} group={current} data={data} refresh={refresh} go={go} />
    <Queue key={`${current.name}:${search.status}`} group={current} status={search.status} go={go} refresh={refresh} />
  </>
  return <>
    <Directory selected={search.group} back={() => go({ group: undefined, status: undefined })} detail={detail}>{list}</Directory>
    {edit && <GroupEditor edit={edit} close={() => setEdit(undefined)} data={data} refresh={refresh} go={go} />}
  </>
}
