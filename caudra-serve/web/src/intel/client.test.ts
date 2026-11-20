import { afterEach, expect, test } from "bun:test"
import { workbenchClient } from "@/workbench/client"
import { nodeIdSchema } from "@/lib/node"
import { INVALID_MESSAGE_CLOSE } from "@/transport/socket"
import { fileInfo, intelClient } from "./client"

const STATUS = { enabled: false, state: "disabled" } as const
const NODE = nodeIdSchema.parse("r".repeat(43))
const TICKET = { ticket: "AAAA" }
const NOT_AN_EVENT = "not an event"
const NORMAL_CLOSURE = 1000
const FIRST_APPLICATION_CODE = 3000
const LAST_APPLICATION_CODE = 4999

/** A WebSocket whose `close` takes only the codes a browser's takes. */
class BrowserSocket extends EventTarget {
  static opened: BrowserSocket[] = []
  readonly closes: (number | undefined)[] = []
  readyState = 1
  binaryType = "blob"
  constructor() {
    super()
    BrowserSocket.opened.push(this)
  }
  send() {}
  close(code?: number) {
    if (code !== undefined && code !== NORMAL_CLOSURE && (code < FIRST_APPLICATION_CODE || code > LAST_APPLICATION_CODE)) {
      throw new Error(`InvalidAccessError: ${code}`)
    }
    this.closes.push(code)
  }
}

const realWebSocket = globalThis.WebSocket

afterEach(() => {
  globalThis.WebSocket = realWebSocket
  BrowserSocket.opened = []
})
test("intel uses the workbench's node, instance, bearer headers and cancellation", async () => {
  const calls: { path: string; init?: RequestInit }[] = []
  const client = intelClient(workbenchClient("tree /", { node: NODE, instance: "process", token: () => "device", fetch: async (path, init) => { calls.push({ path, init }); return Response.json(STATUS) } }))
  expect(await client.status()).toEqual(STATUS)
  expect(calls[0].path).toContain(`/n/${NODE}/worktrees/tree%20%2F/intel/status`)
  expect(calls[0].path).toContain("instance=process")
  expect(new Headers(calls[0].init?.headers).get("Authorization")).toBe("Bearer device")
  const cancel = new AbortController()
  await expect(client.query("hover", { path: "a.ts", line: 0, character: 2, connection: "private" }, cancel.signal)).rejects.toThrow()
  expect(calls[1].init?.signal).toBe(cancel.signal)
  expect(calls[1].path).toContain("connection=private")
})

test("file support uses confined workbench routing and validates the answer", async () => {
  const calls: { path: string; init?: RequestInit }[] = []
  const info = { supported: false, indexed: false }
  const client = workbenchClient("tree", { node: NODE, token: () => "device", fetch: async (path, init) => { calls.push({ path, init }); return Response.json(info) } })
  const cancel = new AbortController()
  expect(await fileInfo(client, "notes & plans.txt", cancel.signal)).toEqual(info)
  expect(calls[0].path).toContain("intel/file?path=notes+%26+plans.txt")
  expect(calls[0].init?.signal).toBe(cancel.signal)
  expect(new Headers(calls[0].init?.headers).get("Authorization")).toBe("Bearer device")
})

test.each([
  ["intelligence", (client: ReturnType<typeof workbenchClient>) => intelClient(client).connect(() => {})],
  ["workbench", (client: ReturnType<typeof workbenchClient>) => client.connect("watch", () => {}, "https://hub.example")],
])("the %s socket closes on a message it cannot read with a code a browser takes", async (_, connect) => {
  globalThis.WebSocket = BrowserSocket as unknown as typeof WebSocket
  const client = workbenchClient("tree", { node: NODE, token: () => "device", fetch: async () => Response.json(TICKET) })
  await connect(client)

  const [socket] = BrowserSocket.opened
  socket.dispatchEvent(new MessageEvent("message", { data: NOT_AN_EVENT }))

  expect(socket.closes).toEqual([INVALID_MESSAGE_CLOSE])
})
