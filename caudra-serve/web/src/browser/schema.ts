import { z } from "zod"

/** The viewer socket protocol and frame format this client speaks: `caudra-browser/src/wire.rs`. */
export const STREAM_PROTOCOL_VERSION = 1
export const FRAME_FORMAT_VERSION = 1

const natural = z.number().int().nonnegative()
const optionalNatural = natural.optional()

export const viewerKindSchema = z.enum(["screencast"])
export const ownerSchema = z.enum(["unclaimed", "user", "agent"])
export const flavorSchema = z.enum(["headlessShell", "full"])

export const tabSchema = z.strictObject({
  id: z.string(),
  url: z.string(),
  title: z.string(),
  loading: z.boolean(),
  favicon: z.string().nullable(),
  owner: ownerSchema,
  active: z.boolean(),
  canBack: z.boolean(),
  canForward: z.boolean(),
  dialog: z.strictObject({ kind: z.string(), message: z.string(), defaultPrompt: z.string() }).nullable(),
  fileChooser: z.strictObject({ mode: z.string() }).nullable(),
})

const consoleEntrySchema = z.strictObject({ level: z.string(), text: z.string(), url: z.string().nullable(), ts: z.number() })
const pickerSchema = z.strictObject({
  selected: z.number().int(),
  rect: z.tuple([z.number(), z.number(), z.number(), z.number()]),
  options: z.array(z.strictObject({ label: z.string(), disabled: z.boolean(), group: z.string().nullable() })),
})
const downloadSchema = z.strictObject({
  guid: z.string(),
  url: z.string(),
  name: z.string(),
  state: z.enum(["inProgress", "completed", "canceled"]),
  bytes: natural.nullable(),
})

export const serverMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("hello"), protocol: natural, frameFormat: natural, kind: viewerKindSchema, devtools: z.boolean() }),
  z.strictObject({ type: z.literal("tabs"), tabs: z.array(tabSchema), active: z.string().nullable() }),
  z.strictObject({ type: z.literal("viewport"), width: natural, height: natural, dpr: z.number(), mobile: z.boolean() }),
  z.strictObject({ type: z.literal("console"), tab: z.string(), entry: consoleEntrySchema }),
  z.strictObject({ type: z.literal("picker"), tab: z.string(), picker: pickerSchema }),
  z.strictObject({ type: z.literal("selection"), tab: z.string(), text: z.string() }),
  z.strictObject({ type: z.literal("download"), download: downloadSchema }),
  z.strictObject({ type: z.literal("ownerBlocked"), tab: z.string() }),
  z.strictObject({ type: z.literal("agentCursor"), tab: z.string(), x: z.number(), y: z.number(), action: z.string() }),
  z.strictObject({ type: z.literal("needSwitch"), id: z.string().nullable() }),
  z.strictObject({
    type: z.literal("stats"), produced: natural, sent: natural, acked: natural, bytes: natural,
    rttMs: z.number(), level: natural, quality: natural, scale: z.number(),
  }),
  z.strictObject({ type: z.literal("grab"), payload: z.unknown().nullable(), error: z.string().nullable() }),
  z.strictObject({ type: z.literal("restarted"), reason: z.string() }),
  z.strictObject({ type: z.literal("pong"), t: z.number() }),
  z.strictObject({ type: z.literal("error"), message: z.string() }),
])

const touchPointSchema = z.strictObject({ x: z.number(), y: z.number(), id: optionalNatural })

export const clientMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ack"), seq: natural }),
  z.strictObject({ type: z.literal("attach"), id: z.string().nullable().optional() }),
  z.strictObject({ type: z.literal("resize"), width: natural, height: natural, dpr: z.number(), mobile: z.boolean().optional() }),
  z.strictObject({
    type: z.literal("mouse"), event: z.enum(["mousePressed", "mouseReleased", "mouseMoved"]), x: z.number(), y: z.number(),
    button: z.enum(["none", "left", "middle", "right", "back", "forward"]).optional(),
    buttons: optionalNatural, clickCount: optionalNatural, modifiers: optionalNatural,
  }),
  z.strictObject({ type: z.literal("wheel"), x: z.number(), y: z.number(), dx: z.number(), dy: z.number(), modifiers: optionalNatural }),
  z.strictObject({
    type: z.literal("key"), event: z.enum(["keyDown", "keyUp"]), key: z.string(), code: z.string().optional(),
    keyCode: optionalNatural, text: z.string().optional(), modifiers: optionalNatural, location: optionalNatural,
    repeat: z.boolean().optional(), commands: z.array(z.string()).optional(),
  }),
  z.strictObject({ type: z.literal("touch"), event: z.enum(["touchStart", "touchMove", "touchEnd", "touchCancel"]), points: z.array(touchPointSchema) }),
  z.strictObject({ type: z.literal("ime"), text: z.string(), selStart: natural, selEnd: natural }),
  z.strictObject({ type: z.literal("insertText"), text: z.string() }),
  z.strictObject({ type: z.literal("paste"), text: z.string() }),
  z.strictObject({ type: z.literal("navigate"), url: z.string() }),
  z.strictObject({ type: z.literal("back") }),
  z.strictObject({ type: z.literal("forward") }),
  z.strictObject({ type: z.literal("reload") }),
  z.strictObject({ type: z.literal("stop") }),
  z.strictObject({ type: z.literal("newTab"), url: z.string().nullable().optional() }),
  z.strictObject({ type: z.literal("closeTab"), id: z.string() }),
  z.strictObject({ type: z.literal("switchTab"), id: z.string() }),
  z.strictObject({ type: z.literal("grab"), on: z.boolean() }),
  z.strictObject({ type: z.literal("pick"), index: z.number().int() }),
  z.strictObject({ type: z.literal("dialog"), accept: z.boolean(), text: z.string().optional() }),
  z.strictObject({ type: z.literal("files"), files: z.array(z.strictObject({ name: z.string(), data: z.string() })) }),
  z.strictObject({ type: z.literal("takeControl") }),
  z.strictObject({ type: z.literal("release") }),
  z.strictObject({ type: z.literal("ping"), t: z.number() }),
])

export const frameHeaderSchema = z.strictObject({
  seq: natural, ts: z.number(), width: natural, height: natural, level: natural,
  offsetTop: z.number(), scrollX: z.number(), scrollY: z.number(), still: z.boolean(),
})

export const installProgressSchema = z.discriminatedUnion("state", [
  z.strictObject({ state: z.literal("idle") }),
  z.strictObject({ state: z.literal("resolving") }),
  z.strictObject({ state: z.literal("downloading"), version: z.string(), received: natural, total: natural.nullable() }),
  z.strictObject({ state: z.literal("unpacking"), version: z.string() }),
  z.strictObject({ state: z.literal("done"), version: z.string(), path: z.string() }),
  z.strictObject({ state: z.literal("failed"), error: z.string() }),
])

export const statusSchema = z.strictObject({
  executable: z.strictObject({
    path: z.string(),
    source: z.enum(["config", "environment", "path", "wellKnown", "caudraCache", "playwrightCache"]),
    flavor: flavorSchema,
  }).nullable(),
  missing: z.string().nullable(),
  running: z.boolean(),
  devtools: z.boolean(),
  tabs: z.array(tabSchema),
  install: installProgressSchema,
})

export const portSchema = z.strictObject({
  port: natural, url: z.string(), status: natural, html: z.boolean(), title: z.string().nullable(),
  server: z.string().nullable(), pid: natural.nullable(), command: z.string(), framework: z.string().nullable(),
  likelyDevServer: z.boolean(),
})

export const ticketRequestSchema = z.strictObject({ kind: viewerKindSchema.optional() })
export const ticketReplySchema = z.strictObject({ ticket: z.string().min(1) })
export const devtoolsTicketRequestSchema = z.strictObject({ tab: z.string() })
export const devtoolsTicketReplySchema = z.strictObject({ frontend: z.string(), socket: z.string() })
export const installRequestSchema = z.strictObject({ flavor: flavorSchema, consent: z.literal(true) })

export type ViewerKind = z.infer<typeof viewerKindSchema>
export type Flavor = z.infer<typeof flavorSchema>
export type Tab = z.infer<typeof tabSchema>
export type ServerMessage = z.infer<typeof serverMessageSchema>
export type ClientMessage = z.input<typeof clientMessageSchema>
export type FrameHeader = z.infer<typeof frameHeaderSchema>
export type BrowserStatus = z.infer<typeof statusSchema>
export type InstallProgress = z.infer<typeof installProgressSchema>
export type ListeningPort = z.infer<typeof portSchema>
export type DevtoolsTicket = z.infer<typeof devtoolsTicketReplySchema>
