import { useEffect, useMemo, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { usePageSpace } from "#web/spaces/space-pages"
import type { ItemKind } from "@/inbox/api"
import { GENERAL, type SpaceId, type SpaceItem } from "@/spaces/api"
import { divided } from "@/spaces/model"
import { scopedMemberships, scopedName, splitName } from "@/spaces/names"
import { readNames } from "@/spaces/place"
import { sessionSpace } from "@/spaces/scope"
import { useApp, type AppState } from "@/store"
import { MESSAGING, type Snapshot, type Trace } from "@/store/messaging"

const RECONNECT_MS = 5000
export type MessagingSearch = {
  view?: "overview" | "inbox" | "participants" | "topics" | "work" | "activity" | "map"
  node?: string
  session?: string
  participant?: string
  topic?: string
  seq?: number
  box?: "messages" | "review"
  /** The one review kind Inbox shows, by its own queue. */
  kind?: ItemKind
  status?: string
  group?: string
}
export type Audience = "direct" | "topic" | "broadcast"
export type MessagingProps = {
  data: Snapshot
  search: MessagingSearch
  go: (change: MessagingSearch) => void
  compose: (kind?: Audience, target?: string) => void
  newTopic: () => void
  refresh: () => void
}

export function useMailRequest() {
  return useApp(state => state.mailRequest)
}

/** Reads the topics, groups and places in a text after the names of their spaces, without the one whose page shows them. */
export function useReadNames(): (text: string) => string {
  const spaces = useApp(state => state.spaces)
  const here = usePageSpace()
  return text => readNames(spaces, here ? text.replaceAll(`${here.id}/`, "") : text)
}

/** The space each participant works in, as far as this page knows now: its agent's, else its session's. Null while
 * nothing told it, unless there is only General. */
function participantSpaces(state: AppState, { agents, participants }: Snapshot): (SpaceId | null)[] {
  const ofAgents = new Map(agents.map(({ agent, space = GENERAL }) => [agent.id, space]))
  const untold = state.spaces && divided(state.spaces) ? null : GENERAL
  return participants.map(({ agent, session }) => ofAgents.get(agent ?? "") ?? sessionSpace(state, state.known[session] ?? { id: session, space: untold }) ?? untold)
}

/** `data` with each participant in the space that `spaces` has for it, with the names that the shares in `items` give a
 * topic, and with the topics that only a share or a subscription names. It leaves out a participant whose space is not
 * known, as its topics would read as those of General. */
function inSpaces(data: Snapshot, spaces: (SpaceId | null)[], items: SpaceItem[]): Snapshot {
  const participants = data.participants.flatMap((peer, index) => {
    const space = spaces[index]!
    return space === null ? [] : space === GENERAL ? [peer] : [{ ...scopedMemberships(peer, space), space }]
  })
  const shares = items.filter(({ kind, shared }) => kind === "topic" && shared.length > 0)
  const also = new Map(shares.map(({ item, shared }) => [item, shared.map(({ space }) => scopedName(space, splitName(item).name))]))
  const meant = new Map([...also].flatMap(([topic, names]) => names.map(name => [name, topic])))
  const topics = new Map(data.topics.map(topic => [topic.name, { ...topic, also: also.get(topic.name) }]))
  for (const mentioned of [[...also.keys()], ...participants.map(peer => peer.topics), ...data.agents.map(agent => agent.revision?.definition.topics ?? [])].flat()) {
    const name = meant.get(mentioned) ?? mentioned
    if (!name.includes("*") && !topics.has(name)) topics.set(name, { name, description: "", archived: false, revision: 0, count: 0, latest_ms: null, also: also.get(name) })
  }
  return { ...data, participants, topics: [...topics.values()] }
}

export function useMessaging(_search: MessagingSearch) {
  const state = useApp(store => store.messaging)
  const listed = state.data
  const spaces = useApp(useShallow(store => listed ? participantSpaces(store, listed) : []))
  const items = useApp(store => store.spaceItems)
  const data = useMemo(() => listed && inSpaces(listed, spaces, items?.items ?? []), [listed, spaces, items])
  const revision = useApp(store => store.spaces && divided(store.spaces) ? store.spaces.revision : null)
  const refreshItems = useApp(store => store.refreshSpaceItems)
  useEffect(() => { if (revision !== null) void refreshItems() }, [revision, refreshItems])
  const refresh = useApp(store => store.refreshMessaging)
  const watch = useApp(store => store.watchMessaging)
  useEffect(() => {
    let controller: AbortController | undefined
    let retry: ReturnType<typeof setTimeout> | undefined
    function close() {
      controller?.abort()
      clearTimeout(retry)
    }
    function open() {
      close()
      if (document.hidden) return
      controller = new AbortController()
      const { signal } = controller
      void refresh()
      function reconnect() {
        if (!signal.aborted) retry = setTimeout(open, RECONNECT_MS)
      }
      void watch(signal).then(reconnect, reconnect)
    }
    document.addEventListener("visibilitychange", open)
    open()
    return () => {
      document.removeEventListener("visibilitychange", open)
      close()
    }
  }, [watch, refresh])
  return { ...state, data, refresh }
}

export function useTrace(seq?: number) {
  const request = useMailRequest()
  const updated = useApp(state => state.messaging.updated)
  const [detail, setDetail] = useState<{ trace?: Trace; error?: string; seq: number }>()
  useEffect(() => {
    if (seq === undefined) return
    let current = true
    void request<Trace>(`${MESSAGING}/activity/${seq}`).then(trace => {
      if (current) setDetail({ seq, trace })
    }, error => {
      if (current) setDetail({ seq, error: String(error) })
    })
    return () => { current = false }
  }, [request, seq, updated])
  const selected = detail?.seq === seq ? detail : undefined
  return { trace: selected?.trace ?? null, error: selected?.error ?? null }
}
