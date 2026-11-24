import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { activateKeepAwakeAsync, deactivateKeepAwake } from "expo-keep-awake"
import * as SecureStore from "expo-secure-store"
import { View } from "react-native"

import { KEEP_AWAKE_KEY, KEEP_SCREEN_ON, KeepAwakeButton, keepAwakeChoices, LET_SCREEN_TURN_OFF, useKeepScreenOn } from "~/ui/keep-awake"
import type { ScreenKind } from "~/ui/screen-choices"

const mockSight = { focused: true, foreground: true }

jest.mock("expo-keep-awake", () => ({ activateKeepAwakeAsync: jest.fn(async () => {}), deactivateKeepAwake: jest.fn(async () => {}) }))
jest.mock("expo-secure-store", () => ({ getItem: jest.fn(() => JSON.stringify({ terminal: true, chat: false })), setItemAsync: jest.fn(async () => {}) }))
jest.mock("expo-router", () => ({ useIsFocused: () => mockSight.focused }))
jest.mock("~/terminal/use-foreground", () => ({ useForeground: () => mockSight.foreground }))

const loaded = keepAwakeChoices().getState()

function Screen({ kind }: { kind: ScreenKind }) {
  const keepAwake = useKeepScreenOn(kind)
  return (
    <View>
      <KeepAwakeButton action={keepAwake} />
    </View>
  )
}

const activations = () => jest.mocked(activateKeepAwakeAsync).mock.calls.length
const deactivations = () => jest.mocked(deactivateKeepAwake).mock.calls.length

async function sight(view: Awaited<ReturnType<typeof render>>, focused: boolean, foreground: boolean) {
  mockSight.focused = focused
  mockSight.foreground = foreground
  await act(async () => view.rerender(<Screen kind="terminal" />))
}

beforeEach(() => {
  jest.clearAllMocks()
  keepAwakeChoices().setState({ terminal: true, chat: false })
  mockSight.focused = true
  mockSight.foreground = true
})

test("each kind keeps the screen on as the device last chose for it", async () => {
  expect(loaded).toEqual({ terminal: true, chat: false })
  const terminal = await render(<Screen kind="terminal" />)
  expect(activations()).toBe(1)
  expect(screen.getByRole("button", { name: LET_SCREEN_TURN_OFF })).toBeOnTheScreen()
  await act(async () => terminal.unmount())
  expect(deactivations()).toBe(1)

  await render(<Screen kind="chat" />)
  expect(activations()).toBe(1)
  expect(screen.getByRole("button", { name: KEEP_SCREEN_ON })).toBeOnTheScreen()
})

test("the screen may turn off while the kept screen loses focus or the app goes to the background", async () => {
  const view = await render(<Screen kind="terminal" />)
  const tag = jest.mocked(activateKeepAwakeAsync).mock.calls[0]![0]

  await sight(view, false, true)
  expect(jest.mocked(deactivateKeepAwake).mock.calls).toEqual([[tag]])
  await sight(view, true, true)
  expect(activations()).toBe(2)
  await sight(view, true, false)
  expect(deactivations()).toBe(2)
  await sight(view, true, true)
  expect(activations()).toBe(3)
  expect(jest.mocked(activateKeepAwakeAsync).mock.calls.every(([called]) => called === tag)).toBe(true)
})

test("the button changes and saves the choice for its kind alone", async () => {
  await render(<Screen kind="terminal" />)
  await fireEvent.press(screen.getByRole("button", { name: LET_SCREEN_TURN_OFF }))
  expect(deactivations()).toBe(1)
  expect(keepAwakeChoices().getState()).toEqual({ terminal: false, chat: false })
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls.at(-1)).toEqual([KEEP_AWAKE_KEY, JSON.stringify({ terminal: false, chat: false })])

  await fireEvent.press(screen.getByRole("button", { name: KEEP_SCREEN_ON }))
  expect(activations()).toBe(2)
  expect(keepAwakeChoices().getState()).toEqual({ terminal: true, chat: false })
})
