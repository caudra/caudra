import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"
import { Linking } from "react-native"
import { router } from "expo-router"
import { createStore } from "zustand/vanilla"

import { SELF_NODE } from "@/lib/node"
import { emptySession } from "@/chat/reducer"
import { StoreContext } from "@/store"
import { MediaScopeContext } from "~/chat/media"
import { Markdown } from "~/markdown/markdown"
import type { ReadImage } from "~/servers/connection"
import { quietStore } from "~/test/quiet-store"
import { OUTSIDE_WORKTREE } from "~/workbench/open-file"
import { nativeNotifier } from "~/servers/notifier"
import { fileHref } from "~/navigation/routes"

const SCOPE = { session: "chat", node: SELF_NODE, cwd: "/repo/sub", tree: { id: "tree", root: "/repo" } }
const URI = "data:image/png;base64,aQ=="
const read = jest.fn<ReadImage>(async () => URI)
const mockMedia = createStore(() => ({ origin: "https://paired.test", read }))
const store = quietStore()
store.setState({ sessions: { chat: emptySession(SCOPE.session, SCOPE.cwd) }, refreshProjects: async () => {},
  projectTree: [{ id: "project", name: "repo", root: SCOPE.tree.root, sessions: [], worktrees: [{ ...SCOPE.tree, main: true, sessions: [], branch: null }] }],
})
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: { media: mockMedia } }) }))
jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))
jest.mock("react-native-safe-area-context", () => ({ SafeAreaView: require("react-native").View, useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.clearAllMocks(); jest.restoreAllMocks() })

function show(text: string, streaming = false) {
  return render(<StoreContext value={store}><MediaScopeContext value={SCOPE}><Markdown text={text} streaming={streaming} /></MediaScopeContext></StoreContext>)
}

test("a styled image reference reads from the session worktree and opens its in-memory image", async () => {
  await show("Before **![Plot][graph]** after.\n\n[graph]: ../plots/chart%201.png")
  expect(read.mock.calls.map(([path]) => path)).toEqual(["/api/n/self/worktrees/tree/read?path=plots%2Fchart+1.png"])
  await fireEvent.press(await screen.findByLabelText("Open image: Plot"))
  expect(screen.getByTestId("full-screen-image").props.source).toEqual({ uri: URI })
  await fireEvent.press(screen.getByLabelText("Close"))
  expect(screen.queryByTestId("full-screen-image")).toBeNull()
})

test("remote images are links, never reads, and a badge uses the enclosing link", async () => {
  const open = jest.spyOn(Linking, "openURL").mockResolvedValue(undefined)
  await show("![Remote](https://external.test/a.png)\n\n[![Badge](https://external.test/b.png)](https://docs.test/)\n\n![Unsafe](data:text/html,no)")
  expect(read).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByText("Remote image: Remote"))
  await fireEvent.press(screen.getByText("Remote image: Badge"))
  expect(open.mock.calls).toEqual([["https://external.test/a.png"], ["https://docs.test/"]])
  expect(screen.queryByTestId("chat-image")).toBeNull()
})

test("streaming does not read a half-written image path", async () => {
  await show("Look ![Plot](./assets/p", true)
  expect(read).not.toHaveBeenCalled()
})

test("file references use the editor with line numbers, not the system URL handler", async () => {
  const open = jest.spyOn(Linking, "openURL").mockResolvedValue(undefined)
  await show("[Source][ref] and [Unsafe](intent:foo)\n\n[ref]: ../My%20File.ts#L12")
  await fireEvent.press(screen.getByText("Source"))
  expect(router.push).toHaveBeenCalledWith(fileHref({ node: SELF_NODE, worktree: "tree", path: "My File.ts", line: 12 }))
  expect(screen.queryByRole("link", { name: "Unsafe" })).toBeNull()
  expect(open).not.toHaveBeenCalled()
})

test("an encoded path outside the worktree is refused by the editor", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  await show("[File](%2e%2e/%2e%2e/etc/passwd)")
  await fireEvent.press(screen.getByText("File"))
  expect(notice).toHaveBeenCalledWith(OUTSIDE_WORKTREE)
  expect(router.push).not.toHaveBeenCalled()
})

test("images outside the checkout and paths that are not images trigger no reads", async () => {
  await show("![Outside](../../outside.png) and ![Document](./valid.pdf)")
  expect(screen.getByText("Outside")).toBeDefined()
  expect(screen.getByText(/Document/)).toBeDefined()
  expect(read).not.toHaveBeenCalled()
})

test("a failed image decode can retry with fresh bytes", async () => {
  await show("![Plot](plot.png)")
  const thumbnail = await screen.findByTestId("chat-image")
  expect(thumbnail.props.resizeMethod).toBe("resize")
  await fireEvent(thumbnail, "error")
  await fireEvent.press(screen.getByText(/Tap to try again/))
  expect(read.mock.calls.map(([, , refresh]) => refresh)).toEqual([false, true])
  expect(await screen.findByTestId("chat-image")).toBeDefined()
})

test("opening a file from a footnote dismisses the sheet", async () => {
  await show("Read[^a].\n\n[^a]: [File](example.ts)")
  await fireEvent.press(screen.getByLabelText("Footnote 1"))
  await fireEvent.press(within(screen.getByTestId("footnote")).getByText("File"))
  expect(screen.queryByTestId("footnote")).toBeNull()
  expect(router.push).toHaveBeenCalledWith(fileHref({ node: SELF_NODE, worktree: "tree", path: "sub/example.ts" }))
})

test("footnotes number by reference order and open the definition without losing the reading position", async () => {
  await show("One[^b], two[^a], again[^b].\n\n[^a]: First definition\n\n[^b]: A **bold** definition\n\n[^unused]: Not referenced")
  expect(screen.queryByText("Not referenced")).toBeNull()
  expect(screen.getByText("First definition")).toBeDefined()
  await fireEvent.press(screen.getAllByLabelText("Footnote 1")[1]!)
  expect(within(screen.getByTestId("footnote")).getByText("bold")).toBeDefined()
  await fireEvent.press(screen.getByLabelText("Close"))
  expect(screen.queryByTestId("footnote")).toBeNull()
})
