import { afterEach, expect, test } from "bun:test"

import { connectAcp } from "@/acp/connection"
import { openAcpSocket } from "@/acp/socket"

const NORMAL_CLOSE = 1000
const URL = "ws://127.0.0.1/api/acp?node=self"

class FakeSocket extends EventTarget {
  static latest: FakeSocket | null = null
  static readonly OPEN = 1
  readyState = FakeSocket.OPEN
  constructor() {
    super()
    FakeSocket.latest = this
    queueMicrotask(() => this.dispatchEvent(new Event("open")))
  }
  send() {}
  close() {
    queueMicrotask(() => this.dispatchEvent(Object.assign(new Event("close"), { code: NORMAL_CLOSE })))
  }
}

const realWebSocket = globalThis.WebSocket

afterEach(() => {
  globalThis.WebSocket = realWebSocket
})

test("a socket the page closes itself ends its stream without an error", async () => {
  globalThis.WebSocket = FakeSocket as unknown as typeof WebSocket
  const unhandled: unknown[] = []
  const record = (reason: unknown) => unhandled.push(reason)
  process.on("unhandledRejection", record)
  try {
    const socket = await openAcpSocket(URL, "ticket")
    const through = connectAcp(socket, new Proxy({}, { get: () => () => undefined }) as never)

    through.close()
    expect(await socket.closed).toBe(NORMAL_CLOSE)
    await new Promise((resolve) => setTimeout(resolve, 0))

    expect(unhandled).toEqual([])
  } finally {
    process.off("unhandledRejection", record)
  }
})
