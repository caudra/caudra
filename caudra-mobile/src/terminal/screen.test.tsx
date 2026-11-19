import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, render } from "@testing-library/react-native"
import { getStringAsync, setStringAsync } from "expo-clipboard"
import { router } from "expo-router"
import type { Ref } from "react"
import { Alert, Linking, type AlertButton } from "react-native"

import { toBase64 } from "@/lib/base64"
import type { NodeId } from "@/lib/node"
import { StoreContext, type AppState, type AppStore } from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import type { Screen, TerminalLink } from "@/terminal/link"
import type { OpenTarget } from "@/terminal/open"
import { PING_SEEN_MS } from "@/terminal/rtt"
import TerminalRoute from "~/app/terminal/[node]/[id]"
import type TerminalDom from "~/dom/terminal"
import type { TerminalHandle } from "~/dom/terminal"
import { fileHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { quietStore } from "~/test/quiet-store"
import { ALLOW_COPY, BELL_NOTICE, COPY_ASK, NOTICE_INTERVAL_MS, SELECTION_SETTLE_MS } from "~/terminal/use-signals"
import { COPIED } from "~/ui/clipboard"

const mockParams = { node: "n".repeat(43), id: "3" }
const NODE = mockParams.node as NodeId
const ID = Number(mockParams.id)
const LABEL = "htop"
const CWD = "/home/me/project"
const OSC_TITLE = "vim notes.md"
const SEQ = 7
const SRTT = 42
const TARGET: OpenTarget = { worktree: "tree", root: "/repo", branch: null, loose: false, path: "src/main.rs", line: 4, column: null }
const encoder = new TextEncoder()

type DomProps = Omit<Parameters<typeof TerminalDom>[0], "ref">

const mockHandle = { write: jest.fn(), reset: jest.fn(), echoed: jest.fn(), setRtt: jest.fn(), paste: jest.fn() }
const mockDom: { props: DomProps | null } = { props: null }
const mockHeader: { title?: string } = {}

jest.mock("expo-clipboard", () => ({ setStringAsync: jest.fn(async () => true), getStringAsync: jest.fn(async () => "") }))
jest.mock("expo-router", () => {
  const { useLayoutEffect } = jest.requireActual<typeof import("react")>("react")
  return {
    Stack: {
      Screen: ({ options }: { options: { title?: string } }) => {
        useLayoutEffect(() => {
          mockHeader.title = options.title
        })
        return null
      },
    },
    router: { push: jest.fn(), back: jest.fn() },
    useIsFocused: () => true,
    useLocalSearchParams: () => mockParams,
  }
})
jest.mock("expo-router/react-navigation", () => ({ useHeaderHeight: () => 0 }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/server-screen", () => ({ ServerScreen: ({ children }: { children: (connection: object) => unknown }) => children({}) }))
jest.mock("~/dom/terminal", () => {
  const { useImperativeHandle } = jest.requireActual<typeof import("react")>("react")
  return {
    __esModule: true,
    default: ({ ref, ...props }: { ref: Ref<TerminalHandle> } & DomProps) => {
      mockDom.props = props
      useImperativeHandle(ref, () => mockHandle as unknown as TerminalHandle)
      return null
    },
  }
})

let screen: Screen
let fakeLink: { input: jest.Mock<(text: string | Uint8Array) => number | null>; dispose: jest.Mock; rtt: { srtt: number } | null }
let store: AppStore

function dom(): DomProps {
  if (mockDom.props === null) throw new Error("the terminal screen did not render")
  return mockDom.props
}

async function open(terminals: TerminalInfo[] = []) {
  store = quietStore()
  fakeLink = { input: jest.fn(() => SEQ), dispose: jest.fn(), rtt: null }
  store.setState({
    terminals,
    linkTerminal: (_id, linked) => {
      screen = linked
      return fakeLink as unknown as TerminalLink
    },
  })
  await render(
    <StoreContext value={store}>
      <TerminalRoute />
    </StoreContext>
  )
  await act(() => dom().onReady())
}

beforeEach(() => {
  jest.useFakeTimers()
})

afterEach(() => {
  jest.clearAllMocks()
  jest.restoreAllMocks()
  mockDom.props = null
  delete mockHeader.title
})

test("output handed within one frame crosses as one write, and every callback runs in order once it is drawn", async () => {
  await open()
  const drawn: string[] = []
  screen.write(encoder.encode("one"), () => drawn.push("one"))
  screen.write(encoder.encode(""), () => drawn.push("echo"))
  screen.write(encoder.encode("two"), () => drawn.push("two"))
  expect(mockHandle.write).not.toHaveBeenCalled()

  await act(async () => jest.advanceTimersToNextFrame())
  expect(mockHandle.write.mock.calls).toEqual([[1, toBase64(encoder.encode("onetwo"))]])
  expect(drawn).toEqual([])

  await act(() => dom().onDrawn(1))
  expect(drawn).toEqual(["one", "echo", "two"])
})

test("the link's echo and round trip reach the screen, the round trip only when it changed", async () => {
  await open()
  screen.echoed?.(SEQ)
  expect(mockHandle.echoed).toHaveBeenCalledWith(SEQ)

  await act(async () => jest.advanceTimersByTime(PING_SEEN_MS))
  expect(mockHandle.setRtt).not.toHaveBeenCalled()
  fakeLink.rtt = { srtt: SRTT }
  await act(async () => jest.advanceTimersByTime(PING_SEEN_MS * 2))
  expect(mockHandle.setRtt.mock.calls).toEqual([[SRTT]])
})

test("typed input answers the sequence the link gave it", async () => {
  await open()
  expect(await dom().onInput("a", false)).toBe(SEQ)
  await dom().onInput("\xff", true)
  expect(fakeLink.input.mock.calls).toEqual([["a"], [Uint8Array.from([0xff])]])
})

test("a program copies only once allowed, and the screen asks only once", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  await dom().onClipboard?.("first", "osc")
  await dom().onClipboard?.("second", "osc")
  expect(ask).toHaveBeenCalledTimes(1)
  expect(ask.mock.calls[0]?.[0]).toBe(COPY_ASK)
  expect(setStringAsync).not.toHaveBeenCalled()

  const buttons = ask.mock.calls[0]?.[2] as AlertButton[]
  await act(async () => buttons.find((button) => button.text === ALLOW_COPY)?.onPress?.())
  await act(() => dom().onClipboard?.("third", "osc"))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual([["first"], ["third"]])
  expect(ask).toHaveBeenCalledTimes(1)
  expect(notice.mock.calls).toEqual([[COPIED], [COPIED]])
})

test("a selection copies once it rests, and says so", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  await dom().onClipboard?.("se", "selection")
  await dom().onClipboard?.("selected", "selection")
  await act(async () => jest.advanceTimersByTime(SELECTION_SETTLE_MS))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual([["selected"]])
  expect(notice).toHaveBeenCalledWith(COPIED)
})

test("the Paste key hands the app's clipboard to the screen", async () => {
  jest.mocked(getStringAsync).mockResolvedValueOnce("pasted")
  await open()
  await dom().onPaste()
  expect(mockHandle.paste).toHaveBeenCalledWith("pasted")
})

test("only web links open", async () => {
  const openURL = jest.spyOn(Linking, "openURL").mockResolvedValue(undefined)
  await open()
  await dom().onOpenUrl?.("https://caudra.ai/docs")
  await dom().onOpenUrl?.("javascript:alert(1)")
  await dom().onOpenUrl?.("intent://scan#Intent;end")
  expect(openURL.mock.calls).toEqual([["https://caudra.ai/docs"]])
})

test("a file the terminal printed opens in the files screen, and one that does not open says why", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  const refusal = "src/gone.rs did not open: No such file"
  const resolveClickedFile = jest.fn<AppState["resolveClickedFile"]>()
  resolveClickedFile.mockResolvedValueOnce(TARGET).mockResolvedValueOnce(refusal)
  await act(async () => store.setState({ resolveClickedFile }))

  await dom().onOpenFile?.({ path: TARGET.path, line: 4 })
  await dom().onOpenFile?.({ path: "src/gone.rs" })

  expect(resolveClickedFile.mock.calls).toEqual([[ID, NODE, { path: TARGET.path, line: 4 }], [ID, NODE, { path: "src/gone.rs" }]])
  expect(router.push).toHaveBeenCalledWith(fileHref({ node: NODE, worktree: TARGET.worktree, path: TARGET.path, line: 4 }))
  expect(notice).toHaveBeenCalledWith(refusal)
})

test("a bell or a notification shows a notice at most once an interval", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  await dom().onBell?.()
  await dom().onNotify?.({ title: "Build", body: "done" })
  await act(async () => jest.advanceTimersByTime(NOTICE_INTERVAL_MS))
  await dom().onNotify?.({ title: "Build", body: "done" })
  expect(notice.mock.calls).toEqual([[BELL_NOTICE], ["Build: done"]])
})

test("the header shows the program's title, else the directory, else the terminal's label", async () => {
  await open([{ id: ID, node: NODE, cwd: "/home/me", command: LABEL, exited: false }])
  expect(mockHeader.title).toBe(LABEL)
  await act(() => dom().onCwd?.(CWD))
  expect(mockHeader.title).toBe(CWD)
  await act(() => dom().onTitle?.(OSC_TITLE))
  expect(mockHeader.title).toBe(OSC_TITLE)
  await act(() => dom().onTitle?.(""))
  expect(mockHeader.title).toBe(CWD)
})
