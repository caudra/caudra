import type { Send } from "@/lib/api"
import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import {
  FRAME_FORMAT_VERSION, STREAM_PROTOCOL_VERSION, capturesSchema, captureTicketSchema, cookieReportSchema, devtoolsTicketReplySchema, domFrameTicketReplySchema,
  downloadTicketSchema, frameHeaderSchema, installProgressSchema, portSchema, profileSchema, profilesSchema, regionHeaderSchema, serverMessageSchema,
  statusSchema, ticketReplySchema, type ClientMessage, type Flavor, type FrameHeader,
  type RegionHeader, type ServerMessage, type ViewerKind,
} from "@/browser/schema"
import { nodePrefix, type NodeId } from "@/lib/node"
import { INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE, openSocket } from "@/transport/socket"

export const VIEWER_PROTOCOL = "caudra.browser"
const HEADER_LENGTH_BYTES = 4
const BAD_MESSAGE = "The server sent an invalid browser message"
const NEWER_SERVER = "The server speaks a newer browser protocol; reload the page"
/** Chromium's own trace viewer among the DevTools files, and the query that names the trace it loads. */
const TRACE_VIEWER = "devtools-ui/trace_app.html?traceURL="
const CAPTURES_SEGMENT = "captures/"

export type Frame = { header: FrameHeader; jpeg: Uint8Array }
export type Region = { header: RegionHeader; jpeg: Uint8Array }

export type ViewerEvents = {
  message: (message: ServerMessage) => void
  frame: (frame: Frame) => void
  region?: (region: Region) => void
  closed: (code: number, reason: string) => void
}

export type Viewer = {
  send: (message: ClientMessage) => void
  close: () => void
}

/** A binary viewer frame: a big-endian header length, the JSON header, then the JPEG. */
export function decodeFrame(bytes: Uint8Array): Frame | null {
  return decodeImage(bytes, frameHeaderSchema)
}

export function decodeRegion(bytes: Uint8Array): Region | null {
  return decodeImage(bytes, regionHeaderSchema)
}

function decodeImage<T>(bytes: Uint8Array, schema: { parse: (value: unknown) => T }): { header: T; jpeg: Uint8Array } | null {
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
  /** A link that saves ready capture `capture`, which the page's own download opens. */
  const captureLink = async (capture: string) =>
    captureTicketSchema.parse(await (await send(`${prefix}${CAPTURES_SEGMENT}${encodeURIComponent(capture)}/ticket`, { method: "POST" })).json()).url

  return {
    status: async () => statusSchema.parse(await (await send(`${prefix}status`)).json()),
    profiles: async () => profilesSchema.parse(await (await send(profiles)).json()),
    createProfile: async (name: string) => profileSchema.parse(await (await post(profiles, { name })).json()),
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
    async connect(kind: ViewerKind, events: ViewerEvents, tab?: string): Promise<Viewer> {
      const viewer = `${prefix}viewer/${kind}`
      const { ticket } = ticketReplySchema.parse(await (await send(`${viewer}/ticket`, { method: "POST" })).json())
      const query = tab ? `?tab=${encodeURIComponent(tab)}` : ""
      const url = `${socketScheme(location)}://${location.host}${viewer}/connect${query}`
      const socket = openSocket(url, [VIEWER_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
      socket.binaryType = "arraybuffer"
      socket.addEventListener("message", event => {
        if (event.data instanceof ArrayBuffer) {
          if (kind === "dom") {
            const region = decodeRegion(new Uint8Array(event.data))
            if (region) events.region?.(region)
            else socket.close(INVALID_MESSAGE_CLOSE, BAD_MESSAGE)
            return
          }
          const frame = decodeFrame(new Uint8Array(event.data))
          if (frame) events.frame(frame)
          else socket.close(INVALID_MESSAGE_CLOSE, BAD_MESSAGE)
          return
        }
        const message = parseMessage(String(event.data))
        if (!message) return socket.close(INVALID_MESSAGE_CLOSE, BAD_MESSAGE)
        if (message.type === "hello" && (message.protocol !== STREAM_PROTOCOL_VERSION || message.frameFormat !== FRAME_FORMAT_VERSION)) {
          return socket.close(NEWER_PROTOCOL_CLOSE, NEWER_SERVER)
        }
        events.message(message)
      })
      socket.addEventListener("close", event => events.closed(event.code, event.reason))
      return {
        send: message => {
          if (socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message))
        },
        close: () => socket.close(),
      }
    },
  }
}
