import { errorMessage } from "@/lib/error-message"
import type { Viewer, ViewerEvents } from "./client"
import type { ClientMessage } from "@/browser/schema"
import { INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE } from "@/transport/socket"

const INITIAL_RETRY_MS = 500
const MAX_RETRY_MS = 15_000
const STABLE_CONNECTION_MS = 10_000
const CONNECT_TIMEOUT_MS = 20_000
/** Closes no retry mends: the server's for a protocol or policy breach, and
 * the page's own for a message or protocol it cannot read. */
const FATAL_CLOSES: ReadonlySet<number> = new Set([1002, 1007, 1008, INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE])
export type ConnectionState = "connecting" | "live" | "reconnecting" | "failed"
type Timer = ReturnType<typeof setTimeout>
type Clock = {
  set: (run: () => void, delay: number) => Timer
  clear: (timer: Timer) => void
}

export function retryDelay(attempt: number) {
  return Math.min(MAX_RETRY_MS, INITIAL_RETRY_MS * 2 ** Math.min(attempt, 10))
}

export function connectViewer(
  connect: (events: ViewerEvents) => Promise<Viewer>,
  events: Omit<ViewerEvents, "closed"> & {
    state: (state: ConnectionState, reason?: string) => void
  },
  clock: Clock = {
    set: (run, delay) => setTimeout(run, delay),
    clear: (timer) => clearTimeout(timer)
  }
) {
  let viewer: Viewer | undefined
  let stopped = false
  let generation = 0
  let attempt = 0
  let ready = false
  let timer: Timer | undefined
  let stable: Timer | undefined
  const clear = () => {
    if (timer !== undefined) clock.clear(timer)
    if (stable !== undefined) clock.clear(stable)
  }
  function start() {
    const current = ++generation
    ready = false
    events.state(attempt ? "reconnecting" : "connecting")
    /** Why the server could not serve this connection, such as a browser that did not start. */
    let refusal: string | undefined
    const closed = (code: number, reason: string) => {
      if (stopped || current !== generation) return
      generation++
      clear()
      ready = false
      viewer?.close()
      viewer = undefined
      const fatal = FATAL_CLOSES.has(code)
      events.state(fatal ? "failed" : "reconnecting", reason || refusal || "Browser connection interrupted")
      if (!fatal) timer = clock.set(start, retryDelay(attempt++))
    }
    timer = clock.set(() => closed(1006, "Browser connection timed out"), CONNECT_TIMEOUT_MS)
    void connect({
      message: (message) => {
        if (stopped || current !== generation) return
        if (message.type === "hello") {
          clear()
          ready = true
          stable = clock.set(() => {
            attempt = 0
          }, STABLE_CONNECTION_MS)
          events.state("live")
        } else if (message.type === "error" && !ready) refusal = message.message
        events.message(message)
      },
      frame: (frame) => {
        if (!stopped && current === generation) events.frame(frame)
      },
      region: (region) => {
        if (!stopped && current === generation) events.region?.(region)
      },
      closed
    }).then(
      (socket) => {
        if (stopped || current !== generation) socket.close()
        else viewer = socket
      },
      (error) => closed(1006, errorMessage(error))
    )
  }
  start()
  return {
    send(message: ClientMessage) {
      if (ready) viewer?.send(message)
    },
    close() {
      stopped = true
      generation++
      clear()
      viewer?.close()
    }
  }
}
