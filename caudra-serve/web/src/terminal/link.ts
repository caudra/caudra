import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { type Closed, type FlowEffect, type FlowEvent, startFlow, step } from "@/terminal/flow"
import { InputQueue, type PendingInput } from "@/terminal/inputs"
import { PING_SEEN_MS, PING_UNSEEN_MS, type Rtt, sampled } from "@/terminal/rtt"
import { LINK_END_TEXT, linkEnd } from "@/lib/link-end"
import { nodePrefix, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"

export const TERMINAL_PROTOCOL = "caudra.terminal"
/** The first byte of each frame the server sends says what the rest is. */
export const CONTROL_TAG = 0x00
export const OUTPUT_TAG = 0x01
/** What the page asks a socket to send: the output byte for byte. */
export const RAW_MODE = "raw"
/** The terminal exited and the page has all of its output. */
export const EXITED_CLOSE = 4404
/** The page read too slowly and the ring dropped output it had not read. */
export const FELL_BEHIND_CLOSE = 4408
export const RETRY_FIRST_MS = 250
export const RETRY_MAX_MS = 4000
/** Clears the screen in turn with the output before it: CAN abandons any
 * escape sequence or string that output left open, and RIS resets the
 * terminal, its parser included. */
export const SCREEN_RESET = new TextEncoder().encode("\x18\x1bc")
/** How long a terminal that shows waits on a silent server before it says so. */
export const SILENCE_NOTICE_MS = 3000
export const INPUT_DROPPED_TEXT = "Dropped input typed while reconnecting"

/** Where a terminal's output shows. */
export interface Screen {
  /** Draws `output` after what it was handed before, then calls `drawn`,
   * which may come later. */
  write: (output: Uint8Array, drawn: () => void) => void
  /** It drew all the output the shell sent for input up to `seq`. */
  echoed?: (seq: number) => void
}

export interface SocketEvents {
  opened: () => void
  frame: (frame: Uint8Array) => void
  closed: (code: number) => void
}

export interface TerminalSocket {
  send: (input: Uint8Array<ArrayBuffer>) => void
  close: () => void
}

/** Opens a terminal's socket with a ticket. */
export type OpenTerminalSocket = (id: number, ticket: string, events: SocketEvents) => TerminalSocket

export interface LinkDeps {
  ticket: (id: number) => Promise<string>
  openSocket: OpenTerminalSocket
  setTimeout: (run: () => void, ms: number) => () => void
  /** A clock in milliseconds. */
  now: () => number
  /** The server says the terminal exited, or no longer runs it. */
  ended: (id: number) => void
}

/** A control frame from the server. */
type Control =
  | { kind: "resumed"; cursor: number; truncated: boolean }
  | { kind: "inputAck"; seq: number }
  | { kind: "echoAck"; seq: number }
  | { kind: "pong"; clock: number }

const decoder = new TextDecoder()
const encoder = new TextEncoder()
const NOTHING = new Uint8Array(0)

export function terminalSocketUrl(location: Pick<Location, "protocol" | "host">, id: number, node?: NodeId): string {
  const scheme = location.protocol === "https:" ? "wss:" : "ws:"
  return `${scheme}//${location.host}${nodePrefix(node)}/terminals/${id}/connect`
}

/** Opens a terminal's WebSocket; output and control frames arrive as binary frames. */
export function openTerminalSocket(url: string, ticket: string, events: SocketEvents): TerminalSocket {
  const socket = new WebSocket(url, [TERMINAL_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
  socket.binaryType = "arraybuffer"
  socket.addEventListener("open", () => events.opened())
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

/** What a terminal that shows says of a server silent for `ms`, if
 * anything. */
export function silenceNotice(ms: number | null): string | null {
  if (ms === null || ms < SILENCE_NOTICE_MS) {
    return null
  }
  return `Last heard from the server ${Math.floor(ms / 1000)} s ago`
}

function tagged(tag: number, body: Uint8Array): Uint8Array<ArrayBuffer> {
  const frame = new Uint8Array(body.length + 1)
  frame[0] = tag
  frame.set(body, 1)
  return frame
}

function controlFrame(control: object): Uint8Array<ArrayBuffer> {
  return tagged(CONTROL_TAG, encoder.encode(JSON.stringify(control)))
}

/**
 * Streams one terminal to its screen across sockets. Each socket's hello
 * asks for a replay from the offset the screen shows up to, which the
 * server's control frame confirms, so a socket that drops loses nothing the
 * ring still holds. A replay shows only once its control frame came, so one
 * the server could not start at the cursor clears the screen first. [`step`]
 * bounds the output the screen has not drawn, so a program that prints
 * without end cannot grow the page without bound.
 *
 * It numbers its input and keeps what the server has not acknowledged,
 * resending it on the next socket, which the server passes to the shell
 * once. Input typed without a socket waits for one. It pings to measure the
 * round trip and to tell a quiet server from a gone one.
 */
export class TerminalLink {
  private flow = startFlow()
  private socket: TerminalSocket | null = null
  /** The socket opened and said hello. */
  private open = false
  private retryMs = RETRY_FIRST_MS
  private cancelRetry: (() => void) | null = null
  private cancelPing: (() => void) | null = null
  private disposed = false
  private readonly inputs = new InputQueue()
  private readonly client = randomId()
  /** Input dropped since the last socket went, which the screen said. */
  private droppedSaid = false
  private seen = true
  private seenAt: number
  private heardAt: number
  private roundTrip: Rtt | null = null
  private readonly id: number
  private readonly screen: Screen
  private readonly deps: LinkDeps

  constructor(id: number, screen: Screen, deps: LinkDeps) {
    this.id = id
    this.screen = screen
    this.deps = deps
    this.seenAt = deps.now()
    this.heardAt = this.seenAt
    void this.connect()
  }

  /** The offset of the output the screen shows up to. */
  get shown(): number {
    return this.flow.cursor
  }

  /** The round trip to the server, once a pong measured it. */
  get rtt(): Rtt | null {
    return this.roundTrip
  }

  /** How long the server said nothing to the terminal while it showed, or
   * `null` once the terminal ended. */
  get silence(): number | null {
    if (this.flow.socket === "ended" || this.flow.socket === "stopped") {
      return null
    }
    return this.deps.now() - Math.max(this.heardAt, this.seenAt)
  }

  /** Sends `text` to the shell, or keeps it until a socket opens, and
   * returns the number of its last input, or `null` once it was dropped. */
  input(text: string | Uint8Array<ArrayBuffer>): number | null {
    const bytes = typeof text === "string" ? encoder.encode(text) : text
    const taken = this.inputs.take(bytes, this.deps.now(), this.open)
    if (taken === null) {
      this.saidDropped()
      return null
    }
    if (this.open) {
      this.sendInputs(taken)
    }
    return taken.at(-1)?.seq ?? null
  }

  /** Whether the person can see the terminal. While they can, the link
   * pings more often and counts silence. */
  show(seen: boolean) {
    if (seen === this.seen) {
      return
    }
    this.seen = seen
    this.seenAt = this.deps.now()
    if (this.open) {
      this.ping()
    }
  }

  dispose() {
    this.disposed = true
    this.cancelRetry?.()
    this.socket?.close()
    this.forgetSocket()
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
    const cursor = this.flow.cursor
    let current: TerminalSocket | null = null
    current = this.deps.openSocket(this.id, ticket, {
      opened: () => {
        if (this.socket === current) {
          this.opened(cursor)
        }
      },
      frame: (frame) => {
        if (this.socket === current) {
          this.frame(frame)
        }
      },
      closed: (code) => {
        if (this.socket === current) {
          this.forgetSocket()
          this.dispatch({ kind: "closed", why: closedBy(code) })
        }
      },
    })
    this.socket = current
  }

  /** Says hello, asking for output from `cursor`, then sends every input
   * the server has not acknowledged. */
  private opened(cursor: number) {
    this.open = true
    this.heardAt = this.deps.now()
    if (this.inputs.expire(this.heardAt)) {
      this.saidDropped()
    }
    this.socket?.send(controlFrame({ hello: { client: this.client, seq: this.inputs.first, cursor, mode: RAW_MODE } }))
    this.sendInputs(this.inputs.pending)
    this.inputs.sentAll()
    this.ping()
  }

  private sendInputs(inputs: readonly PendingInput[]) {
    for (const input of inputs) {
      this.socket?.send(tagged(OUTPUT_TAG, input.body))
    }
  }

  private ping() {
    this.cancelPing?.()
    this.socket?.send(controlFrame({ ping: this.deps.now() }))
    this.cancelPing = this.deps.setTimeout(() => this.ping(), this.seen ? PING_SEEN_MS : PING_UNSEEN_MS)
  }

  private forgetSocket() {
    this.socket = null
    this.open = false
    this.droppedSaid = false
    this.cancelPing?.()
    this.cancelPing = null
  }

  /** Says once per lost socket that input was dropped. */
  private saidDropped() {
    if (!this.droppedSaid) {
      this.droppedSaid = true
      this.screen.write(encoder.encode(`\r\n[${INPUT_DROPPED_TEXT}]\r\n`), () => undefined)
    }
  }

  private frame(frame: Uint8Array) {
    this.heardAt = this.deps.now()
    const body = frame.subarray(1)
    if (frame[0] === OUTPUT_TAG) {
      this.dispatch({ kind: "output", body })
    } else if (frame[0] === CONTROL_TAG) {
      this.control(controlOf(body))
    }
  }

  private control(control: Control | null) {
    switch (control?.kind) {
      case undefined:
        this.dispatch({ kind: "invalid" })
        break
      case "resumed":
        this.retryMs = RETRY_FIRST_MS
        this.dispatch({ kind: "control", cursor: control.cursor, truncated: control.truncated })
        break
      case "inputAck":
        this.inputs.acked(control.seq)
        break
      case "echoAck": {
        const { seq } = control
        if (this.flow.replay === null && this.flow.held === null) {
          this.screen.write(NOTHING, () => this.screen.echoed?.(seq))
        }
        break
      }
      case "pong":
        if (control.clock <= this.heardAt) {
          this.roundTrip = sampled(this.roundTrip, this.heardAt - control.clock)
        }
        break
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
        this.forgetSocket()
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
        this.screen.write(encoder.encode(`\r\n[${LINK_END_TEXT[effect.why]}]\r\n`), () => undefined)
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

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
}

/** A control frame, or `null` for a frame that is not one the server sends:
 * where live output starts and whether the replay was cut short, or one
 * notice. */
function controlOf(body: Uint8Array): Control | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(decoder.decode(body))
  } catch {
    return null
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return null
  }
  if ("cursor" in parsed) {
    const { cursor, truncated } = parsed as { cursor: unknown; truncated?: unknown }
    return isCount(cursor) && typeof truncated === "boolean" ? { kind: "resumed", cursor, truncated } : null
  }
  const [notice, ...rest] = Object.entries(parsed)
  if (notice === undefined || rest.length > 0) {
    return null
  }
  const [kind, value] = notice
  switch (kind) {
    case "inputAck":
    case "echoAck":
      return isCount(value) ? { kind, seq: value } : null
    case "pong":
      return typeof value === "number" && Number.isFinite(value) ? { kind, clock: value } : null
  }
  return null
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
