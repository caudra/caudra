import { useState, type SubmitEvent } from "react"
import { ArchiveIcon, ArchiveRestoreIcon, HashIcon, MailIcon, NetworkIcon, PencilIcon, RadioIcon } from "lucide-react"

import { GENERAL } from "@/spaces/api"
import { scopedName, splitName } from "@/spaces/names"
import type { Snapshot, Topic } from "@/store/messaging"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { ItemPlace, useHeld, useItemMenu, useNewHome } from "#web/spaces/page-scope"
import { matchingGroups, matchingPatterns, MembershipEditor, namesOf, placeOf, reaches, recipients, SELECT, validTopic, type Selection } from "./memberships"
import { useMailRequest, useReadNames, type MessagingProps } from "./model"
import { Directory, Recent, ROW, ROW_TEXT, stateOf, useReadOnly } from "./participants"

function category(topic: Topic) {
  return topic.archived ? "Archived" : topic.revision ? "Managed" : "Observed"
}

/** Whether the hub knows `topic`. It refuses to share one that only a subscription names. */
const isKnown = ({ revision, count, also }: Topic) => revision > 0 || count > 0 || also !== undefined

/** What each participant takes of `topic`, in its own space and in each it is shared with. */
function subscriptions(data: Snapshot, topic: Topic) {
  const spaces = namesOf(topic).map(name => splitName(name).space)
  return recipients(data).filter(target => spaces.includes(target.space)).map(target => {
    const active = target.live?.topics.filter(p => reaches(p, topic)) ?? []
    const saved = target.agent?.revision?.definition.topics?.filter(p => reaches(p, topic)) ?? []
    return { target, active, saved, patterns: [...new Set([...active, ...saved])] }
  })
}

function ArchivePreview({ topic, data, go }: MessagingProps & { topic: Topic }) {
  const read = useReadNames()
  const subscribers = subscriptions(data, topic).filter(s => s.patterns.length)
  const groups = matchingGroups(data.groups, topic.name)
  return <section className="space-y-3 wrap-anywhere">
    <p>Archiving <strong>{read(topic.name)}</strong> blocks new posts and thread replies on every machine. History, subscriptions, accepted deliveries and queued work stay intact.</p>
    <div><h3 className="font-medium">Matching subscriptions · {subscribers.length}</h3>
      {subscribers.map(({ target, patterns }) => <p key={target.id} className="text-muted-foreground">{target.name} · {target.machine} · {patterns.map(p => splitName(p).name).join(", ")}</p>)}
    </div>
    <div><h3 className="font-medium">Consumer groups · {groups.length}</h3>
      {groups.map(g => <p key={g.name} className="text-muted-foreground">{read(g.name)} · {matchingPatterns(g, topic.name).join(", ")}</p>)}
    </div>
    <Recent go={go} topic={topic.name} activity={data.activity} />
  </section>
}

type CatalogEdit = { original: Topic; toggle: boolean }

export function TopicEditor(props: MessagingProps & { close: () => void; edit?: CatalogEdit }) {
  const { close, data, refresh, go, edit } = props
  const request = useMailRequest()
  const read = useReadNames()
  const original = edit?.original
  const home = useNewHome()
  const [typed, setName] = useState("")
  const bare = typed.trim()
  const name = original?.name ?? (bare && scopedName(home.into, bare))
  const [description, setDescription] = useState(original?.description ?? "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const current = data.topics.find(t => namesOf(t).includes(name))
  const archived = edit?.toggle ? !original?.archived : !!original?.archived
  const action = edit?.toggle ? (archived ? "Archive topic" : "Restore topic") : original?.revision ? "Save description" : current ? "Adopt topic" : "Create topic"
  const issue = original && original.revision !== current?.revision ? "This topic changed. Close and review its latest settings."
    : !original && current && (current.revision || current.name !== name) ? "This name is already taken. Edit the existing topic instead."
    : name && !validTopic(name) ? "A topic is lowercase words with dots between them, such as ci.failures." : ""

  async function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!name || busy || issue) return
    setBusy(true)
    setError("")
    try {
      await request("/api/messaging/topics", { name, description: description.trim(), archived, revision: original?.revision ?? 0 })
      refresh()
      close()
      go({ view: "topics", topic: name, status: undefined })
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
      refresh()
    } finally {
      setBusy(false)
    }
  }

  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="sm:max-w-lg" showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle>{!edit ? home.title("New topic") : edit.toggle ? action : original?.revision ? "Edit topic" : "Adopt topic"}</DialogTitle>
        <DialogDescription>{edit?.toggle ? read(name) : original ? "The name cannot change." : "Agents post to a topic. Agents that listen to it get each post. Its name cannot change later."}</DialogDescription>
      </DialogHeader>
      <DialogBody>
        {edit?.toggle && (archived ? <ArchivePreview {...props} topic={edit.original} /> : <p>Restoring this topic allows new posts and replies. The hub won’t replay old messages.</p>)}
        <form id="topic-editor" className="space-y-3" onSubmit={submit}>
          {!edit?.toggle && <>
            {!original && home.field}
            <label className="grid gap-1">Topic name<Input required value={original ? read(name) : typed} onChange={event => setName(event.target.value)} readOnly={!!original} disabled={busy} placeholder="ci.failures" maxLength={128} autoCapitalize="none" spellCheck={false} data-testid="topic-name" /></label>
            <label className="grid gap-1">Description<Textarea value={description} onChange={event => setDescription(event.target.value)} disabled={busy} /></label>
          </>}
        </form>
      </DialogBody>
      {(issue || error) && <p role="alert" className="text-sm wrap-anywhere text-destructive">{issue || error}</p>}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={busy} onClick={close}>Cancel</Button>
        <Button form="topic-editor" type="submit" variant={edit?.toggle && archived ? "destructive" : "default"} disabled={busy || home.gone || !name || !!issue} data-testid="topic-save">{busy ? "Saving…" : action}</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
}

function Subscribers({ topic, data, search, go, edit }: MessagingProps & { topic: Topic; edit: (selection: Selection) => void }) {
  const read = useReadNames()
  const readOnly = useReadOnly()
  const [adding, setAdding] = useState(false)
  const [query, setQuery] = useState("")
  const [checked, setChecked] = useState<string[]>([])
  const scoped = subscriptions(data, topic).filter(({ target }) => !search.node || target.node === search.node)
  const matches = scoped.filter(row => row.patterns.length)
  const rows = adding ? scoped.filter(({ target }) => `${target.name} ${target.machine} ${target.live?.handle ?? ""}`.toLowerCase().includes(query.trim().toLowerCase())) : matches
  const editable = rows.map(row => row.target).filter(target => readOnly(target) === null)
  const targets = editable.filter(t => checked.includes(t.id))
  const selectedPatterns = rows.filter(r => checked.includes(r.target.id)).flatMap(r => r.patterns)
  const value = adding || selectedPatterns.some(p => !p.includes("*")) ? topic.name : selectedPatterns[0]
  return <section className="space-y-2 border-t pt-3">
    <StickyStack className="z-20 -mx-4 -mt-1 mb-1 flex flex-col gap-2 px-4 py-1" header={<>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-medium">Subscriptions · {matches.length}{search.node && " in scope"}</h3>
        <Button size="sm" variant="outline" onClick={() => { setAdding(!adding); setChecked([]) }}>{adding ? "Show subscribers" : "Attach participants"}</Button>
      </div>
      {adding && <Input type="search" value={query} onChange={e => setQuery(e.target.value)} placeholder="Name or machine" aria-label="Find participants" />}
    </>}>
      {rows.length ? <div className="divide-y rounded-lg border">
        <Sticky className="flex min-h-10 items-center gap-2 rounded-t-lg border-border px-2 text-xs text-muted-foreground data-stuck:rounded-none">
          <label className="flex items-center gap-2"><input type="checkbox" disabled={!editable.length} checked={!!targets.length && targets.length === editable.length} onChange={e => setChecked(e.target.checked ? editable.map(t => t.id) : [])} /> Select all editable</label>
          <Button size="sm" className="ml-auto" disabled={!targets.length} onClick={() => edit({ targets, topic: topic.name, action: adding ? "subscribe" : "unsubscribe", value })}>
            {adding ? "Attach" : "Detach"} ({targets.length})
          </Button>
        </Sticky>
        {rows.map(({ target, active, saved, patterns }) => {
          const why = readOnly(target)
          return <div key={target.id} className="flex items-center gap-2 p-2">
            <input type="checkbox" disabled={why !== null} aria-label={`Select ${target.name} on ${target.machine}`} checked={checked.includes(target.id)} onChange={e => setChecked(e.target.checked ? [...checked, target.id] : checked.filter(id => id !== target.id))} />
            <div className="min-w-0 text-xs text-muted-foreground">
              <button className="text-left text-sm font-medium text-foreground hover:underline" onClick={() => go({ view: "participants", participant: target.id })}>{target.name}</button> · {read(placeOf(target))} · {stateOf(target, data)}
              {patterns.map(pattern => <p key={pattern}>{pattern.includes("*") ? `Wildcard ${splitName(pattern).name}` : "Exact"} · {[active.includes(pattern) && "active now", saved.includes(pattern) && "saved"].filter(Boolean).join(" and ")}</p>)}
              {why && <p>{why}</p>}
            </div>
          </div>
        })}
      </div> : <p className="text-muted-foreground">{adding ? "No participants match." : "No known subscriptions in this scope."}</p>}
    </StickyStack>
  </section>
}

function TopicDetail({ topic, edit, membership, ...props }: MessagingProps & { topic: Topic; edit: (edit: CatalogEdit) => void; membership: (selection: Selection) => void }) {
  const { data, go, compose } = props
  const read = useReadNames()
  const groups = matchingGroups(data.groups, topic.name)
  const away = useHeld().sharedIn("topic", topic.name)
  return <>
    <header className="space-y-1">
      <h2 className="text-base font-semibold">{read(topic.name)}</h2>
      <p className="text-muted-foreground">{category(topic)} · {topic.count} messages{topic.latest_ms !== null && ` · ${new Date(topic.latest_ms).toLocaleString()}`}</p>
      {topic.description && <p className="whitespace-pre-wrap">{topic.description}</p>}
      {topic.archived && <p>Restore this topic to allow new posts and replies.</p>}
    </header>
    <div className="flex flex-wrap gap-2">
      <Button size="sm" disabled={topic.archived} onClick={() => compose("topic", topic.name)}><MailIcon /> Compose</Button>
      <Button size="sm" variant="outline" onClick={() => go({ view: "map", topic: topic.name })}><NetworkIcon /> Map</Button>
      {!away && <Button size="sm" variant="outline" onClick={() => edit({ original: topic, toggle: false })}>{topic.revision ? "Edit description" : "Adopt"}</Button>}
      {!away && <Button size="sm" variant="outline" onClick={() => edit({ original: topic, toggle: true })}><ArchiveIcon /> {topic.archived ? "Restore" : "Archive"}</Button>}
    </div>
    <Subscribers {...props} topic={topic} edit={membership} />
    {!!groups.length && <section className="space-y-2 border-t pt-3">
      <Sticky className="-mx-4 -mt-1 mb-1 px-4 py-1"><h3 className="font-medium">Consumer groups · {groups.length}</h3></Sticky>
      <p className="text-xs text-muted-foreground">Each group queues one job per new post, separate from notifications. Replies don’t queue work.</p>
      {groups.map(group => <button key={group.name} className="block text-left hover:underline" onClick={() => go({ view: "work", group: group.name })}>
        {read(group.name)}{group.paused && " (paused)"} · {matchingPatterns(group, topic.name).join(", ")}
      </button>)}
    </section>}
    <Recent activity={data.activity} go={go} topic={topic.name} />
  </>
}

export function Topics(props: MessagingProps) {
  const { data, search, go, compose, newTopic } = props
  const held = useHeld()
  const inSpaces = useItemMenu()
  const read = useReadNames()
  const [query, setQuery] = useState("")
  const [edit, setEdit] = useState<CatalogEdit>()
  const [selection, setSelection] = useState<Selection>()
  const selected = data.topics.find(t => namesOf(t).some(name => name === search.topic))
  const shown = data.topics.filter(t => (!search.status || category(t).toLowerCase() === search.status) && `${read(t.name)} ${t.description}`.toLowerCase().includes(query.trim().toLowerCase()))
  const actionsOf = (topic: Topic): RowAction[] => {
    if (held.sharedIn("topic", topic.name)) return inSpaces.actions("topic", topic.name)
    return [
      { label: "Edit description…", icon: PencilIcon, movesFocus: true, onSelect: () => setEdit({ original: topic, toggle: false }), testId: "topic-edit" },
      ...(isKnown(topic) ? inSpaces.actions("topic", topic.name) : []),
      { label: topic.archived ? "Restore…" : "Archive…", icon: topic.archived ? ArchiveRestoreIcon : ArchiveIcon, movesFocus: true, onSelect: () => setEdit({ original: topic, toggle: true }), testId: "topic-archive" },
    ]
  }
  return <>
    <Directory selected={search.topic} back={() => go({ topic: undefined })} detail={selected ?
      <TopicDetail key={selected.name} {...props} topic={selected} edit={setEdit} membership={setSelection} /> : <p role="status">This topic is no longer in the catalog or retained history.</p>}>
      <Sticky className="-mx-4 -mt-1 mb-2 flex flex-wrap gap-2 px-4 py-1">
        <Input type="search" className="min-w-32 flex-1" value={query} onChange={event => setQuery(event.target.value)} aria-label="Search topics" placeholder="Name or description" />
        <select className={SELECT} value={search.status ?? ""} aria-label="Topic status" onChange={event => go({ status: event.target.value || undefined })}>
          <option value="">All topics</option>
          {["Managed", "Observed", "Archived"].map(status => <option key={status} value={status.toLowerCase()}>{status}</option>)}
        </select>
      </Sticky>
      {search.node && <p className="text-xs text-muted-foreground">Topics belong to the hub. The machine filter applies to subscribers.</p>}
      <section aria-label="Topics" tabIndex={-1} onFocus={inSpaces.keepFocus} className="divide-y rounded-xl border outline-none">
        {shown.map(topic => {
          const { name } = splitName(topic.name)
          return <div key={topic.name} className="flex items-center pr-2" data-testid="topic-row" data-topic={name}><button aria-current={topic === selected} className={ROW} onClick={() => go({ topic: topic.name })}>
            <HashIcon className="size-4 shrink-0 text-muted-foreground" />
            <span className={ROW_TEXT}>
              <span className="grid min-w-0 flex-1 basis-48"><span className="truncate font-medium">{name}</span>
                <span className="truncate text-xs text-muted-foreground">{category(topic)}{topic.description && ` · ${topic.description}`}</span>
              </span>
              <ItemPlace kind="topic" id={topic.name} />
            </span>
            <span className="shrink-0 text-right text-xs text-muted-foreground">{topic.count} messages{topic.latest_ms !== null && <span className="block">{new Date(topic.latest_ms).toLocaleDateString()}</span>}</span>
          </button><RowMenu label={`Actions for ${name}`} actions={actionsOf(topic)} testId="topic-menu" /></div>
        })}
        {!shown.length && <div className="space-y-2 p-4 text-center text-muted-foreground"><p>{data.topics.length ? "No matching topics." : "No topics yet."}</p><Button variant="outline" onClick={newTopic}>New topic</Button></div>}
      </section>
      {(held.space === null || held.space.id === GENERAL) && <Button variant="ghost" onClick={() => compose("broadcast")}><RadioIcon /> Compose a broadcast</Button>}
    </Directory>
    {inSpaces.dialogs}
    {selection && <MembershipEditor {...props} selection={selection} close={() => setSelection(undefined)} />}
    {edit && <TopicEditor {...props} edit={edit} close={() => setEdit(undefined)} />}
  </>
}
