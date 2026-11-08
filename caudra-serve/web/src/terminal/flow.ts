import type { LinkEnd } from "@/lib/link-end"

/** Asks the server for all the output it still holds. */
export const REPLAY_ALL = 0
/** Undrawn output past which a link holds one more frame, and the next
 * closes its socket. */
export const HIGH_WATERMARK = 2 * 1024 * 1024
/** Undrawn output a link with a held frame, or without a socket, waits to
 * draw down to before it shows the frame or connects. */
export const LOW_WATERMARK = 512 * 1024
/** The output the server's ring keeps for a replay. */
export const RING_BYTES = 2 * 1024 * 1024
/** The most output one frame from the server carries. */
export const OUTPUT_FRAME_BYTES = 64 * 1024
/** A replay past the ring and one more frame is not one the server sends. */
export const MAX_REPLAY_BYTES = RING_BYTES + OUTPUT_FRAME_BYTES

/** What a link's socket is doing. */
export type Socket =
  /** Open, or opening. */
  | "open"
  /** Gone; it connects once the screen drew down to [`LOW_WATERMARK`]. */
  | "drain"
  /** Gone; it waits for its backoff, then as for `drain`. */
  | "backoff"
  /** The terminal exited, or the server no longer runs it. */
  | "ended"
  /** Its node's link refuses it until the person acts. */
  | "stopped"

/** Why a socket went: as the terminal's server said, or as the node's link
 * ended when no retry mends it. */
export type Closed = "exited" | "behind" | "dropped" | LinkEnd

/** How far a terminal's output got on its way to the screen. */
export interface Flow {
  /** The offset of the output handed to the screen. */
  cursor: number
  /** Output handed to the screen, or replayed to it, and not drawn yet. */
  undrawn: number
  /** A replay's output, until its control frame says where live output
   * starts. */
  replay: Uint8Array[] | null
  /** The one frame that came past the high watermark. */
  held: Uint8Array | null
  socket: Socket
}

export type FlowEvent =
  | { kind: "opened" }
  | { kind: "output"; body: Uint8Array }
  | { kind: "control"; cursor: number; truncated: boolean }
  | { kind: "drawn"; bytes: number }
  | { kind: "closed"; why: Closed }
  /** The socket sent what the server never sends. */
  | { kind: "invalid" }
  | { kind: "waited" }

export type FlowEffect =
  | { kind: "show"; output: Uint8Array }
  | { kind: "reset" }
  /** Stop reading the socket; the ring keeps the output for the reconnect. */
  | { kind: "close" }
  | { kind: "connect" }
  | { kind: "backoff" }
  | { kind: "ended" }
  | { kind: "stopped"; why: LinkEnd }

export function startFlow(): Flow {
  return { cursor: REPLAY_ALL, undrawn: 0, replay: null, held: null, socket: "open" }
}

/**
 * The next flow and what to do. Live output shows while what the screen has
 * not drawn is within [`HIGH_WATERMARK`]. Past it one more frame is held, and
 * anything after a held frame closes the socket, so nothing overtakes it.
 * The held frame shows, and a socket that went reconnects, only once the
 * screen drew down to [`LOW_WATERMARK`], whatever closed it. A replay counts
 * toward what is undrawn from the moment it arrives.
 */
export function step(flow: Flow, event: FlowEvent): [Flow, FlowEffect[]] {
  switch (event.kind) {
    case "opened":
      return [{ ...flow, replay: [] }, []]
    case "output":
      return output(flow, event.body)
    case "control":
      return control(flow, event.cursor, event.truncated)
    case "drawn":
      return drained({ ...flow, undrawn: flow.undrawn - event.bytes }, [])
    case "closed":
      return closed(flow, event.why)
    case "invalid":
      return refused(flow)
    case "waited":
      return drained({ ...flow, socket: flow.socket === "backoff" ? "drain" : flow.socket }, [])
  }
}

function output(flow: Flow, body: Uint8Array): [Flow, FlowEffect[]] {
  const undrawn = flow.undrawn + body.length
  if (flow.replay !== null) {
    const replay = [...flow.replay, body]
    if (bytesOf(replay) > MAX_REPLAY_BYTES) {
      return refused(flow)
    }
    return [{ ...flow, undrawn, replay }, []]
  }
  if (flow.held === null && flow.undrawn <= HIGH_WATERMARK) {
    return [{ ...flow, undrawn, cursor: flow.cursor + body.length }, [{ kind: "show", output: body }]]
  }
  if (flow.held === null) {
    return [{ ...flow, held: body }, []]
  }
  return drained({ ...flow, held: null, socket: "drain" }, [{ kind: "close" }])
}

function control(flow: Flow, cursor: number, truncated: boolean): [Flow, FlowEffect[]] {
  if (flow.replay === null) {
    return [flow, []]
  }
  const effects: FlowEffect[] = truncated ? [{ kind: "reset" }] : []
  for (const output of flow.replay) {
    effects.push({ kind: "show", output })
  }
  return [{ ...flow, replay: null, cursor }, effects]
}

/** A socket that fell behind before its control frame came failed to
 * reconnect, so it backs off like one that dropped. */
function closed(flow: Flow, why: Closed): [Flow, FlowEffect[]] {
  const gone = { ...flow, replay: null, undrawn: flow.undrawn - bytesOf(flow.replay ?? []) }
  switch (why) {
    case "exited":
      return [{ ...gone, socket: "ended" }, [{ kind: "ended" }]]
    case "behind":
      if (flow.replay === null) {
        return drained({ ...gone, held: null, socket: "drain" }, [])
      }
      return [{ ...gone, held: null, socket: "backoff" }, [{ kind: "backoff" }]]
    case "dropped":
      return [{ ...gone, held: null, socket: "backoff" }, [{ kind: "backoff" }]]
    case "refused":
    case "version":
      return [{ ...gone, held: null, socket: "stopped" }, [{ kind: "stopped", why }]]
  }
}

/** Closes a socket that broke the protocol, which then backs off. */
function refused(flow: Flow): [Flow, FlowEffect[]] {
  const [next, effects] = closed(flow, "dropped")
  return [next, [{ kind: "close" }, ...effects]]
}

function bytesOf(outputs: Uint8Array[]): number {
  return outputs.reduce((sum, output) => sum + output.length, 0)
}

/** Shows the held frame, then connects a socket that waits to, once the
 * screen drew down to the low watermark. */
function drained(flow: Flow, effects: FlowEffect[]): [Flow, FlowEffect[]] {
  let next = flow
  if (next.held !== null && next.undrawn <= LOW_WATERMARK) {
    const held = next.held
    next = { ...next, held: null, cursor: next.cursor + held.length, undrawn: next.undrawn + held.length }
    effects.push({ kind: "show", output: held })
  }
  if (next.socket === "drain" && next.undrawn <= LOW_WATERMARK) {
    next = { ...next, socket: "open" }
    effects.push({ kind: "connect" })
  }
  return [next, effects]
}
