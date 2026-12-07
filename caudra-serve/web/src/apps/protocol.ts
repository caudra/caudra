/** The messages between an app's frame and the page that hosts it. The frame's
 * document posts `ready` to the page once, transferring one end of a
 * `MessageChannel`, and from then on both sides speak only over that port, so
 * nothing the page says reaches another document the frame navigates to. The
 * page checks the source window, opaque origin and shape of that one message
 * and the shape of every message on the port. */

export const APP_MESSAGE = "caudra-app"
export const APP_PROTOCOL = 1
/** The origin a sandboxed frame without `allow-same-origin` posts from. */
export const OPAQUE_ORIGIN = "null"
export const MAX_TOOL_NAME_CHARS = 64
export const MAX_ERROR_CHARS = 4000
/** The largest tool input the page sends on, as JSON. */
export const MAX_INPUT_BYTES = 256 * 1024

export type Theme = "light" | "dark"
export type CallError = { kind: string; message: string }

/** `ready`: the document started, and its port came with this message. `mounted`: the app's
 * component rendered, or an error report already told why it could not. */
export type FrameMessage =
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "ready" }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "mounted" }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "call"; id: number; tool: string; input: unknown }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "error"; message: string }

/** `changed`: the app's state changed under the same revision, so data the frame read may be stale. */
export type ParentMessage =
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "reply"; id: number; ok: true; value: unknown }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "reply"; id: number; ok: false; error: CallError }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "theme"; theme: Theme }
  | { type: typeof APP_MESSAGE; v: typeof APP_PROTOCOL; kind: "changed"; clock: number }

type Envelope = { type: unknown; v: unknown; kind: unknown }

const TOOL_NAME = /^[A-Za-z_$][\w$]*$/

function envelope(data: unknown): (Envelope & Record<string, unknown>) | null {
  if (typeof data !== "object" || data === null || Array.isArray(data)) return null
  const message = data as Envelope & Record<string, unknown>
  return message.type === APP_MESSAGE && message.v === APP_PROTOCOL ? message : null
}

function callId(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0
}

function text(value: unknown, limit: number): string | null {
  return typeof value === "string" ? value.slice(0, limit) : null
}

/** Whether `event` reached the page's window from the document in `frame`, whatever it says. */
export function fromFrame(event: Pick<MessageEvent, "source">, frame: Window | null): boolean {
  return frame !== null && event.source === frame
}

/** The port the frame's document handed over with `event`, when it is a valid `ready` from an
 * opaque origin, else null. */
export function handshake(event: Pick<MessageEvent, "data" | "origin" | "ports">): MessagePort | null {
  return event.origin === OPAQUE_ORIGIN && event.ports.length === 1 && envelope(event.data)?.kind === "ready" ? event.ports[0]! : null
}

/** What the frame said on its port, when `data` is a valid message, else null. */
export function frameMessage(data: unknown): FrameMessage | null {
  const message = envelope(data)
  switch (message?.kind) {
    case "mounted":
      return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "mounted" }
    case "call": {
      const { id, tool, input } = message
      if (!callId(id) || typeof tool !== "string" || tool.length > MAX_TOOL_NAME_CHARS || !TOOL_NAME.test(tool)) return null
      return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "call", id, tool, input: input ?? {} }
    }
    case "error": {
      const said = text(message.message, MAX_ERROR_CHARS)
      return said === null ? null : { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "error", message: said }
    }
    default:
      return null
  }
}

/** What the page said on the frame's port, when `data` is a valid message. */
export function parentMessage(data: unknown): ParentMessage | null {
  const message = envelope(data)
  switch (message?.kind) {
    case "reply": {
      const { id } = message
      if (!callId(id)) return null
      if (message.ok === true) return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "reply", id, ok: true, value: message.value }
      const error = message.error as Partial<CallError> | undefined
      const kind = text(error?.kind, MAX_TOOL_NAME_CHARS)
      const said = text(error?.message, MAX_ERROR_CHARS)
      return kind === null || said === null ? null : { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "reply", id, ok: false, error: { kind, message: said } }
    }
    case "theme":
      return message.theme === "light" || message.theme === "dark" ? { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "theme", theme: message.theme } : null
    case "changed":
      return typeof message.clock === "number" && Number.isFinite(message.clock) ? { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "changed", clock: message.clock } : null
    default:
      return null
  }
}

export function ready(): FrameMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "ready" }
}

export function mounted(): FrameMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "mounted" }
}

export function call(id: number, tool: string, input: unknown): FrameMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "call", id, tool, input }
}

export function failed(message: string): FrameMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "error", message: message.slice(0, MAX_ERROR_CHARS) }
}

export function reply(id: number, outcome: { ok: true; value: unknown } | { ok: false; error: CallError }): ParentMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "reply", id, ...outcome }
}

export function theme(theme: Theme): ParentMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "theme", theme }
}

export function changed(clock: number): ParentMessage {
  return { type: APP_MESSAGE, v: APP_PROTOCOL, kind: "changed", clock }
}
