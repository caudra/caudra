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
export const rewoundSchema = z.object({ sessionId: z.string(), messageId: z.string() })
export const rewindSchema = z.object({ prompt: promptSchema })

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
