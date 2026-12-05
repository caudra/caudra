import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { AccessibilityInfo, FlatList, View, type ScrollViewInstance, type ViewProps } from "react-native"

import { DISMISS } from "@/chat/ask-words"

import { JUMP_TO_LATEST, LIST_TOP_PX } from "@/chat/follow"
import { CLOSE_FIND, CONVERSATION_TURNS, FIND, NEXT_MATCH, PREVIOUS_MATCH, turnLabel } from "@/chat/navigation"
import { reduce } from "@/chat/reducer"
import { CALL_UNAVAILABLE, FINDING_CALL, SHOWING_CALL, type CallSite } from "@/chat/reveal"
import type { ChatEvent } from "@/chat/types"
import { StoreContext } from "@/store"
import { MessageList } from "~/chat/message-list"
import { COLLAPSE, GO_TO_HEADER } from "~/chat/pinned-fold"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
afterEach(() => { jest.restoreAllMocks(); jest.useRealTimers() })

const prompts = [promptItem("1", "First needle"), promptItem("2", "No match"), promptItem("3", "Last needle")]
const scroll = (y: number) => ({ nativeEvent: { contentOffset: { x: 0, y }, contentSize: { width: 360, height: 900 }, layoutMeasurement: { width: 360, height: 400 } } })
const button = (name: string) => screen.getByRole("button", { name })

async function chat(shown = sessionWith(prompts), closeFind?: () => void) {
  const store = openStore(shown, [])
  await render(<StoreContext value={store}><MessageList sessionId={SESSION} running closeFind={closeFind} /></StoreContext>)
  return store
}

test("scrolling away counts new rows until the reader jumps to latest", async () => {
  const end = jest.spyOn(FlatList.prototype, "scrollToEnd").mockImplementation(() => {})
  const store = await chat()
  const list = screen.getByTestId("message-list")
  await fireEvent(list, "scrollBeginDrag", scroll(500))
  await fireEvent.scroll(list, scroll(200))
  await fireEvent(list, "scrollEndDrag", scroll(200))
  expect(button(JUMP_TO_LATEST)).toBeVisible()
  await act(() => store.setState({ sessions: { [SESSION]: sessionWith([...prompts, promptItem("4", "More"), promptItem("5", "Again")]) } }))
  await fireEvent.scroll(list, scroll(500))
  await fireEvent.press(button(`${JUMP_TO_LATEST} · 2 new`))
  expect(end).toHaveBeenCalled()
  expect(screen.queryByTestId("jump-to-latest")).toBeNull()
})

test("find scrolls to and highlights matching rows, wraps in both directions and reports no matches", async () => {
  const go = jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  const close = jest.fn()
  await chat(sessionWith(prompts), close)
  const input = screen.getByPlaceholderText(FIND)
  await fireEvent.changeText(input, "NEEDLE")
  function hit(n: number, index: number) {
    expect(screen.getByText(`${n}/2`)).toBeVisible()
    expect(screen.getByTestId(`timeline-${prompts[index].key}`)).toBeSelected()
    expect(go).toHaveBeenLastCalledWith(expect.objectContaining({ index }))
  }
  hit(1, 0)
  await fireEvent.press(button(PREVIOUS_MATCH))
  hit(2, 2)
  await fireEvent.press(button(NEXT_MATCH))
  hit(1, 0)
  await fireEvent.changeText(input, "absent")
  expect(screen.getByText("0 matches")).toBeVisible()
  expect(button(NEXT_MATCH)).toBeDisabled()
  await fireEvent.press(button(CLOSE_FIND))
  expect(close).toHaveBeenCalled()
})

test("find holds its row when earlier text starts to match, including after new rows arrive", async () => {
  const go = jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  const store = await chat(sessionWith(prompts), jest.fn())
  await fireEvent.changeText(screen.getByPlaceholderText(FIND), "needle")
  await fireEvent.press(button(NEXT_MATCH))
  go.mockClear()
  const earlier = { ...prompts[1], text: "Now a needle" }
  const shown = store.getState().sessions[SESSION]
  await act(() => store.setState({ sessions: { [SESSION]: { ...shown, entities: { ...shown.entities, [earlier.key]: earlier } } } }))
  expect(screen.getByText("3/3")).toBeVisible()
  expect(screen.getByTestId(`timeline-${prompts[2].key}`)).toBeSelected()
  await act(() => store.setState({ sessions: { [SESSION]: sessionWith([prompts[0], earlier, prompts[2], promptItem("4", "More")]) } }))
  expect(screen.getByText("3/3")).toBeVisible()
  expect(screen.getByTestId(`timeline-${prompts[2].key}`)).toBeSelected()
  expect(go).not.toHaveBeenCalled()
})

test("find counts a match streamed into a reply it already shows", async () => {
  jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  const chunk = (text: string): ChatEvent => ({ type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "reply", content: { type: "text", text } } })
  const store = await chat(reduce(sessionWith(prompts), [chunk("Still looking")]), jest.fn())
  await fireEvent.changeText(screen.getByPlaceholderText(FIND), "needle")
  expect(screen.getByText("1/2")).toBeVisible()
  const shown = store.getState().sessions[SESSION]
  await act(() => store.setState({ sessions: { [SESSION]: reduce(shown, [chunk(" for the needle")]) } }))
  expect(screen.getByText("1/3")).toBeVisible()
})

test("rows arriving while following do not show the jump pill", async () => {
  const store = await chat()
  await act(() => store.setState({ sessions: { [SESSION]: sessionWith([...prompts, promptItem("4", "More")]) } }))
  expect(screen.getByText("More")).toBeVisible()
  expect(screen.queryByTestId("jump-to-latest")).toBeNull()
})

test("momentum reaching the end resumes follow after the drag ends", async () => {
  await chat()
  const list = screen.getByTestId("message-list")
  await fireEvent(list, "scrollBeginDrag", scroll(500))
  await fireEvent(list, "scrollEndDrag", scroll(200))
  await fireEvent(list, "scrollBeginDrag", scroll(200))
  await fireEvent(list, "scrollEndDrag", scroll(450))
  expect(button(JUMP_TO_LATEST)).toBeVisible()
  await fireEvent(list, "momentumScrollBegin", scroll(450))
  await fireEvent(list, "momentumScrollEnd", scroll(500))
  expect(screen.queryByTestId("jump-to-latest")).toBeNull()
})

test("growth inside a row is unseen activity until a drag reaches the end", async () => {
  const store = await chat()
  const list = screen.getByTestId("message-list")
  await fireEvent(list, "scrollBeginDrag", scroll(500))
  await fireEvent(list, "scrollEndDrag", scroll(200))
  const shown = store.getState().sessions[SESSION]
  await act(() => store.setState({ sessions: { [SESSION]: { ...shown, revision: shown.revision + 1 } } }))
  expect(button(`${JUMP_TO_LATEST} · new activity`)).toBeVisible()
  await fireEvent(list, "scrollBeginDrag", scroll(200))
  await fireEvent(list, "scrollEndDrag", scroll(500))
  expect(screen.queryByTestId("jump-to-latest")).toBeNull()
})

test("choosing a turn jumps to its prompt and releases follow", async () => {
  const go = jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  await chat()
  await fireEvent.press(button(CONVERSATION_TURNS))
  await fireEvent.press(button(turnLabel(1)))
  expect(go).toHaveBeenCalledWith(expect.objectContaining({ index: 1 }))
  expect(screen.queryByTestId("turn-picker")).toBeNull()
  expect(button(JUMP_TO_LATEST)).toBeVisible()
})

function pinLayout() {
  jest.useFakeTimers()
  // At measurement time the native scroll is already beyond the JS event's offset.
  const origin = -240
  jest.spyOn(FlatList.prototype, "getNativeScrollRef").mockReturnValue({
    getInnerViewRef: () => ({ getBoundingClientRect: () => ({ top: origin }) }),
  } as unknown as ScrollViewInstance)
  return jest.spyOn(View.prototype, "getBoundingClientRect").mockImplementation(function (this: { props: ViewProps }) {
    return { top: origin + 100, bottom: origin + (this.props.accessibilityState?.expanded ? 140 : 400) }
  })
}

const nextFrame = () => act(() => jest.advanceTimersToNextFrame())

test("an expanded row pins only while its header is above the view and its body still crosses the top", async () => {
  const go = jest.spyOn(FlatList.prototype, "scrollToOffset").mockImplementation(() => {})
  pinLayout()
  const title = "Review results"
  const body = "Details of the review"
  await chat(reduce(sessionWith(prompts), [{ type: "structured", notification: { sessionId: SESSION, runId: 1, eventId: "review", event: {
    type: "notice", kind: "injected", tone: "info", text: `${title}\n${body}`, observation: true,
  } } }]))
  const list = screen.getByTestId("message-list")
  await fireEvent.press(screen.getByText(title))
  expect(screen.getByText(body)).toBeVisible()
  expect(screen.queryByTestId("pinned-bar")).toBeNull()
  await fireEvent.scroll(list, scroll(200))
  await nextFrame()
  await fireEvent.press(button(GO_TO_HEADER))
  expect(go).toHaveBeenCalledWith({ offset: 100 - LIST_TOP_PX, animated: false })
  await fireEvent.press(button(CONVERSATION_TURNS))
  await fireEvent.scroll(list, scroll(410))
  await nextFrame()
  expect(screen.getByTestId("turn-picker")).toBeVisible()
  await fireEvent.press(button("Close"))
  expect(screen.queryByTestId("pinned-bar")).toBeNull()
  await fireEvent.scroll(list, scroll(200))
  await nextFrame()
  await fireEvent.press(button(COLLAPSE))
  await nextFrame()
  expect(screen.queryByTestId("pinned-bar")).toBeNull()
  expect(screen.queryByText(body)).toBeNull()
})

test("streaming into the pinned fold updates its line without measuring or rendering the list again", async () => {
  const bounds = pinLayout()
  const title = "Review results"
  const event = { type: "structured", notification: { sessionId: SESSION, runId: 1, eventId: "review", event: {
    type: "notice", kind: "injected", tone: "info", text: `${title}\nDetails of the review`, observation: true,
  } } } as const
  const shown = reduce(sessionWith(), [event])
  const store = await chat(shown)
  await fireEvent.press(screen.getByText(title))
  await fireEvent.scroll(screen.getByTestId("message-list"), scroll(200))
  await nextFrame()
  const bar = screen.getByTestId("pinned-bar")
  const draws = jest.spyOn(FlatList.prototype, "render")
  bounds.mockClear()
  const row = shown.entities["notice:review"]
  if (row.type !== "notice") throw new Error("Missing review")
  for (const word of [" so", " far"]) {
    const next = store.getState().sessions[SESSION]
    const text = `${title}${word}\n${row.text}`
    await act(() => store.setState({ sessions: { [SESSION]: { ...next, revision: next.revision + 1, entities: { ...next.entities, [row.key]: { ...row, text } } } } }))
    await nextFrame()
    expect(within(bar).getByText(title + word)).toBeVisible()
  }
  expect(screen.getByTestId("pinned-bar")).toBe(bar)
  expect(bounds).not.toHaveBeenCalled()
  expect(draws).not.toHaveBeenCalled()
})

test("a reveal scrolls to its row, marks it and says so, and the mark goes once the reader scrolls", async () => {
  jest.useFakeTimers()
  const go = jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  const announce = jest.spyOn(AccessibilityInfo, "announceForAccessibility").mockImplementation(() => {})
  const done = jest.fn()
  const reveal: CallSite = { lane: null, keys: [prompts[1].key], expand: false }
  await render(<StoreContext value={openStore(sessionWith(prompts), [])}><MessageList sessionId={SESSION} running={false} reveal={reveal} onRevealed={done} /></StoreContext>)
  expect(go).toHaveBeenLastCalledWith(expect.objectContaining({ index: 1 }))
  expect(within(screen.getByTestId(`timeline-${prompts[1].key}`)).getByTestId("revealed-row")).toBeOnTheScreen()
  expect(announce).toHaveBeenCalledWith(SHOWING_CALL)
  expect(done).toHaveBeenCalled()
  await fireEvent(screen.getByTestId("message-list"), "scrollBeginDrag", scroll(500))
  expect(screen.queryByTestId("revealed-row")).toBeNull()
})

test("a call the conversation does not show reads earlier pages for it, then says it is unavailable and marks no other row", async () => {
  const go = jest.spyOn(FlatList.prototype, "scrollToIndex").mockImplementation(() => {})
  const read = jest.fn()
  const done = jest.fn()
  const store = openStore(sessionWith(prompts), [])
  const reveal: CallSite = { lane: null, keys: ["tool:absent"], expand: true }
  const view = await render(<StoreContext value={store}><MessageList sessionId={SESSION} running={false} reveal={reveal} onRevealed={done} onStartReached={read} /></StoreContext>)
  expect(read).toHaveBeenCalledTimes(1)
  expect(screen.getByText(FINDING_CALL)).toBeOnTheScreen()
  expect(done).not.toHaveBeenCalled()
  await view.rerender(<StoreContext value={store}><MessageList sessionId={SESSION} running={false} reveal={reveal} onRevealed={done} /></StoreContext>)
  expect(screen.getByText(CALL_UNAVAILABLE)).toBeOnTheScreen()
  expect(done).toHaveBeenCalled()
  expect(go).not.toHaveBeenCalled()
  expect(screen.queryByTestId("revealed-row")).toBeNull()
  await fireEvent.press(button(DISMISS))
  expect(screen.queryByTestId("reveal-status")).toBeNull()
})
