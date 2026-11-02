import type { ContentBlock, InitializeResponse } from "@agentclientprotocol/sdk"
import { z } from "zod"

const blockSchema = z.discriminatedUnion("type", [
  z.object({ type: z.literal("text"), text: z.string() }),
  z.object({ type: z.literal("image"), data: z.string(), mimeType: z.string() }),
  z.object({ type: z.literal("audio"), data: z.string(), mimeType: z.string() }),
  z.object({ type: z.literal("resource_link"), uri: z.string(), name: z.string() }),
  z.object({
    type: z.literal("resource"),
    resource: z.union([
      z.object({ uri: z.string(), text: z.string() }),
      z.object({ uri: z.string(), blob: z.string() })
    ])
  })
])
export const promptSchema = z.array(z.custom<ContentBlock>((value) => blockSchema.safeParse(value).success))
export const queueSchema = z.object({
  items: z.array(z.object({ promptId: z.string(), messageId: z.string().optional(), prompt: promptSchema }))
})
export const queueChangedSchema = queueSchema.extend({ sessionId: z.string() })
export const rewoundSchema = z.object({ sessionId: z.string(), messageId: z.string() })
export const rewindSchema = z.object({ prompt: promptSchema })
export type QueueItem = z.infer<typeof queueSchema>["items"][number]
export type QueueChange =
  | { kind: "edit"; promptId: string; prompt: ContentBlock[] }
  | { kind: "remove"; promptId: string }
  | { kind: "move"; promptId: string; index: number }

export const PDF_FEATURE = "prompt/pdf"
export const RETRY_FEATURE = "session/retry"
export const REWIND_FEATURE = "session/rewind"
export const FORK_FEATURE = "session/fork"
export const QUEUE_MESSAGE_IDS_FEATURE = "queue/messageId"
export const NEWER_SERVER = "Needs a newer server"
const featuresSchema = z.object({ features: z.array(z.string()) })
const BASE58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
const MESSAGE_BYTES = 16

export function serverFeatures(initialized: InitializeResponse): string[] {
  const parsed = featuresSchema.safeParse(initialized.agentCapabilities?._meta?.caudra)
  return parsed.success ? parsed.data.features : []
}

export function messageId(bytes = crypto.getRandomValues(new Uint8Array(MESSAGE_BYTES))): string {
  let value = 0n
  for (const byte of bytes) value = value * 256n + BigInt(byte)
  let encoded = ""
  while (value > 0n) {
    encoded = BASE58[Number(value % 58n)] + encoded
    value /= 58n
  }
  for (const byte of bytes) {
    if (byte !== 0) break
    encoded = BASE58[0] + encoded
  }
  return encoded
}

export function changeQueue(items: QueueItem[], change: QueueChange): QueueItem[] {
  if (change.kind === "edit")
    return items.map((item) =>
      item.promptId === change.promptId ? { ...item, prompt: change.prompt } : item
    )
  const remaining = items.filter((item) => item.promptId !== change.promptId)
  const moved = items.find((item) => item.promptId === change.promptId)
  if (change.kind === "move" && moved) remaining.splice(Math.max(0, change.index), 0, moved)
  return remaining
}
