import { useEffect, useState } from "react"
import { useStore } from "zustand"

import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"
import type { PrivateChats } from "./client"

export type { PrivateChat, PrivateTurn } from "./client"
export const INCOGNITO = "Incognito"
export const DISCLOSURE = "Read-only. Closing discards this chat. Caudra records usage and your provider receives the messages."
export const UNAVAILABLE = "Incognito is unavailable on this machine."

export function useIncognito<T>(select: (state: PrivateChats) => T): T {
  const chats = useApp(state => state.incognito)
  return useStore(chats, select)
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
