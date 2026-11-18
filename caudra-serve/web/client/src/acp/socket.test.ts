import { afterEach, expect, test } from "bun:test"

import { connectAcp } from "@/acp/connection"
import { openAcpSocket } from "@/acp/socket"
import type { AnyMessage } from "@agentclientprotocol/sdk"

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

test("compose passes its fields and AbortSignal cancels the same JSON-RPC request", async () => {
  let input!: ReadableStreamDefaultController<AnyMessage>
  let sent!: (message: AnyMessage) => void
  let cancelled!: (message: AnyMessage) => void
  const request = new Promise<AnyMessage>(resolve => { sent = resolve })
  const cancellation = new Promise<AnyMessage>(resolve => { cancelled = resolve })
  const readable = new ReadableStream<AnyMessage>({ start(controller) { input = controller } })
  const writable = new WritableStream<AnyMessage>({ write(message) {
    if ("method" in message && message.method === "$/cancel_request") cancelled(message)
    else sent(message)
  } })
  const channel = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, new Proxy({}, { get: () => () => undefined }) as never)
  const controller = new AbortController()
  const params = { sessionId: "session", base: "main", head: "feature", template: "## Summary", noun: "merge request" }
  const response = channel.composeChangeRequest(params, controller.signal)
  const outgoing = await request
  expect(outgoing).toMatchObject({ method: "_caudra/changeRequest/compose", params })
  if (!("id" in outgoing)) throw new Error("Expected a request id")
  controller.abort()
  expect(await cancellation).toMatchObject({ method: "$/cancel_request", params: { requestId: outgoing.id } })
  const composed = { title: "Add reconnect", body: "## Summary\nReconnect sessions." }
  input.enqueue({ jsonrpc: "2.0", id: outgoing.id, result: composed })
  expect(await response).toEqual(composed)
  channel.close()
})
