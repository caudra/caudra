import { useEffect, useState } from "react"

import type { ItemKind } from "@/inbox/api"
import { readNames } from "@/spaces/place"
import { useApp } from "@/store"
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

/** Reads the topics, groups and places in a text after the names of their spaces. */
export function useReadNames(): (text: string) => string {
  const spaces = useApp(state => state.spaces)
  return text => readNames(spaces, text)
}

export function useMessaging(_search: MessagingSearch) {
  const state = useApp(store => store.messaging)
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
  return { ...state, refresh }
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
