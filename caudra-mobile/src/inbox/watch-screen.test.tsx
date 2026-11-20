import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"
import { beforeEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { useIsFocused } from "expo-router"

import { OBSERVE_FEATURE, SESSION_OBSERVE } from "@/acp/observe"
import type { AcpSocket } from "@/acp/socket"
import { TICKET_PATH } from "@/acp/wire"
import { commissionPath } from "@/inbox/api"
import { StoreContext } from "@/store"
import { SHOW_COMMISSION, SHOW_WHOLE } from "@/watch/presentation"
import { WatchScreen } from "~/inbox/watch-screen"
import "~/runtime/streams"
import { useForeground } from "~/terminal/use-foreground"
import { RUNNING, WORKER } from "~/test/commission"
import { quietStore } from "~/test/quiet-store"

const SCOPED = "Working on the commission."
const WHOLE = "Earlier work from this session."

jest.mock("expo-router", () => ({ useIsFocused: jest.fn() }))
jest.mock("~/terminal/use-foreground", () => ({ useForeground: jest.fn() }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))

beforeEach(() => {
  jest.mocked(useIsFocused).mockReturnValue(true)
  jest.mocked(useForeground).mockReturnValue(true)
})

async function liveWatch() {
  const observe = jest.fn()
  const close = jest.fn()
  const store = quietStore({
    fetch: async (path) => {
      if (path === commissionPath(RUNNING.id)) return Response.json(RUNNING)
      if (path === TICKET_PATH) return Response.json({ ticket: "ticket" })
      return new Promise(() => undefined)
    },
    openSocket: async (): Promise<AcpSocket> => {
      let server!: ReadableStreamDefaultController<AnyMessage>
      const readable = new ReadableStream<AnyMessage>({ start(controller) { server = controller } })
      const writable = new WritableStream<AnyMessage>({ write(message) {
        if (!("method" in message && "id" in message)) return
        let result: unknown
        if (message.method === "initialize") {
          result = { protocolVersion: PROTOCOL_VERSION, agentCapabilities: { _meta: { caudra: { features: [OBSERVE_FEATURE] } } } }
        } else if (message.method === SESSION_OBSERVE) {
          const params = message.params as { sessionId: string; commission?: string }
          observe(params)
          const text = params.commission ? SCOPED : WHOLE
          server.enqueue({ jsonrpc: "2.0", method: "session/update", params: { sessionId: WORKER, update: { sessionUpdate: "agent_message_chunk", messageId: "reply", content: { type: "text", text } } } })
          result = { sessionId: WORKER, live: true, spans: [] }
        } else throw new Error(message.method)
        server.enqueue({ jsonrpc: "2.0", id: message.id, result } as AnyMessage)
      } })
      return { stream: { readable, writable }, close, closed: new Promise(() => undefined) }
    },
  })
  const view = () => <StoreContext value={store}><WatchScreen id={RUNNING.id} /></StoreContext>
  const { rerender } = await render(view())
  expect(await screen.findByText(SCOPED)).toBeOnTheScreen()
  return { observe, close, store, redraw: () => rerender(view()) }
}

test("Watch replays the commission, switches to the whole conversation, and switches back", async () => {
  const { observe } = await liveWatch()
  expect(observe).toHaveBeenLastCalledWith({ sessionId: WORKER, commission: RUNNING.id })
  await fireEvent.press(screen.getByRole("button", { name: SHOW_WHOLE }))
  expect(await screen.findByText(WHOLE)).toBeOnTheScreen()
  expect(screen.queryByText(SCOPED)).toBeNull()
  expect(observe).toHaveBeenLastCalledWith({ sessionId: WORKER })
  await fireEvent.press(screen.getByRole("button", { name: SHOW_COMMISSION }))
  expect(await screen.findByText(SCOPED)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: "Commission details" }))
  expect(screen.getByTestId("cancel-commission")).toBeOnTheScreen()
  expect(screen.getByTestId("guide-text")).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId("cancel-commission"))
  expect(screen.getByTestId("sheet-footer")).toContainElement(screen.getByTestId("commission-reason"))
  expect(screen.getByTestId("sheet-footer")).toContainElement(screen.getByTestId("confirm-commission"))
})

test.each([["blur", useIsFocused], ["background", useForeground]] as const)("Watch releases the observer on %s and subscribes again when shown", async (_, visibility) => {
  const { store, close, redraw, observe } = await liveWatch()
  jest.mocked(visibility).mockReturnValue(false)
  await redraw()
  expect(close).toHaveBeenCalledTimes(1)
  expect(store.getState().inlineWatches[RUNNING.id]).toBeUndefined()
  jest.mocked(visibility).mockReturnValue(true)
  await redraw()
  expect(await screen.findByText(SCOPED)).toBeOnTheScreen()
  expect(observe).toHaveBeenCalledTimes(2)
})
