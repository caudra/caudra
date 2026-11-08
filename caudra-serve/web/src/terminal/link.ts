import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { type Closed, type FlowEffect, type FlowEvent, startFlow, step } from "@/terminal/flow"
import { LINK_END_TEXT, linkEnd } from "@/lib/link-end"
import { nodePrefix, type NodeId } from "@/lib/node"

export const TERMINAL_PROTOCOL = "caudra.terminal"
/** The first byte of each frame the server sends says what the rest is. */
export const CONTROL_TAG = 0x00
export const OUTPUT_TAG = 0x01
/** The terminal exited and the page has all of its output. */
export const EXITED_CLOSE = 4404
/** The page read too slowly and the ring dropped output it had not read. */
export const FELL_BEHIND_CLOSE = 4408
/** The largest input frame the server takes. */
export const MAX_INPUT_BYTES = 64 * 1024
export const RETRY_FIRST_MS = 250
export const RETRY_MAX_MS = 4000
/** Clears the screen in turn with the output before it: CAN abandons any
 * escape sequence or string that output left open, and RIS resets the
 * terminal, its parser included. */
export const SCREEN_RESET = new TextEncoder().encode("\x18\x1bc")

/** Where a terminal's output shows. */
export interface Screen {
  /** Draws `output` after what it was handed before, then calls `drawn`,
   * which may come later. */
  write: (output: Uint8Array, drawn: () => void) => void
}

export interface SocketEvents {
  frame: (frame: Uint8Array) => void
  closed: (code: number) => void
}

export interface TerminalSocket {
  send: (input: Uint8Array<ArrayBuffer>) => void
  close: () => void
}

/** Opens a terminal's socket with a ticket, asking for output from `cursor`. */
export type OpenTerminalSocket = (
  id: number,
  cursor: number,
  ticket: string,
  events: SocketEvents
) => TerminalSocket

export interface LinkDeps {
  ticket: (id: number) => Promise<string>
  openSocket: OpenTerminalSocket
  setTimeout: (run: () => void, ms: number) => () => void
  /** The server says the terminal exited, or no longer runs it. */
  ended: (id: number) => void
}

interface Resumed {
  cursor: number
  truncated: boolean
}

const decoder = new TextDecoder()

export function terminalSocketUrl(
  location: Pick<Location, "protocol" | "host">,
  id: number,
  cursor: number,
  node?: NodeId
): string {
  const scheme = location.protocol === "https:" ? "wss:" : "ws:"
  return `${scheme}//${location.host}${nodePrefix(node)}/terminals/${id}/connect?cursor=${cursor}`
}

/** Opens a terminal's WebSocket; output and the control frame arrive as binary frames. */
export function openTerminalSocket(url: string, ticket: string, events: SocketEvents): TerminalSocket {
  const socket = new WebSocket(url, [TERMINAL_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
  socket.binaryType = "arraybuffer"
  socket.addEventListener("message", (event) => {
    if (event.data instanceof ArrayBuffer) {
      events.frame(new Uint8Array(event.data))
    }
  })
  socket.addEventListener("close", (event) => events.closed(event.code))
  return {
    send: (input) => {
      if (socket.readyState === WebSocket.OPEN) {
        socket.send(input)
      }
    },
    close: () => socket.close(),
  }
}

/** `input` in frames the server takes. */
export function inputFrames(input: Uint8Array<ArrayBuffer>): Uint8Array<ArrayBuffer>[] {
  const frames: Uint8Array<ArrayBuffer>[] = []
  for (let at = 0; at < input.length; at += MAX_INPUT_BYTES) {
    frames.push(input.subarray(at, at + MAX_INPUT_BYTES))
  }
  return frames
}

/**
 * Streams one terminal to its screen across sockets. Each socket replays
 * from the offset the screen shows up to, which the server's control frame
 * confirms, so a socket that drops loses nothing the ring still holds. A
 * replay shows only once its control frame came, so one the server could
 * not start at the cursor clears the screen first. [`step`] bounds the
 * output the screen has not drawn, so a program that prints without end
 * cannot grow the page without bound.
 */
export class TerminalLink {
  private flow = startFlow()
  private socket: TerminalSocket | null = null
  private retryMs = RETRY_FIRST_MS
  private cancelRetry: (() => void) | null = null
  private disposed = false
  private readonly encoder = new TextEncoder()
  private readonly id: number
  private readonly screen: Screen
  private readonly deps: LinkDeps

  constructor(id: number, screen: Screen, deps: LinkDeps) {
    this.id = id
    this.screen = screen
    this.deps = deps
    void this.connect()
  }

  /** The offset of the output the screen shows up to. */
  get shown(): number {
    return this.flow.cursor
  }

  input(text: string | Uint8Array<ArrayBuffer>) {
    const bytes = typeof text === "string" ? this.encoder.encode(text) : text
    for (const frame of inputFrames(bytes)) {
      this.socket?.send(frame)
    }
  }

  dispose() {
    this.disposed = true
    this.cancelRetry?.()
    this.socket?.close()
    this.socket = null
  }

  private async connect() {
    let ticket: string
    try {
      ticket = await this.deps.ticket(this.id)
    } catch (error) {
      this.dispatch({ kind: "closed", why: error instanceof TerminalGone ? "exited" : "dropped" })
      return
    }
    if (this.disposed) {
      return
    }
    this.dispatch({ kind: "opened" })
    let current: TerminalSocket | null = null
    current = this.deps.openSocket(this.id, this.flow.cursor, ticket, {
      frame: (frame) => {
        if (this.socket === current) {
          this.frame(frame)
        }
      },
      closed: (code) => {
        if (this.socket === current) {
          this.socket = null
          this.dispatch({ kind: "closed", why: closedBy(code) })
        }
      },
    })
    this.socket = current
  }

  private frame(frame: Uint8Array) {
    const body = frame.subarray(1)
    if (frame[0] === OUTPUT_TAG) {
      this.dispatch({ kind: "output", body })
    } else if (frame[0] === CONTROL_TAG) {
      const resumed = resumedFrom(body)
      if (resumed === null) {
        this.dispatch({ kind: "invalid" })
        return
      }
      this.retryMs = RETRY_FIRST_MS
      this.dispatch({ kind: "control", cursor: resumed.cursor, truncated: resumed.truncated })
    }
  }

  private dispatch(event: FlowEvent) {
    if (this.disposed) {
      return
    }
    const [flow, effects] = step(this.flow, event)
    this.flow = flow
    for (const effect of effects) {
      this.apply(effect)
    }
  }

  private apply(effect: FlowEffect) {
    switch (effect.kind) {
      case "show": {
        const bytes = effect.output.length
        this.screen.write(effect.output, () => this.dispatch({ kind: "drawn", bytes }))
        break
      }
      case "reset":
        this.screen.write(SCREEN_RESET, () => undefined)
        break
      case "close": {
        const socket = this.socket
        this.socket = null
        socket?.close()
        break
      }
      case "connect":
        void this.connect()
        break
      case "backoff":
        this.retry()
        break
      case "ended":
        this.deps.ended(this.id)
        break
      case "stopped":
        this.screen.write(this.encoder.encode(`\r\n[${LINK_END_TEXT[effect.why]}]\r\n`), () => undefined)
        break
    }
  }

  private retry() {
    const delay = this.retryMs
    this.retryMs = Math.min(this.retryMs * 2, RETRY_MAX_MS)
    this.cancelRetry = this.deps.setTimeout(() => {
      this.cancelRetry = null
      this.dispatch({ kind: "waited" })
    }, delay)
  }
}

/** A control frame's cursor and whether the replay was cut short, or `null`
 * for a frame that is not one the server sends. */
function resumedFrom(body: Uint8Array): Resumed | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(decoder.decode(body))
  } catch {
    return null
  }
  if (typeof parsed !== "object" || parsed === null || !("cursor" in parsed) || !("truncated" in parsed)) {
    return null
  }
  const { cursor, truncated } = parsed
  if (typeof cursor !== "number" || !Number.isSafeInteger(cursor) || cursor < 0 || typeof truncated !== "boolean") {
    return null
  }
  return { cursor, truncated }
}

function closedBy(code: number): Closed {
  switch (code) {
    case EXITED_CLOSE:
      return "exited"
    case FELL_BEHIND_CLOSE:
      return "behind"
  }
  const end = linkEnd(code)
  return end ?? "dropped"
}

/** The server no longer runs the terminal a ticket was asked for. */
export class TerminalGone extends Error {}
