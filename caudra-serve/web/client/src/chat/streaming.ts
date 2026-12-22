import { createContext, useContext } from "react"

import { useTranscript } from "@/chat/transcript"
import { lastTurn } from "@/chat/turns"
import type { ChatItem, Transcript } from "@/chat/types"

export const Streaming = createContext(false)
/** Whether the conversation around a row still runs: its session's turn, or its child's work. */
export const ConversationRunning = createContext(false)

/** Whether the model wrote `item`: a reply, a thought or a call, never a prompt or bookkeeping. */
function written(item: ChatItem | undefined): item is ChatItem {
  return item?.type === "tool" || (item?.type === "message" && item.role !== "user")
}

/** Whether the reply or thought `key` is still being written in a conversation that runs:
 * nothing the model wrote follows it in the latest turn, and a thought has not been told
 * how long it took. */
export function isStreaming(transcript: Pick<Transcript, "entities" | "turns">, key: string): boolean {
  const items = lastTurn(transcript.turns)?.items ?? []
  for (let index = items.length - 1; index >= 0; index--) {
    const item = transcript.entities[items[index]]
    if (!written(item)) continue
    return item.key === key && item.type === "message" && item.durationMs === undefined && item.thinkingProgress !== "done"
  }
  return false
}

export function useStreaming(key: string) {
  const running = useContext(ConversationRunning)
  return useTranscript((transcript) => running && isStreaming(transcript, key))
}
