import { z } from "zod"

import { drivingSchema, holdSchema, ownerSchema, runStepSchema, statsMessageSchema, type ClientMessage } from "@/browser/schema"

/** The desktop viewer socket protocol this client speaks: `STREAM_PROTOCOL_VERSION` in `caudra-serve/src/computers/viewer.rs`. */
export const DESKTOP_PROTOCOL_VERSION = 4

const natural = z.number().int().nonnegative()

/** The hold a session waits on, with the id that stopping it names. */
const desktopHoldSchema = holdSchema.extend({ id: natural })

/** What a desktop viewer hears besides frames: `Outgoing` in `caudra-serve/src/computers/viewer.rs`. */
export const desktopMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("hello"), protocol: natural, frameFormat: natural }),
  z.strictObject({ type: z.literal("control"), owner: ownerSchema, generation: natural, hold: desktopHoldSchema.nullable() }),
  z.strictObject({ type: z.literal("agentCursor"), x: natural, y: natural, action: z.string() }),
  z.strictObject({ type: z.literal("cursor"), png: z.string().nullable(), x: natural, y: natural }),
  statsMessageSchema,
  /** The run that drives the desktop and its newest step, `target` in desktop pixels: `RunView` in
   * `caudra-serve/src/computers/codrive.rs`. */
  z.strictObject({ type: z.literal("run"), driving: drivingSchema.nullable(), step: runStepSchema.nullable() }),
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
export type GuestCursor = Omit<Extract<DesktopMessage, { type: "cursor" }>, "type">
export type DesktopRun = Omit<Extract<DesktopMessage, { type: "run" }>, "type">

/** The CSS cursor that draws `cursor`, the pointer the guest draws, or null when it draws none. */
export function guestCursorCss(cursor: GuestCursor | null): string | null {
  return cursor?.png ? `url("data:image/png;base64,${cursor.png}") ${cursor.x} ${cursor.y}, default` : null
}

/** What a desktop viewer sends: `DesktopMessage` and the browser input it takes in `caudra-serve/src/computers/viewer.rs`. */
export type DesktopClientMessage =
  | Exclude<ClientMessage, { type: "handBack" | "stopWaiting" }>
  | { type: "handBack"; generation: number; note?: string | null }
  | { type: "stopWaiting"; hold: number }
  | { type: "refresh" }

/** `message` as the desktop takes it: a hand-back names the generation the user was shown, and a
 * stop names the hold the user saw, so one that crossed another viewer's takeover is ignored.
 * Null for one with no hold or control to name. */
export function forDesktop(message: ClientMessage, control: DesktopControl | null): DesktopClientMessage | null {
  switch (message.type) {
    case "handBack":
      return control && { type: "handBack", generation: control.generation, note: message.note }
    case "stopWaiting":
      return control?.hold ? { type: "stopWaiting", hold: control.hold.id } : null
    default:
      return message
  }
}
