import type { Send } from "@/lib/api"
import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import {
  FRAME_FORMAT_VERSION, STREAM_PROTOCOL_VERSION, capturesSchema, captureTicketSchema, cookieReportSchema, devtoolsTicketReplySchema, domFrameTicketReplySchema,
  downloadTicketSchema, frameHeaderSchema, installProgressSchema, portSchema, profileSchema, profilesSchema, regionHeaderSchema, runningBrowserSchema, serverMessageSchema,
  statusSchema, ticketReplySchema, type ClientMessage, type Flavor, type FrameHeader,
  type RegionHeader, type ServerMessage, type ViewerKind,
} from "@/browser/schema"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import { INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE, openSocket } from "@/transport/socket"

export const VIEWER_PROTOCOL = "caudra.browser"
const HEADER_LENGTH_BYTES = 4
/** Chromium's own trace viewer among the DevTools files, and the query that names the trace it loads. */
const TRACE_VIEWER = "devtools-ui/trace_app.html?traceURL="
const CAPTURES_SEGMENT = "captures/"

export type Frame = { header: FrameHeader; jpeg: Uint8Array }
export type Region = { header: RegionHeader; jpeg: Uint8Array }

/** What a viewer socket hands on: messages `M`, frames `F` and, from a DOM viewer, regions `R`. */
export type ViewerListeners<M, F, R = never> = {
  message: (message: M) => void
  frame: (frame: F) => void
  region?: (region: R) => void
  closed: (code: number, reason: string) => void
}

export type ViewerEvents = ViewerListeners<ServerMessage, Frame, Region>

export type Viewer<C = ClientMessage> = {
  send: (message: C) => void
  close: () => void
}

/** How a viewer socket reads what it hears: `binary` hands on a binary message and says whether
 * it could read it, `text` parses a text one, and `newer` spots a hello of a protocol this page
 * does not speak. `noun` names the viewer in what the page says about a broken socket. */
export type ViewerReader<M> = {
  noun: string
  binary: (bytes: Uint8Array) => boolean
  text: (text: string) => M | null
  newer: (message: M) => boolean
}

/** A binary viewer frame: a big-endian header length, the JSON header, then the JPEG. */
export function decodeFrame(bytes: Uint8Array): Frame | null {
  return decodeImage(bytes, frameHeaderSchema)
}

export function decodeRegion(bytes: Uint8Array): Region | null {
  return decodeImage(bytes, regionHeaderSchema)
}

export function decodeImage<T>(bytes: Uint8Array, schema: { parse: (value: unknown) => T }): { header: T; jpeg: Uint8Array } | null {
  if (bytes.length < HEADER_LENGTH_BYTES) return null
  const length = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0)
  const end = HEADER_LENGTH_BYTES + length
  if (end > bytes.length) return null
  try {
    const header = schema.parse(JSON.parse(new TextDecoder().decode(bytes.subarray(HEADER_LENGTH_BYTES, end))))
    return { header, jpeg: bytes.subarray(end) }
  } catch {
    return null
  }
}

export function parseMessage(text: string): ServerMessage | null {
  try {
    return serverMessageSchema.parse(JSON.parse(text))
  } catch {
    return null
  }
}

function socketScheme(location: Pick<Location, "protocol">) {
  return location.protocol === "https:" ? "wss" : "ws"
}

/** Opens the viewer socket at `viewer`, speaking `protocol`, with a ticket the server hands out
 * there, and hands `message` what `read` reads. A message it cannot read, or a newer server's
 * hello, closes the socket. */
export async function openViewer<M extends { type: string }, C = ClientMessage>(
  send: Send,
  viewer: string,
  protocol: string,
  read: ViewerReader<M>,
  events: { message: (message: M) => void; closed: (code: number, reason: string) => void },
  location: Pick<Location, "protocol" | "host">,
  query = "",
): Promise<Viewer<C>> {
  const { ticket } = ticketReplySchema.parse(await (await send(`${viewer}/ticket`, { method: "POST" })).json())
  const socket = openSocket(`${socketScheme(location)}://${location.host}${viewer}/connect${query}`, [protocol, TICKET_PROTOCOL_PREFIX + ticket])
  socket.binaryType = "arraybuffer"
  const invalid = () => socket.close(INVALID_MESSAGE_CLOSE, `The server sent an invalid ${read.noun} message`)
  socket.addEventListener("message", event => {
    if (event.data instanceof ArrayBuffer) {
      if (!read.binary(new Uint8Array(event.data))) invalid()
      return
    }
    const message = read.text(String(event.data))
    if (!message) return invalid()
    if (read.newer(message)) return socket.close(NEWER_PROTOCOL_CLOSE, `The server speaks a newer ${read.noun} protocol; reload the page`)
    events.message(message)
  })
  socket.addEventListener("close", event => events.closed(event.code, event.reason))
  return {
    send: message => {
      if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message))
    },
    close: () => socket.close(),
  }
}

/** The built-in browser of one project, as the signed-in browser sees it. */
export function browserClient(
  project: string,
  send: Send,
  location: Pick<Location, "protocol" | "host"> = globalThis.location,
  node?: NodeId
) {
  const browser = `${nodePrefix(node)}/browser`
  const prefix = `${browser}/${encodeURIComponent(project)}/`
  const json = (method: string) => (path: string, body: unknown) => send(path, {
    method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })
  const post = json("POST")
  const profiles = `${browser}/profiles`
  const running = `${browser}/running`
  /** A link that saves ready capture `capture`, which the page's own download opens. */
  const captureLink = async (capture: string) =>
    captureTicketSchema.parse(await (await send(`${prefix}${CAPTURES_SEGMENT}${encodeURIComponent(capture)}/ticket`, { method: "POST" })).json()).url

  return {
    status: async () => statusSchema.parse(await (await send(`${prefix}status`)).json()),
    profiles: async () => profilesSchema.parse(await (await send(profiles)).json()),
    /** Every browser Caudra runs on the node, whatever project uses it. */
    running: async () => runningBrowserSchema.array().parse(await (await send(running)).json()),
    /** Stops the browser of profile `profile`, which closes every tab in it. */
    stopBrowser: async (profile: string) => { await send(`${running}/${encodeURIComponent(profile)}`, { method: "DELETE" }) },
    /** Makes named profile `name` in `space`, or in General. */
    createProfile: async (name: string, space?: SpaceId) => profileSchema.parse(await (await post(profiles, { name, space })).json()),
    /** Makes named profile `name` filter with `filterLists`, from its browser's next request on. */
    setFilterLists: async (name: string, filterLists: string[]) => profileSchema.parse(await (await json("PUT")(
      `${profiles}/${encodeURIComponent(name)}/filters`, { filterLists },
    )).json()),
    /** Makes named profile `name` load the unpacked extensions in `extensions`. Its running browser
     * starts again with its tabs reopened. */
    setExtensions: async (name: string, extensions: string[]) => profileSchema.parse(await (await json("PUT")(
      `${profiles}/${encodeURIComponent(name)}/extensions`, { extensions },
    )).json()),
    /** Makes the project use profile `name`, or its own for `null`. Its tabs in the one it used
     * close, and its viewers' sockets close so they connect again to the new one. */
    useProfile: async (name: string | null) =>
      statusSchema.parse(await (await json("PUT")(`${prefix}profile`, { profile: name })).json()),
    /** Counts the cookies the file or profile directory `from` on the server holds for each of
     * `domains`, with their subdomains, writing nothing. */
    previewCookies: async (from: string, domains: string[]) =>
      cookieReportSchema.parse(await (await post(`${prefix}cookies/preview`, { from, domains, declined: [] })).json()),
    /** Imports the cookies of `domains` from `from` into the profile the project uses, leaving out
     * those of the `declined` domains, subdomains of a domain taken among them. */
    importCookies: async (from: string, domains: string[], declined: string[]) =>
      cookieReportSchema.parse(await (await post(`${prefix}cookies`, { from, domains, declined })).json()),
    ports: async () => portSchema.array().parse(await (await send(`${browser}/ports`)).json()),
    /** The file of finished download `guid`, read through the device token. */
    readDownload: (guid: string, signal?: AbortSignal) => send(`${prefix}downloads/${encodeURIComponent(guid)}`, { signal }),
    /** A link that saves finished download `guid`, which the page's own download opens. */
    downloadLink: async (guid: string) =>
      downloadTicketSchema.parse(await (await send(`${prefix}downloads/${encodeURIComponent(guid)}/ticket`, { method: "POST" })).json()).url,
    /** The project's captures in every running browser, oldest first. */
    captures: async () => capturesSchema.parse(await (await send(`${prefix}captures`)).json()),
    captureLink,
    /** Chromium's trace viewer on ready trace capture `capture`, from the project's DevTools files.
     * It fetches the trace through the capture's ticketed link. */
    async traceViewer(capture: string) {
      const link = await captureLink(capture)
      return `${link.slice(0, link.lastIndexOf(CAPTURES_SEGMENT))}${TRACE_VIEWER}${encodeURIComponent(link)}`
    },
    /** Downloads Chrome for Testing. Call it only from the user's own action in the browser panel. */
    install: async (flavor: Flavor) =>
      installProgressSchema.parse(await (await post(`${browser}/install`, { flavor, consent: true })).json()),
    /** The DevTools frontend for `tab`, to load in an iframe sandboxed without `allow-same-origin`. */
    async devtools(tab: string) {
      const reply = devtoolsTicketReplySchema.parse(await (await post(`${prefix}devtools-ticket`, { tab })).json())
      return `${reply.frontend}?${socketScheme(location)}=${location.host}${reply.socket}`
    },
    async domFrame(capability: string) {
      return domFrameTicketReplySchema.parse(await (await post(`${prefix}dom/frame-ticket`, { capability })).json()).url
    },
    /** Connects a viewer to the browser that holds `tab`, else to the project's own. */
    connect(kind: ViewerKind, events: ViewerEvents, tab?: string): Promise<Viewer> {
      const read: ViewerReader<ServerMessage> = {
        noun: "browser",
        binary: bytes => {
          if (kind === "dom") {
            const region = decodeRegion(bytes)
            if (region) events.region?.(region)
            return !!region
          }
          const frame = decodeFrame(bytes)
          if (frame) events.frame(frame)
          return !!frame
        },
        text: parseMessage,
        newer: message => message.type === "hello" && (message.protocol !== STREAM_PROTOCOL_VERSION || message.frameFormat !== FRAME_FORMAT_VERSION),
      }
      const query = tab ? `?tab=${encodeURIComponent(tab)}` : ""
      return openViewer(send, `${prefix}viewer/${kind}`, VIEWER_PROTOCOL, read, events, location, query)
    },
  }
}
