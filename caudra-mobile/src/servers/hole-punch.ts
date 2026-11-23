import type { Punched, QuicModule } from "../../modules/quic/protocol"
import type { SocketTransport } from "~/servers/quic-sockets"

export const DIRECT_PUNCH_PATH = "/api/direct/punch"
/**
 * How long the app waits after a round that got no hole, or whose hole carried no socket, before it punches again,
 * doubling after each one.
 */
export const PUNCH_RETRY_MS = 15_000
/** The longest wait between two rounds. */
export const PUNCH_MAX_MS = 600_000
const HTTPS_PORT = 443

type Puncher = Required<Pick<QuicModule, "punch" | "prefer">>

export interface HolePunchDeps {
  native: Pick<QuicModule, "punch" | "prefer"> | null
  /** The headers that sign a request to `origin`, or null while that origin may not have the token. */
  signed: (origin: string) => Record<string, string> | null
  later: (run: () => void, ms: number) => () => void
  /** How many sockets began opening so far, which numbers the next one. */
  begun: () => number
  /** A round got through to the server at `origin`, and a connection through the hole is open for its sockets to move to. */
  punched: (origin: string) => void
}

export interface HolePunch {
  /**
   * Hears what the last socket to the server at `origin`, a `caudra connect` address the server takes QUIC past, opened
   * over, as the app last knew it. QUIC through the relay starts punching toward the server, unless a round runs or
   * waits already, or one got through, and again after each round that got no hole. That socket may have opened before
   * the hole, so it never shows the hole closed.
   */
  heard: (origin: string, transport: SocketTransport | undefined) => void
  /**
   * Hears that socket number `socket` to the server at `origin`, counted as `begun` counts, just opened over
   * `transport`. Once a round got through, sockets that begin later open through the hole, and one of them that opens
   * through the relay shows the hole closed, so the app punches anew after a wait, which doubles as after a round that
   * got no hole when no socket opened through the hole first. A socket that began before may have taken the relay
   * first, so it shows nothing. One that opens through the hole calls off a round that runs or waits.
   */
  opened: (origin: string, transport: SocketTransport, socket: number) => void
  /** Stops punching, and forgets any round in flight. Later sockets keep the hole a round got through. */
  stop: () => void
  /** Stops, and opens later sockets through the relay again, as the holes punched on the network the phone left lead nowhere. */
  forget: () => void
}

/** Whether the platform's quic module punches holes: iOS has no such calls. */
function canPunch(native: HolePunchDeps["native"]): native is Puncher {
  return native?.punch !== undefined && native.prefer !== undefined
}

function hostAndPort(origin: string): [string, number] {
  const url = new URL(origin)
  return [url.hostname, url.port === "" ? HTTPS_PORT : Number(url.port)]
}

/**
 * Punches holes past the relay toward a server through the quic module `native`, where it can, waiting longer after
 * each round that got none. A round that got through leaves a connection open through the hole, which later sockets
 * share, and `punched` moves the open ones there.
 */
export function createHolePunch({ native, signed, later, begun, punched: movable }: HolePunchDeps): HolePunch {
  const puncher = canPunch(native) ? native : null
  let run = 0
  /** The origin a round runs or waits for. */
  let punching: string | null = null
  /** The origin a round got through to, whose later sockets open past the relay. */
  let through: string | null = null
  /** The number of the first socket that began after the hole opened. */
  let throughFrom = 0
  /** Whether a socket opened through the hole since the round got through. */
  let carried = false
  let cancel: (() => void) | null = null
  let retryMs = PUNCH_RETRY_MS

  function stop() {
    run += 1
    cancel?.()
    cancel = null
    punching = null
  }

  function wait(puncher: Puncher, origin: string, ms: number) {
    const current = run
    cancel = later(() => void punchNow(puncher, current, origin), ms)
  }

  async function punchNow(puncher: Puncher, current: number, origin: string) {
    cancel = null
    const headers = signed(origin)
    if (headers === null) {
      if (current === run) punching = null
      return
    }
    const punched = await puncher
      .punch(new URL(DIRECT_PUNCH_PATH, origin).href, headers)
      .catch((error: unknown): Punched => ({ type: "failed", reason: String(error) }))
    if (current !== run) return
    if (punched.type !== "through") {
      console.info("Caudra punched no hole to its server", origin, punched)
      wait(puncher, origin, retryMs)
      retryMs = Math.min(retryMs * 2, PUNCH_MAX_MS)
      return
    }
    console.info("Caudra punched a hole to its server", origin, punched.address)
    punching = null
    through = origin
    throughFrom = begun()
    carried = false
    movable(origin)
  }

  function start(puncher: Puncher, origin: string, ms: number | null) {
    stop()
    punching = origin
    if (ms === null) void punchNow(puncher, run, origin)
    else wait(puncher, origin, ms)
  }

  function forget() {
    stop()
    retryMs = PUNCH_RETRY_MS
    if (puncher === null || through === null) return
    const [host, port] = hostAndPort(through)
    through = null
    try {
      puncher.prefer(host, port, [])
    } catch (error) {
      console.debug("Caudra could not open sockets through the relay again", error)
    }
  }

  /**
   * Hears a socket to `origin` over `transport`. One through the relay that `opened` after the hole did shows the hole
   * closed once sockets went through it, or else that it carries none, so the wait before the next round doubles as
   * after a round that got no hole.
   */
  function hear(origin: string, transport: SocketTransport | undefined, opened: boolean) {
    if (puncher === null) return
    if (transport === "punched") {
      if (punching === origin) stop()
      through = origin
      carried = true
      retryMs = PUNCH_RETRY_MS
      return
    }
    if (transport !== "quic" || punching === origin) return
    if (through === null) {
      start(puncher, origin, null)
    } else if (through === origin && opened) {
      through = null
      start(puncher, origin, retryMs)
      if (!carried) retryMs = Math.min(retryMs * 2, PUNCH_MAX_MS)
    }
  }

  return {
    heard: (origin, transport) => hear(origin, transport, false),
    opened: (origin, transport, socket) => hear(origin, transport, socket >= throughFrom),
    stop,
    forget,
  }
}
