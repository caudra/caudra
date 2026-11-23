import type { EventSubscription } from "expo-modules-core"

/** The code `open` throws with when sockets over HTTP/3 cannot start in this process. */
export const UNAVAILABLE = "ERR_QUIC_UNAVAILABLE"
/** The code a call throws with when the socket refuses what it was given, as a WebSocket's does. */
export const REFUSED = "ERR_QUIC_REFUSED"
/** The code a send throws with when the socket already holds all it may of what it has not sent. The socket carries on. */
export const BACKLOGGED = "ERR_QUIC_BACKLOGGED"

/** Why an opening never went out, so a platform WebSocket may carry the socket. */
export type Unreached = "name" | "certificate" | "connection" | "noExtendedConnect" | "timedOut"

/** What one socket tells, in order: `opened`, `unanswered` or `closed` first, and at most one `closed`, never after `unanswered`. */
export type QuicEvent = { id: number } & (
  | { type: "opened"; protocol: string; direct?: boolean }
  | { type: "unanswered"; unreached: Unreached; reason: string }
  | { type: "text"; text: string }
  | { type: "binary"; data: ArrayBuffer | ArrayBufferView }
  | { type: "closed"; code: number; reason: string; clean: boolean }
)

/** How a punch round ended: a punch of the server's came from `address`, none came, or the round never ran. */
export type Punched = { type: "through"; address: string } | { type: "missed" } | { type: "failed"; reason: string }

/** WebSockets over HTTP/3, each named by the id the app gave it. */
export interface QuicModule {
  /** Opens socket `id` to the `wss:` URL `url`, offering `protocols`. */
  open(id: number, url: string, protocols: string[]): void
  sendText(id: number, text: string): void
  sendBinary(id: number, data: Uint8Array): void
  close(id: number, code: number | null, reason: string): void
  /** Frees socket `id` once it told its last event, or drops it before that, which ends its connection without another event. */
  release(id: number): void
  /**
   * Asks the server at the `https:` URL `url` for a punch round over the connection the sockets to its host share, with
   * `headers`, and punches toward the candidates it offers. Absent where the platform cannot punch.
   */
  punch?(url: string, headers: Record<string, string>): Promise<Punched>
  /** Opens later sockets to `host` at `port` at `candidates` first, past the relay, until the network changes. None opens them through the relay again. */
  prefer?(host: string, port: number, candidates: string[]): void
  /**
   * Opens later sockets to `host` at `port` only at `candidates`, addresses on the phone's tailnet or local network,
   * until the network changes. An opening that fails there is `unanswered`, never sent through the relay. None unpins
   * them, and leaves a hole a punch opened. Absent where the platform has no such call.
   */
  pin?(host: string, port: number, candidates: string[]): void
  addListener(event: "onSocketEvent", listener: (event: QuicEvent) => void): EventSubscription
  /** The phone's network changed, and the sockets moved to it. */
  addListener(event: "onNetworkChanged", listener: () => void): EventSubscription
}
