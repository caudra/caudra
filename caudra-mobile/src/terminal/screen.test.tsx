import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render } from "@testing-library/react-native"
import { getStringAsync, setStringAsync } from "expo-clipboard"
import { router } from "expo-router"
import * as SecureStore from "expo-secure-store"
import type { ReactNode, Ref } from "react"
import { Alert, BackHandler, Linking, type AlertButton } from "react-native"

import { toBase64 } from "@/lib/base64"
import type { NodeId } from "@/lib/node"
import { EXIT_FULL_SCREEN, FULL_SCREEN } from "@/navigation/full-screen"
import { StoreContext, type AppState, type AppStore, type TokenStorage } from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import type { Screen, ScreenMark, TerminalLink } from "@/terminal/link"
import type { OpenTarget } from "@/terminal/open"
import { PING_SEEN_MS } from "@/terminal/rtt"
import TerminalRoute from "~/app/terminal/[node]/[id]"
import type TerminalDom from "~/dom/terminal"
import type { TerminalHandle } from "~/dom/terminal"
import { LAST_SCREEN_KEY } from "~/navigation/last-screen-store"
import { fileHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { quietStore } from "~/test/quiet-store"
import { CANCEL_LINK, OPEN_LINK, OPEN_LINK_ASK } from "~/terminal/targets"
import { chooseClipboardAccess, clipboardAccess } from "~/terminal/clipboard-access"
import { ALLOW_ONCE, ALWAYS_ALLOW, BELL_NOTICE, COPY_ASK, NOTICE_INTERVAL_MS, READ_ASK, REFUSE } from "~/terminal/use-signals"
import { DEFAULT_PREFERENCES, terminalPreferences } from "~/terminal/preferences"
import { SWITCH_TERMINAL } from "~/terminal/switcher"
import { ESCAPE } from "~/terminal/use-terminal-keys"
import { COPIED } from "~/ui/clipboard"
import { fullScreenChoices } from "~/ui/full-screen"
import { terminalKeys, type VolumeKey } from "../../modules/terminal-keys"
import { testNodeId } from "@/test/ids"

const mockParams = { node: testNodeId("node"), id: "3" }
const NODE = mockParams.node as NodeId
const ID = Number(mockParams.id)
const LABEL = "htop"
const CWD = "/home/me/project"
const OSC_TITLE = "vim notes.md"
const SEQ = 7
const SRTT = 42
const TARGET: OpenTarget = { worktree: "tree", root: "/repo", branch: null, loose: false, path: "src/main.rs", line: 4, column: null }
const ECHOED: ScreenMark = { kind: "echoed", seq: SEQ }
const WEB_LINK = "https://caudra.ai/docs"
const DRAFT = "echo draft"
const CLIPBOARD_TEXT = "on the clipboard"
const encoder = new TextEncoder()

type DomProps = Omit<Parameters<typeof TerminalDom>[0], "ref">

const mockHandle = { write: jest.fn(), reset: jest.fn(), setRtt: jest.fn(), paste: jest.fn(), setKeyboard: jest.fn(), latch: jest.fn(), restoreDraft: jest.fn() }
const mockVolume: { listener: ((event: { key: VolumeKey }) => void) | null } = { listener: null }
const mockSight = { focused: true, server: 0 }
const mockStorages = new Map<string, Map<string, string>>()
const mockKeyboard = new Map<string, () => void>()
const mockDom: { props: DomProps | null } = { props: null }
const mockHeader: { title?: string } = {}

type HeaderOptions = {
  title?: string
  headerShown?: boolean
  headerTitle?: (props: { children: string; tintColor?: string }) => ReactNode
  headerRight?: (props: { tintColor?: string }) => ReactNode
}

jest.mock("expo-clipboard", () => ({ setStringAsync: jest.fn(async () => true), getStringAsync: jest.fn(async () => "") }))
jest.mock("expo-router", () => {
  const { useLayoutEffect } = jest.requireActual<typeof import("react")>("react")
  return {
    Stack: {
      Screen: ({ options }: { options: HeaderOptions }) => {
        useLayoutEffect(() => {
          mockHeader.title = options.title
        })
        return options.headerShown === false ? null : <>{options.headerTitle?.({ children: options.title ?? "" })}{options.headerRight?.({})}</>
      },
    },
    router: { push: jest.fn(), back: jest.fn() },
    useIsFocused: () => mockSight.focused,
    useLocalSearchParams: () => mockParams,
  }
})
jest.mock("../../modules/terminal-keys", () => ({
  terminalKeys: {
    tap: jest.fn(async () => {}),
    setVolumeKeys: jest.fn(),
    addListener: (_event: string, listener: (event: { key: VolumeKey }) => void) => {
      mockVolume.listener = listener
      return { remove: () => { mockVolume.listener = null } }
    },
  },
}))
jest.mock("expo-router/react-navigation", () => ({ useHeaderHeight: () => 0 }))
jest.mock("react-native-keyboard-controller", () => ({
  ...jest.requireActual<object>("react-native-keyboard-controller"),
  KeyboardEvents: {
    addListener: (name: string, listener: () => void) => {
      mockKeyboard.set(name, listener)
      return { remove: () => mockKeyboard.delete(name) }
    },
  },
}))
jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: jest.fn(async () => {}), deleteItemAsync: jest.fn(async () => {}) }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/server-screen", () => ({
  ServerScreen: ({ children }: { children: (connection: { id: string; storage: TokenStorage }) => unknown }) => {
    const id = `server-${mockSight.server}`
    const items = mockStorages.get(id) ?? new Map<string, string>()
    mockStorages.set(id, items)
    return children({
      id,
      storage: { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) },
    })
  },
}))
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

let rerender: () => Promise<void>

function tree() {
  return (
    <StoreContext value={store}>
      <TerminalRoute />
    </StoreContext>
  )
}

/** Shows the terminal on a server of its own, so no other test's answers carry over, unless `again`. */
async function mount(terminals: TerminalInfo[] = [], again = false) {
  if (!again) mockSight.server++
  store = quietStore()
  fakeLink = { input: jest.fn(() => SEQ), dispose: jest.fn(), rtt: null }
  store.setState({
    terminals,
    linkTerminal: (_id, linked) => {
      screen = linked
      return fakeLink as unknown as TerminalLink
    },
  })
  const view = await render(tree())
  rerender = () => act(async () => view.rerender(tree()))
  return view
}

/** Shows the terminal, as `mount` does, and opens its screen. */
async function open(terminals: TerminalInfo[] = [], again = false) {
  const view = await mount(terminals, again)
  await act(() => dom().onReady())
  return view
}

async function blur() {
  mockSight.focused = false
  await rerender()
}

type BackListener = Parameters<typeof BackHandler.addEventListener>[1]
const BACK_PRESS: Parameters<BackListener>[0] = { type: "hardwareBackPress", timeStamp: 0 }
let backListeners: BackListener[] = []

/** Hands Back to the newest listener first, as React Native does, and answers whether one took it. */
async function pressBack(): Promise<boolean> {
  let taken = false
  await act(async () => {
    taken = backListeners.toReversed().some((listener) => listener(BACK_PRESS) === true)
  })
  return taken
}

beforeEach(() => {
  jest.useFakeTimers()
  mockSight.focused = true
  terminalPreferences().setState(DEFAULT_PREFERENCES)
  backListeners = []
  jest.spyOn(BackHandler, "addEventListener").mockImplementation((_event, listener) => {
    backListeners.push(listener)
    return { remove: () => { backListeners = backListeners.filter((kept) => kept !== listener) } }
  })
})

afterEach(() => {
  jest.clearAllMocks()
  jest.restoreAllMocks()
  mockDom.props = null
  delete mockHeader.title
})

test("output and marks handed within one frame cross as one write, and every callback runs in order once it is drawn", async () => {
  await open()
  const drawn: string[] = []
  screen.write(encoder.encode("one"), () => drawn.push("one"))
  screen.mark?.(ECHOED, () => drawn.push("echo"))
  screen.write(encoder.encode("two"), () => drawn.push("two"))
  expect(mockHandle.write).not.toHaveBeenCalled()

  await act(async () => jest.advanceTimersToNextFrame())
  expect(mockHandle.write.mock.calls).toEqual([[1, toBase64(encoder.encode("onetwo")), [{ at: "one".length, mark: ECHOED }]]])
  expect(drawn).toEqual([])

  await act(() => dom().onDrawn(1))
  expect(drawn).toEqual(["one", "echo", "two"])
})

test("the link's round trip reaches the screen only when it changed", async () => {
  await open()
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

test("the screen hears of the system's keyboard once ready and while in sight, and of its going as the screen leaves sight", async () => {
  await mount()
  expect(mockKeyboard.size).toBe(0)
  await act(() => dom().onReady())
  mockKeyboard.get("keyboardWillShow")?.()
  mockKeyboard.get("keyboardWillHide")?.()
  expect(mockHandle.setKeyboard.mock.calls).toEqual([[true], [false]])

  await blur()
  expect(mockHandle.setKeyboard.mock.calls.at(-1)).toEqual([false])
  expect(mockKeyboard.size).toBe(0)
})

/** The shown server's storage, as the screen keeps it. */
function serverStorage(): TokenStorage {
  const items = mockStorages.get(`server-${mockSight.server}`)!
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

test("a program copies once allowed, asks again after Allow once, and never again after Always allow", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  void dom().onClipboard?.("first", "osc")
  void dom().onClipboard?.("second", "osc")
  expect(ask).toHaveBeenCalledTimes(1)
  expect(ask.mock.calls[0]?.[0]).toBe(COPY_ASK)
  expect(setStringAsync).not.toHaveBeenCalled()

  await pressed(ask, ALLOW_ONCE)
  void dom().onClipboard?.("third", "osc")
  expect(ask).toHaveBeenCalledTimes(2)
  await pressed(ask, ALWAYS_ALLOW)
  await act(() => dom().onClipboard?.("fourth", "osc"))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual([["first"], ["third"], ["fourth"]])
  expect(ask).toHaveBeenCalledTimes(2)
  expect(notice.mock.calls).toEqual([[COPIED], [COPIED], [COPIED]])
  expect(clipboardAccess(serverStorage()).write).toBe("always")
})

test("a program refused stays unasked and copies nothing until the app quits", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  await open()
  void dom().onClipboard?.("first", "osc")
  await pressed(ask, REFUSE)
  await act(() => dom().onClipboard?.("second", "osc"))
  expect(ask).toHaveBeenCalledTimes(1)
  expect(setStringAsync).not.toHaveBeenCalled()
})

test.each([
  ["Always copies without asking", "always", [["copied"]]],
  ["Never copies nothing and asks nothing", "never", []],
] as const)("the server's %s", async (_, choice, copies) => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  chooseClipboardAccess(serverStorage(), "write", choice)
  await act(() => dom().onClipboard?.("copied", "osc"))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual(copies)
  expect(ask).not.toHaveBeenCalled()
})

test("a program reads nothing unless the server's choice lets it, and then only once the person allows it", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  jest.mocked(getStringAsync).mockResolvedValueOnce(CLIPBOARD_TEXT).mockResolvedValueOnce(CLIPBOARD_TEXT)
  await open()
  expect(await dom().onClipboardRead?.()).toBeNull()
  expect(ask).not.toHaveBeenCalled()

  chooseClipboardAccess(serverStorage(), "read", "ask")
  const reading = dom().onClipboardRead?.()
  expect(ask.mock.calls[0]?.[0]).toBe(READ_ASK)
  await pressed(ask, ALWAYS_ALLOW)
  expect(await reading).toBe(CLIPBOARD_TEXT)
  expect(await dom().onClipboardRead?.()).toBe(CLIPBOARD_TEXT)
  expect(ask).toHaveBeenCalledTimes(1)
  expect(clipboardAccess(serverStorage())).toEqual({ write: "ask", read: "always" })
})

test("a read allowed after the screen went away reads nothing", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  await open()
  chooseClipboardAccess(serverStorage(), "read", "ask")
  const reading = dom().onClipboardRead?.()
  await blur()
  await pressed(ask, ALLOW_ONCE)
  expect(await reading).toBeNull()
  expect(getStringAsync).not.toHaveBeenCalled()
})

test.each([
  ["a percent fills the bar to it", { state: 1, percent: 40 }, "Progress 40%"],
  ["no percent sweeps the bar", { state: 3, percent: null }, "Progress Working"],
] as const)("%s, and clearing the progress takes the bar away", async (_, progress, label) => {
  const view = await open()
  expect(view.queryByTestId("terminal-progress")).toBeNull()
  await act(() => dom().onProgress?.(progress))
  expect(view.getByTestId("terminal-progress")).toHaveProp("accessibilityLabel", label)
  await act(() => dom().onProgress?.(null))
  expect(view.queryByTestId("terminal-progress")).toBeNull()
})

test("a selection's Copy copies at once, without asking, and says so", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  await act(() => dom().onClipboard?.("selected", "selection"))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual([["selected"]])
  expect(notice).toHaveBeenCalledWith(COPIED)
  expect(ask).not.toHaveBeenCalled()
})

test("the Paste key hands the app's clipboard to the screen", async () => {
  jest.mocked(getStringAsync).mockResolvedValueOnce("pasted")
  await open()
  await dom().onPaste()
  expect(mockHandle.paste).toHaveBeenCalledWith("pasted")
})

function pressed(ask: jest.SpiedFunction<typeof Alert.alert>, text: string) {
  const buttons = ask.mock.calls.at(-1)?.[2] as AlertButton[]
  return act(async () => buttons.find((button) => button.text === text)?.onPress?.())
}

test("a web link a program printed opens once the person chose Open, and no other link asks", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  const openURL = jest.spyOn(Linking, "openURL").mockResolvedValue(undefined)
  await open()
  await dom().onOpenUrl?.(WEB_LINK)
  await dom().onOpenUrl?.("javascript:alert(1)")
  await dom().onOpenUrl?.("intent://scan#Intent;end")
  expect(ask.mock.calls.map(([title, body]) => [title, body])).toEqual([[OPEN_LINK_ASK, WEB_LINK]])
  expect(ask.mock.calls[0]?.[2]).toContainEqual({ text: CANCEL_LINK, style: "cancel" })
  expect(openURL).not.toHaveBeenCalled()

  await pressed(ask, OPEN_LINK)
  expect(openURL.mock.calls).toEqual([[WEB_LINK]])
})

test("a link chosen after the screen went away opens nothing", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  const openURL = jest.spyOn(Linking, "openURL").mockResolvedValue(undefined)
  await open()
  await dom().onOpenUrl?.(WEB_LINK)
  await blur()
  await pressed(ask, OPEN_LINK)
  expect(openURL).not.toHaveBeenCalled()
})

test("a file found after the screen went away opens nothing and says nothing", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  const found = Promise.withResolvers<OpenTarget>()
  await act(async () => store.setState({ resolveClickedFile: () => found.promise }))
  const opening = dom().onOpenFile?.({ path: TARGET.path })
  await blur()
  found.resolve(TARGET)
  await act(async () => opening)
  expect(router.push).not.toHaveBeenCalled()
  expect(notice).not.toHaveBeenCalled()
})

test("an answer to a program's copy after the screen went away copies nothing, and Always allow outlasts the screen", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  const view = await open()
  void dom().onClipboard?.("first", "osc")
  await blur()
  await pressed(ask, ALWAYS_ALLOW)
  expect(setStringAsync).not.toHaveBeenCalled()

  await view.unmount()
  mockSight.focused = true
  await open([], true)
  await act(() => dom().onClipboard?.("second", "osc"))
  expect(jest.mocked(setStringAsync).mock.calls).toEqual([["second"]])
  expect(ask).toHaveBeenCalledTimes(1)
})

test("a hidden screen copies nothing", async () => {
  const ask = jest.spyOn(Alert, "alert").mockImplementation(() => undefined)
  await open()
  await blur()
  await dom().onClipboard?.("program", "osc")
  await dom().onClipboard?.("selected", "selection")
  expect(setStringAsync).not.toHaveBeenCalled()
  expect(ask).not.toHaveBeenCalled()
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

test("Full screen hides the header until Exit full screen, keeps a way to switch terminals, and the next terminal opens in full screen", async () => {
  const first = await open()
  expect(first.getByTestId("terminal-switcher")).toBeOnTheScreen()
  await fireEvent.press(first.getByRole("button", { name: FULL_SCREEN }))
  expect(first.queryByTestId("terminal-end")).toBeNull()
  expect(first.queryByTestId("terminal-switcher")).toBeNull()
  expect(first.getByRole("button", { name: SWITCH_TERMINAL })).toBeOnTheScreen()

  await first.unmount()
  const next = await open([], true)
  expect(next.queryByTestId("terminal-end")).toBeNull()
  await fireEvent.press(next.getByRole("button", { name: EXIT_FULL_SCREEN }))
  expect(next.getByTestId("terminal-end")).toBeOnTheScreen()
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

test.each([
  ["a terminal the server still runs is kept for a cold start to reopen", [{ id: ID, node: NODE, cwd: CWD, command: LABEL, exited: false }], false],
  ["a terminal the server no longer runs shows that its shell exited, and a cold start leaves it closed", [], true],
])("%s", async (_, terminals, gone) => {
  const view = await open(terminals)
  const kept = JSON.stringify({ server: `server-${mockSight.server}`, kind: "terminal", node: NODE, id: ID })
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls).toEqual([[LAST_SCREEN_KEY, kept]])

  await act(async () => store.setState({ connection: "online", refreshTerminals: async () => {} }))

  expect(view.queryByTestId("terminal-exited") !== null).toBe(gone)
  expect(jest.mocked(SecureStore.deleteItemAsync).mock.calls).toEqual(gone ? [[LAST_SCREEN_KEY]] : [])
})

test("a shell that exits and closes takes its screen back once, and so does End", async () => {
  const shell: TerminalInfo = { id: ID, node: NODE, cwd: CWD, command: null, exited: false }
  const view = await open([shell])
  await act(async () => store.setState({ terminals: [] }))
  await act(async () => store.setState({ terminals: [] }))
  const closed = jest.mocked(router.back).mock.calls.length

  const closeTerminal = async () => {
    store.setState({ terminals: [] })
    return null
  }
  await act(async () => store.setState({ terminals: [shell], closeTerminal }))
  await fireEvent.press(view.getByTestId("terminal-end"))
  await act(async () => {})

  expect([closed, jest.mocked(router.back).mock.calls.length]).toEqual([1, 2])
})

test("chosen volume keys hold Ctrl and Fn on the open screen, and go back to the system as the screen leaves sight", async () => {
  terminalPreferences().setState({ volumeKeys: true })
  await mount()
  expect(terminalKeys?.setVolumeKeys).not.toHaveBeenCalled()
  await act(() => dom().onReady())
  mockVolume.listener?.({ key: "down" })
  mockVolume.listener?.({ key: "up" })
  expect(mockHandle.latch.mock.calls).toEqual([["Control"], ["Fn"]])

  await blur()
  expect(jest.mocked(terminalKeys!.setVolumeKeys).mock.calls).toEqual([[true], [false]])
  expect(mockVolume.listener).toBeNull()
})

test("the volume keys stay the system's unless chosen", async () => {
  await open()
  expect(terminalKeys?.setVolumeKeys).not.toHaveBeenCalled()
  expect(mockVolume.listener).toBeNull()
})

test("chosen, Back sends Escape even in full screen, and leaves once no link takes it", async () => {
  fullScreenChoices().setState({ terminal: true })
  terminalPreferences().setState({ backSendsEscape: true })
  const view = await mount()
  expect(await pressBack()).toBe(false)

  await act(() => dom().onReady())
  expect(await pressBack()).toBe(true)
  expect(fakeLink.input.mock.calls).toEqual([[ESCAPE]])
  expect(view.queryByTestId("terminal-end")).toBeNull()
  fullScreenChoices().setState({ terminal: false })
})

test("unchosen, Back leaves full screen and sends nothing", async () => {
  fullScreenChoices().setState({ terminal: true })
  const view = await open()
  expect(await pressBack()).toBe(true)
  expect(view.getByTestId("terminal-end")).toBeOnTheScreen()
  expect(fakeLink.input).not.toHaveBeenCalled()
  fullScreenChoices().setState({ terminal: false })
})

test.each([
  ["chosen, a key on the row and the bell tap", true, 2],
  ["unchosen, nothing taps", false, 0],
])("%s", async (_, haptics, taps) => {
  terminalPreferences().setState({ haptics })
  jest.spyOn(nativeNotifier, "message").mockImplementation(() => undefined)
  await open()
  await dom().onHaptic()
  await dom().onBell?.()
  expect(terminalKeys?.tap).toHaveBeenCalledTimes(taps)
})

test("the compose field's draft outlasts the screen, and reaches only its own terminal once the next screen is ready", async () => {
  const view = await open()
  expect(mockHandle.restoreDraft.mock.calls).toEqual([[""]])
  await dom().onDraft(DRAFT)
  await view.unmount()

  await mount([], true)
  expect(mockHandle.restoreDraft.mock.calls).toEqual([[""]])
  await act(() => dom().onReady())
  expect(mockHandle.restoreDraft.mock.calls.at(-1)).toEqual([DRAFT])

  await open()
  expect(mockHandle.restoreDraft.mock.calls.at(-1)).toEqual([""])
})
