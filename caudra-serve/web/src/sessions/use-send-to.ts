import { useContext, useMemo } from "react"
import { toast } from "sonner"

import { chatTabId } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { useKept } from "@/lib/use-kept"
import {
  NEW_SESSION,
  sendTo,
  sourcePlace,
  type Build,
  type Candidate,
  type Linked,
  type Made,
  type Payload,
  type Prepare,
  type SessionPlace,
} from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { useCandidates } from "@/sessions/use-candidates"
import { readVisits } from "@/sessions/visits"
import { StoreContext, useApp, type TargetRef } from "@/store"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useOpenSession, usePanel } from "#web/router"

export const OPEN_CHAT = "Open chat"
const NOT_LINKED: readonly Linked[] = []
const NO_OPTIONS: SendToOptions = {}
/** The options of a source that adds mentions of its files. */
export const MENTIONS: SendToOptions = { mentions: true }

export function addedText(label: string, title: string): string {
  return `Added ${label} to ${title}`
}

export function startedText(place: string): string {
  return `Started a session in ${place}`
}

/** The notes the model reads beside the images of `made`, as one line. */
function imageNotes(made: Payload): string | undefined {
  if (!("attachments" in made)) return undefined
  return made.attachments.flatMap((attachment) => (attachment.kind === "image" && attachment.note ? [attachment.note] : [])).join(" ") || undefined
}

type SendOptions = { to?: Candidate; stay?: boolean }

/** How a source adds beyond what it is: `except` leaves out a session, such as the one a quote
 * comes from, `stay` keeps the source in front after every add, as a browser tab does, with
 * Open chat on the toast to show the session, and `mentions` says that what it adds names files of
 * its worktree, which only a session working there takes. */
export interface SendToOptions {
  except?: string
  stay?: boolean
  mentions?: boolean
}

/** Where a source adds, and how. */
export interface SendTo {
  source: Source
  linked: readonly Linked[]
  options: SendToOptions
  /** The session it adds to in one click, or null when none suits it or the one it chose is out of
   * reach, when adding opens the picker. */
  target: Candidate | null
  /** The session it chose before that is out of reach now, while the page knows its name. */
  lost: TargetRef | null
  candidates: Candidate[]
  /** Where a new session for it starts, or null when the user picks the project. */
  place: SessionPlace | null
  /** Adds what `build` makes to `to`, the target unless given, and shows that session's chat,
   * unless `stay`, which defaults to the source's own, keeps the page in front. */
  send: (build: Build, options?: SendOptions) => boolean
  /** {@link SendTo.send} for what takes a while to make. A failure to make it shows as a refusal,
   * and nothing made adds nothing. */
  sendPrepared: (prepare: Prepare, options?: SendOptions) => Promise<boolean>
  /** Makes `to` the session the source adds to next, adding nothing. */
  choose: (to: Candidate) => void
  /** Starts a session in `place`, and adds what `prepare` makes to it when given, answering
   * whether it started, and added what it was given. With `stay` the session starts behind the page. */
  newSession: (place: SessionPlace, prepare?: Prepare) => Promise<boolean>
}

/** The sessions `source` can add to, ranked by what the page knows and by `linked`, the sessions
 * the source names itself, and for an app by the sessions that used it. */
export function useSendTo(source: Source, linked: readonly Linked[] = NOT_LINKED, options: SendToOptions = NO_OPTIONS): SendTo {
  const store = useContext(StoreContext)!
  const phone = usePhoneLayout()
  const { sessionId: routed, setPanel } = usePanel()
  const visits = useMemo(() => readVisits(localStorage), [])
  const { candidates, target, lost } = useCandidates(source, { routed, visits, linked, except: options.except, mentions: options.mentions })
  const place = useApp(useKept((state) => sourcePlace(state, source)))
  const open = useApp((state) => state.open)
  const focusTab = useApp((state) => state.focusCenterTab)
  const openSession = useOpenSession()
  const startSession = useApp((state) => state.newSession)
  const rememberTarget = useApp((state) => state.rememberTarget)
  const rememberProject = useApp((state) => state.rememberProject)
  const show = (to: Candidate) => {
    open({ id: to.id, title: to.title, cwd: to.cwd, node: to.node, ...(to.instance === undefined ? {} : { instance: to.instance }) }, "tab")
    focusTab(chatTabId(to.id))
    openSession(to.id)
    if (phone) setPanel("chat")
  }
  /** Adds `made` to `to`. Open chat takes the focus out of the toast first: the toaster hands it
   * back to where it was before once it leaves, which would otherwise be on the next click. */
  const deliver = (to: Candidate, made: Made, stay: boolean) => {
    const sent = sendTo(store.getState(), source, to, () => made)
    if (!sent.sent) {
      if (sent.refused !== null) toast.error(sent.refused)
      return false
    }
    if (!stay) show(to)
    const description = "refused" in made ? undefined : imageNotes(made)
    toast.success(addedText(sent.label, sent.title), { description, ...(stay && { action: { label: OPEN_CHAT, onClick: (event) => { event.currentTarget.blur(); show(to) } } }) })
    return true
  }
  const stays = options.stay === true
  const send: SendTo["send"] = (build, { to = target ?? undefined, stay = stays } = {}) => to !== undefined && deliver(to, build(to, store.getState()), stay)
  const sendPrepared: SendTo["sendPrepared"] = async (prepare, { to = target ?? undefined, stay = stays } = {}) => {
    if (to === undefined) return false
    const made = await Promise.resolve()
      .then(() => prepare(to, store.getState()))
      .catch((error: unknown) => ({ refused: errorMessage(error) }))
    return made !== null && deliver(to, made, stay)
  }
  return {
    source,
    linked,
    options,
    target,
    lost,
    candidates,
    place,
    send,
    sendPrepared,
    choose: (to) => rememberTarget(source, to),
    newSession: async (at, prepare) => {
      const id = await startSession(at.root, undefined, at.node, at.instance, stays ? "background" : "tab")
      if (id === null) return false
      if (place === null) rememberProject({ node: at.node, root: at.root, ...(at.instance === undefined ? {} : { instance: at.instance }) })
      const started: Candidate = { id, title: NEW_SESSION, node: at.node, ...(at.instance === undefined ? {} : { instance: at.instance }), cwd: at.root, group: "suggested", reasons: [] }
      if (prepare) return sendPrepared(prepare, { to: started })
      rememberTarget(source, started)
      if (stays) toast.success(startedText(at.name), { action: { label: OPEN_CHAT, onClick: (event) => { event.currentTarget.blur(); show(started) } } })
      return true
    },
  }
}
