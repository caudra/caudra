import { z } from "zod"
import type { Region } from "./client"
import { MAX_HOVER_LABEL_CHARS, MAX_LINK_CHARS, MAX_MENU_TEXT_CHARS } from "./dom-frame/limits"
import {
  domFallbackReasonSchema,
  domInputSchema,
  domTargetSchema,
  MAX_DOM_REGIONS,
  type ServerMessage
} from "@/browser/schema"

const MAX_PENDING_MESSAGES = 64
const MAX_PENDING_BYTES = 16 * 1024 * 1024
const MAX_LOG_LENGTH = 4096
const UTF16_BYTES_PER_CHAR = 2
const natural = z.number().int().nonnegative()
const sides = z.tuple([z.number(), z.number(), z.number(), z.number()])
const hoverBoxSchema = z.strictObject({
  x: z.number(),
  y: z.number(),
  width: z.number().nonnegative(),
  height: z.number().nonnegative(),
  margin: sides,
  padding: sides
})
const webLink = z
  .string()
  .max(MAX_LINK_CHARS)
  .regex(/^https?:\/\//i)
export const frameMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ready") }),
  z.strictObject({ type: z.literal("input"), input: domInputSchema }),
  z.strictObject({ type: z.literal("regions"), nodes: z.array(natural).max(MAX_DOM_REGIONS) }),
  z.strictObject({ type: z.literal("snapshot") }),
  z.strictObject({
    type: z.literal("stats"),
    batches: natural,
    events: natural,
    applyMs: z.number().nonnegative()
  }),
  z.strictObject({
    type: z.literal("fallback"),
    reason: z.union([domFallbackReasonSchema, z.literal("frameFailed")])
  }),
  z.strictObject({ type: z.literal("log"), text: z.string().max(MAX_LOG_LENGTH) }),
  z.strictObject({
    type: z.literal("hover"),
    box: hoverBoxSchema.nullable(),
    label: z.string().max(MAX_HOVER_LABEL_CHARS)
  }),
  z.strictObject({ type: z.literal("pick"), target: domTargetSchema, keep: z.boolean() }),
  z.strictObject({ type: z.literal("grabCancel") }),
  z.strictObject({
    type: z.literal("menu"),
    x: z.number(),
    y: z.number(),
    target: domTargetSchema.nullable(),
    link: webLink.nullable(),
    text: z.string().max(MAX_MENU_TEXT_CHARS),
    selection: z.string().max(MAX_MENU_TEXT_CHARS)
  })
])

export type FrameMessage = z.infer<typeof frameMessageSchema>
export type Hover = Omit<Extract<FrameMessage, { type: "hover" }>, "type">
export type FrameMenu = Omit<Extract<FrameMessage, { type: "menu" }>, "type">
export type DomMessage =
  | Extract<ServerMessage, { type: "domBatch" | "domInputResult" }>
  | { type: "region"; region: Region }
export type ToFrame =
  | DomMessage
  | { type: "state"; enabled: boolean; selection: string; grabbing: boolean }

export function fromFrame(event: Pick<MessageEvent, "source" | "data">, frame: Window | null) {
  if (!frame || event.source !== frame) return null
  const parsed = frameMessageSchema.safeParse(event.data)
  return parsed.success ? parsed.data : null
}

export function frameQueue(post: (message: ToFrame) => void, overflow: () => void) {
  let ready = false
  let failed = false
  let bytes = 0
  let pending: ToFrame[] = []
  return {
    push(message: ToFrame) {
      if (failed) return
      if (ready) return post(message)
      bytes +=
        message.type === "region"
          ? message.region.jpeg.byteLength
          : JSON.stringify(message).length * UTF16_BYTES_PER_CHAR
      if (pending.length >= MAX_PENDING_MESSAGES || bytes > MAX_PENDING_BYTES) {
        pending = []
        failed = true
        overflow()
      } else pending.push(message)
    },
    ready() {
      if (failed || ready) return
      ready = true
      for (const message of pending) post(message)
      pending = []
      bytes = 0
    }
  }
}

export const fallbackText = {
  tooLarge: "The page is too large for the DOM view.",
  noSnapshot: "The page did not send a DOM snapshot in time.",
  notHtml: "This page is not an HTML document.",
  recorderFailed: "The browser could not record this page.",
  frameFailed: "The panel could not display the DOM copy."
} as const
