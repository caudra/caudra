import { useContext, useEffect, useMemo, useState } from "react"
import { toast } from "sonner"
import { useShallow } from "zustand/react/shallow"

import { chatTabId } from "@/center/model"
import { useAppSessionUsers } from "@/headless/use-apps"
import { errorMessage } from "@/lib/error-message"
import { useKept } from "@/lib/use-kept"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { sessionsApi, type SessionMatch } from "@/sessions/api"
import {
  foundCandidates,
  NEW_SESSION,
  sendTo,
  sourcePlace,
  targetCandidates,
  type Build,
  type Candidate,
  type Linked,
  type Made,
  type Payload,
  type Prepare,
  type SessionPlace,
} from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { NOT_LISTED, useActiveOutside } from "@/sessions/use-organized"
import { readVisits } from "@/sessions/visits"
import { linkedMachines, StoreContext, useApp } from "@/store"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { useOpenSession, usePanel } from "#web/router"

export const OPEN_CHAT = "Open chat"
export const SEARCH_DELAY_MS = 250
const NOT_LINKED: readonly Linked[] = []
const NO_OPTIONS: SendToOptions = {}
const NOTHING_FOUND: Candidate[] = []

export function addedText(label: string, title: string): string {
  return `Added ${label} to ${title}`
}

/** The notes the model reads beside the images of `made`, as one line. */
function imageNotes(made: Payload): string | undefined {
  if (!("attachments" in made)) return undefined
  return made.attachments.flatMap((attachment) => (attachment.kind === "image" && attachment.note ? [attachment.note] : [])).join(" ") || undefined
}

type SendOptions = { to?: Candidate; stay?: boolean }

/** How a source adds beyond what it is: `except` leaves out a session, such as the one a quote
 * comes from, and `stay` keeps the source in front after every add, as a browser tab does, with
 * Open chat on the toast to show the session. */
export interface SendToOptions {
  except?: string
  stay?: boolean
}

/** Where a source adds, and how. */
export interface SendTo {
  source: Source
  linked: readonly Linked[]
  options: SendToOptions
  /** The session it adds to in one click: the first of `candidates`. */
  target: Candidate | null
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
   * whether it started, and added what it was given. */
  newSession: (place: SessionPlace, prepare?: Prepare) => Promise<boolean>
}

/** The sessions `source` can add to, ranked by what the page knows and by `linked`, the sessions
 * the source names itself, and for an app by the sessions that used it. */
export function useSendTo(source: Source, linked: readonly Linked[] = NOT_LINKED, options: SendToOptions = NO_OPTIONS): SendTo {
  const store = useContext(StoreContext)!
  const phone = usePhoneLayout()
  const { sessionId: routed, setPanel } = usePanel()
  const [now] = useState(Date.now)
  const visits = useMemo(() => readVisits(localStorage), [])
  useActiveOutside(NOT_LISTED)
  useAppSessionUsers(source.kind === "app" ? source.app : null)
  const candidates = useApp(useKept((state) => targetCandidates(state, source, { routed, visits, linked, now, except: options.except })))
  const place = useApp(useKept((state) => sourcePlace(state, source)))
  const open = useApp((state) => state.open)
  const focusTab = useApp((state) => state.focusCenterTab)
  const openSession = useOpenSession()
  const startSession = useApp((state) => state.newSession)
  const rememberTarget = useApp((state) => state.rememberTarget)
  const rememberProject = useApp((state) => state.rememberProject)
  const target = candidates[0] ?? null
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
    candidates,
    place,
    send,
    sendPrepared,
    choose: (to) => rememberTarget(source, to.id),
    newSession: async (at, prepare) => {
      const id = await startSession(at.root, undefined, at.node, at.instance)
      if (id === null) return false
      if (place === null) rememberProject({ node: at.node, root: at.root, ...(at.instance === undefined ? {} : { instance: at.instance }) })
      const started: Candidate = { id, title: NEW_SESSION, node: at.node, ...(at.instance === undefined ? {} : { instance: at.instance }), cwd: at.root, group: "suggested", reasons: [] }
      if (prepare) return sendPrepared(prepare, { to: started })
      rememberTarget(source, id)
      return true
    },
  }
}

type Answer = { node: NodeId; archived: boolean; matches: SessionMatch[]; indexing: boolean }

/** What the server of each linked machine finds for `query` beyond `shown` and `except`, older and archived
 * sessions alike, asked once the typing pauses and again while an index catches up. */
export function useFoundSessions(query: string, shown: readonly Candidate[], except?: string): { found: Candidate[]; searching: boolean; indexing: boolean } {
  const nodes = useApp(useShallow((state) => [SELF_NODE, ...linkedMachines(state).map((machine) => machine.id)]))
  const [answers, setAnswers] = useState<Answer[]>([])
  const [searching, setSearching] = useState(false)
  const words = query.trim()
  useEffect(() => {
    setAnswers([])
    setSearching(words !== "")
    if (words === "") return
    let disposed = false
    const ask = async (node: NodeId, archived: boolean) => {
      const api = sessionsApi(fetch, localStorage, node)
      for (let indexing = true; indexing && !disposed; ) {
        const answer = await api.search(words, null, archived)
        if (disposed) return
        indexing = answer.indexing
        setAnswers((previous) => [...previous.filter((other) => other.node !== node || other.archived !== archived), { node, archived, ...answer }])
      }
    }
    const timer = setTimeout(() => {
      const asked = nodes.flatMap((node) => [false, true].map((archived) => ask(node, archived).catch((error: unknown) => console.debug("Caudra did not search a machine's sessions", error))))
      void Promise.all(asked).then(() => {
        if (!disposed) setSearching(false)
      })
    }, SEARCH_DELAY_MS)
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [words, nodes])
  if (words === "") return { found: NOTHING_FOUND, searching: false, indexing: false }
  const seen = new Set(shown.map((candidate) => candidate.id))
  if (except !== undefined) seen.add(except)
  const found = [false, true].flatMap((archived) =>
    answers.filter((answer) => answer.archived === archived).flatMap((answer) => {
      const added = foundCandidates(answer.matches, archived, seen)
      for (const candidate of added) seen.add(candidate.id)
      return added
    })
  )
  return { found, searching, indexing: answers.some((answer) => answer.indexing) }
}
