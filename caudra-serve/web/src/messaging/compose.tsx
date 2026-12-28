import { useEffect, useId, useState } from "react"
import { EyeIcon, SendIcon } from "lucide-react"

import { PLACE_SEPARATOR } from "@/projects/api"
import { ALL_SPACES, GENERAL } from "@/spaces/api"
import { scopedName, splitName } from "@/spaces/names"
import { SPACE_GONE, spaceBefore } from "@/spaces/text"
import { MESSAGING } from "@/store/messaging"
import { Refused } from "@/lib/api"
import { randomId } from "@/lib/random-id"
import { ComposerAction, ComposerFrame, ComposerInput } from "#web/composer/frame"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { useHeld, useNewHome } from "#web/spaces/page-scope"
import { namesOf } from "./memberships"
import { useMailRequest, useReadNames, type Audience, type MessagingProps } from "./model"
import { BROADCAST_SPACE } from "./space-field"

const FIELD = "h-9 w-full min-w-0 rounded-md border bg-background px-2 text-sm text-ellipsis"
const REFUSALS = new Map([
  ["preview_changed", "The audience changed or the preview expired. Preview the message again before sending."],
  ["unknown_recipient", "The participant disconnected or changed. Select a current participant."],
  ["invalid_audience", "Choose a participant or an exact topic name."],
  ["topic_archived", "This topic is archived. Restore it before posting."],
  ["topic_conflict", "The topic changed. Review the audience again."],
  ["unknown_space", SPACE_GONE],
])
type Post = { kind: Audience; target: string; text: string; key: string }
type Preview = {
  confirmation: string
  topic: string | null
  recipients: { name: string; node: string; target: string; patterns: string[]; may_wake: boolean }[]
  groups: string[]
  skipped: number
  paused: boolean
}
type Receipt = { message_id: string; recipients: { title: string; handle?: string; status: string; reason?: string }[]; skipped: number }
type Props = MessagingProps & { kind: Audience; target: string; close: () => void }

export function Compose({ data, search, close, refresh, kind: initialKind, target: initialTarget }: Props) {
  const request = useMailRequest()
  const read = useReadNames()
  const { view } = useHeld()
  const home = useNewHome()
  const [kind, setKind] = useState(initialKind)
  const [target, setTarget] = useState(read(initialTarget))
  const [text, setText] = useState("")
  const [key, setKey] = useState(randomId)
  const [preview, setPreview] = useState<Preview & { post: Post }>()
  const [receipt, setReceipt] = useState<Receipt>()
  const [error, setError] = useState<string>()
  const [busy, setBusy] = useState(false)
  const messageField = useId()
  const machine = (id: string) => data.machines.find(node => node.node === id)?.machine ?? id
  const place = (space = GENERAL, node: string) => read(scopedName(space, machine(node)))
  /** The name of a topic, participant or work group after that of its space. While the space is not known, its ID stays. */
  const named = (key: string) => {
    const { space, name } = splitName(key)
    const label = spaceBefore(view, space, ALL_SPACES)
    return label === null ? key : `${label}${PLACE_SEPARATOR}${name}`
  }
  const topic = data.topics.find(known => namesOf(known).some(name => read(name) === target))
  // A name that the page shows for no topic is looked up in the open space, or in the one picked for it.
  const isNew = kind === "topic" && !!target && !topic
  const options = [
    ...data.agents.map(({ agent, alias, space }) => ({ id: agent.id, name: alias ? `@${alias.alias}` : agent.id, place: place(space, agent.node) })),
    ...data.participants.map(peer => ({ id: peer.instance, name: `${peer.name} · ${peer.handle ? `@${peer.handle}` : peer.instance}`, place: place(peer.space, peer.node) })),
  ]
  const renew = () => { setError(undefined); setKey(randomId()) }
  // The fieldset hears of every change but that of the space.
  useEffect(renew, [home.into])
  async function submit() {
    setBusy(true)
    setError(undefined)
    const post = preview?.post ?? { kind, target: kind === "topic" ? topic?.name ?? scopedName(home.into, target) : target, text, key }
    try {
      if (!preview) {
        setPreview({ ...await request<Preview>(`${MESSAGING}/preview`, post), post })
      } else {
        setReceipt(await request<Receipt>(`${MESSAGING}/send`, { ...post, confirmation: preview.confirmation }))
        refresh()
      }
    } catch (reason) {
      const refusal = reason instanceof Refused && Array.from(REFUSALS.keys()).find(code => reason.message.includes(code))
      if (refusal) {
        setPreview(undefined)
        setError(REFUSALS.get(refusal))
      } else {
        setError(preview ? `Could not confirm delivery. Retrying here uses the same message key. ${String(reason)}` : String(reason))
      }
    } finally {
      setBusy(false)
    }
  }
  function edit() {
    setPreview(undefined)
    setError(undefined)
  }
  return (
    <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{receipt ? "Delivery receipt" : preview ? "Check the audience" : "Compose a message"}</DialogTitle>
          <DialogDescription>{receipt ? receipt.message_id : "You send as yourself. Agents can reply privately to your Inbox."}</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-4 text-sm">
          {receipt ? (
            <div role="status" className="space-y-2">
              {receipt.recipients.map((row, i) => <p key={i}>{row.handle ?? row.title}: {row.status}{row.reason && ` · ${row.reason}`}</p>)}
              {!receipt.recipients.length && <p>Recorded with no individual recipients.</p>}
              {!!receipt.skipped && <p>Skipped: {receipt.skipped}</p>}
            </div>
          ) : preview ? (
            <>
              <p className="whitespace-pre-wrap break-words rounded-lg bg-muted p-3">{text}</p>
              {preview.topic && (view || splitName(preview.topic).space !== GENERAL) && <p>Topic: {named(preview.topic)}</p>}
              <p>{preview.recipients.length} recipients · {preview.groups.length} work groups · {preview.skipped} skipped</p>
              {preview.recipients.map(row => <div key={row.target} className="border-b pb-2">
                <strong>{named(row.name)}</strong> · {machine(row.node)} {search.node && search.node !== row.node && <span className="font-medium text-destructive">Outside scope</span>}
                <p className="text-muted-foreground">{[...row.patterns, ...(row.may_wake ? ["May wake this agent"] : [])].join(" · ")}</p>
              </div>)}
              {preview.groups.map(group => <p key={group}>{named(group)} · One work item</p>)}
              <p>{preview.paused ? "Messaging is paused." : "This can start paid turns. Screening, budgets and recipient policies still apply."}</p>
            </>
          ) : (
            <fieldset disabled={busy} onChange={renew} className="grid min-w-0 gap-4">
              <label>Send to<select className={FIELD} value={kind} onChange={event => {
                const next = event.target.value
                if (next === "direct" || next === "topic" || next === "broadcast") setKind(next)
                setTarget("")
              }}><option value="direct">One participant</option><option value="topic">A topic</option><option value="broadcast">{view ? BROADCAST_SPACE : "Everyone accepting broadcasts"}</option></select></label>
              {kind === "direct" && <label>Participant<select className={FIELD} value={target} onChange={event => setTarget(event.target.value)}>
                <option value="">Choose a participant</option>
                {options.map(item => <option key={item.id} value={item.id}>{item.name} · {item.place}</option>)}
              </select></label>}
              {kind === "topic" && <label>Topic<Input list="compose-topics" value={target} onChange={event => setTarget(event.target.value)} placeholder="ci.failures" />
                <datalist id="compose-topics">{data.topics.filter(topic => !topic.archived).map(topic => <option key={topic.name} value={read(topic.name)} />)}</datalist>
              </label>}
              {isNew && home.field}
              <div>
                <label htmlFor={messageField}>Message</label>
                <ComposerFrame actions={
                  <ComposerAction icon={EyeIcon} label={busy ? "Working…" : "Preview delivery"} disabled={!text.trim() || (kind !== "broadcast" && !target) || (isNew && home.gone)} onClick={() => void submit()} />
                }>
                  <ComposerInput id={messageField} value={text} onChange={event => setText(event.target.value)} />
                </ComposerFrame>
              </div>
              {kind !== "direct" && <p className="text-muted-foreground">This reaches subscribers on all machines, regardless of your filter.</p>}
            </fieldset>
          )}
          {error && <p role="alert" className="break-words text-destructive">{error}</p>}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={preview && !receipt ? edit : close}>{receipt ? "Done" : preview ? "Edit" : "Cancel"}</Button>
          {preview && !receipt && <Button disabled={busy || preview.paused} onClick={() => void submit()}>
            <SendIcon />{busy ? "Working…" : "Confirm and send"}
          </Button>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
