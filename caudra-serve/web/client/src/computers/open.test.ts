import { expect, test } from "bun:test"

import type { AcpEvents } from "@/acp/connection"
import { CLIENT_COMPUTER_DESKTOPS_OPEN, CLIENT_COMPUTERS_OPEN, COMPUTERS_OPEN, DESKTOP_VIEW } from "@/acp/wire"
import { DEFAULT_LAYOUT, HOME_TAB, focusTab, openTab, type CenterLayout, type CenterTab, type OpenOptions } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { agentDesktopOpener, agentTerminalOpener } from "@/store/computers"
import { announced, fakeAgent } from "@/test/acp"
import { testNodeId } from "@/test/ids"
import type { TerminalInfo } from "@/terminal/api"

const COMPUTER = "box"
const OTHER_COMPUTER = "other-box"
const SESSION = "s1"
const TERMINAL = 7
const TERMINAL_TAB: CenterTab = { kind: "terminal", id: TERMINAL, node: SELF_NODE }
const DESKTOP_TAB: CenterTab = { kind: "computer", node: SELF_NODE, name: COMPUTER }
const LIST_FAILED = "the terminals did not list"
const IN_COMPUTER: TerminalInfo = { id: TERMINAL, cwd: "/home/ubuntu", command: null, exited: false, computer: COMPUTER }

test.each([
  ["shows computers' terminals", true],
  ["cannot show them", false],
])("a page that %s says so as it initializes", async (_, shows) => {
  const events: Partial<AcpEvents> = shows ? { openComputerTerminal: () => {} } : {}
  const { channel, firstWrite } = fakeAgent(events, "openComputerTerminal")
  void channel.initialize().catch(() => {})
  expect(announced(await firstWrite)[CLIENT_COMPUTERS_OPEN]).toBe(shows ? true : undefined)
  channel.close()
})

test("the agent's computer.open shows the terminal of the computer for its session, and one with no computer shows nothing", async () => {
  const { promise: opened, resolve } = Promise.withResolvers<[number, string, string]>()
  const { channel, send } = fakeAgent({ openComputerTerminal: (terminal, computer, session) => resolve([terminal, computer, session]) }, "openComputerTerminal")
  send({ jsonrpc: "2.0", method: COMPUTERS_OPEN, params: { sessionId: SESSION, terminal: TERMINAL } })
  send({ jsonrpc: "2.0", method: COMPUTERS_OPEN, params: { sessionId: SESSION, computer: COMPUTER, terminal: TERMINAL } })
  expect(await opened).toEqual([TERMINAL, COMPUTER, SESSION])
  channel.close()
})

const chatShown = openTab(DEFAULT_LAYOUT, { kind: "chat", session: SESSION, node: SELF_NODE }, { focus: true })
const otherTabShown = focusTab(chatShown, HOME_TAB)

/** Opens the agent's terminal on a page whose center is `center` and whose listing answers `listed`, or fails when
 * null, and answers each step the page took. */
async function openOn(center: CenterLayout, listed: TerminalInfo[] | null): Promise<string[]> {
  const steps: string[] = []
  let terminals: TerminalInfo[] = []
  const open = agentTerminalOpener(() => ({
    center,
    terminals,
    refreshTerminals: async () => {
      if (listed === null) throw new Error(LIST_FAILED)
      terminals = listed
    },
    holdTerminalKeyboard: (id, node) => void steps.push(`keyboard held for ${node}/${id}`),
    openCenterTab: (tab: CenterTab, options?: OpenOptions) => void steps.push(`opened ${JSON.stringify(tab)} focus ${options?.focus}`),
  }))
  await open(TERMINAL, COMPUTER, SESSION)
  return steps
}

test("while the session's chat shows, the terminal comes to the front and the keyboard stays where it was", async () => {
  expect(await openOn(chatShown, [IN_COMPUTER])).toEqual([`keyboard held for ${SELF_NODE}/${TERMINAL}`, `opened ${JSON.stringify(TERMINAL_TAB)} focus true`])
})

test("while another tab shows, even with the session selected, the terminal opens behind it", async () => {
  expect(await openOn(otherTabShown, [IN_COMPUTER])).toEqual([`opened ${JSON.stringify(TERMINAL_TAB)} focus false`])
})

test.each([
  ["the listing fails", null],
  ["the terminal runs in another computer", [{ ...IN_COMPUTER, computer: OTHER_COMPUTER }]],
  ["the terminal runs on the machine itself", [{ ...IN_COMPUTER, computer: undefined }]],
  ["only a linked node runs that terminal", [{ ...IN_COMPUTER, node: testNodeId("linked") }]],
  ["no terminal of that number is listed", []],
])("when %s, no tab opens", async (_, listed) => {
  expect(await openOn(chatShown, listed)).toEqual([])
})

test.each([
  ["shows computers' desktops", true],
  ["cannot show them", false],
])("a page that %s says so as it initializes", async (_, shows) => {
  const events: Partial<AcpEvents> = shows ? { openComputerDesktop: () => {} } : {}
  const { channel, firstWrite } = fakeAgent(events, "openComputerDesktop")
  void channel.initialize().catch(() => {})
  expect(announced(await firstWrite)[CLIENT_COMPUTER_DESKTOPS_OPEN]).toBe(shows ? true : undefined)
  channel.close()
})

test("the agent's computer.open of a desktop shows that computer's desktop, not a terminal", async () => {
  const terminals: number[] = []
  const { promise: opened, resolve } = Promise.withResolvers<[string, string]>()
  const { channel, send } = fakeAgent(
    { openComputerTerminal: (terminal) => void terminals.push(terminal), openComputerDesktop: (computer, session) => resolve([computer, session]) },
    "openComputerDesktop",
  )
  send({ jsonrpc: "2.0", method: COMPUTERS_OPEN, params: { sessionId: SESSION, computer: COMPUTER, view: DESKTOP_VIEW } })
  expect(await opened).toEqual([COMPUTER, SESSION])
  expect(terminals).toEqual([])
  channel.close()
})

test.each([
  ["the session's chat shows", chatShown, true],
  ["another tab shows", otherTabShown, false],
])("when %s, the desktop opens in front only then", (_, center, focus) => {
  const steps: string[] = []
  const open = agentDesktopOpener(() => ({
    center,
    openCenterTab: (tab: CenterTab, options?: OpenOptions) => void steps.push(`opened ${JSON.stringify(tab)} focus ${options?.focus}`),
  }))
  open(COMPUTER, SESSION)
  expect(steps).toEqual([`opened ${JSON.stringify(DESKTOP_TAB)} focus ${focus}`])
})
