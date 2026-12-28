import { z } from "zod"
import { NODE_ID_SOURCE } from "@/lib/node"

/** The viewer socket protocol and frame format this client speaks: `caudra-browser/src/wire.rs`. */
export const STREAM_PROTOCOL_VERSION = 15
export const FRAME_FORMAT_VERSION = 1

/** The longest note a hand-back carries: `MAX_NOTE_CHARS` in `caudra-browser/src/hold.rs`. */
export const MAX_NOTE_CHARS = 500

/** The canvas, video and frame nodes one DOM viewer paints from captures: `MAX_REGIONS` in `caudra-browser/src/dom/mod.rs`. */
export const MAX_DOM_REGIONS = 16

const natural = z.number().int().nonnegative()
const optionalNatural = natural.optional()

export const viewerKindSchema = z.enum(["screencast", "dom"])
export const ownerSchema = z.enum(["unclaimed", "user", "agent"])
export const flavorSchema = z.enum(["headlessShell", "full"])
/** The page's mouse cursor, a CSS keyword and never a page's image: `CURSOR_KEYWORDS` in `caudra-browser/src/wire.rs`. */
export const cursorSchema = z.enum([
  "auto", "default", "none", "context-menu", "help", "pointer", "progress", "wait", "cell", "crosshair", "text",
  "vertical-text", "alias", "copy", "move", "no-drop", "not-allowed", "grab", "grabbing", "all-scroll", "col-resize",
  "row-resize", "n-resize", "e-resize", "s-resize", "w-resize", "ne-resize", "nw-resize", "se-resize", "sw-resize",
  "ew-resize", "ns-resize", "nesw-resize", "nwse-resize", "zoom-in", "zoom-out",
])
export type PageCursor = z.infer<typeof cursorSchema>
/** What the agent does on a page: `Op` in `caudra-browser/src/observe.rs`. */
export const opSchema = z.enum(["click", "type", "select", "press", "scroll_up", "scroll_down", "drag", "wait"])
/** What an approval does: an op on the page, or `reveal`, which shows the agent one request's
 * secrets: `ApprovalOp` in `caudra-browser/src/wire.rs`. */
export const approvalOpSchema = z.union([opSchema, z.literal("reveal")])
/** The user took a tab or a desktop from a session that waits for the hand-back: `TabHold` in
 * `caudra-browser/src/wire.rs`. `title` is the session's, when the server knows it, and `since` is
 * in Unix epoch milliseconds. */
export const holdSchema = z.strictObject({
  session: z.string(), title: z.string().nullable(), reason: z.string().nullable(), since: natural,
})
/** How a viewer's frames keep up: `ServerMessage::Stats` in `caudra-browser/src/wire.rs`. */
export const statsMessageSchema = z.strictObject({
  type: z.literal("stats"), produced: natural, sent: natural, acked: natural, bytes: natural,
  rttMs: z.number(), level: natural, quality: natural, scale: z.number(),
})

/** The run that drives a tab or a desktop: `Driving` in `caudra-browser/src/codrive.rs`. */
export const drivingSchema = z.strictObject({
  run: z.string(), goal: z.string(), paused: z.boolean(), waiting: z.string().nullable(),
})

export const tabSchema = z.strictObject({
  id: z.string(),
  url: z.string(),
  title: z.string(),
  loading: z.boolean(),
  favicon: z.string().nullable(),
  owner: ownerSchema,
  incognito: z.boolean(),
  active: z.boolean(),
  canBack: z.boolean(),
  canForward: z.boolean(),
  dialog: z.strictObject({ id: z.number().int(), kind: z.string(), message: z.string(), defaultPrompt: z.string() }).nullable(),
  fileChooser: z.strictObject({ mode: z.string() }).nullable(),
  driving: drivingSchema.nullable(),
  /** Requests the profile's filter lists stopped since the tab's page loaded. */
  blocked: natural,
  hold: holdSchema.nullable(),
  /** An op the agent asked the user to approve, which runs only once they do: `TabApproval` in
   * `caudra-browser/src/wire.rs`. `rect` is where the element was, `[x, y, width, height]` in CSS
   * pixels of the viewport, `value` is `null` for a sensitive field, and `clipped` says it stops
   * short of what the op types. For a `reveal`, `label` is the request's method and URL. */
  approval: z.strictObject({
    id: z.string(),
    session: z.string(),
    title: z.string().nullable(),
    reason: z.string(),
    op: approvalOpSchema,
    label: z.string().nullable(),
    role: z.string().nullable(),
    value: z.string().nullable(),
    clipped: z.boolean(),
    rect: z.tuple([z.number().int(), z.number().int(), natural, natural]).nullable(),
    since: natural,
  }).nullable(),
  /** What the agent emulates on the tab while it controls it: `Emulation` in
   * `caudra-browser/src/emulation.rs`. `cpu` is how many times slower the CPU runs. */
  emulating: z.strictObject({
    network: z.strictObject({
      preset: z.enum(["slow-3g", "fast-3g", "offline"]).nullable(),
      offline: z.boolean(),
      latencyMs: z.number(),
      downloadKbps: z.number(),
      uploadKbps: z.number(),
    }).nullable(),
    cpu: z.number().nullable(),
    cache: z.enum(["enabled", "disabled"]),
  }).nullable(),
  /** The agent's routes of the tab's requests, oldest first, which stay through the user's
   * takeover: `RouteSummary` in `caudra-browser/src/routes.rs`. `url` is the route's URL pattern
   * and `remaining` the requests left before it goes, `null` for every one. */
  routes: z.array(z.strictObject({
    id: z.string(),
    url: z.string(),
    method: z.string().nullable(),
    action: z.enum(["block", "fulfill", "delay"]),
    remaining: natural.nullable(),
  })),
})

export const runStepStatusSchema = z.enum(["acting", "waiting", "stopped", "done"])
const rectSchema = z.tuple([z.number(), z.number(), z.number(), z.number()])
/** One decision of run `run`: `RunStep` in `caudra-browser/src/codrive.rs`. `target` is
 * `[x, y, width, height]` in the pixels of the page or desktop it acts on. */
export const runStepSchema = z.strictObject({
  run: z.string(), op: z.string().nullable(), target: rectSchema.nullable(),
  top: z.array(z.strictObject({ label: z.string(), probability: z.number() })), status: runStepStatusSchema,
})

const consoleEntrySchema = z.strictObject({ level: z.string(), text: z.string(), url: z.string().nullable(), ts: z.number() })
const pickerSchema = z.strictObject({
  selected: z.number().int(),
  rect: z.tuple([z.number(), z.number(), z.number(), z.number()]),
  options: z.array(z.strictObject({ label: z.string(), disabled: z.boolean(), group: z.string().nullable() })),
})
/** A link that fetches one finished download: `download_ticket` in `caudra-serve/src/browser/mod.rs`. */
export const downloadTicketSchema = z.strictObject({
  url: z.string().regex(new RegExp(`^\\/f\\/${NODE_ID_SOURCE}\\/browser\\/[^/?#]+\\/downloads\\/[^/?#]+\\?ticket=[A-Za-z0-9_-]{43}(&instance=[A-Za-z0-9_%+.-]+)?$`)),
  expiresAt: z.iso.datetime(),
})
/** A link that fetches one ready capture: `capture_ticket` in `caudra-serve/src/browser/mod.rs`. */
export const captureTicketSchema = z.strictObject({
  url: z.string().regex(new RegExp(`^\\/f\\/${NODE_ID_SOURCE}\\/browser\\/[^/?#]+\\/captures\\/cap_[0-9a-f]+\\?ticket=[A-Za-z0-9_-]{43}(&instance=[A-Za-z0-9_%+.-]+)?$`)),
  expiresAt: z.iso.datetime(),
})
export const captureKindSchema = z.enum(["har", "body", "cpu", "trace", "heap_sampling", "heap_snapshot", "coverage"])
const captureFields = {
  capture: z.string(),
  kind: captureKindSchema,
  tab: z.string(),
  session: z.string().nullable(),
  bytes: natural,
  created: natural,
  /** What a ready capture found, read from the page: its shape depends on `kind`. */
  summary: z.record(z.string(), z.unknown()).optional(),
}
/** One capture of the project: `CaptureInfo` in `caudra-browser/src/capture/mod.rs`. */
export const captureSchema = z.discriminatedUnion("state", [
  z.strictObject({ ...captureFields, state: z.enum(["recording", "finishing", "ready"]) }),
  z.strictObject({ ...captureFields, state: z.enum(["failed", "cancelled"]), reason: z.string() }),
])
export const capturesSchema = z.array(captureSchema)
const downloadSchema = z.strictObject({
  guid: z.string(),
  url: z.string(),
  name: z.string(),
  state: z.enum(["inProgress", "completed", "canceled", "deleted"]),
  bytes: natural.nullable(),
})

const mouseEventSchema = z.enum(["mousePressed", "mouseReleased", "mouseMoved"])
const mouseButtonSchema = z.enum(["none", "left", "middle", "right", "back", "forward"])
const touchEventSchema = z.enum(["touchStart", "touchMove", "touchEnd", "touchCancel"])
const keyFields = {
  event: z.enum(["keyDown", "keyUp"]), key: z.string(), code: z.string().optional(),
  keyCode: optionalNatural, text: z.string().optional(), modifiers: optionalNatural, location: optionalNatural,
  repeat: z.boolean().optional(), commands: z.array(z.string()).optional(),
}

export const domInputErrorSchema = z.enum(["document", "generation", "stale", "detached", "notFormControl", "blocked", "failed"])
export const domFallbackReasonSchema = z.enum(["tooLarge", "noSnapshot", "notHtml", "recorderFailed"])

/** A node of the DOM copy, and a point in its box as fractions of its width and height. */
export const domTargetSchema = z.strictObject({
  doc: z.string(), generation: natural, node: natural, fx: z.number().optional(), fy: z.number().optional(),
})

export const domInputSchema = z.discriminatedUnion("kind", [
  z.strictObject({
    kind: z.literal("mouse"), target: domTargetSchema, event: mouseEventSchema, button: mouseButtonSchema.optional(),
    buttons: optionalNatural, clickCount: optionalNatural, modifiers: optionalNatural,
  }),
  z.strictObject({ kind: z.literal("wheel"), target: domTargetSchema, dx: z.number(), dy: z.number(), modifiers: optionalNatural }),
  z.strictObject({ kind: z.literal("scroll"), target: domTargetSchema, left: z.number(), top: z.number() }),
  z.strictObject({ kind: z.literal("value"), target: domTargetSchema, value: z.string() }),
  z.strictObject({ kind: z.literal("focus"), target: domTargetSchema }),
  z.strictObject({
    kind: z.literal("select"), target: domTargetSchema, start: natural, end: natural,
    direction: z.string().nullable().optional(),
  }),
  z.strictObject({ kind: z.literal("key"), ...keyFields }),
  z.strictObject({ kind: z.literal("text"), text: z.string() }),
  z.strictObject({ kind: z.literal("ime"), text: z.string(), selStart: natural, selEnd: natural }),
  z.strictObject({ kind: z.literal("drag"), target: domTargetSchema, to: domTargetSchema }),
  z.strictObject({
    kind: z.literal("touch"), event: touchEventSchema,
    points: z.array(z.strictObject({ target: domTargetSchema, id: optionalNatural })),
  }),
])

/** The part of the shown page a screenshot takes. A region is in viewport CSS pixels. */
export const shotAreaSchema = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("visible") }),
  z.strictObject({ kind: z.literal("full") }),
  z.strictObject({ kind: z.literal("region"), x: z.number(), y: z.number(), width: z.number(), height: z.number() }),
])

/** `scale` is image pixels per CSS pixel, and `clip` the captured part of the page in document CSS pixels. */
const shotSchema = z.strictObject({
  mime: z.enum(["image/png", "image/jpeg"]), data: z.string(), width: natural, height: natural, scale: z.number(),
  clip: z.tuple([z.number(), z.number(), z.number(), z.number()]),
})

/** A request the tab's policies blocked: `resource` is Chromium's type, such as `Script`, and `reason` names the
 * filter list or policy. */
const blockedRequestSchema = z.strictObject({ url: z.string(), resource: z.string(), reason: z.string() })

export const serverMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("hello"), protocol: natural, frameFormat: natural, kind: viewerKindSchema, devtools: z.boolean() }),
  z.strictObject({ type: z.literal("tabs"), tabs: z.array(tabSchema), active: z.string().nullable() }),
  z.strictObject({ type: z.literal("viewport"), width: natural, height: natural, dpr: z.number(), mobile: z.boolean() }),
  z.strictObject({ type: z.literal("console"), tab: z.string(), entry: consoleEntrySchema }),
  z.strictObject({ type: z.literal("blockedRequests"), tab: z.string(), requests: z.array(blockedRequestSchema) }),
  z.strictObject({ type: z.literal("picker"), tab: z.string(), picker: pickerSchema }),
  z.strictObject({ type: z.literal("selection"), tab: z.string(), text: z.string() }),
  z.strictObject({ type: z.literal("download"), download: downloadSchema, path: z.string().optional() }),
  z.strictObject({ type: z.literal("agentCursor"), tab: z.string(), x: z.number(), y: z.number(), action: z.string() }),
  z.strictObject({ type: z.literal("cursor"), tab: z.string(), cursor: cursorSchema }),
  runStepSchema.extend({ type: z.literal("runStep"), tab: z.string() }),
  z.strictObject({ type: z.literal("needSwitch"), id: z.string().nullable() }),
  statsMessageSchema,
  z.strictObject({ type: z.literal("grab"), payload: z.unknown().nullable(), error: z.string().nullable() }),
  z.strictObject({
    type: z.literal("screenshot"), tab: z.string(), area: shotAreaSchema, shot: shotSchema.nullable(),
    context: z.unknown().nullable(), error: z.string().nullable(),
  }),
  z.strictObject({ type: z.literal("restarted"), reason: z.string() }),
  z.strictObject({ type: z.literal("domSession"), capability: z.string().min(1) }),
  z.strictObject({ type: z.literal("domBatch"), doc: z.string(), generation: natural, events: z.array(z.unknown()) }),
  z.strictObject({ type: z.literal("domInputResult"), seq: natural, error: domInputErrorSchema.nullable() }),
  z.strictObject({ type: z.literal("domFallback"), reason: domFallbackReasonSchema }),
  z.strictObject({ type: z.literal("pong"), t: z.number() }),
  z.strictObject({ type: z.literal("error"), message: z.string() }),
])

const touchPointSchema = z.strictObject({ x: z.number(), y: z.number(), id: optionalNatural })

export const clientMessageSchema = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("ack"), seq: natural }),
  z.strictObject({ type: z.literal("attach"), id: z.string().nullable().optional() }),
  z.strictObject({ type: z.literal("resize"), width: natural, height: natural, dpr: z.number(), mobile: z.boolean().optional() }),
  z.strictObject({
    type: z.literal("mouse"), event: mouseEventSchema, x: z.number(), y: z.number(), button: mouseButtonSchema.optional(),
    buttons: optionalNatural, clickCount: optionalNatural, modifiers: optionalNatural,
  }),
  z.strictObject({ type: z.literal("wheel"), x: z.number(), y: z.number(), dx: z.number(), dy: z.number(), modifiers: optionalNatural }),
  z.strictObject({ type: z.literal("key"), ...keyFields }),
  z.strictObject({ type: z.literal("touch"), event: touchEventSchema, points: z.array(touchPointSchema) }),
  z.strictObject({ type: z.literal("ime"), text: z.string(), selStart: natural, selEnd: natural }),
  z.strictObject({ type: z.literal("insertText"), text: z.string() }),
  z.strictObject({ type: z.literal("paste"), text: z.string() }),
  z.strictObject({ type: z.literal("navigate"), url: z.string() }),
  z.strictObject({ type: z.literal("back") }),
  z.strictObject({ type: z.literal("forward") }),
  z.strictObject({ type: z.literal("reload") }),
  z.strictObject({ type: z.literal("stop") }),
  z.strictObject({ type: z.literal("newTab"), url: z.string().nullable().optional(), incognito: z.boolean().optional() }),
  z.strictObject({ type: z.literal("closeTab"), id: z.string() }),
  z.strictObject({ type: z.literal("clearEmulation"), id: z.string() }),
  z.strictObject({ type: z.literal("clearRoutes"), id: z.string() }),
  z.strictObject({ type: z.literal("switchTab"), id: z.string() }),
  z.strictObject({ type: z.literal("grab"), on: z.boolean() }),
  z.strictObject({ type: z.literal("screenshot"), area: shotAreaSchema }),
  z.strictObject({ type: z.literal("pick"), index: z.number().int() }),
  z.strictObject({ type: z.literal("dialog"), id: z.number().int(), accept: z.boolean(), text: z.string().optional() }),
  z.strictObject({ type: z.literal("files"), files: z.array(z.strictObject({ name: z.string(), data: z.string() })) }),
  z.strictObject({ type: z.literal("takeControl") }),
  z.strictObject({ type: z.literal("blockedRequests") }),
  z.strictObject({ type: z.literal("handBack"), note: z.string().max(MAX_NOTE_CHARS).nullable().optional() }),
  z.strictObject({ type: z.literal("stopWaiting") }),
  z.strictObject({ type: z.literal("approve"), approval: z.string() }),
  z.strictObject({ type: z.literal("reject"), approval: z.string(), note: z.string().max(MAX_NOTE_CHARS).nullable().optional() }),
  z.strictObject({ type: z.literal("takeOverApproval"), approval: z.string() }),
  z.strictObject({ type: z.literal("steer"), text: z.string().refine((text) => text.trim().length > 0) }),
  z.strictObject({ type: z.literal("pause") }),
  z.strictObject({ type: z.literal("resume") }),
  z.strictObject({ type: z.literal("step") }),
  z.strictObject({ type: z.literal("endRun") }),
  z.strictObject({ type: z.literal("ping"), t: z.number() }),
  z.strictObject({ type: z.literal("domInput"), seq: natural, input: domInputSchema }),
  z.strictObject({ type: z.literal("domRegions"), nodes: z.array(natural).max(MAX_DOM_REGIONS) }),
  z.strictObject({ type: z.literal("domSnapshot") }),
  z.strictObject({ type: z.literal("domGrab"), target: domTargetSchema }),
])

export const frameHeaderSchema = z.strictObject({
  seq: natural, ts: z.number(), width: natural, height: natural, level: natural,
  offsetTop: z.number(), scrollX: z.number(), scrollY: z.number(), still: z.boolean(),
})

/** The header of a DOM viewer's binary frame: a JPEG of the shown part of one canvas, video or frame node. */
export const regionHeaderSchema = z.strictObject({
  node: natural, doc: z.string(), generation: natural, width: natural, height: natural,
  part: z.tuple([z.number(), z.number(), z.number(), z.number()]),
})

export const installProgressSchema = z.discriminatedUnion("state", [
  z.strictObject({ state: z.literal("idle") }),
  z.strictObject({ state: z.literal("resolving") }),
  z.strictObject({ state: z.literal("downloading"), version: z.string(), received: natural, total: natural.nullable() }),
  z.strictObject({ state: z.literal("unpacking"), version: z.string() }),
  z.strictObject({ state: z.literal("done"), version: z.string(), path: z.string() }),
  z.strictObject({ state: z.literal("failed"), error: z.string() }),
])

/** An unpacked extension of a profile: `Extension` in `caudra-browser/src/extensions.rs`. `error` says
 * why it no longer loads, its name and version then unknown. */
export const extensionSchema = z.strictObject({
  path: z.string(), name: z.string().nullable(), version: z.string().nullable(), error: z.string().nullable(),
})
export type BrowserExtension = z.infer<typeof extensionSchema>

export const statusSchema = z.strictObject({
  executable: z.strictObject({
    path: z.string(),
    source: z.enum(["config", "environment", "path", "wellKnown", "caudraCache", "playwrightCache"]),
    flavor: flavorSchema,
  }).nullable(),
  missing: z.string().nullable(),
  refused: z.string().nullable(),
  unsandboxed: z.string().nullable(),
  running: z.boolean(),
  devtools: z.boolean(),
  /** The named profile the project uses, `null` while it uses its own. */
  profile: z.string().nullable(),
  filterLists: z.array(z.string()),
  extensions: z.array(extensionSchema),
  tabs: z.array(tabSchema),
  install: installProgressSchema,
})

/** A named profile: `ProfileView` in `caudra-browser/src/wire.rs`. */
export const profileSchema = z.strictObject({
  name: z.string(), createdMs: natural, running: z.boolean(), projects: z.array(z.string()),
  filterLists: z.array(z.string()),
  extensions: z.array(extensionSchema),
})
export const profilesSchema = z.array(profileSchema)
/** A running browser: `RunningBrowser` in `caudra-browser/src/wire.rs`. A project's name is `null`
 * once it is not listed any more, and the memory where the system does not tell. */
export const runningBrowserSchema = z.strictObject({
  profile: z.string(),
  projects: z.array(z.strictObject({ id: z.string(), name: z.string().nullable(), tabs: natural })),
  pid: natural.nullable(),
  memoryBytes: natural.nullable(),
})
export type RunningBrowser = z.infer<typeof runningBrowserSchema>
export const createProfileSchema = z.strictObject({ name: z.string().min(1), space: z.string().optional() })
/** Each list is `easylist`, `easyprivacy`, an http(s) URL, or an absolute path on the server. */
export const setFilterListsSchema = z.strictObject({ filterLists: z.array(z.string().min(1)) })
/** Each is the absolute path of a directory on the server that holds a Manifest V3 `manifest.json`. */
export const setExtensionsSchema = z.strictObject({ extensions: z.array(z.string().min(1)) })
export const assignProfileSchema = z.strictObject({ profile: z.string().nullable() })
/** A cookie import's preview or import: `CookieImport` in `caudra-browser/src/wire.rs`. `from` is a
 * Chrome-family profile directory, a cookies.txt or a JSON export on the server. */
export const cookieImportSchema = z.strictObject({
  from: z.string().min(1), domains: z.array(z.string().min(1)), declined: z.array(z.string().min(1)),
})
/** One domain's cookie counts, never a value: `DomainCookies`. */
export const domainCookiesSchema = z.strictObject({
  domain: z.string(), cookies: natural, expired: natural, undecryptable: natural, unsupported: natural, refused: natural,
})
export type DomainCookies = z.infer<typeof domainCookiesSchema>
export const cookieReportSchema = z.strictObject({
  format: z.enum(["chrome", "netscape", "json"]), domains: z.array(domainCookiesSchema), notes: z.array(z.string()),
})
export type CookieReport = z.infer<typeof cookieReportSchema>

export const portSchema = z.strictObject({
  port: natural, url: z.string(), status: natural, html: z.boolean(), title: z.string().nullable(),
  server: z.string().nullable(), pid: natural.nullable(), command: z.string(), framework: z.string().nullable(),
  likelyDevServer: z.boolean(), cwd: z.string().nullable().optional(),
})

export const ticketReplySchema = z.strictObject({ ticket: z.string().min(1) })
export const devtoolsTicketRequestSchema = z.strictObject({ tab: z.string() })
export const devtoolsTicketReplySchema = z.strictObject({ frontend: z.string(), socket: z.string() })
export const domFrameTicketRequestSchema = z.strictObject({ capability: z.string().min(1) })
/** `url` works once within 30 seconds, in an iframe sandboxed with `allow-scripts` alone. */
export const domFrameTicketReplySchema = z.strictObject({ url: z.string() })
export const installRequestSchema = z.strictObject({ flavor: flavorSchema, consent: z.literal(true) })

export type ViewerKind = z.infer<typeof viewerKindSchema>
export type Flavor = z.infer<typeof flavorSchema>
export type Tab = z.infer<typeof tabSchema>
export type ServerMessage = z.infer<typeof serverMessageSchema>
export type ClientMessage = z.input<typeof clientMessageSchema>
export type FrameHeader = z.infer<typeof frameHeaderSchema>
export type BrowserStatus = z.infer<typeof statusSchema>
export type InstallProgress = z.infer<typeof installProgressSchema>
export type BrowserProfile = z.infer<typeof profileSchema>
export type ListeningPort = z.infer<typeof portSchema>
export type DevtoolsTicket = z.infer<typeof devtoolsTicketReplySchema>
export type DomTarget = z.infer<typeof domTargetSchema>
export type DomInput = z.input<typeof domInputSchema>
export type DomInputError = z.infer<typeof domInputErrorSchema>
export type DomFallbackReason = z.infer<typeof domFallbackReasonSchema>
export type RegionHeader = z.infer<typeof regionHeaderSchema>
export type ShotArea = z.infer<typeof shotAreaSchema>
export type ScreenshotMessage = Extract<ServerMessage, { type: "screenshot" }>
export type BlockedRequest = z.infer<typeof blockedRequestSchema>
export type Capture = z.infer<typeof captureSchema>
export type CaptureKind = z.infer<typeof captureKindSchema>
export type RunStepMessage = Extract<ServerMessage, { type: "runStep" }>
export type RunStep = z.infer<typeof runStepSchema>
export type Driving = NonNullable<Tab["driving"]>
export type TabHold = NonNullable<Tab["hold"]>
export type TabApproval = NonNullable<Tab["approval"]>
