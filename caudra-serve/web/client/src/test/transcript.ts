import type { ToolCallStatus } from "@agentclientprotocol/sdk"

import { advance, isOpen, UNANNOUNCED_RUN, type CallRun, type Said } from "@/chat/calls"
import { draftOf, put, settled } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import { fixedTranscript, type TranscriptSource } from "@/chat/transcript"
import type { ChatItem, ChatSession, Transcript } from "@/chat/types"

/** Where a call stands once the server said `status` of it, and `said` beside it. */
export function runAt(status: ToolCallStatus, said: Omit<Said, "status"> = {}): CallRun {
  return advance(UNANNOUNCED_RUN, { ...said, status }, null)
}

/** A session whose transcript is `items`, in order: each prompt starts a turn. */
export function sessionOf(items: readonly ChatItem[], id = "session"): ChatSession {
  const draft = draftOf(emptySession(id, null), null, null)
  const children: Record<string, string[]> = {}
  const openCalls: string[] = []
  for (const item of items) {
    put(draft, item)
    if (item.type !== "tool") continue
    if (item.call.subagentId !== null) (children[item.call.subagentId] ??= []).push(item.key)
    if (isOpen(item.call.execution)) openCalls.push(item.key)
  }
  return { ...settled(draft), children, openCalls }
}

export function sourceOf(items: readonly ChatItem[]): TranscriptSource {
  return fixedTranscript(sessionOf(items))
}

/** A transcript a test changes: `set` shows the next one to every reader. */
export function liveTranscript(initial: Transcript): { source: TranscriptSource; set: (next: Transcript) => void } {
  let current = initial
  const readers = new Set<() => void>()
  return {
    source: {
      subscribe: (heard) => {
        readers.add(heard)
        return () => void readers.delete(heard)
      },
      get: () => current,
    },
    set: (next) => {
      current = next
      for (const heard of readers) heard()
    },
  }
}
