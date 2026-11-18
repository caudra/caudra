import type { ContentBlock } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { byteLength, draftFromBlocks, type Draft } from "@/composer/draft"

/** What all of one server's held prompts may weigh, images included. */
export const OUTBOX_BYTES = 20 * 1024 * 1024
export const OUTBOX_FULL = "Too much is waiting to be sent. Send or cancel a waiting message first."
export const WAITS_FOR_CONNECTION = "Waiting for a connection"
export const WAITS_FOR_TURN = "Waiting for the current run to end"
const OUTBOX_VERSION = 1

/** A file the app keeps for one server, read and written whole. */
export interface StoredText {
  read: () => string | null
  write: (text: string) => void
}

/** A prompt the page keeps until its server takes it. It goes out again on
 * the next connection under the same message id, which the server runs once. */
export interface OutboxEntry {
  sessionId: string
  promptId: string
  messageId: string
  text: string
  content: ContentBlock[]
  /** The composer's draft it came from, which Edit and a refusal put back. */
  draft: Draft
  createdAt: number
  /** The channel it went out on, until the server takes it. Null while it waits. */
  sentOn: number | null
}

const storedSchema = z.object({
  version: z.literal(OUTBOX_VERSION),
  prompts: z.array(
    z.object({
      sessionId: z.string(),
      promptId: z.string(),
      messageId: z.string(),
      text: z.string(),
      content: z.array(z.looseObject({ type: z.string() })),
      createdAt: z.number(),
    })
  ),
})

function bytesOf(content: readonly ContentBlock[]): number {
  return byteLength(JSON.stringify(content))
}

/** Why `content` cannot wait beside what `outbox` holds, or null when it can. */
export function outboxRefusal(outbox: readonly OutboxEntry[], content: readonly ContentBlock[]): string | null {
  const held = outbox.reduce((sum, entry) => sum + bytesOf(entry.content), 0)
  return held + bytesOf(content) > OUTBOX_BYTES ? OUTBOX_FULL : null
}

/** The prompts of `sessionId` that wait to go out, oldest first. */
export function waitingIn(outbox: readonly OutboxEntry[], sessionId: string): OutboxEntry[] {
  return outbox.filter((entry) => entry.sessionId === sessionId && entry.sentOn === null)
}

/** `outbox` as the file keeps it: no channel, and no draft, which the content gives back. */
export function outboxText(outbox: readonly OutboxEntry[]): string {
  const prompts = outbox.map(({ sessionId, promptId, messageId, text, content, createdAt }) => ({ sessionId, promptId, messageId, text, content, createdAt }))
  return JSON.stringify({ version: OUTBOX_VERSION, prompts })
}

/** The prompts a file kept, waiting again; none when it holds nothing this build reads. */
export function readOutbox(text: string | null): OutboxEntry[] {
  if (text === null) return []
  try {
    const { prompts } = storedSchema.parse(JSON.parse(text))
    return prompts.map((prompt) => {
      const content = prompt.content as ContentBlock[]
      return { ...prompt, content, draft: draftFromBlocks(content), sentOn: null }
    })
  } catch {
    return []
  }
}
