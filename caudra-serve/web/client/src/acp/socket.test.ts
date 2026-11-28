import { afterEach, expect, test } from "bun:test"

import { connectAcp } from "@/acp/connection"
import { GOING_AWAY_CLOSE, openAcpSocket } from "@/acp/socket"
import type { AnyMessage } from "@agentclientprotocol/sdk"

const NORMAL_CLOSE = 1000
const STILL_OPEN = "still open"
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
    expect(await socket.closed).toBe(GOING_AWAY_CLOSE)
    await new Promise((resolve) => setTimeout(resolve, 0))

    expect(unhandled).toEqual([])
  } finally {
    process.off("unhandledRejection", record)
  }
})

test("a socket the page closes counts as closed at once, though its transport never says it closed", async () => {
  class SilentSocket extends FakeSocket {
    override close() {}
  }
  globalThis.WebSocket = SilentSocket as unknown as typeof WebSocket
  const socket = await openAcpSocket(URL, "ticket")
  const reader = socket.stream.readable.getReader()

  socket.close()
  const code = await Promise.race([socket.closed, new Promise((resolve) => setTimeout(() => resolve(STILL_OPEN), 0))])

  expect(code).toBe(GOING_AWAY_CLOSE)
  expect(await reader.read()).toEqual({ done: true, value: undefined })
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
