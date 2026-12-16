import { describe, expect, test } from "bun:test"
import { connectViewer, retryDelay } from "./connection"
import type { Viewer, ViewerEvents } from "./client"
import type { ClientMessage } from "@/browser/schema"
import { INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE } from "@/transport/socket"

const HELLO = {
  type: "hello",
  protocol: 1,
  frameFormat: 1,
  kind: "screencast",
  devtools: false
} as const
const CLICK: ClientMessage = { type: "mouse", event: "mousePressed", x: 12, y: 20 }
const LAUNCH_FAILED = "could not start the browser: /opt/chrome/chrome needs libnss3.so, which this system lacks"
const INTERRUPTED = "Browser connection interrupted"

function fixture() {
  type Timer = ReturnType<typeof setTimeout>
  let next = 0
  const timers = new Map<Timer, { run: () => void; delay: number }>()
  const callbacks: ViewerEvents[] = []
  const sent: ClientMessage[] = []
  const states: string[] = []
  const reasons: (string | undefined)[] = []
  let closed = 0
  const socket: Viewer = {
    send: (message) => {
      sent.push(message)
    },
    close: () => {
      closed++
    }
  }
  const connection = connectViewer(
    async (events: ViewerEvents) => {
      callbacks.push(events)
      return socket
    },
    {
      message: () => {},
      frame: () => {},
      state: (state, reason) => {
        states.push(state)
        reasons.push(reason)
      }
    },
    {
      set: (run, delay) => {
        const id = ++next as unknown as Timer
        timers.set(id, { run, delay })
        return id
      },
      clear: (id) => {
        timers.delete(id)
      }
    }
  )
  return {
    connection,
    callbacks,
    sent,
    states,
    reasons,
    timers,
    closed: () => closed,
    tick(delay: number) {
      const entry = [...timers].find(([, timer]) => timer.delay === delay)
      expect(entry).toBeDefined()
      if (entry) {
        timers.delete(entry[0])
        entry[1].run()
      }
    }
  }
}

describe("browser viewer lifetime", () => {
  test("backs off without replaying interaction and resets only after a stable connection", async () => {
    const f = fixture()
    await Promise.resolve()
    f.connection.send(CLICK)
    expect(f.sent).toEqual([])
    f.callbacks[0].message(HELLO)
    f.connection.send(CLICK)
    f.callbacks[0].closed(1006, "lost")
    f.connection.send(CLICK)
    f.tick(500)
    await Promise.resolve()
    f.callbacks[1].message(HELLO)
    f.callbacks[1].closed(1006, "lost again")
    f.tick(1000)
    await Promise.resolve()
    f.callbacks[2].message(HELLO)
    f.tick(10_000)
    f.callbacks[2].closed(1006, "lost after stable")
    expect([...f.timers.values()].map((timer) => timer.delay)).toEqual([500])
    expect(f.sent).toEqual([CLICK])
    f.connection.close()
    expect(f.timers.size).toBe(0)
  })
  test.each([1002, 1007, 1008, INVALID_MESSAGE_CLOSE, NEWER_PROTOCOL_CLOSE])(
    "does not retry a fatal protocol or policy close %s",
    async (code) => {
      const f = fixture()
      await Promise.resolve()
      f.callbacks[0].closed(code, "reload required")
      expect(f.states.at(-1)).toBe("failed")
      expect(f.timers.size).toBe(0)
      f.connection.close()
    }
  )
  test("keeps the server's reason when it closes before the browser is ready", async () => {
    const f = fixture()
    await Promise.resolve()
    f.callbacks[0].message({ type: "error", message: LAUNCH_FAILED })
    f.callbacks[0].closed(1006, "")
    expect(f.reasons.at(-1)).toBe(LAUNCH_FAILED)
    f.tick(500)
    await Promise.resolve()
    f.callbacks[1].message(HELLO)
    f.callbacks[1].message({ type: "error", message: LAUNCH_FAILED })
    f.callbacks[1].closed(1006, "")
    expect(f.reasons.at(-1)).toBe(INTERRUPTED)
    f.connection.close()
  })
  test("closing a hidden panel disposes a ticket that resolves later", async () => {
    const f = fixture()
    f.connection.close()
    await Promise.resolve()
    expect(f.closed()).toBe(1)
    f.callbacks[0].message(HELLO)
    expect(f.states).toEqual(["connecting"])
    expect(f.timers.size).toBe(0)
  })
  test("times out an unopened socket and caps exponential retries", async () => {
    const f = fixture()
    await Promise.resolve()
    f.tick(20_000)
    expect(f.states.at(-1)).toBe("reconnecting")
    expect([0, 1, 2, 8, 1000].map(retryDelay)).toEqual([500, 1000, 2000, 15000, 15000])
    f.connection.close()
  })
})
