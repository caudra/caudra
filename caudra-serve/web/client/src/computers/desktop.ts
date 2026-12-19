import { z } from "zod"

import { THE_AGENT } from "@/browser/hold"
import { drivingSchema, holdSchema, ownerSchema, runStepSchema, statsMessageSchema, type ClientMessage, type Driving, type RunStep } from "@/browser/schema"
import type { Computer } from "@/computers/api"
import { canStart, capturedText, DESKTOP_AGENTS, DESKTOP_FREE, DESKTOP_IGNORED, DESKTOP_YOURS, quoted, waitingForYou } from "@/computers/text"

/** The desktop viewer socket protocol this client speaks: `STREAM_PROTOCOL_VERSION` in `caudra-serve/src/computers/viewer.rs`. */
export const DESKTOP_PROTOCOL_VERSION = 6

/** Stats intervals in a row that must be slow before the viewer says the connection is. */
export const SLOW_INTERVALS = 3
/** The round trip, in milliseconds, from which an interval that sent frames counts as slow. */
export const SLOW_RTT_MS = 300
/** The quality ladder's step from which frames are scaled down, which counts as slow. */
export const SLOW_LEVEL = 2
/** CDP's modifier bit of each modifier key a combo holds. */
const MODIFIER_BITS: Readonly<Record<string, number>> = { Alt: 1, Control: 2, Meta: 4, Shift: 8 }
/** How the viewer's picture is chosen: `Picture` in `caudra-browser/src/wire.rs`. Auto follows the link. */
export const PICTURES = ["auto", "sharp", "dataSaver"] as const
/** The fixed screen sizes a user may give the desktop, the first the one a computer starts with. */
export const SCREEN_SIZES = [[1280, 800], [1920, 1080], [1440, 900], [1024, 768]] as const
/** The resolution choice that sizes the desktop to the viewer's viewport. */
export const MATCH_WINDOW = "match"
/** What a matched screen's sides are multiples of. */
const MATCH_STEP = 8
/** The bounds a requested screen keeps to: `requestable` in `caudra-computer/src/desktop/screen.rs`. */
const MIN_EDGE = 320
const MAX_EDGE = 8192
const MAX_PIXELS = 3840 * 2160
/** The most UTF-8 bytes the desktop's clipboard takes: `MAX_CLIPBOARD_BYTES` in
 * `caudra-agent/src/tools/native/computer/wire.rs`. */
export const MAX_CLIPBOARD_BYTES = 64 * 1024

const natural = z.number().int().nonnegative()
const codecSchema = z.enum(["jpeg", "png"])

/** The hold a session waits on, with the id that stopping it names. */
const desktopHoldSchema = holdSchema.extend({ id: natural })

/** What a desktop viewer hears besides frames: `Outgoing` in `caudra-serve/src/computers/viewer.rs`. */
export const desktopMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("hello"), protocol: natural, frameFormat: natural }),
  z.strictObject({ type: z.literal("control"), owner: ownerSchema, generation: natural, hold: desktopHoldSchema.nullable() }),
  z.strictObject({ type: z.literal("agentCursor"), x: natural, y: natural, action: z.string() }),
  z.strictObject({ type: z.literal("cursor"), png: z.string().nullable(), x: natural, y: natural }),
  /** The browser's stats, with the pixels that changed, the frames the budget held back, the time frames took to
   * encode, and how the last was encoded. */
  statsMessageSchema.extend({ changedPixels: natural, refused: natural, encodeMs: z.number(), codec: codecSchema }),
  /** The run that drives the desktop and its newest step, `target` in desktop pixels: `RunView` in
   * `caudra-serve/src/computers/codrive.rs`. */
  z.strictObject({ type: z.literal("run"), driving: drivingSchema.nullable(), step: runStepSchema.nullable() }),
  /** How clipboard call `id` ended: the text read, empty after a write, or why it failed. */
  z.strictObject({ type: z.literal("clipboardResult"), id: natural, text: z.string(), truncated: z.boolean(), error: z.string().nullable() }),
  z.strictObject({ type: z.literal("pong"), t: z.number() }),
  z.strictObject({ type: z.literal("error"), message: z.string() }),
])

/** A desktop frame's header: the image, encoded as `codec`, covers `rect`, `[x, y, width, height]` of a `width` by
 * `height` screen. */
export const desktopFrameHeaderSchema = z.strictObject({
  seq: natural, ts: z.number(), width: natural, height: natural, level: natural, still: z.boolean(),
  rect: z.tuple([natural, natural, natural, natural]), codec: codecSchema,
})

export type Picture = (typeof PICTURES)[number]
export type Codec = z.infer<typeof codecSchema>
export type DesktopMessage = z.infer<typeof desktopMessageSchema>
export type DesktopFrameHeader = z.infer<typeof desktopFrameHeaderSchema>
export type DesktopControl = Omit<Extract<DesktopMessage, { type: "control" }>, "type">
export type DesktopHold = NonNullable<DesktopControl["hold"]>
export type DesktopCursor = Omit<Extract<DesktopMessage, { type: "agentCursor" }>, "type">
export type GuestCursor = Omit<Extract<DesktopMessage, { type: "cursor" }>, "type">
export type DesktopRun = Omit<Extract<DesktopMessage, { type: "run" }>, "type">
export type DesktopStats = Omit<Extract<DesktopMessage, { type: "stats" }>, "type">
export type ClipboardResult = Omit<Extract<DesktopMessage, { type: "clipboardResult" }>, "type" | "id">
type KeyMessage = Extract<ClientMessage, { type: "key" }>

/** The CSS cursor that draws `cursor`, the pointer the guest draws, or null when it draws none. */
export function guestCursorCss(cursor: GuestCursor | null): string | null {
  return cursor?.png ? `url("data:image/png;base64,${cursor.png}") ${cursor.x} ${cursor.y}, default` : null
}

/** What a desktop viewer sends: `DesktopMessage`, `ClipboardRequest` and the browser input it takes in
 * `caudra-serve/src/computers/viewer.rs`. */
export type DesktopClientMessage =
  | Exclude<ClientMessage, { type: "handBack" | "stopWaiting" }>
  | { type: "handBack"; generation: number; note?: string | null }
  | { type: "stopWaiting"; hold: number }
  | { type: "refresh" }
  | { type: "clipboardRead"; id: number; generation: number }
  | { type: "clipboardWrite"; id: number; generation: number; text: string }
  | { type: "picture"; mode: Picture }
  | { type: "decodes"; codecs: Codec[] }
  | { type: "resolution"; width: number; height: number; generation: number }

/** `value` as a picture choice, Auto for anything else. */
export function asPicture(value: string | null): Picture {
  return PICTURES.find((picture) => picture === value) ?? "auto"
}

/** A resolution choice's value: Match window, or a `width` by `height` screen. */
export function sizeValue(width: number, height: number): string {
  return `${width}x${height}`
}

/** The screen a choice of `value` asks for, null for Match window or anything else. */
export function chosenSize(value: string): { width: number; height: number } | null {
  const size = SCREEN_SIZES.find(([width, height]) => sizeValue(width, height) === value)
  return size ? { width: size[0], height: size[1] } : null
}

/** The screen that fills a `width` by `height` viewport in CSS pixels: sides cut to multiples of 8 and kept to what a
 * desktop may be asked for. */
export function matchedSize(width: number, height: number): { width: number; height: number } {
  const side = (length: number) => Math.min(MAX_EDGE, Math.max(MIN_EDGE, Math.floor(length / MATCH_STEP) * MATCH_STEP))
  let size = { width: side(width), height: side(height) }
  const over = Math.sqrt((size.width * size.height) / MAX_PIXELS)
  if (over > 1) size = { width: side(size.width / over), height: side(size.height / over) }
  return size
}

/** The UTF-8 bytes `text` takes when it is more than the desktop's clipboard takes, else null. */
export function clipboardOverLimit(text: string): number | null {
  const bytes = new TextEncoder().encode(text).length
  return bytes > MAX_CLIPBOARD_BYTES ? bytes : null
}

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

/** What the desktop's viewport shows from the computer's record before any socket: whether to connect, or why not. */
export type DesktopPlan =
  | { kind: "loading" }
  | { kind: "connect" }
  | { kind: "offline" }
  | { kind: "stopped"; startable: boolean }
  | { kind: "starting" }
  | { kind: "failed"; reason: string }

/** The plan for `computer`, as last listed, on a machine that may be `offline`: undefined before the list is read, and
 * null when the list does not name it, which connects and lets the server say why. */
export function desktopPlan(computer: Pick<Computer, "state" | "desktop"> | null | undefined, offline: boolean): DesktopPlan {
  if (offline) return { kind: "offline" }
  if (computer === undefined) return { kind: "loading" }
  if (computer === null) return { kind: "connect" }
  switch (computer.state) {
    case "running":
      if (computer.desktop?.state === "starting") return { kind: "starting" }
      if (computer.desktop?.state === "failed") return { kind: "failed", reason: computer.desktop.reason }
      return { kind: "connect" }
    case "creating":
    case "starting":
      return { kind: "starting" }
    default:
      return { kind: "stopped", startable: canStart(computer) }
  }
}

/** Where the keyboard the user's desktop holds sends keys: the computer's `name`, and whether full screen `locked`
 * Esc in, so only holding it leaves. */
export type KeyboardCapture = { name: string; locked: boolean }

/** What the control strip shows: the first that holds of an error, a hold the user was handed, input
 * the agent's control dropped, the keyboard the user's desktop holds, the run that drives the desktop, and who
 * controls it. */
export type StripState =
  | { kind: "error"; message: string }
  | { kind: "hold"; hold: DesktopHold }
  | { kind: "ignored" }
  | { kind: "captured"; capture: KeyboardCapture }
  | { kind: "waiting"; driving: Driving; waiting: string }
  | { kind: "run"; driving: Driving; step: RunStep | null }
  | { kind: "agent" }
  | { kind: "user" }
  | { kind: "free" }

export function stripState({ error, control, ignored, capture, run }: {
  error: string | null
  control: DesktopControl | null
  /** Whether the user's input reached for the desktop while the agent controlled it. */
  ignored: boolean
  capture: KeyboardCapture | null
  run: DesktopRun | null
}): StripState {
  const driving = run?.driving ?? null
  if (error) return { kind: "error", message: error }
  if (control?.hold) return { kind: "hold", hold: control.hold }
  if (ignored && control?.owner === "agent") return { kind: "ignored" }
  if (capture && control?.owner === "user") return { kind: "captured", capture }
  if (driving?.waiting) return { kind: "waiting", driving, waiting: driving.waiting }
  if (driving) return { kind: "run", driving, step: run?.step?.run === driving.run ? run.step : null }
  switch (control?.owner) {
    case "agent":
      return { kind: "agent" }
    case "user":
      return { kind: "user" }
    default:
      return { kind: "free" }
  }
}

/** What the control strip says in `state`. */
export function stripText(state: StripState): string {
  switch (state.kind) {
    case "error":
      return state.message
    case "hold":
      return waitingForYou(state.hold.title === null ? THE_AGENT : quoted(state.hold.title), state.hold.reason)
    case "ignored":
      return DESKTOP_IGNORED
    case "captured":
      return capturedText(state.capture.name, state.capture.locked)
    case "waiting":
      return state.waiting
    case "run": {
      const step = state.step?.status === "acting" ? state.step.top[0]?.label : undefined
      return step ? `${state.driving.goal} · ${step}` : state.driving.goal
    }
    case "agent":
      return DESKTOP_AGENTS
    case "user":
      return DESKTOP_YOURS
    case "free":
      return DESKTOP_FREE
  }
}

/** How the viewer's frames keep up: the newest stats, and how many intervals in a row were slow.
 * Only intervals that moved frames count, so a still screen never reads as a slow link. */
export type Health = { stats: DesktopStats | null; slow: number }

export const HEALTHY: Health = { stats: null, slow: 0 }

/** `health` after `stats`. A `picture` the user pinned fixes the level, so only the round trip tells a slow link. */
export function nextHealth(health: Health, stats: DesktopStats, picture: Picture): Health {
  if (!stats.sent && !stats.acked) return health
  const slow = stats.rttMs >= SLOW_RTT_MS || (picture === "auto" && stats.level >= SLOW_LEVEL)
  return { stats, slow: slow ? health.slow + 1 : 0 }
}

/** Whether the frames kept up badly long enough to say so. */
export function isSlow(health: Health): boolean {
  return health.slow >= SLOW_INTERVALS
}

/** `keys` pressed in order and let go in reverse, as one combo, each carrying the modifiers held then. */
export function comboMessages(keys: readonly string[]): KeyMessage[] {
  let held = 0
  const pressed = keys.map((key): KeyMessage => {
    const message: KeyMessage = { type: "key", event: "keyDown", key, modifiers: held }
    held |= MODIFIER_BITS[key] ?? 0
    return message
  })
  const released = [...keys].reverse().map((key): KeyMessage => {
    held &= ~(MODIFIER_BITS[key] ?? 0)
    return { type: "key", event: "keyUp", key, modifiers: held }
  })
  return [...pressed, ...released]
}
