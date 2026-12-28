import { useEffect, useState } from "react"
import { ArrowLeftIcon, MailIcon, NetworkIcon } from "lucide-react"

import { useApp } from "@/store"
import { MESSAGING, OWNER, type Activity as Entry, type ActivityPage, type Snapshot, type Trace } from "@/store/messaging"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { useHeld } from "#web/spaces/page-scope"
import { placeOf } from "./memberships"
import { useMailRequest, useReadNames, useTrace, type MessagingProps } from "./model"

const FIELD = "min-w-0 max-w-full rounded-md border bg-background px-2 py-1 text-sm"
const HOUR = 3600000
const RANGES = [["Last hour", HOUR], ["Last day", 24 * HOUR], ["Last week", 168 * HOUR]] as const
const OUTCOMES = ["queued", "held", "delivered", "refused", "rejected", "dropped", "unknown"]
const time = (stamp: number) => new Date(stamp).toLocaleString()
const author = (item: Entry) => item.sender_session === OWNER ? "You" : item.sender_handle ? `@${item.sender_handle}` : item.sender

function replyTarget(data: Snapshot, trace: Trace) {
  const { sender_session: sender, kind } = trace.message
  const peer = sender === OWNER && kind === "direct" ? trace.deliveries[0]?.recipient_session : sender
  if (!peer || peer === OWNER) return
  const agent = peer.split("#")[1]
  if (agent && data.agents.some(row => row.agent.id === agent)) return agent
  return data.participants.find(row => row.instance === peer)?.instance
}

function Delivery({ data, search, go, compose, refresh }: MessagingProps) {
  const request = useMailRequest()
  const read = useReadNames()
  const { trace, error } = useTrace(search.seq)
  const [failed, setFailed] = useState<string>()
  const mailbox = search.box === "messages"
  const target = trace && mailbox ? replyTarget(data, trace) : undefined
  async function markRead(seq: number) {
    try {
      await request(`${MESSAGING}/activity/${seq}/read`, {})
      refresh()
    } catch (reason) {
      setFailed(String(reason))
    }
  }
  return (
    <section aria-label="Message details" className="min-w-0 space-y-4 rounded-lg border p-4 text-sm">
      <Button variant="ghost" size="sm" onClick={() => go({ seq: undefined })}><ArrowLeftIcon /> Back to messages</Button>
      {error && <p role="alert">This message is no longer available. {error}</p>}
      {trace && <>
        <div>
          <h3 className="break-words font-medium">{author(trace.message)} · {read(trace.message.topic ?? trace.message.kind)}</h3>
          <p className="text-xs text-muted-foreground">{time(trace.message.created_ms)} · {trace.message.node_label ?? "Machine not recorded"}</p>
        </div>
        <div className="whitespace-pre-wrap rounded-md bg-muted p-3 [overflow-wrap:anywhere]">{trace.text}</div>
        <div className="flex flex-wrap gap-2">
          {target && <Button size="sm" onClick={() => compose("direct", target)}>Reply privately</Button>}
          {mailbox && trace.message.sender_session !== OWNER && !search.session && <Button size="sm" variant="outline" onClick={() => go({ session: trace.message.sender_session, seq: undefined, node: undefined })}>Show conversation</Button>}
          {mailbox && trace.message.unread && <Button size="sm" variant="outline" onClick={() => void markRead(trace.message.seq)}>Mark read</Button>}
          <Button size="sm" variant="outline" onClick={() => go({ view: "map", seq: trace.message.seq })}><NetworkIcon /> Trace delivery</Button>
          {trace.message.topic && <Button size="sm" variant="outline" onClick={() => go({ view: "topics", topic: trace.message.topic ?? undefined })}>View topic</Button>}
        </div>
        {mailbox && !target && trace.message.kind === "direct" && <p>This participant is no longer reachable at the same address.</p>}
        {failed && <p role="alert">{failed}</p>}
        <h4 className="font-medium">Recipients ({trace.deliveries.length})</h4>
        {trace.deliveries.map(row => <div key={row.recipient_session} className="space-y-1 border-t pt-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            {row.recipient_session === OWNER ? "You" : row.recipient_handle ? `@${row.recipient_handle}` : row.recipient_name ?? "Unknown recipient"}
            <StatusPill label={row.status} tone={stateTone(row.status)} />
          </div>
          <p className="break-words text-xs text-muted-foreground">{time(row.updated_ms)} · {row.recipient_node ?? "Machine not recorded"} {row.reason}</p>
          {row.status === "held" && <Button size="sm" variant="outline" onClick={() => go({ view: "inbox", box: "review" })}>Open review queue</Button>}
        </div>)}
        {trace.message.skipped > 0 && <p>Skipped: {trace.message.skipped}</p>}
        {trace.work.map(item => <Button key={item.name} variant="outline" size="sm" onClick={() => go({ view: "work", group: item.group })}>{read(item.group)} · {item.state}</Button>)}
        {trace.thread.length > 1 && <div><h4 className="font-medium">Public thread</h4>
          {trace.thread.map(row => <button key={row.seq} disabled={row.seq === search.seq} className="block w-full border-b py-2 text-left hover:bg-muted disabled:font-medium" onClick={() => go({ view: "activity", seq: row.seq })}>{author(row)} · {time(row.created_ms)}</button>)}
        </div>}
      </>}
    </section>
  )
}

function Feed(props: MessagingProps & { query: string }) {
  const { query, go, search } = props
  const updated = useApp(store => store.messaging.updated)
  const request = useMailRequest()
  const read = useReadNames()
  const [page, setPage] = useState<ActivityPage>()
  const [before, setBefore] = useState<number>()
  const [error, setError] = useState<string>()
  const revision = before === undefined ? updated : null
  useEffect(() => {
    let current = true
    const params = new URLSearchParams(query)
    if (before !== undefined) params.set("before", String(before))
    void request<ActivityPage>(`${MESSAGING}/activity?${params}`).then(next => {
      if (!current) return
      setError(undefined)
      setPage(old => before !== undefined && old ? { items: [...old.items, ...next.items], next: next.next } : next)
    }, reason => { if (current) setError(String(reason)) })
    return () => { current = false }
  }, [before, request, query, revision])
  return (
    <div className={search.seq ? "grid min-w-0 items-start gap-4 lg:grid-cols-2" : "min-w-0"}>
      <div className={search.seq ? "hidden lg:block" : undefined}>
        {error && <p role="alert">{error}</p>}
        {before !== undefined && <Button variant="ghost" onClick={() => setBefore(undefined)}>Show latest</Button>}
        {page?.items.length === 0 && <EmptyState icon={MailIcon}>No messages match this view.</EmptyState>}
        <div className="divide-y rounded-lg border">
          {page?.items.map(item => <button key={item.seq} aria-current={item.seq === search.seq} className="flex w-full flex-wrap items-center justify-between gap-2 px-4 py-3 text-left text-sm hover:bg-muted aria-current:bg-muted" onClick={() => go({ seq: item.seq })}>
            <span className="grid min-w-0 gap-1">
              <span className="break-words font-medium">{item.unread && <span className="text-primary">Unread · </span>}{author(item)} · {read(item.topic ?? item.kind)}</span>
              <span className="text-xs text-muted-foreground">{time(item.created_ms)} {item.node_label}{item.replies > 0 && ` · ${item.replies} replies`}</span>
            </span>
            <span className="flex flex-wrap gap-1">{item.statuses.map(status => <StatusPill key={status} label={status} tone={stateTone(status)} />)}</span>
          </button>)}
        </div>
        {page?.next && <Button className="mt-3" variant="outline" onClick={() => setBefore(page.next ?? undefined)}>Load older messages</Button>}
      </div>
      {search.seq !== undefined && <Delivery key={search.seq} {...props} />}
    </div>
  )
}

export function Activity(props: MessagingProps) {
  const { data, search, go } = props
  const read = useReadNames()
  const [kind, setKind] = useState("")
  const [since, setSince] = useState("")
  const { space } = useHeld()
  const params = new URLSearchParams()
  // A shared topic or agent also has messages that only involve its own space.
  if (space && !search.topic && !search.session) params.set("space", space.id)
  const mailbox = search.view === "inbox"
  if (mailbox) params.set("mailbox", "true")
  if (search.node) params.set("node", search.node)
  if (search.topic) params.set("topic", search.topic)
  if (search.session) params.set("session", search.session)
  if (search.status) params.set("status", search.status)
  if (kind) params.set("kind", kind)
  if (since) params.set("since", since)
  const query = params.toString()
  return <section className="space-y-4">
    {search.session && <Button variant="ghost" size="sm" onClick={() => go({ session: undefined, seq: undefined })}><ArrowLeftIcon /> All conversations</Button>}
    <div className="flex flex-wrap gap-2">
      <select aria-label="Message type" className={FIELD} value={kind} onChange={event => setKind(event.target.value)}>
        <option value="">All types</option><option value="direct">Direct</option><option value="topic">Topic</option><option value="broadcast">Broadcast</option><option value="work">With work</option>
      </select>
      <select aria-label="Outcome" className={FIELD} value={search.status ?? ""} onChange={event => go({ status: event.target.value || undefined, seq: undefined })}>
        <option value="">All outcomes</option>{OUTCOMES.map(value => <option key={value}>{value}</option>)}
      </select>
      <select aria-label="Time period" className={FIELD} onChange={event => setSince(event.target.value ? String(Date.now() - Number(event.target.value)) : "")}>
        <option value="">All time</option>{RANGES.map(([name, value]) => <option key={name} value={value}>{name}</option>)}
      </select>
      <select aria-label="Filter by topic" className={FIELD} value={search.topic ?? ""} onChange={event => go({ topic: event.target.value || undefined, seq: undefined })}>
        <option value="">Every topic</option>{data.topics.map(topic => <option key={topic.name} value={topic.name}>{read(topic.name)}</option>)}
      </select>
      <select aria-label="Filter by session" className={FIELD} value={search.session ?? ""} onChange={event => go({ session: event.target.value || undefined, seq: undefined })}>
        <option value="">Every session</option>{data.participants.map(peer => <option key={peer.instance} value={mailbox ? peer.instance : peer.session}>{peer.name} · {read(placeOf(peer))}</option>)}
      </select>
    </div>
    <Feed key={query} query={query} {...props} />
  </section>
}
