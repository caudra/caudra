import { expect, test } from "bun:test"
import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp, type AcpEvents } from "@/acp/connection"
import { CLIENT_COMPUTERS_OPEN, COMPUTERS_OPEN } from "@/acp/wire"
import type { CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { agentTerminalOpener } from "@/store/computers"

const COMPUTER = "box"
const SESSION = "s1"
const OTHER_SESSION = "s2"
const TERMINAL = 7

function connected(events: Partial<AcpEvents>) {
  let input!: ReadableStreamDefaultController<AnyMessage>
  const outgoing: AnyMessage[] = []
  const readable = new ReadableStream<AnyMessage>({ start: (controller) => void (input = controller) })
  const writable = new WritableStream<AnyMessage>({ write: (message) => void outgoing.push(message) })
  const handlers = new Proxy(events, { get: (target, key) => (key in target || key === "openComputerTerminal" ? target[key as keyof AcpEvents] : () => undefined) })
  const through = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, handlers as AcpEvents)
  return { input, outgoing, through }
}

const settle = () => new Promise((resolve) => setTimeout(resolve))

test.each([
  ["shows computers' terminals", true],
  ["cannot show them", false],
])("a page that %s says so as it initializes", async (_, shows) => {
  const events: Partial<AcpEvents> = shows ? { openComputerTerminal: () => {} } : {}
  const { outgoing, through } = connected(events)
  void through.initialize().catch(() => {})
  while (outgoing.length === 0) await settle()
  const meta = (outgoing[0] as { params: { clientCapabilities: { _meta: Record<string, unknown> } } }).params.clientCapabilities._meta
  expect(meta[CLIENT_COMPUTERS_OPEN]).toBe(shows ? true : undefined)
  through.close()
})

test("the agent's computer.open shows the terminal for its session, and one with no terminal id shows nothing", async () => {
  const opened: [number, string][] = []
  const { input, through } = connected({ openComputerTerminal: (terminal, session) => void opened.push([terminal, session]) })
  input.enqueue({ jsonrpc: "2.0", method: COMPUTERS_OPEN, params: { sessionId: SESSION, name: COMPUTER } })
  input.enqueue({ jsonrpc: "2.0", method: COMPUTERS_OPEN, params: { sessionId: SESSION, name: COMPUTER, terminal: TERMINAL } })
  while (opened.length === 0) await settle()
  expect(opened).toEqual([[TERMINAL, SESSION]])
  through.close()
})

test.each([
  ["in front for the session the page shows", SESSION, true],
  ["behind for another session", OTHER_SESSION, false],
])("an agent's terminal opens %s, after the page lists the terminals again", async (_, active, focus) => {
  const steps: string[] = []
  const open = agentTerminalOpener(() => ({
    activeSessionId: active,
    refreshTerminals: async (node) => void steps.push(`listed ${node}`),
    openCenterTab: (tab: CenterTab, options?: { focus?: boolean }) => void steps.push(`${JSON.stringify(tab)} ${options?.focus}`),
  }))
  await open(TERMINAL, SESSION)
  expect(steps).toEqual([`listed ${SELF_NODE}`, `${JSON.stringify({ kind: "terminal", id: TERMINAL, node: SELF_NODE })} ${focus}`])
})
