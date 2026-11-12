import { createContext } from "react"

import { useTranscript } from "@/chat/transcript"

export const Streaming = createContext(false)

export function useStreaming(key: string) {
  return useTranscript(({ entities, turns }) => {
    const turn = turns.byId[turns.owner[key] ?? ""]
    const item = entities[key]
    return item?.type === "message" && item.role !== "user" && turn?.state === "running" && turn.items.at(-1) === key
  })
}
