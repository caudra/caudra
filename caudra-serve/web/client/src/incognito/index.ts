import { useEffect, useMemo, useState } from "react"
import { useStore } from "zustand"

import { EMPTY_TRANSCRIPT } from "@/chat/reducer"
import type { TranscriptSource } from "@/chat/transcript"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import type { PrivateChats } from "./client"

export type { PrivateChat } from "./client"
export const INCOGNITO = "Incognito"
export const DISCLOSURE = "Read-only. Closing discards this chat. Caudra records usage and your provider receives the messages."
export const UNAVAILABLE = "Incognito is unavailable on this machine."

export function useIncognito<T>(select: (state: PrivateChats) => T): T {
  const chats = useApp(state => state.incognito)
  return useStore(chats, select)
}

/** The transcript of the incognito chat `id`, empty once it closes. */
export function useIncognitoTranscript(id: string): TranscriptSource {
  const chats = useApp(state => state.incognito)
  return useMemo(() => ({
    get: () => chats.getState()[id]?.session ?? EMPTY_TRANSCRIPT,
    subscribe: (heard: () => void) => chats.subscribe((next, previous) => {
      if (next[id]?.session !== previous[id]?.session) heard()
    }),
  }), [chats, id])
}

export function useIncognitoAvailable(node: NodeId | undefined): boolean | null {
  const chats = useApp(state => state.incognito)
  const connection = useApp(state => state.connection)
  const [result, setResult] = useState<{ node: NodeId; available: boolean } | null>(null)
  useEffect(() => {
    let current = true
    setResult(null)
    if (node !== undefined) void chats.available(node).then(available => {
      if (current) setResult({ node, available })
    })
    return () => { current = false }
  }, [node, chats, connection])
  return result && result.node === node ? result.available : null
}
