import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { AppState } from "react-native"
import { createStore } from "zustand"

import { ConfirmNeeded, type AppsApi } from "@/apps/api"
import { APP, detail, summary } from "@/apps/fixture"
import { call, failed } from "@/apps/protocol"
import { StoreContext } from "@/store"
import { Apps } from "~/apps/apps"
import type { MediaAccess } from "~/servers/connection"
import { quietStore } from "~/test/quiet-store"
import type { AppFrameHandle } from "../../modules/app-frame"

const original = AppState.currentState
const mockSend = jest.fn<AppFrameHandle["send"]>(async () => {})
const mockRevoke = jest.fn<AppFrameHandle["revoke"]>(async () => {})
const ORIGIN = "https://server.example"
const FRAME = { url: "/apps/frame/single-use", frame: "first" }
const POST = { tool: "post", description: "Post the report", approval: "challenge", input: {}, destructive: false, connections: [] }

jest.mock("expo-router", () => ({ useIsFocused: () => true }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("../../modules/app-frame", () => ({ NativeAppFrame: (props: { ref: React.Ref<AppFrameHandle> }) => {
  const { useImperativeHandle } = jest.requireActual<typeof import("react")>("react")
  const { View } = jest.requireActual<typeof import("react-native")>("react-native")
  useImperativeHandle(props.ref, () => ({ send: mockSend, revoke: mockRevoke }))
  return <View {...props} ref={undefined} testID="frame" />
} }))

afterEach(() => {
  Object.assign(AppState, { currentState: original })
  jest.clearAllMocks()
})

async function open(url = FRAME.url) {
  AppState.currentState = "active"
  const store = quietStore()
  const media = createStore<MediaAccess | null>(() => ({ origin: ORIGIN, read: jest.fn<MediaAccess["read"]>() }))
  const app = summary({ ui: true, tools: detail().tools })
  const run = jest.fn<AppsApi["call"]>()
  const releaseFrame = jest.fn<AppsApi["releaseFrame"]>(async () => {})
  const frameTicket = jest.fn<AppsApi["frameTicket"]>(async () => ({ ...FRAME, url }))
  store.setState({ appsApi: { ...store.getState().appsApi, frameTicket, releaseFrame, call: run }, refreshApps: async () => store.setState({ appsListing: [app] }) })
  await render(<StoreContext value={store}><Apps media={media} /></StoreContext>)
  await fireEvent.press(screen.getByTestId(`app-${APP}`))
  return { run, media, releaseFrame, frameTicket }
}

const post = (text: string) => fireEvent(screen.getByTestId("frame"), "frameMessage", { nativeEvent: { text } })

test("launch binds a single revision, refuses unknown tools and drops approval on same-origin trust reset", async () => {
  const { run, media, releaseFrame, frameTicket } = await open()
  expect(screen.getByTestId("frame")).toHaveProp("ticket", ORIGIN + FRAME.url)
  await post("ready")
  await post(JSON.stringify(call(1, "missing", {})))
  expect(run).not.toHaveBeenCalled()
  expect(mockSend).toHaveBeenLastCalledWith(expect.stringContaining("unknown_tool"))
  run.mockRejectedValueOnce(new ConfirmNeeded(POST))
  await post(JSON.stringify(call(2, POST.tool, {})))
  expect(screen.getByLabelText("Allow once")).toBeDisabled()
  await act(() => { media.setState({ origin: ORIGIN }) })
  expect(frameTicket).toHaveBeenCalledTimes(2)
  expect(screen.queryByLabelText("Allow once")).toBeNull()
  expect(run).toHaveBeenCalledTimes(1)
  expect(mockRevoke).toHaveBeenCalled()
  expect(releaseFrame).toHaveBeenCalledWith(APP, FRAME.frame)
})

test("unexpected failures stay native and a navigation closes the frame", async () => {
  const { run, releaseFrame } = await open()
  run.mockRejectedValueOnce(new Error("private server response"))
  await post("ready")
  await post(JSON.stringify(failed("App error")))
  await fireEvent.press(screen.getByLabelText("Dismiss app error"))
  await post(JSON.stringify(call(1, "notes", {})))
  expect(mockSend).toHaveBeenLastCalledWith(expect.stringContaining("unavailable"))
  expect(JSON.stringify(mockSend.mock.calls)).not.toContain("private server response")
  await post("closed")
  expect(screen.queryByTestId("frame")).toBeNull()
  expect(releaseFrame).toHaveBeenCalledWith(APP, FRAME.frame)
})

test("a non-ticket path never enters the native view", async () => {
  const { releaseFrame } = await open("/apps/frame/../../api")
  expect(screen.queryByTestId("frame")).toBeNull()
  expect(releaseFrame).toHaveBeenCalledWith(APP, FRAME.frame)
})
