import type { ServerAddress } from "@/acp/socket"
import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { type Adapt, adapt, type AdaptEvent, DEFAULT_MODE, type ModeSetting, startAdapt } from "@/terminal/adapt"
import { openRefusedSchema, openTargetSchema, type OpenRefused, type OpenTarget } from "@/terminal/open"
import { type Closed, type Flow, type FlowEffect, type FlowEvent, LOW_WATERMARK, type Mode, startFlow, step } from "@/terminal/flow"
import { InputQueue, type PendingInput } from "@/terminal/inputs"
import type { TerminalMetrics } from "@/terminal/metrics"
import { PING_SEEN_MS, PING_UNSEEN_MS, type Rtt, sampled } from "@/terminal/rtt"
import { LINK_END_TEXT, linkEnd } from "@/lib/link-end"
import { nodePrefix, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { openSocket } from "@/transport/socket"

export const TERMINAL_PROTOCOL = "caudra.terminal"
/** The first byte of each frame the server sends says what the rest is. */
export const CONTROL_TAG = 0x00
export const OUTPUT_TAG = 0x01
/** A sync frame's last part, or its only one. */
export const FRAME_TAG = 0x02
/** A part of a sync frame that more parts follow. */
export const FRAME_PART_TAG = 0x03
/** A frame part's tag, then the frame's number in 4 bytes and the output
 * offset it shows up to in 8, both big-endian. */
export const FRAME_HEADER_BYTES = 13
export const FRAME_NUMBER_AT = 1
export const FRAME_OFFSET_AT = 5
const MAX_OFFSET = BigInt(Number.MAX_SAFE_INTEGER)
/** What the page asks a socket to send: the output byte for byte, or frames
 * of the latest screen. */
export const RAW_MODE: Mode = "raw"
export const SYNC_MODE: Mode = "sync"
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

/** A point in a terminal's output that its screen acts on once it drew
 * everything before it. */
export type ScreenMark =
  /** The shell's output for input up to `seq` ends here. */
  | { kind: "echoed"; seq: number }
  /** The link's first replay ends here, and live output starts. */
  | { kind: "live" }
  /** Output no page received starts here: the screen answers its queries,
   * and fires no other side effect until the `live` mark. */
  | { kind: "answering" }

/** A mark at byte `at` of one write's output. */
export interface PlacedMark {
  at: number
  mark: ScreenMark
}

/** Where a terminal's output shows. */
export interface Screen {
  /** Draws `output` after what it was handed before, then calls `drawn`,
   * which may come later. */
  write: (output: Uint8Array, drawn: () => void) => void
  /** Acts on `mark` once it drew the output handed before it, then calls
   * `drawn`, which may come later. */
  mark?: (mark: ScreenMark, drawn: () => void) => void
  /** A program in the terminal asked this page to open a file. */
  open?: (target: OpenTarget) => void
  /** A file a program in the terminal asked for did not open. */
  refused?: (refused: OpenRefused) => void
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
  /** The link asks for `mode` from now on. It also says the mode it starts
   * in. */
  moded: (id: number, mode: Mode) => void
  /** Where the link records how fast the terminal answers, in builds that
   * measure it. */
  metrics?: TerminalMetrics
  /** The link was disposed. */
  released?: () => void
}

/** A control frame from the server. */
type Control =
  | { kind: "resumed"; cursor: number; truncated: boolean; unanswered: number }
  | { kind: "inputAck"; seq: number }
  | { kind: "echoAck"; seq: number }
  | { kind: "pong"; clock: number }
  | { kind: "open"; target: OpenTarget }
  | { kind: "openRefused"; refused: OpenRefused }

const decoder = new TextDecoder()
const encoder = new TextEncoder()

export function terminalSocketUrl(server: ServerAddress, id: number, node?: NodeId): string {
  const scheme = server.protocol === "https:" ? "wss:" : "ws:"
  return `${scheme}//${server.host}${nodePrefix(node)}/terminals/${id}/connect`
}

/** Opens a terminal's WebSocket; output and control frames arrive as binary frames. */
export function openTerminalSocket(url: string, ticket: string, events: SocketEvents): TerminalSocket {
  const socket = openSocket(url, [TERMINAL_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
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
 *
 * In sync mode a socket sends frames of the latest screen instead, and the
 * link acks each once the screen drew it. [`adapt`] picks the mode, and a
 * switch reconnects in the new one.
 */
export class TerminalLink {
  private flow: Flow
  private adaptive: Adapt
  private socket: TerminalSocket | null = null
  /** A socket opening over a better route, which takes over once it opened. */
  private superseding: TerminalSocket | null = null
  /** Counts connects, so only the latest opens a socket. */
  private attempts = 0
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
  /** The screen heard where the link's first replay ended. */
  private replayed = false
  private seen = true
  private seenAt: number
  private heardAt: number
  private roundTrip: Rtt | null = null
  private readonly id: number
  private readonly screen: Screen
  private readonly deps: LinkDeps

  constructor(id: number, screen: Screen, deps: LinkDeps, setting: ModeSetting = DEFAULT_MODE) {
    this.id = id
    this.screen = screen
    this.deps = deps
    this.adaptive = startAdapt(setting)
    this.flow = startFlow(this.adaptive.mode)
    this.seenAt = deps.now()
    this.heardAt = this.seenAt
    deps.moded(id, this.flow.mode)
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
    const seq = taken.at(-1)?.seq ?? null
    if (seq !== null) {
      this.deps.metrics?.typed(seq, this.deps.now())
    }
    return seq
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

  /** Sets when the terminal shows the latest screen rather than every
   * byte. */
  setMode(setting: ModeSetting) {
    this.retune({ kind: "setting", setting })
  }

  dispose() {
    this.disposed = true
    this.cancelRetry?.()
    this.socket?.close()
    this.forgetSocket()
    this.deps.released?.()
  }

  /**
   * Opens a socket anew over a route that just opened, while the open one
   * carries on, and moves to it once it opened, asking for output from where
   * the screen shows up to, so the screen loses and repeats nothing. One that
   * fails, or opens while the link reconnects or catches up, leaves the open
   * socket as it was.
   */
  async supersede() {
    if (!this.open || this.superseding !== null || this.disposed) {
      return
    }
    const attempt = this.attempts
    let ticket: string
    try {
      ticket = await this.deps.ticket(this.id)
    } catch {
      return
    }
    if (this.disposed || attempt !== this.attempts || !this.open || this.superseding !== null) {
      return
    }
    let next: TerminalSocket | null = null
    next = this.deps.openSocket(this.id, ticket, {
      opened: () => {
        if (next !== null && this.superseding === next) {
          this.takeOver(next)
        }
      },
      frame: (frame) => {
        if (this.socket === next) {
          this.frame(frame)
        }
      },
      closed: (code) => {
        if (this.superseding === next) {
          this.superseding = null
        } else if (this.socket === next) {
          this.forgetSocket()
          this.closed(closedBy(code))
        }
      },
    })
    this.superseding = next
  }

  private async connect() {
    const attempt = ++this.attempts
    let ticket: string
    try {
      ticket = await this.deps.ticket(this.id)
    } catch (error) {
      if (attempt === this.attempts) {
        this.dispatch({ kind: "closed", why: error instanceof TerminalGone ? "exited" : "dropped" })
      }
      return
    }
    if (this.disposed || attempt !== this.attempts) {
      return
    }
    this.dispatch({ kind: "opened" })
    const { cursor, mode } = this.flow
    let current: TerminalSocket | null = null
    current = this.deps.openSocket(this.id, ticket, {
      opened: () => {
        if (this.socket === current) {
          this.opened(cursor, mode)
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
          this.closed(closedBy(code))
        }
      },
    })
    this.socket = current
  }

  /** Says hello, asking for `mode` and for output from `cursor`, then
   * sends every input the server has not acknowledged. */
  private opened(cursor: number, mode: Mode) {
    this.open = true
    this.heardAt = this.deps.now()
    if (this.inputs.expire(this.heardAt)) {
      this.saidDropped()
    }
    this.socket?.send(controlFrame({ hello: { client: this.client, seq: this.inputs.first, cursor, mode } }))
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

  /** Moves to `next`, which opened in place of the open socket, while the
   * flow is live and holds nothing, as a socket that just connected finds
   * it. Otherwise it lets `next` go. */
  private takeOver(next: TerminalSocket) {
    this.superseding = null
    const { cursor, mode, socket, replay, held, parts } = this.flow
    if (!this.open || socket !== "open" || replay !== null || held !== null || parts !== null) {
      next.close()
      return
    }
    const previous = this.socket
    this.forgetSocket()
    previous?.close()
    this.socket = next
    this.dispatch({ kind: "opened" })
    this.opened(cursor, mode)
  }

  /** Forgets the open socket, and lets go of one opening to supersede it. */
  private forgetSocket() {
    this.socket = null
    this.open = false
    this.droppedSaid = false
    this.cancelPing?.()
    this.cancelPing = null
    const superseding = this.superseding
    this.superseding = null
    superseding?.close()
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
    this.deps.metrics?.received(frame[0], frame.length, this.heardAt)
    const body = frame.subarray(1)
    if (frame[0] === OUTPUT_TAG) {
      this.dispatch({ kind: "output", body })
    } else if (frame[0] === CONTROL_TAG) {
      this.control(controlOf(body))
    } else if (frame[0] === FRAME_TAG || frame[0] === FRAME_PART_TAG) {
      this.dispatch(screenFrameOf(frame))
    }
  }

  /** A socket that fell behind may switch the link to sync, which
   * reconnects it. */
  private closed(why: Closed) {
    if (why !== "behind" || !this.retune({ kind: "behind" })) {
      this.dispatch({ kind: "closed", why })
    }
  }

  /** Feeds the link's choice of mode, and switches the flow when it
   * changed, which it returns. */
  private retune(event: AdaptEvent): boolean {
    const before = this.adaptive.mode
    this.adaptive = adapt(this.adaptive, event)
    if (this.adaptive.mode === before) {
      return false
    }
    this.deps.moded(this.id, this.adaptive.mode)
    this.dispatch({ kind: "mode", mode: this.adaptive.mode })
    return true
  }

  private control(control: Control | null) {
    switch (control?.kind) {
      case undefined:
        this.dispatch({ kind: "invalid" })
        break
      case "resumed": {
        this.retryMs = RETRY_FIRST_MS
        const replaying = this.flow.replay !== null
        this.dispatch({ kind: "control", cursor: control.cursor, truncated: control.truncated, unanswered: control.unanswered })
        if (replaying) {
          this.wentLive()
        }
        break
      }
      case "inputAck":
        this.inputs.acked(control.seq)
        break
      case "echoAck": {
        const { seq } = control
        if (this.flow.replay === null && this.flow.held === null) {
          this.screen.mark?.({ kind: "echoed", seq }, () => this.deps.metrics?.echoed(seq, this.deps.now()))
        }
        break
      }
      case "pong":
        if (control.clock <= this.heardAt) {
          this.roundTrip = sampled(this.roundTrip, this.heardAt - control.clock)
          this.retune({ kind: "rtt", srtt: this.roundTrip.srtt, now: this.heardAt })
        }
        break
      case "open":
        this.screen.open?.(control.target)
        break
      case "openRefused":
        this.screen.refused?.(control.refused)
        break
    }
  }

  /** Steps the flow, and tells [`adapt`] when what the screen has not drawn
   * crossed the low watermark. */
  private dispatch(event: FlowEvent) {
    if (this.disposed) {
      return
    }
    const before = this.flow.undrawn
    const [flow, effects] = step(this.flow, event)
    this.flow = flow
    for (const effect of effects) {
      this.apply(effect)
    }
    if (before <= LOW_WATERMARK && flow.undrawn > LOW_WATERMARK) {
      this.retune({ kind: "backlog", now: this.deps.now() })
    }
  }

  private apply(effect: FlowEffect) {
    switch (effect.kind) {
      case "show": {
        const bytes = effect.output.length
        this.screen.write(effect.output, () => this.dispatch({ kind: "drawn", bytes }))
        break
      }
      case "frame": {
        this.retryMs = RETRY_FIRST_MS
        const { socket } = this
        const ack = controlFrame({ ack: effect.number })
        if (!this.replayed) {
          this.screen.mark?.({ kind: "answering" }, () => undefined)
        }
        this.screen.write(effect.body, () => {
          if (this.socket === socket) {
            socket?.send(ack)
          }
        })
        this.wentLive()
        break
      }
      case "reset":
        this.screen.write(SCREEN_RESET, () => undefined)
        break
      case "answering":
        this.screen.mark?.({ kind: "answering" }, () => undefined)
        break
      case "close": {
        const socket = this.socket
        this.forgetSocket()
        socket?.close()
        break
      }
      case "behind":
        this.retune({ kind: "behind" })
        break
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

  /** Marks where the output the server held before this link ends: after the
   * first raw socket's replay, or the first frame of a sync one. Later
   * sockets replay only what the screen never had. */
  private wentLive() {
    if (this.replayed || this.disposed) {
      return
    }
    this.replayed = true
    this.screen.mark?.({ kind: "live" }, () => undefined)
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
    const { cursor, truncated, unanswered = 0 } = parsed as { cursor: unknown; truncated?: unknown; unanswered?: unknown }
    return isCount(cursor) && typeof truncated === "boolean" && isCount(unanswered) ? { kind: "resumed", cursor, truncated, unanswered } : null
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
    case "open": {
      const target = openTargetSchema.safeParse(value)
      return target.success ? { kind, target: target.data } : null
    }
    case "openRefused": {
      const refused = openRefusedSchema.safeParse(value)
      return refused.success ? { kind, refused: refused.data } : null
    }
  }
  return null
}

/** A part of a sync frame, or `invalid` for one too short for its header or
 * with an offset past a safe integer. */
function screenFrameOf(frame: Uint8Array): FlowEvent {
  if (frame.length < FRAME_HEADER_BYTES) {
    return { kind: "invalid" }
  }
  const header = new DataView(frame.buffer, frame.byteOffset, FRAME_HEADER_BYTES)
  const at = header.getBigUint64(FRAME_OFFSET_AT)
  if (at > MAX_OFFSET) {
    return { kind: "invalid" }
  }
  return {
    kind: "frame",
    number: header.getUint32(FRAME_NUMBER_AT),
    at: Number(at),
    body: frame.subarray(FRAME_HEADER_BYTES),
    last: frame[0] === FRAME_TAG,
  }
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
