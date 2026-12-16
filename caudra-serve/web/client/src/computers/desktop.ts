import { z } from "zod"

import { holdSchema, ownerSchema, statsMessageSchema } from "@/browser/schema"

/** The desktop viewer socket protocol this client speaks: `STREAM_PROTOCOL_VERSION` in `caudra-serve/src/computers/viewer.rs`. */
export const DESKTOP_PROTOCOL_VERSION = 1

const natural = z.number().int().nonnegative()

/** What a desktop viewer hears besides frames: `Outgoing` in `caudra-serve/src/computers/viewer.rs`. */
export const desktopMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("hello"), protocol: natural, frameFormat: natural }),
  z.strictObject({ type: z.literal("control"), owner: ownerSchema, hold: holdSchema.nullable() }),
  z.strictObject({ type: z.literal("agentCursor"), x: natural, y: natural, action: z.string() }),
  statsMessageSchema,
  z.strictObject({ type: z.literal("pong"), t: z.number() }),
  z.strictObject({ type: z.literal("error"), message: z.string() }),
])

/** A desktop frame's header: the JPEG covers `rect`, `[x, y, width, height]` of a `width` by `height` screen. */
export const desktopFrameHeaderSchema = z.strictObject({
  seq: natural, ts: z.number(), width: natural, height: natural, level: natural, still: z.boolean(),
  rect: z.tuple([natural, natural, natural, natural]),
})

export type DesktopMessage = z.infer<typeof desktopMessageSchema>
export type DesktopFrameHeader = z.infer<typeof desktopFrameHeaderSchema>
export type DesktopControl = Omit<Extract<DesktopMessage, { type: "control" }>, "type">
export type DesktopCursor = Omit<Extract<DesktopMessage, { type: "agentCursor" }>, "type">
