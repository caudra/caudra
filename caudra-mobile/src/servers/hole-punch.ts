import type { Punched, QuicModule } from "../../modules/quic/protocol"
import type { SocketTransport } from "~/servers/quic-sockets"

export const DIRECT_PUNCH_PATH = "/api/direct/punch"
/** How long the app waits after a round that got no hole before it punches again, doubling after each one. */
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
}

export interface HolePunch {
  /**
   * Hears what the last socket to the server at `origin`, a `caudra connect` address the server takes QUIC past, opened
   * over. QUIC through the relay starts punching toward the server, unless a round runs or waits already, and again
   * after each round that got no hole. Once one got through, later sockets open there, and one that opens through the
   * relay again shows the hole closed, so the app punches anew after a wait.
   */
  heard: (origin: string, transport: SocketTransport | undefined) => void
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

/** Punches holes past the relay toward a server through the quic module `native`, where it can, waiting longer after each round that got none. */
export function createHolePunch({ native, signed, later }: HolePunchDeps): HolePunch {
  const puncher = canPunch(native) ? native : null
  let run = 0
  /** The origin a round runs or waits for. */
  let punching: string | null = null
  /** The origin a round got through to, whose later sockets open past the relay. */
  let through: string | null = null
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
    retryMs = PUNCH_RETRY_MS
    try {
      puncher.prefer(...hostAndPort(origin), [punched.address])
      through = origin
    } catch (error) {
      console.debug("Caudra could not open sockets through the hole it punched", error)
    }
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

  return {
    heard: (origin, transport) => {
      if (puncher === null) return
      if (transport === "punched") {
        through = origin
        return
      }
      if (transport !== "quic" || punching === origin) return
      if (through === origin) {
        through = null
        start(puncher, origin, retryMs)
      } else if (through === null) {
        start(puncher, origin, null)
      }
    },
    stop,
    forget,
  }
}
