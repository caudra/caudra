import { expect, test } from "bun:test"
import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp, type AcpEvents } from "@/acp/connection"
import { APPS_OPEN, CLIENT_APPS_OPEN } from "@/acp/wire"

const APP = "tracker"
const SESSION = "s1"

function connected(events: Partial<AcpEvents>) {
  let input!: ReadableStreamDefaultController<AnyMessage>
  const outgoing: AnyMessage[] = []
  const readable = new ReadableStream<AnyMessage>({ start: (controller) => void (input = controller) })
  const writable = new WritableStream<AnyMessage>({ write: (message) => void outgoing.push(message) })
  const handlers = new Proxy(events, { get: (target, key) => (key in target || key === "openApp" ? target[key as keyof AcpEvents] : () => undefined) })
  const through = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, handlers as AcpEvents)
  return { input, outgoing, through }
}

const settle = () => new Promise((resolve) => setTimeout(resolve))

test.each([
  ["opens apps", true],
  ["cannot open apps", false],
])("a page that %s says so as it initializes", async (_, opens) => {
  const events: Partial<AcpEvents> = opens ? { openApp: () => {} } : {}
  const { outgoing, through } = connected(events)
  void through.initialize().catch(() => {})
  while (outgoing.length === 0) await settle()
  const meta = (outgoing[0] as { params: { clientCapabilities: { _meta: Record<string, unknown> } } }).params.clientCapabilities._meta
  expect(meta[CLIENT_APPS_OPEN]).toBe(opens ? true : undefined)
  through.close()
})

test("the agent's apps.open opens the app for its session, and a name no app can have opens nothing", async () => {
  const opened: [string, string][] = []
  const { input, through } = connected({ openApp: (app, session) => void opened.push([app, session]) })
  input.enqueue({ jsonrpc: "2.0", method: APPS_OPEN, params: { sessionId: SESSION, name: "Not An App" } })
  input.enqueue({ jsonrpc: "2.0", method: APPS_OPEN, params: { sessionId: SESSION, name: APP } })
  while (opened.length === 0) await settle()
  expect(opened).toEqual([[APP, SESSION]])
  through.close()
})
